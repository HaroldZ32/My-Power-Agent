"""Read-only W24 metering of order attempts in a disposable daily lab."""
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re

from lab_session import read_metadata, session_file, session_lines, session_paths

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
ATTEMPT_STATES = ("claimed", "sent", "running", "waiting", "completed", "failed",
                  "cancelled", "interrupted", "unknown")
HEX_ID = re.compile("[a-f0-9]{32}")
SEGMENT = re.compile("[a-zA-Z0-9_-]{1,128}")
ORDER_ID = re.compile("WO-[a-f0-9]{20}")
CREDENTIAL = re.compile(
    r"sk[-_]|gh[pousr]_|github_pat_|AIza|AKIA|ASIA|xox[a-z]-|hf_|eyJ[A-Za-z0-9_-]+\."
    r"|[A-Za-z0-9]{32,}", re.IGNORECASE)


class Conflict(Exception):
    """Do not publish even a partial total when event identity or order failed."""


def attempt_rows(db):
    # Preserve unbound, failed, interrupted and resident attempts in the denominator.
    # Reused seat numbers and project names cannot establish historical identity.
    return [dict(row) for row in db.execute("""
        SELECT a.rowid AS attempt_row,COUNT(*) AS joins,
               a.run,a.uid,a.order_id,a.input_version,a.round,a.state,a.started_ms,a.ended_ms,r.project,r.owner,
               r.started_ms AS run_start,r.ended_ms AS run_end,i.memory_key,
               e.claim->>'harness' AS harness,e.claim->'source_ref' AS source_ref,
               e.claim->>'requested_model' AS requested_model,
               e.claim->>'requested_effort' AS requested_effort,
               e.host->>'transport' AS transport,e.host->>'version' AS host_version,
               e.session->>'model' AS host_model,e.session->>'sent_effort' AS sent_effort,
               e.session->>'effort' AS effort,e.session->>'effort_status' AS effort_status
        FROM order_attempts a
        LEFT JOIN work_runs r ON r.id=a.run AND r.order_id=a.order_id AND r.owner=a.owner
        LEFT JOIN project_instances i ON i.project=r.project AND i.uid=a.uid
          AND EXISTS(SELECT 1 FROM person_profiles p WHERE p.agent=a.owner AND p.identity=a.identity)
        LEFT JOIN run_environments e ON e.run=r.id AND e.claim->>'instance'=i.uid
          AND e.claim->>'owner_identity'=a.identity AND e.claim->>'order_version'=a.input_version
          AND json_type(e.claim,'$.order_version')='integer'
        GROUP BY a.rowid ORDER BY a.started_ms,a.rowid""")]


def host_label(value):
    # Only structured host labels are eligible, never arbitrary log text.
    if (isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.:/+-]{0,159}", value)
            and not CREDENTIAL.search(value)
            and all(p not in ("", ".", "..") for p in re.split("[/:]", value))):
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


def _source_key(source):
    # Same array and compact encoding as Head::capture in store/work/replay.rs.
    return sha256(json.dumps(source, separators=(",", ":")).encode()).hexdigest()


def claim_key(attempt, instance, project, order, version, owner, source):
    """Bind one run to one queue selection without exporting private seat identifiers."""
    values = [attempt, instance, project, order, version, owner, source]
    return sha256(json.dumps(values, separators=(",", ":")).encode()).hexdigest()


def verified_pools(records):
    """Only the operator can supply these bindings, independently of host logs."""
    if not isinstance(records, list):
        raise ValueError("expected a list of verified pools")
    bindings = {}
    for rec in records:
        if (not isinstance(rec, dict) or set(rec) != {"source_ref", "provider", "from_ms", "until_ms", "pool"}
                or rec["source_ref"] is None or not host_label(rec["provider"])
                or _number(rec["from_ms"]) is None or not _number(rec["until_ms"])
                or rec["from_ms"] >= rec["until_ms"] or not _number(rec["pool"])):
            raise ValueError("invalid verified pool")
        key = _source(rec["source_ref"]), rec["provider"]
        bindings.setdefault(key, []).append((rec["from_ms"], rec["until_ms"], rec["pool"]))
    return bindings


