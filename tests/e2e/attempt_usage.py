"""Read-only W24 metering of order attempts in a disposable daily lab."""
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
import stat

try:
    from compression import zstd
except ImportError:  # Python < 3.14
    zstd = None


FIELDS = ("input", "output", "cacheRead", "cacheWrite", "totalTokens")
NATIVE = {
    "pi": FIELDS,
    "dsh": ("inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens", "totalTokens"),
    "codex": ("input_tokens", "output_tokens", "cached_input_tokens", None, "total_tokens"),
}
TRANSPORT = {"pi": "pi-stdio", "dsh": "acp", "codex": "app-server"}
HEX_ID = re.compile("[a-f0-9]{32}")
SEGMENT = re.compile("[a-zA-Z0-9_-]{1,128}")


class Conflict(Exception):
    """Do not publish even a partial total when event identity or order failed."""


def attempt_rows(db):
    # Preserve unbound, failed, interrupted and resident attempts in the denominator.
    # Reused seat numbers and project names cannot establish historical identity.
    return [dict(row) for row in db.execute("""
        SELECT a.run,a.order_id,a.round,a.started_ms,a.ended_ms,r.project,r.owner,
               r.started_ms AS run_start,r.ended_ms AS run_end,i.memory_key,
               e.claim->>'harness' AS harness,e.claim->'source_ref' AS source_ref,
               e.claim->>'requested_model' AS requested_model,
               e.claim->>'requested_effort' AS requested_effort,
               e.host->>'transport' AS transport,e.host->>'version' AS host_version,
               e.session->>'model' AS host_model,e.session->>'sent_effort' AS sent_effort,
               e.session->>'effort' AS effort,e.session->>'effort_status' AS effort_status
        FROM order_attempts a
        LEFT JOIN work_runs r ON r.id=a.run AND r.order_id=a.order_id AND r.owner=a.owner
        LEFT JOIN run_environments e ON e.run=r.id AND e.claim->>'instance'=a.uid
          AND e.claim->>'owner_identity'=a.identity AND e.claim->>'order_version'=a.input_version
        LEFT JOIN project_instances i ON i.project=r.project AND i.uid=a.uid
          AND EXISTS(SELECT 1 FROM person_profiles p WHERE p.agent=a.owner AND p.identity=a.identity)
        ORDER BY a.started_ms,a.rowid""")]


def _label(value):
    # Use the same restricted model vocabulary as orchestrator/environment.rs.
    if (isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.:/+-]{0,159}", value)
            and all(p not in ("", ".", "..") and
                    not p.startswith(("sk-", "ghp_", "ghs_", "github_pat_"))
                    for p in re.split("[/:]", value))):
        return value
    return None


def _number(value):
    return value if type(value) is int and value >= 0 else None


def _source(ref):
    if ref is None:
        return None
    if (not isinstance(ref, dict) or set(ref) != {"kind", "source_id", "revision"}
            or not isinstance(ref["kind"], str) or ref["kind"] not in TRANSPORT
            or not isinstance(ref["source_id"], str)
            or not HEX_ID.fullmatch(ref["source_id"]) or not _number(ref["revision"])):
        raise ValueError("invalid model source")
    return ref["kind"], ref["source_id"], ref["revision"]


def verified_pools(records):
    """Only the operator can supply these bindings, independently of host logs."""
    if not isinstance(records, list):
        raise ValueError("expected a list of verified pools")
    bindings = {}
    for rec in records:
        if (not isinstance(rec, dict) or set(rec) != {"source_ref", "provider", "from_ms", "until_ms", "pool"}
                or rec["source_ref"] is None or not _label(rec["provider"])
                or _number(rec["from_ms"]) is None or not _number(rec["until_ms"])
                or rec["from_ms"] >= rec["until_ms"] or not _number(rec["pool"])):
            raise ValueError("invalid verified pool")
        key = _source(rec["source_ref"]), rec["provider"]
        bindings.setdefault(key, []).append((rec["from_ms"], rec["until_ms"], rec["pool"]))
    return bindings


