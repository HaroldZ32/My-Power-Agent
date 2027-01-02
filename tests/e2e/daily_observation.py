"""One read-only observation of a disposable M86+ daily lab.

No product operations, polling, timers or conversational fixtures. The tester
supplies the lab root, not a user's home. See docs/daily-baseline.zh-CN.md.
"""
from argparse import ArgumentParser
from collections import Counter
from contextlib import closing
import json
import os
from pathlib import Path
import pwd
import sqlite3
import stat
import sys

from attempt_usage import attempt_rows, host_label, report, verified_pools
from lab_session import session_file, session_lines, session_paths


UNSET = object()


def _columns(db, table, *names):
    return set(names) <= {row[0] for row in db.execute("SELECT name FROM pragma_table_info(?)", (table,))}


def _confirmations(db):
    """A missing confirmation says nothing about tool availability or host effects."""
    if not _columns(db, "work_interactions", "run", "kind", "receipt", "created_ms"):
        return None
    result = {}
    for run, mode, status, at in db.execute("""
            WITH entries AS (
                SELECT i.run,r.order_id,i.created_ms,
                       CASE WHEN json_valid(i.receipt) THEN i.receipt END AS receipt
                FROM work_interactions i JOIN work_runs r ON r.id=i.run WHERE i.kind='confirm')
            SELECT run,
                   CASE WHEN json_type(receipt,'$.submission_mode') IS NULL THEN 'confirm'
                        WHEN receipt->>'submission_mode'='submit_once' THEN 'submit_once' END,
                   CASE WHEN receipt->>'run'=run AND receipt->>'order_id'=order_id
                          AND json_type(receipt,'$.created_ms')='integer'
                          AND receipt->>'created_ms'=created_ms
                          AND receipt->>'status' IN ('accepted','completed','failed')
                        THEN receipt->>'status' END,created_ms
            FROM entries"""):
        if run in result or mode is None or status is None:
            result[run] = (None, "invalid", None)
        else:
            result[run] = (mode, status, at)
    return result


def _stages(db):
    """Attribute snapshot work only from recorded claims, compositions and finish logs.

    Settlement clears the provisional single_review markers. A successful joint
    review still has two submitted inputs at claim and two exact accept actions.
    """
    if not (_columns(db, "work_runs", "project")
            and _columns(db, "work_log", "project", "request_id", "response")
            and _columns(db, "snapshot_compositions", "uid", "id", "plan", "detail", "output")):
        return {}
    return {run: (stage, path) for run, stage, path in db.execute("""
        WITH checks AS (
          SELECT c.id AS composition,r.id AS run
          FROM snapshot_compositions c JOIN work_runs r ON r.order_id=c.detail->>'check_id'
            AND r.owner=c.plan->>'verifier'
          JOIN run_environments e ON e.run=r.id AND c.uid=e.claim->>'instance'
            AND c.output=e.claim->>'input')
        SELECT r.id,
          CASE WHEN json_type(e.claim,'$.reviews')='object' THEN
            CASE WHEN l.request->>'action'='submit' THEN 'leader_submit'
                 WHEN l.request->>'action'='wait' AND json_type(l.request,'$.integrate')='object'
                   THEN 'leader_integrate'
                 WHEN l.request->>'action'='wait' AND EXISTS (
                    SELECT 1 FROM json_each(l.request,'$.actions') a
                    WHERE a.type='object' AND a.value->>'action'='create') THEN 'leader_plan'
            END
            WHEN EXISTS (SELECT 1 FROM checks WHERE run=r.id) THEN 'member_verify'
            WHEN json_array_length(e.claim,'$.write_paths')>0 THEN 'member_implement'
          END,
          CASE WHEN l.request->>'action'='wait' AND json_type(e.claim,'$.reviews')='object'
                 AND json_type(l.request,'$.single_review')='object'
                 THEN 'requested'
               WHEN l.request->>'action'='submit' AND l.response->>'state'='SUBMITTED'
                 AND l.response->>'error' IS NULL AND r.ended_ms IS NOT NULL
                 AND json_array_length(c.plan,'$.members')=1
                 AND m.value->>'run'=c.plan->>'$.members[0].run'
                 AND v.value->>'state'='SUBMITTED'
                 AND EXISTS (SELECT 1 FROM checks WHERE composition=c.id AND run=v.value->>'run') THEN
            CASE WHEN m.value->>'state'='ACCEPTED' THEN 'standard'
                 WHEN m.value->>'state'='SUBMITTED' AND json_array_length(l.request,'$.actions')=2
                   AND (SELECT count(DISTINCT a.value->>'id')=2 AND count(DISTINCT a.value->>'review_ref')=2
                        FROM json_each(l.request,'$.actions') a
                        WHERE a.type='object' AND a.value->>'action'='accept'
                          AND a.value->>'id' IN (m.key,v.key)
                          AND json_type(a.value,'$.review_ref')='text') THEN 'single_review'
            END
          END
        FROM work_runs r JOIN run_environments e ON e.run=r.id
        LEFT JOIN work_log l ON l.project=r.project AND l.actor=r.owner
          AND l.request_id='internal:finish-'||r.id AND l.response->>'id'=r.order_id
        LEFT JOIN snapshot_compositions c ON c.uid=e.claim->>'instance'
          AND c.id=l.request->>'integration_id' AND c.plan->>'target'=r.order_id
          AND c.plan->>'leader'=r.owner AND c.output=e.claim->>'input'
        LEFT JOIN json_each(e.claim,'$.reviews') m ON m.key=c.plan->>'$.members[0].order_id'
        LEFT JOIN json_each(e.claim,'$.reviews') v ON v.key=c.detail->>'check_id'
        WHERE e.claim->>'input' IS NOT NULL AND e.claim->>'meeting' IS NULL""")}


