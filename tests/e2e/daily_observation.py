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
                       CASE WHEN typeof(i.receipt)='text' AND json_valid(i.receipt)
                            THEN i.receipt END AS receipt
                FROM work_interactions i JOIN work_runs r ON r.id=i.run WHERE i.kind='confirm')
            SELECT run,
                   CASE WHEN json_type(receipt,'$.submission_mode') IS NULL THEN 'confirm'
                        WHEN receipt->>'submission_mode'='submit_once' THEN 'submit_once' END,
                   CASE WHEN json_type(receipt,'$.run')='text' AND receipt->>'run'=run
                          AND json_type(receipt,'$.order_id')='text' AND receipt->>'order_id'=order_id
                          AND typeof(created_ms)='integer'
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


def _valid_review_checks(raw):
    """Decode the JSON fragment from ->. Older SQLite ->> can truncate a string at NUL."""
    try:
        checks = json.loads(raw)
        if isinstance(checks, str):
            checks = [checks]
        if not isinstance(checks, list) or not checks:
            return False
        if not all(isinstance(item, str) and item.strip() and "\0" not in item for item in checks):
            return False
        return len("\n".join(checks).encode("utf-8")) <= 4096
    except (ValueError, RecursionError):
        # Malformed JSON or an unencodable string cannot establish a request.
        return False