def _pool(bindings, source, provider, row):
    start, end = row["run_start"], row["run_end"]
    if start is None or end is None or start > end:
        return None, "unknown"
    relevant = [(lo, hi, pool) for lo, hi, pool in bindings.get((source, provider), ())
                if lo <= end and hi > start]
    if len({pool for _, _, pool in relevant}) > 1:
        return None, "conflict"
    for lo, hi, pool in relevant:
        if lo <= start and end < hi:
            return pool, "operator_verified"
    return None, "unknown"


def _regular(path, root):
    # Never open a symlink, special file, hard link or a path outside the lab.
    # Only inspect files below the exact daemon-selected runtime directory.
    current = root
    for part in path.relative_to(root).parts:
        if part in ("", ".", ".."):
            return False
        current /= part
        info = current.lstat()
        if current != path and not stat.S_ISDIR(info.st_mode):
            return False
    return current != root and stat.S_ISREG(info.st_mode) and info.st_nlink == 1


def _runtime(hosts, row, source):
    project, owner, key = row["project"], row["owner"], row["memory_key"]
    if (not all(isinstance(v, str) and SEGMENT.fullmatch(v) for v in (project, owner, key))
            or not isinstance(row["run"], str) or not HEX_ID.fullmatch(row["run"])):
        raise ValueError("unbound attempt")
    harness = row["harness"]
    root = hosts / project / key
    if source:
        kind, source_id, revision = source
        if kind != harness:
            raise ValueError("source mismatch")
        root = root / "model-sources" / source_id / str(revision)
    base = root / "runtime" / harness
    if harness != "codex":
        base /= project
    base = base / owner / "captain"
    directory = base / "agent" if harness == "pi" else base
    path = directory / "session-meta" / (row["run"] + ".json")
    if not _regular(path, hosts):
        raise ValueError("unbound session")
    meta = json.loads(path.read_bytes())
    if (not isinstance(meta, dict) or meta.get("session_id") != row["run"]
            or meta.get("role") != "captain" or not isinstance(meta.get("external_session_id"), str)
            or not meta["external_session_id"]):
        raise ValueError("unbound session")
    return base, meta["external_session_id"], meta.get("working_dir")


def _entry(line):
    item = json.loads(line)
    if not isinstance(item, dict):
        raise ValueError("invalid session row")
    return item


def _identify(path, harness):
    with path.open("rb") as stream:
        return _header(stream.readline(), harness)


def _header(line, harness):
    item = _entry(line)
    if harness == "pi" and item.get("type") == "session":
        return item.get("id"), None
    if harness == "codex" and item.get("type") == "session_meta":
        payload = item.get("payload")
        if isinstance(payload, dict):
            return payload.get("id"), _label(payload.get("model_provider"))
    raise ValueError("missing session header")


def _session(hosts, harness, base, ext, cwd, indices):
    if harness == "dsh":
        if (not SEGMENT.fullmatch(ext) or not isinstance(cwd, str)
                or not Path(cwd).is_absolute()):
            raise ValueError("invalid DSH session")
        encoded = "-" + cwd.replace("/", "-") + "--"
        path = base / "home/sessions" / encoded / ext / "session.v4.jsonl.zstd"
        if not _regular(path, hosts):
            raise ValueError("unbound DSH session")
        return path, ext, None

    sessions = base / "sessions"
    if sessions.is_symlink():
        raise ValueError("unsafe sessions directory")
    if harness == "pi" and Path(ext).is_absolute():
        path = Path(ext)
        if not path.is_relative_to(sessions) or path.suffix != ".jsonl" or not _regular(path, hosts):
            raise ValueError("invalid Pi session path")
        session, provider = _identify(path, harness)
        if not isinstance(session, str) or not session:
            raise ValueError("invalid Pi session header")
        return path, session, provider

    # An ID-only binding needs a header lookup. Read each directory once
    # even when the same seat handled many attempts.
    if sessions not in indices:
        index = {}
        pattern = "*.jsonl" if harness == "pi" else "rollout-*.jsonl"
        for path in sessions.rglob(pattern):
            try:
                if not _regular(path, hosts):
                    continue
                session, provider = _identify(path, harness)
            except (ValueError, OSError, RecursionError):
                continue
            if isinstance(session, str) and session:
                index.setdefault(session, []).append((path, session, provider))
        indices[sessions] = index
    matches = indices[sessions].get(ext, [])
    if not matches:
        raise ValueError("no matching session")
    if len(matches) != 1:
        raise Conflict("ambiguous_session")
    return matches[0]