def _run_rows(db):
    """Keep the original Run denominator. Unsupported refers to the receipt schema.

    Split at confirmation creation and stop at work_runs.ended_ms. A missing
    endpoint leaves that interval unknown.
    """
    confirmations, stages = _confirmations(db), _stages(db)
    rows = []
    for record in db.execute("""
            SELECT r.id,r.order_id,a.round,r.started_ms,r.ended_ms,a.state,a.progress_ms,
                   a.retry_ms,a.waiting_for,e.claim->>'harness' AS harness,
                   e.host->>'version' AS host_version,e.claim->>'requested_model' AS requested_model,
                   e.claim->>'requested_effort' AS requested_effort
            FROM work_runs r LEFT JOIN order_attempts a ON a.run=r.id AND a.order_id=r.order_id
              AND a.owner=r.owner
            LEFT JOIN run_environments e ON e.run=r.id ORDER BY r.started_ms,r.rowid"""):
        row = dict(record)
        run = row.pop("id")
        row["stage"], row["review_path"] = stages.get(run, (None, None))
        mode, status, at = ((None, "unsupported", None) if confirmations is None else
                            confirmations.get(run, (None, "unconfirmed", None)))
        start, end = row["started_ms"], row["ended_ms"]
        complete = type(start) is int and type(end) is int and 0 <= start <= end
        timed = (type(at) is int and type(start) is int and 0 <= start <= at
                 and (end is None or (complete and at <= end)))
        row.update(submission_mode=mode, receipt_status=status,
                   duration_ms=end - start if complete else None,
                   to_confirm_ms=at - start if timed else None,
                   after_confirm_ms=end - at if timed and complete else None)
        rows.append(row)
    return rows