def _stages(db):
    """Keep ambiguous evidence out of attribution, never out of the Run count.

    Settlement clears the provisional single_review markers. Count a request
    separately from the two authenticated accepts in a successful submission.
    """
    if not (_columns(db, "work_runs", "project", "result")
            and _columns(db, "project_instances", "project", "uid")
            and _columns(db, "work_log", "project", "request_id", "response")
            and _columns(db, "snapshot_runs", "uid", "run", "phase", "claim", "output")
            and _columns(db, "snapshot_compositions", "uid", "id", "plan", "detail", "output")):
        return {}
    result = {}
    for run, stage, path, proposed_checks in db.execute("""
        WITH scoped AS (
          SELECT r.id AS run,r.project,i.uid,r.order_id,r.owner,r.started_ms,r.ended_ms,e.claim,
                 CASE WHEN json_valid(r.result) THEN r.result END AS result
          FROM work_runs r JOIN run_environments e ON e.run=r.id
          JOIN project_instances i ON i.project=r.project AND i.uid=e.claim->>'instance'
          WHERE json_type(e.claim,'$.input')='text' AND e.claim->>'meeting' IS NULL),
        members AS (
          SELECT * FROM scoped WHERE json_type(claim,'$.reviews') IS NULL),
        deliveries AS (
          -- A reworked member can start from a different input than its base.
          SELECT m.*,s.output,s.claim->>'base' AS base,json_array_length(s.claim,'$.write_paths') AS writes
          FROM members m JOIN snapshot_runs s ON s.run=m.run AND s.uid=m.uid
            AND s.phase IN ('finished','cleaned') AND s.claim->>'order_id'=m.order_id
            AND s.claim->>'input'=m.claim->>'input' AND m.claim->>'input'<>''
            AND s.claim->>'order_version'=m.claim->>'order_version'
            AND json_type(m.claim,'$.order_version')='integer'
            AND json_type(s.claim,'$.write_paths')='array'
            AND s.claim->'write_paths'=coalesce(m.claim->'write_paths','[]')
          WHERE m.result->>'action'='submit' AND json_type(m.result,'$.snapshot_id')='text'
            AND s.output=m.result->>'snapshot_id' AND s.output<>''),
        checks AS (
          SELECT c.id AS composition,m.*
          FROM snapshot_compositions c JOIN members m ON m.uid=c.uid
            AND m.order_id=c.detail->>'check_id' AND m.owner=c.plan->>'verifier'
            AND m.claim->>'input'=c.output),
        finishes AS (
          SELECT project,actor,request_id,request,response,created_ms FROM work_log
          WHERE request_id GLOB 'internal:finish-*'
          GROUP BY project,actor,request_id HAVING count(*)=1),
        leaders AS (
          SELECT r.*,l.request,
            CASE WHEN r.ended_ms>=r.started_ms AND l.response->>'error' IS NULL
                 THEN l.response->>'state' END AS settled,
            CASE WHEN l.request->>'action'='submit' THEN 'leader_submit'
                 WHEN l.request->>'action'='wait' AND json_type(l.request,'$.integrate')='object'
                   THEN 'leader_integrate'
                 WHEN l.request->>'action'='wait' AND EXISTS (
                    SELECT 1 FROM json_each(l.request,'$.actions') a
                    WHERE CASE WHEN a.type='object' THEN a.value->>'action'='create' END)
                   THEN 'leader_plan'
            END AS stage
          FROM scoped r JOIN finishes l ON l.project=r.project AND l.actor=r.owner
            AND l.request_id='internal:finish-'||r.run AND l.response->>'id'=r.order_id
            AND l.created_ms>=r.started_ms AND (r.ended_ms IS NULL OR l.created_ms>=r.ended_ms)
          WHERE json_type(r.claim,'$.reviews')='object'),
        reviews AS (
          SELECT l.run,r.key,CASE WHEN r.type='object' THEN r.value END AS value
          FROM leaders l JOIN json_each(l.claim,'$.reviews') r WHERE l.stage='leader_submit'),
        selection AS (
          SELECT c.uid,c.id,c.detail->>'check_id' AS check_id,json_array_length(c.plan,'$.members') AS size,
                 CASE WHEN j.type='object' THEN j.value END AS item
          FROM snapshot_compositions c JOIN json_each(c.plan,'$.members') j
          WHERE json_type(c.plan,'$.members')='array'),
        implementations AS (
          -- The frozen plan records the accepted version. single_review projects
          -- that acceptance while the actual claim still sees SUBMITTED.
          SELECT l.run,min(m.value->>'state'='ACCEPTED') AS all_accepted,
                 CASE WHEN count(*)=1 THEN min(m.key) END AS only_child,
                 CASE WHEN count(*)=1 THEN min(d.owner) END AS only_owner
          FROM leaders l JOIN selection f ON f.uid=l.uid AND f.id=l.request->>'integration_id'
          JOIN reviews m ON m.run=l.run AND m.key=f.item->>'order_id' AND m.key<>f.check_id
          JOIN deliveries d ON d.project=l.project AND d.uid=l.uid AND d.order_id=m.key
            AND d.run=f.item->>'run' AND d.run=m.value->>'run'
            AND d.owner=f.item->>'owner' AND d.owner=m.value->>'owner'
            AND d.base=f.item->>'base' AND d.base<>''
            AND d.output=f.item->>'snapshot_id' AND d.output=m.value->>'snapshot_id'
            AND d.ended_ms BETWEEN d.started_ms AND l.started_ms
          WHERE NOT EXISTS (SELECT 1 FROM checks WHERE run=d.run)
            AND json_type(f.item,'$.version')='integer' AND json_type(m.value,'$.version')='integer'
            AND f.item->>'version'=(d.claim->>'order_version')+2
            AND m.value->>'version'=(f.item->>'version')-
                CASE m.value->>'state' WHEN 'ACCEPTED' THEN 0 WHEN 'SUBMITTED' THEN 1 END
          -- selection expands dependencies, including read-only material.
          GROUP BY l.run HAVING count(*)=max(f.size) AND count(DISTINCT m.key)=max(f.size)
            AND max(d.writes)>0),
        actions AS (
          SELECT l.run,l.request->'review_refs' AS refs,CASE WHEN a.type='object' THEN a.value END AS action
          FROM leaders l JOIN json_each(l.request,'$.actions') a
          WHERE l.stage='leader_submit' AND l.settled='SUBMITTED'
            AND coalesce(json_type(l.request,'$.review_refs'),'object')='object'),
        supplied AS (
          SELECT a.run,a.action->>'id' AS child,json_type(a.action,'$.review_ref')='text' AS direct,
                 coalesce(a.action->>'review_ref',n.value) AS ref
          FROM actions a LEFT JOIN json_each(a.refs) n ON n.key=a.action->>'id'
          WHERE a.action->>'action'='accept' AND coalesce(json_type(a.action,'$.review_ref'),'text')='text'
            AND coalesce(n.type,'text')='text' AND coalesce(a.action->>'review_ref'=n.value,1)),
        accepts AS (
          -- inspection::validate authenticates supplied references at finish.
          SELECT * FROM supplied WHERE ref IS NULL OR (length(ref)=32 AND ref NOT GLOB '*[^0-9a-f]*')
          GROUP BY run,child HAVING count(*)=1),
        submissions AS (
          SELECT l.run,
            CASE WHEN NOT i.all_accepted AND i.only_owner=vr.owner AND vr.owner<>l.owner
                      AND v.value->>'state'='SUBMITTED'
                      AND json_array_length(l.request,'$.actions')=2
                      AND ma.direct AND va.direct AND ma.ref<>va.ref THEN 'single_review'
                 WHEN i.all_accepted AND (
                      (v.value->>'state'='SUBMITTED' AND json_array_length(l.request,'$.actions')=1
                       AND va.ref IS NOT NULL)
                      OR (
                        -- validate_reviews and promotion::verify permit an exact delivery
                        -- seen at claim. A previously accepted check needs no second action.
                        v.value->>'owner'=vr.owner AND json_type(v.value,'$.commit')='null'
                        AND json_type(v.value,'$.version')='integer'
                        AND json_type(vr.claim,'$.order_version')='integer'
                        AND ((v.value->>'state'='SUBMITTED' AND va.child=v.key
                              AND json_array_length(l.request,'$.actions')=1
                              AND v.value->>'version'=(vr.claim->>'order_version')+1)
                             OR (v.value->>'state'='ACCEPTED'
                              AND (json_type(l.request,'$.actions') IS NULL OR
                                   (json_type(l.request,'$.actions')='array' AND json_array_length(l.request,'$.actions')=0))
                              AND NOT EXISTS (SELECT 1 FROM json_each(l.request,'$.review_refs'))
                              AND v.value->>'version'=(vr.claim->>'order_version')+2))
                        AND json_type(v.value,'$.snapshot_id')='text' AND v.value->>'snapshot_id'=proof.output))
                   THEN 'standard'
            END AS path
          FROM leaders l JOIN snapshot_compositions c ON c.uid=l.uid
            AND c.id=l.request->>'integration_id' AND c.plan->>'target'=l.order_id
            AND c.plan->>'leader'=l.owner AND c.output=l.claim->>'input'
          JOIN implementations i ON i.run=l.run
          JOIN reviews v ON v.run=l.run AND v.key=c.detail->>'check_id'
          JOIN checks vr ON vr.project=l.project AND vr.uid=l.uid AND vr.composition=c.id
            AND vr.run=v.value->>'run' AND vr.order_id=v.key
          JOIN deliveries proof ON proof.run=vr.run AND proof.base=c.output
            AND proof.ended_ms BETWEEN proof.started_ms AND l.started_ms
            AND json_type(proof.result,'$.passed')='true' AND proof.writes=0
          LEFT JOIN accepts va ON va.run=l.run AND va.child=v.key
          LEFT JOIN accepts ma ON ma.run=l.run AND ma.child=i.only_child
          WHERE l.settled='SUBMITTED'
            AND coalesce(json_type(l.request,'$.review_refs'),'object')='object')
        SELECT l.run,l.stage,s.path,
          CASE WHEN l.stage='leader_plan' AND l.settled='WAITING'
                 AND json_array_length(l.request,'$.actions')=1
                 AND json_type(l.request,'$.single_review')='object'
                 AND (SELECT count(*) FROM json_each(l.request,'$.single_review'))=2
                 AND l.request->>'$.single_review.verifier'=l.request->>'$.actions[0].owner'
                 AND json_type(l.request,'$.single_review.verifier')='text'
                 AND l.request->>'$.single_review.verifier'<>l.owner
                 AND json_type(l.request,'$.integrate') IS NULL AND json_type(l.request,'$.options') IS NULL
                 AND json_type(l.request,'$.continue') IS NULL AND json_type(l.request,'$.independent') IS NULL
                 AND json_type(l.request,'$.actions[0].independent') IS NULL
               THEN l.request->'$.single_review.checks' END
        FROM leaders l LEFT JOIN submissions s ON s.run=l.run
        UNION ALL
        SELECT m.run,CASE WHEN EXISTS (SELECT 1 FROM checks c WHERE c.run=m.run
                          AND c.project=m.project AND c.uid=m.uid) THEN 'member_verify'
                          WHEN json_array_length(m.claim,'$.write_paths')>0 THEN 'member_implement' END,NULL,NULL
        FROM members m"""):
        if proposed_checks is not None and _valid_review_checks(proposed_checks):
            path = "requested"
        result[run] = (None, None) if run in result else (stage, path)
    return result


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