def _pool(bindings, source, provider, row):
    start, end = row["run_start"], row["run_end"]
    if _number(start) is None or _number(end) is None or start > end:
        return None, "unknown"
    relevant = [(lo, hi, pool) for lo, hi, pool in bindings.get((source, provider), ())
                if lo <= end and hi > start]
    if len({pool for _, _, pool in relevant}) > 1:
        return None, "conflict"
    for lo, hi, pool in relevant:
        if lo <= start and end < hi:
            return pool, "operator_verified"
    return None, "unknown"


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
    with session_file(path) as stream:
        meta = json.loads(read_metadata(stream))
    if (not isinstance(meta, dict) or meta.get("session_id") != row["run"]
            or meta.get("role") != "captain" or not isinstance(meta.get("external_session_id"), str)
            or not 0 < len(meta["external_session_id"]) <= 4096):
        raise ValueError("unbound session")
    return base, meta["external_session_id"], meta.get("working_dir")


def _entry(line):
    item = json.loads(line)
    if not isinstance(item, dict):
        raise ValueError("invalid session row")
    return item


def _identify(path, harness):
    with session_file(path) as stream:
        return _header(next(session_lines(stream), b""), harness)


def _header(line, harness):
    item = _entry(line)
    if harness == "pi" and item.get("type") == "session":
        session, provider = item.get("id"), None
    elif (harness == "codex" and item.get("type") == "session_meta"
          and isinstance(item.get("payload"), dict)):
        session = item["payload"].get("id")
        provider = item["payload"].get("model_provider")
    else:
        raise ValueError("missing session header")
    if (not isinstance(session, str) or not 0 < len(session) <= 256
            or (provider is not None and (not isinstance(provider, str) or len(provider) > 256))):
        raise ValueError("invalid session identity")
    return session, provider


def _session(hosts, alias, harness, base, ext, cwd):
    if harness == "dsh":
        if (not SEGMENT.fullmatch(ext) or not isinstance(cwd, str)
                or not Path(cwd).is_absolute()):
            raise ValueError("invalid DSH session")
        encoded = "-" + cwd.replace("/", "-") + "--"
        path = base / "home/sessions" / encoded / ext / "session.v4.jsonl.zstd"
        return ext, (path, None)

    sessions = base / "sessions"
    if harness == "pi" and Path(ext).is_absolute():
        path = Path(ext)
        # A caller may use a symlink spelling of the lab root (e.g. /var).
        # Only translate that exact prefix. Never resolve a host-provided path.
        if not path.is_relative_to(sessions) and alias and path.is_relative_to(alias):
            path = hosts / path.relative_to(alias)
        if not path.is_relative_to(sessions) or path.suffix != ".jsonl" or ".." in path.parts:
            raise ValueError("invalid Pi session path")
        session, provider = _identify(path, harness)
        return session, (path, provider)
    return ext, None


def _file(harness, base, session, expected, indices):
    if harness == "dsh":
        return expected
    # Apply the same uniqueness test to path-bound and ID-bound Pi sessions.
    # A copied header makes *both* forms ambiguous, in either discovery order.
    sessions = base / "sessions"
    if sessions not in indices:
        index = {}
        pattern = "*.jsonl" if harness == "pi" else "rollout-*.jsonl"
        for path in session_paths(sessions, pattern):
            try:
                identity, provider = _identify(path, harness)
            except (ValueError, OSError, RecursionError):
                continue
            index.setdefault(identity, []).append((path, provider))
        indices[sessions] = index
    matches = indices[sessions].get(session, [])
    if expected and expected not in matches:
        raise Conflict("changed_header")
    if not matches:
        raise FileNotFoundError("missing session")
    if len(matches) != 1:
        raise Conflict("ambiguous_session")
    return matches[0]