def _events(harness, path, session, provider):
    if harness == "dsh":
        try:
            with zstd.open(path, "rb") as stream:
                for line in stream:
                    item = _entry(line)
                    if item.get("type") != "assistant/message":
                        continue
                    seq, data = _number(item.get("seq")), item.get("data")
                    if seq is None or not isinstance(data, dict):
                        raise ValueError("invalid DSH event")
                    message = data.get("message")
                    source = message.get("source") if isinstance(message, dict) else None
                    if not isinstance(source, dict) or source.get("kind") != "model":
                        source = {}
                    yield seq, source.get("provider"), source.get("model"), data.get("usage"), False
        except zstd.ZstdError as error:
            raise ValueError("invalid compressed session") from error
        return

    with path.open("rb") as stream:
        if _header(stream.readline(), harness) != (session, provider):
            raise Conflict("changed_header")
        model = None
        for line_no, line in enumerate(stream, 2):
            item = _entry(line)
            if item.get("type") in ("session", "session_meta"):
                raise Conflict("multiple_headers")
            if harness == "pi":
                if item.get("type") != "message":
                    continue
                msg = item.get("message")
                if not isinstance(msg, dict):
                    raise ValueError("invalid Pi message")
                if msg.get("role") != "assistant":
                    continue
                seq = item.get("id")
                if not isinstance(seq, str) or not seq:
                    raise ValueError("missing Pi message identity")
                interrupted = msg.get("stopReason") in ("aborted", "error")
                yield seq, msg.get("provider"), msg.get("model"), msg.get("usage"), interrupted
            elif item.get("type") in ("event_msg", "turn_context"):
                data = item.get("payload")
                if not isinstance(data, dict):
                    raise ValueError("invalid Codex event")
                if item["type"] == "turn_context":
                    model = _label(data.get("model"))
                elif data.get("type") == "token_count":
                    # A rollout has no per-message usage ID. Use the persisted
                    # line number. Never add last_token_usage to this total.
                    info = data.get("info")
                    usage = info.get("total_token_usage") if isinstance(info, dict) else None
                    yield line_no, provider, model, usage, False


def _group(provider, model):
    return dict(provider=provider, model=model, events=0,
                observed=dict.fromkeys(FIELDS), coverage=dict.fromkeys(FIELDS, 0))


def _meter(harness, events):
    seen, groups = {}, {}
    cumulative = harness == "codex"
    for seq, provider, model, usage, interrupted in events:
        if usage is not None and not isinstance(usage, dict):
            raise ValueError("invalid usage")
        # Compare only the native fields that affect attribution and counting.
        # Keep null distinct from a missing field, true from 1, and 1 from 1.0.
        # Neither raw host labels nor malformed values belong in the report.
        native = {k: v for k, v in (usage or {}).items() if k in NATIVE[harness]}
        raw = json.dumps([provider, model, interrupted, native], sort_keys=True)
        event = sha256(raw.encode()).digest()
        if seq in seen:
            if seen[seq] != event:
                raise Conflict("inconsistent_event")
            continue
        seen[seq] = event
        provider, model = _label(provider), _label(model)
        counts = tuple(_number(native.get(k)) for k in NATIVE[harness])
        if interrupted and not any(counts):
            counts = (None,) * len(FIELDS)
        key = provider, model
        if key not in groups:
            groups[key] = _group(*key)
        group = groups[key]
        group["events"] += 1
        for field, value in zip(FIELDS, counts):
            if value is None:
                continue
            old = group["observed"][field]
            if cumulative and old is not None and value < old:
                raise Conflict("cumulative_regression")
            group["coverage"][field] += 1
            group["observed"][field] = value if cumulative or old is None else old + value
    # A cumulative session spanning models cannot be billed to the last model.
    if cumulative and sum(any(g["coverage"].values()) for g in groups.values()) > 1:
        raise Conflict("cumulative_model_change")
    return list(groups.values())