def observe(db):
    """Read one consistent snapshot. All times are recorded UTC Unix ms."""
    def rows(query):
        return [dict(row) for row in db.execute(query)]

    lineage = """
        WITH RECURSIVE path(root,seq,id,identity,session) AS (
            SELECT seq,seq,request_id,identity,body->>'session'
            FROM personal_turns WHERE body->>'source'='local_human_composer'
            UNION ALL
            SELECT p.root,t.seq,t.request_id,t.identity,p.session
            FROM path p JOIN personal_turns t ON t.body->>'parent_turn'=p.id
              AND t.identity=p.identity AND t.body->>'session'=p.session AND t.seq>p.seq
              AND t.body->>'source' IS NOT 'local_human_composer')
    """
    local = lineage + """, origins AS (
        SELECT t.root,a.* FROM assignments a JOIN path t
          ON a.origin_turn=t.id AND a.audience=t.identity
        WHERE a.issuer='0' AND a.device='local')
    """

    # Preserve the denominator even when the agent never registered a goal.
    return dict(
        writer=db.execute("SELECT min_writer FROM mpa_format WHERE slot=1").fetchone()[0],
        turns=rows("""
            SELECT seq,status,created_ms,updated_ms FROM personal_turns
            WHERE body->>'source'='local_human_composer' ORDER BY seq"""),
        calls=rows(lineage + """
            SELECT t.root AS turn,t.seq AS call_turn,c.seq,c.tool,c.created_ms
            FROM path t JOIN chat_calls c ON c.turn=t.id AND c.session=t.session
            ORDER BY c.seq"""),
        assignments=rows(local + """
            SELECT a.root AS turn,a.seq,a.item,a.revision,a.created_ms,
                   a.withdrawn_ms,d.order_id,d.created_ms AS issued_ms,
                   CASE WHEN json_type(d.constraints_json,'$.manager')='text'
                          AND d.constraints_json->>'direct_approval' IS NULL THEN 'manager'
                        WHEN d.constraints_json->>'manager' IS NULL
                          AND d.constraints_json->>'reviewed'=1
                          AND json_type(d.constraints_json,'$.direct_approval.id')='text'
                        THEN 'secretary_direct' END AS route
            FROM origins a
            LEFT JOIN order_dispatch d ON d.source=a.source_id AND d.slot=a.item-1
              AND d.uid=a.bound_uid AND d.constraints_json->>'assignment_ref'=a.id
              AND d.constraints_json->>'assignment_revision'=a.revision
            ORDER BY a.seq"""),
        attempts=rows(local + """
            SELECT a.seq AS assignment,t.action,t.state,t.created_ms,t.updated_ms
            FROM origins a JOIN dispatch_attempts t ON t.operation=a.operation_id
            ORDER BY t.created_ms,t.rowid"""),
        manager_plans=rows(local + """
            SELECT a.seq AS assignment,t.revision,t.generation,t.lease_epoch,t.created_ms,
                   t.sent_ms,t.revoked_ms,t.receipt->>'accepted' AS accepted,
                   t.receipt->>'accepted_ms' AS accepted_ms,t.receipt->>'gap' AS gap
            FROM origins a JOIN assignment_attempts t ON t.assignment_id=a.id
            WHERE t.purpose='manager_plan'
            ORDER BY t.created_ms,t.rowid"""),
        orders=rows("""
            SELECT o.value->>'id' AS order_id,o.value->>'parent' AS parent,
                   o.value->>'version' AS revision,o.value->>'state' AS state
            FROM work_boards b,json_each(b.body,'$.orders') o ORDER BY order_id"""),
        runs=_run_rows(db),
        reviews=rows("""
            SELECT seq,request->>'id' AS order_id,request->>'action' AS action,created_ms
            FROM work_log WHERE actor='0' AND request->>'action' IN ('accept','rework')
            ORDER BY seq"""),
        notices=rows("""
            SELECT seq,order_id,kind,state,created_ms,ack_ms FROM order_events
            WHERE audience='human:0' ORDER BY seq"""))