def _events(harness, path, session, provider):
    if harness == "dsh":
        try:
            options = {zstd.DecompressionParameter.window_log_max: 26}
            with session_file(path) as raw, zstd.open(raw, "rb", options=options) as stream:
                for line in session_lines(stream):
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
                    yield (seq, source.get("provider"), source.get("model"), data.get("usage"),
                           data.get("interrupted") is True)
        except zstd.ZstdError as error:
            raise ValueError("invalid compressed session") from error
        return

    with session_file(path) as stream:
        lines = session_lines(stream)
        if _header(next(lines, b""), harness) != (session, provider):
            raise Conflict("changed_header")
        model, context = None, False
        for line_no, line in enumerate(lines, 2):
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
                if not isinstance(seq, str) or not 0 < len(seq) <= 256:
                    raise ValueError("missing Pi message identity")
                interrupted = msg.get("stopReason") in ("aborted", "error")
                yield seq, msg.get("provider"), msg.get("model"), msg.get("usage"), interrupted
            elif item.get("type") in ("event_msg", "turn_context"):
                data = item.get("payload")
                if not isinstance(data, dict):
                    raise ValueError("invalid Codex event")
                if item["type"] == "turn_context":
                    # A model change can precede a failure with no further
                    # token_count. Check before label redaction or grouping.
                    if context and model != data.get("model"):
                        raise Conflict("cumulative_model_change")
                    model, context = data.get("model"), True
                elif data.get("type") == "token_count":
                    # A rollout has no per-message usage ID. Use the persisted
                    # line number. Never add last_token_usage to this total.
                    info = data.get("info")
                    usage = info.get("total_token_usage") if isinstance(info, dict) else None
                    context = True
                    yield line_no, provider, model, usage, False


def _group(provider, model):
    return dict(provider=provider, model=model, events=0,
                observed=dict.fromkeys(FIELDS), coverage=dict.fromkeys(FIELDS, 0))


def _meter(harness, events):
    seen, groups, last_known = {}, {}, {}
    cumulative = harness == "codex"
    for seq, provider, model, usage, interrupted in events:
        if usage is not None and not isinstance(usage, dict):
            raise ValueError("invalid usage")
        # Compare only the native fields that affect attribution and counting.
        # Keep null distinct from a missing field, true from 1, and 1 from 1.0.
        # Neither raw host labels nor malformed values belong in the report.
        native = {k: v for k, v in (usage or {}).items() if k in NATIVE[harness]}
        raw = json.dumps([provider, model, interrupted, usage is None, native], sort_keys=True)
        event = sha256(raw.encode()).digest()
        if seq in seen:
            if seen[seq] != event:
                raise Conflict("inconsistent_event")
            continue
        seen[seq] = event
        provider, model = host_label(provider), host_label(model)
        counts = tuple(_number(native.get(k)) for k in NATIVE[harness])
        if interrupted and not any(counts):
            counts = (None,) * len(FIELDS)
        if cumulative:
            inputs, outputs, cached, _, total = counts
            if ((total is not None and total < (inputs or 0) + (outputs or 0))
                    or (inputs is not None and cached is not None and cached > inputs)):
                raise Conflict("inconsistent_snapshot")
        key = provider, model
        if key not in groups:
            groups[key] = _group(*key)
        group = groups[key]
        group["events"] += 1
        for field, value in zip(FIELDS, counts):
            # Observations are one snapshot, never a patchwork of stale
            # fields. Only the regression check can look across a gap.
            if cumulative:
                group["observed"][field] = value
            if value is None:
                continue
            group["coverage"][field] += 1
            if cumulative:
                if field in last_known and value < last_known[field]:
                    raise Conflict("cumulative_regression")
                last_known[field] = value
            else:
                group["observed"][field] = (group["observed"][field] or 0) + value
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