def _model_match(request, provider, model, sent=None):
    if not request or not model:
        return None
    candidates = {model}
    if provider:
        candidates.add(f"{provider}/{model}")
    if sent:
        candidates.update(f"{name}:{sent}" for name in tuple(candidates))
    return request in candidates


def _attempt(row):
    start, end = row["run_start"], row["run_end"]
    harness = row["harness"]
    # Keep a stable join key across samples without exporting the host session ID.
    key = sha256(f"order_attempt:{row['run']}".encode()).hexdigest()[:32]
    elapsed = end - start if start is not None and end is not None and end >= start else None
    return dict(attempt=key, order_id=row["order_id"], round=row["round"], started_ms=row["started_ms"],
                ended_ms=row["ended_ms"], run_started_ms=start, run_ended_ms=end, run_ms=elapsed,
                harness=harness if harness in (*TRANSPORT, "agy") else None,
                host_version=_label(row["host_version"]), host_model=_label(row["host_model"]),
                requested_effort=_label(row["requested_effort"]),
                requested_model=_label(row["requested_model"]), effort=_label(row["effort"]),
                effort_status=_label(row["effort_status"]), status="unbound", groups=[])


def _summary(attempts):
    combined = {}
    for attempt in attempts:
        for group in attempt["groups"]:
            key = attempt["harness"], group["provider"], group["model"], group["pool"]
            if key not in combined:
                combined[key] = dict(_group(group["provider"], group["model"]),
                                     harness=attempt["harness"], pool=group["pool"])
            dest = combined[key]
            dest["events"] += group["events"]
            for field, value in group["observed"].items():
                if value is not None:
                    dest["observed"][field] = (dest["observed"][field] or 0) + value
                    dest["coverage"][field] += group["coverage"][field]
    return list(combined.values())


def report(rows, hosts, pools):
    """The database snapshot is closed before reading any host files."""
    attempts = [_attempt(row) for row in rows]
    bound, indices = {}, {}
    for row, attempt in zip(rows, attempts):
        harness = attempt["harness"]
        if not harness or not row["memory_key"]:
            continue
        if harness not in TRANSPORT:
            attempt["status"] = "unsupported"
            continue
        if row["transport"] not in (TRANSPORT[harness], "headless"):
            continue
        if harness == "dsh" and zstd is None:
            attempt["status"] = "zstd_unavailable"
            continue
        try:
            source = _source(json.loads(row["source_ref"]) if row["source_ref"] else None)
            runtime = _runtime(hosts, row, source)
            path, session, provider = _session(hosts, harness, *runtime, indices)
            key = harness, session
            if key in bound:
                previous = bound[key]
                previous.update(status="conflict", reason="shared_session", groups=[])
                raise Conflict("shared_session")
            bound[key] = attempt
            attempt["mode"] = "cumulative" if harness == "codex" else "delta"
            if not _regular(path, hosts):
                raise ValueError("invalid session file")
            groups = _meter(harness, _events(harness, path, session, provider))
            for group in groups:
                provider, model = group["provider"], group["model"]
                sent = _label(row["sent_effort"]) if harness == "pi" else None
                group["matches_request"] = _model_match(attempt["requested_model"], provider, model, sent)
                group["matches_host"] = _model_match(attempt["host_model"], provider, model)
                group["pool"], group["pool_basis"] = _pool(pools, source, provider, row)
            attempt["groups"] = groups
            if not any(any(g["coverage"].values()) for g in groups):
                attempt["status"] = "missing"
            elif all(g["coverage"]["totalTokens"] == g["events"] for g in groups):
                attempt["status"] = "reported_totals"
            else:
                attempt["status"] = "partial"
        except Conflict as error:
            attempt.update(status="conflict", reason=str(error), groups=[])
        except FileNotFoundError:
            attempt["status"] = "missing_file"
        except (ValueError, OSError, EOFError, RecursionError):
            attempt["status"] = "unreadable"
    statuses = Counter(attempt["status"] for attempt in attempts)
    return dict(scope="order_attempts", unit="tokens", price_unit=None, cost=None, balance=None,
                coverage=dict(attempts=len(attempts), with_counts=statuses["reported_totals"] + statuses["partial"],
                              with_all_reported_totals=statuses["reported_totals"], by_status=dict(statuses)),
                by_provider=_summary(attempts), attempts=attempts)