def pi_usage(paths):
    """Pi session snapshots are independent of the committed board cut.

    Count each persisted assistant message once within a session. No pricing
    estimates, content, file names, message IDs or reasoning in the output.
    """
    fields = ("input", "output", "cacheRead", "cacheWrite", "totalTokens")
    seen, groups = {}, {}
    for path in paths:
        session = None
        with session_file(path) as stream:
            for line in session_lines(stream):
                entry = json.loads(line)
                if not isinstance(entry, dict):
                    raise ValueError("invalid Pi session entry")
                if entry.get("type") == "session":
                    session = entry.get("id")
                    if not isinstance(session, str) or not session:
                        raise ValueError("missing Pi session identity")
                    continue
                if entry.get("type") != "message":
                    continue
                msg = entry.get("message")
                if not isinstance(msg, dict):
                    raise ValueError("invalid Pi message")
                if msg.get("role") != "assistant":
                    continue
                key = (session, entry.get("id"))
                if not all(isinstance(k, str) and k for k in key):
                    raise ValueError("missing Pi session or message identity")
                identity = (msg.get("provider"), msg.get("model"))
                if any(v is not None and (not isinstance(v, str) or not v) for v in identity):
                    raise ValueError("invalid Pi provider or model")
                counts = msg.get("usage")
                if counts is None:
                    counts = {}
                if not isinstance(counts, dict):
                    raise ValueError("invalid Pi usage")
                sample = tuple((type(counts.get(field)), counts.get(field)) for field in fields)
                if key in seen:
                    if seen[key] != (identity, sample):
                        raise ValueError("inconsistent Pi usage for one message")
                    continue
                seen[key] = identity, sample
                labels = tuple(host_label(v) for v in identity)
                count, coverage, totals = groups.setdefault(labels, (Counter(), Counter(), Counter()))
                count["messages"] += 1
                for name, (_, n) in zip(fields, sample):
                    if type(n) is int and n >= 0:
                        coverage[name] += 1
                        totals[name] += n
    return [dict(provider=provider, model=model, messages=count["messages"],
                 observed={k: totals.get(k) for k in fields},
                 coverage={k: coverage[k] for k in fields})
            for (provider, model), (count, coverage, totals) in groups.items()]


def pi_sessions(hosts):
    """Follow the isolated runtime layout in orchestrator/pi.rs only."""
    hosts = Path(os.path.abspath(hosts))
    try:
        paths = sorted(session_paths(hosts, "*.jsonl"))
    except FileNotFoundError:
        return
    for path in paths:
        parts = path.relative_to(hosts).parts
        # work/local.rs selects project and memory key. sources.rs can
        # insert exactly one model-sources/<source>/<revision> prefix.
        i = 5 if parts[2:3] == ("model-sources",) else 2
        if (len(parts) < i + 7 or parts[i:i+3] != ("runtime", "pi", parts[0])
                or parts[i+5] != "sessions" or (i == 5 and not parts[4].isdecimal())):
            continue
        yield path


def sample(root, *, attempt_usage=False, pools=UNSET):
    requested = Path(os.path.abspath(root))
    root = root.resolve(strict=True)
    homes = (Path.home(), Path(pwd.getpwuid(os.getuid()).pw_dir))
    if any(root.is_relative_to(home.resolve()) for home in homes):
        raise ValueError("expected a disposable lab, not the user home")
    state, data = root / "state", root / "data"
    mailbox, hosts = state / "mailbox.sqlite3", data / "work-hosts"
    if any(path.is_symlink() for path in (state, mailbox, data, hosts)):
        raise ValueError("lab path escapes or aliases disposable root")
    if not mailbox.is_file() or mailbox.stat().st_nlink != 1:
        raise ValueError("expected a lab mailbox")
    for suffix in ("-shm", "-journal", "-wal"):
        sidecar = state / (mailbox.name + suffix)
        try:
            info = sidecar.lstat()
        except FileNotFoundError:
            continue
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError("unsafe lab mailbox sidecar")
    bindings = verified_pools([] if pools is UNSET else pools)
    with closing(sqlite3.connect(mailbox.as_uri() + "?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        result = attempt_rows(db) if attempt_usage else observe(db)
    if attempt_usage:
        return report(result, hosts, bindings, alias=requested / "data/work-hosts")
    for run in result["runs"]:
        for key in ("harness", "host_version", "requested_model", "requested_effort"):
            run[key] = host_label(run[key])
    result["pi"] = pi_usage(pi_sessions(hosts))
    return result


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("disposable_lab", type=Path)
    parser.add_argument("--attempt-usage", action="store_true",
                        help="only measure work order attempts and host usage coverage")
    parser.add_argument("--verified-pools-stdin", action="store_true",
                        help="operator-verified source and pool bindings as a JSON list on stdin")
    options = parser.parse_args()
    if options.verified_pools_stdin and not options.attempt_usage:
        parser.error("verified pools require --attempt-usage")
    pools = json.load(sys.stdin) if options.verified_pools_stdin else []
    if not isinstance(pools, list):
        parser.error("verified pools must be a JSON list")
    print(json.dumps(sample(options.disposable_lab, attempt_usage=options.attempt_usage, pools=pools),
                     ensure_ascii=False, indent=2))