def _attempt(row, occurrences):
    run = row["run"]
    unique = isinstance(run, str) and HEX_ID.fullmatch(run) and occurrences == 1
    # Keep a stable join key across samples without exporting the host session ID.
    # Corrupt rows still get distinct denominator entries, never session access.
    identity = f"order_attempt:{run}" if unique else f"invalid_attempt_row:{row['attempt_row']}"
    key = sha256(identity.encode()).hexdigest()[:32]
    conflict = row["joins"] != 1 or (run and occurrences > 1)
    trusted = unique and not conflict and row["memory_key"] and row["harness"]
    start = _number(row["run_start"]) if trusted else None
    end = _number(row["run_end"]) if trusted else None
    elapsed = end - start if start is not None and end is not None and end >= start else None
    order = row["order_id"]
    harness = row["harness"] if trusted else None
    result = dict(attempt=key, order_id=order if isinstance(order, str) and ORDER_ID.fullmatch(order) else None,
                  round=_number(row["round"]), started_ms=_number(row["started_ms"]),
                  ended_ms=_number(row["ended_ms"]), run_started_ms=start, run_ended_ms=end, run_ms=elapsed,
                  harness=harness if harness in (*TRANSPORT, "agy") else None, status="unbound", groups=[],
                  claim_key=None, attempt_state=row["state"] if trusted and row["state"] in ATTEMPT_STATES else None)
    for key in ("host_version", "host_model", "requested_effort", "requested_model", "effort", "effort_status"):
        result[key] = host_label(row[key]) if trusted else None
    if conflict:
        result.update(status="conflict", reason="ambiguous_run")
    return result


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
                dest["coverage"][field] += group["coverage"][field]
                if value is not None:
                    dest["observed"][field] = (dest["observed"][field] or 0) + value
    return list(combined.values())


def meter_status(groups):
    if not any(value is not None for g in groups for value in g["observed"].values()):
        return "missing"
    if all(g["coverage"]["totalTokens"] == g["events"] for g in groups):
        return "reported_totals"
    return "partial"


def report(rows, hosts, pools, *, alias=None):
    """The database snapshot is closed before reading any host files."""
    occurrences = Counter(row["run"] for row in rows)
    attempts = [_attempt(row, occurrences[row["run"]]) for row in rows]
    bound, indices = {}, {}
    for row, attempt in zip(rows, attempts):
        harness = attempt["harness"]
        if not harness or not row["memory_key"]:
            continue
        if harness not in TRANSPORT:
            attempt["status"] = "unsupported"
            continue
        # SQL -> returns the string "null" for an explicit default source.
        # An absent field cannot establish even that much. Never try another
        # seat's default runtime just because the historical source is missing.
        if row["source_ref"] is None:
            continue
        try:
            source = _source(json.loads(row["source_ref"]))
            # Preserve the claim even if the host failed at startup.
            if ((source is None or source[0] == harness) and attempt["order_id"] and _number(row["input_version"])
                    and all(isinstance(row[k], str) and row[k] for k in ("uid", "project", "owner"))):
                attempt["claim_key"] = claim_key(
                    attempt["attempt"], row["uid"], row["project"], row["order_id"],
                    row["input_version"], row["owner"], _source_key(source) if source else None)
            if row["transport"] not in (TRANSPORT[harness], "headless"):
                continue
            if harness == "dsh" and zstd is None:
                attempt["status"] = "zstd_unavailable"
                continue
            base, ext, cwd = _runtime(hosts, row, source)
            session, expected = _session(hosts, alias, harness, base, ext, cwd)
            key = harness, session
            if key in bound:
                previous = bound[key]
                previous.update(status="conflict", reason="shared_session", groups=[])
                raise Conflict("shared_session")
            bound[key] = attempt
            path, provider = _file(harness, base, session, expected, indices)
            attempt["mode"] = "cumulative" if harness == "codex" else "delta"
            groups = _meter(harness, _events(harness, path, session, provider))
            for group in groups:
                provider, model = group["provider"], group["model"]
                sent = host_label(row["sent_effort"]) if harness == "pi" else None
                group["matches_request"] = _model_match(attempt["requested_model"], provider, model, sent)
                group["matches_host"] = _model_match(attempt["host_model"], provider, model)
                group["pool"], group["pool_basis"] = _pool(pools, source, provider, row)
            attempt["groups"] = groups
            attempt["status"] = meter_status(groups)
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
