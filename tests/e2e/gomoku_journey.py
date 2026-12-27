"""Live opt-in. Start with no projects, workers or manager, and record the user's work.

The driver sends a single natural-language request, never a tool call. Inspect
the real home screen before sending any keystrokes. The separate operator log
counts every follow-up, choice, permission and approval, including refusals.

Use status during a run or --report-only --report DIR from a second terminal.
Keep DIR private. It contains follow-up and card text, card labels and disposable IDs.
Only --live can start the client. A start limit bounds launches, not cost.
"""
import argparse
import json
import os
from pathlib import Path
import select
import shutil
import sqlite3
import sys
import tempfile
import time
from collections import Counter
from contextlib import closing

from harness_profiles import REPO
from personal_tools import turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

REQUEST = ("帮我拉个总经理（manager），让他从零建个五子棋项目，组个团队把开发和独立测试安排好，"
           "做成离线浏览器打开就能玩的人机对战，按完整连珠规则来，开局交换、黑棋禁手和假活三都得算对，"
           "电脑要有点水平，别光顾着自己下连我的四都不堵，测好给我一个本机能玩的包，细节你们定，尽量别让我来回操作。")


def summarize(events, starts):
    # Count user submissions, not renders or background observations. A
    # keystroke is an attempt. Only the stored review state proves execution.
    messages = Counter()
    buttons = Counter()
    key_presses = Counter()
    last = {}
    last_kind = None
    ordered = False
    manager_before_order = None
    for event in events:
        kind = event["kind"]
        last_kind = kind
        if kind in {"request", "follow_up"}:
            messages[kind] += 1
        if kind == "interaction":
            cards = event.get("cards", [])
            buttons[cards[0][0] if len(cards) == 1 else "other"] += 1
            key_presses.update(event.get("keys", []))
        if "state" not in event:
            continue
        last = event["state"]
        if not ordered and any(b["orders"] for b in last.get("boards", {}).values()):
            ordered = True
            manager_before_order = bool(last.get("manager"))
    return dict(
        messages=sum(messages.values()), follow_ups=messages["follow_up"],
        key_sequences=dict(buttons), user_actions=sum(messages.values()) + sum(buttons.values()),
        # Enter used to submit text is already counted in messages.
        interaction_keys=dict(key_presses), actions_counting_each_key=sum(messages.values()) + sum(key_presses.values()),
        host_starts=dict(Counter(starts)),
        reviews=dict(Counter(f"{kind}:{state}" for kind, _, state in last.get("reviews", []))),
        decisions=dict(Counter(r["decision"] for r in last.get("decisions", []))),
        ended=last_kind == "end", boards=last.get("boards", {}),
        manager=last.get("manager"), people=last.get("people", []),
        manager_at_first_observed_order=manager_before_order,
        # Null on old logs. Never infer participation from an appointment.
        manager_evidence=last.get("manager_evidence"),
        # A seat, a role title, or even a submitted order cannot establish
        # who coordinated the work or whether a playable artifact exists.
        requires_manual_checks=["manager_actions", "independent_tests", "local_package", "rules", "play_strength"],
    )


def report_counts(directory):
    def events():
        with (directory / "events.jsonl").open("rb") as lines:
            for line in lines:
                try:
                    yield json.loads(line)
                except (UnicodeDecodeError, json.JSONDecodeError):
                    if line.endswith(b"\n"):
                        raise
                    # A concurrent append may be between UTF-8 bytes.
                    break

    return summarize(events(), (f.read_text().strip() or "unspecified"
                                for f in sorted(directory.glob("start-*"))))


def cap(lab, ledger, limit):
    codex = shutil.which("codex")
    source = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
    if not codex or not (source / "auth.json").is_file():
        raise SystemExit("A local Codex login is required")
    guard = lab.home / "limited-codex"
    guard.write_text(f"""#!/usr/bin/env python3
import os, sys
from pathlib import Path
args = sys.argv[1:]
if args == ['app-server']:
    for n in range(1, {limit} + 1):
        try:
            with (Path({str(ledger)!r}) / ('start-%02d' % n)).open('x') as f:
                f.write(os.environ.get('MPA_PROJECT_ROLE', 'unspecified'))
            break
        except FileExistsError:
            continue
    else:
        sys.exit(75)
elif args != ['--version']:
    sys.exit(78)
os.execv({codex!r}, [{codex!r}, *args])
""")
    guard.chmod(0o700)
    lab.env.update(MPA_CODEX_BIN=str(guard), MPA_CODEX_SOURCE_HOME=str(source.resolve()),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"),
                   MPA_WORK_CONCURRENCY="3")
    # Do not fall back to an unrelated, installed account.
    for name in ("PI", "DSH", "AGY"):
        lab.env[f"MPA_{name}_BIN"] = str(lab.home / "not-configured")


def records(db, sql, *args):
    cursor = db.execute(sql, args)
    fields = [c[0] for c in cursor.description]
    return [dict(zip(fields, row)) for row in cursor]


def manager_evidence(db, project, uid, board):
    """Compare completed, project-bound manager output with the first durable writes.

    Work versions increase on board writes. A completed advice step rechecks
    its input version at finish, but its created_ms is only the reservation.
    Never compare row numbers across tables or use the current appointment
    to attribute a historical write by the same person in a different role.
    reply_before only proves a previous reply. coordinated and applied also
    require a link to the write. no_evidence means no verified reply here,
    not that a call never happened. See recorded_states for incomplete work.
    """
    writes = records(db, """
        SELECT seq,actor,created_ms,request_id,response->>'version' version,
               coalesce(request->>'action',request->>'$.operation.action') action,
               request->>'request_id' step, response->>'seq' proposal,
               response->>'author' author, response->>'status' status,
               coalesce(request->>'parent',request->>'$.operation.parent') parent,
               coalesce(response->>'id',response->>'$.applied.id') order_id,
               response->>'need_id' need_id, request->>'epoch' epoch
        FROM work_log WHERE project=? AND (
            request->>'action' IN ('join','staffing.team','staffing.delegated','create','staffing.goal')
            OR (request_id='internal:decision-' || (response->>'seq')
                AND request->>'$.operation.action'='create' AND response->>'status'='approved'))
        ORDER BY seq""", project)
    teams = [w for w in writes if w["action"] in {"join", "staffing.team", "staffing.delegated"}]
    goals = [w for w in writes if w["action"] in {"create", "staffing.goal"} and w["order_id"]]
    assignments = [w for w in goals if w["parent"]]
    # A Leader may create children in a completed Run instead of through
    # an individual order write. Failed completions roll back all actions.
    assignments.extend(records(db, """
        SELECT seq,actor,created_ms,response->>'version' version,'run.create' action
        FROM work_log WHERE project=? AND request_id LIKE 'internal:finish-%'
          AND response->>'error' IS NULL AND request->>'action' IN ('wait','submit')
          AND EXISTS(SELECT 1 FROM json_each(request,'$.actions') a WHERE a.value->>'action'='create')
        ORDER BY seq LIMIT 1""", project))
    assignments.sort(key=lambda w: w["seq"])
    replies = records(db, """
        SELECT 'director_entries' source,seq,author agent,epoch,version,status,created_ms,
               reply->>'$.operation.action' action
        FROM director_entries WHERE project=? AND author!='secretary' AND epoch>0
        ORDER BY seq""", project)
    for r in replies:
        if r["action"] == "create" and r["status"] == "approved":
            for goal in goals:
                if goal["proposal"] == r["seq"] and goal["author"] == r["agent"]:
                    r["applied_seq"] = goal["seq"]

    # The home screen records a completed consultation independently of
    # staffing. A proposed/approved call alone is not a manager reply.
    consultations = records(db, """
        SELECT 'chat_plan_steps' source,r.seq,r.id,r.body->>'$.effect.kind' kind,
               s.created_ms,s.body->>'agent' agent,
               s.body->>'epoch' epoch,s.body->>'version' version,r.state status
        FROM chat_requests r JOIN chat_plan_steps s ON s.request=r.id
        WHERE r.kind='plan' AND r.state='done'
          AND r.body->>'$.effect.kind' IN ('goal','staffing','order')
          AND r.body->>'$.effect.action'='consult_manager'
          AND r.body->>'$.effect.target.project'=? AND r.body->>'$.effect.target.instance'=?
          AND s.body->>'kind'='manager_advice' AND s.body->>'project'=? AND s.body->>'instance'=?
          AND s.body->>'agent'=r.body->>'$.effect.manager.agent'
          AND s.body->>'epoch'=r.body->>'$.effect.manager.epoch'
          AND s.body->>'version'=r.body->>'$.effect.target.version'
        ORDER BY r.seq""", project, uid, project, uid)
    # A subsequent reviewed operation can explicitly reference the advice.
    # Require both the reviewed card and its associated work write. The
    # approving actor is still the user, even with this coordination link.
    followups = records(db, """
        SELECT id,seq,body->>'$.effect.kind' kind,body->>'$.effect.coordination.request' consultation
        FROM chat_requests WHERE kind='plan' AND state='done'
          AND body->>'$.effect.coordination.source'='manager'
          AND body->>'$.effect.target.project'=? AND body->>'$.effect.target.instance'=?
        ORDER BY seq""", project, uid)
    linkage = {"staffing": ("staffing.team", "step", "team"),
               "goal": ("create", "request_id", "goal"),
               "order": ("create", "request_id", "order-create")}
    for r in consultations:
        key = r.pop("id")
        r["coordinated"] = []
        action, field, suffix = linkage[r["kind"]]
        for card in followups:
            if card["consultation"] != key or card["seq"] <= r["seq"] or card["kind"] != r["kind"]:
                continue
            for w in writes:
                if w["actor"] == "0" and w["action"] == action and w[field] == f"chat-{card['id']}-{suffix}":
                    r["coordinated"].append(dict(card_seq=card["seq"], work_seq=w["seq"]))
        replies.append(r)
    advice = records(db, """
        SELECT 'staffing_steps' source,a.rowid seq,a.state status,a.body->>'agent' agent,
               a.body->>'epoch' epoch,a.body->>'version' version,t.request_id adopted
        FROM staffing_steps a LEFT JOIN staffing_steps t ON t.uid=a.uid AND t.kind='team'
          AND t.state='done' AND t.body->>'advice_id'=a.request_id
          AND t.body->>'manager'=a.body->>'agent' AND t.body->>'manager_epoch'=a.body->>'epoch'
        WHERE a.uid=? AND a.kind='advice' AND a.state='done'
          AND a.body->>'$.suggestion.kind'='team' ORDER BY a.rowid""", uid)
    for r in advice:
        adopted = r.pop("adopted")
        if adopted:
            for team in teams:
                if team["step"] == adopted:
                    r["applied_seq"] = team["seq"]
        replies.append(r)
    for r in records(db, """
        SELECT 'staffing_decisions' source,rowid seq,state status,need_id,
               body->>'agent' agent,body->>'epoch' epoch,body->>'version' version
        FROM staffing_decisions WHERE uid=? AND state='added' ORDER BY rowid""", uid):
        need = r.pop("need_id")
        for team in teams:
            if (team["action"] == "staffing.delegated" and team["need_id"] == need
                    and team["actor"] == r["agent"] and team["epoch"] == r["epoch"]
                    and team["version"] == r["version"]):
                r["applied_seq"] = team["seq"]
                replies.append(r)
                break

    def compare(changes, present):
        if not changes:
            return dict(result="missing_receipt" if present else "not_reached")
        first = changes[0]
        evidence = []
        for i, reply in enumerate(replies):
            version = reply["version"]
            # A stale director entry contains an old *input* version. The
            # response could have arrived after the write, so exclude it.
            if reply.get("applied_seq") == first["seq"]:
                evidence.append(i)
            elif (reply["status"] != "stale" and isinstance(version, int)
                  and reply.get("created_ms", 0) <= first["created_ms"]
                  and isinstance(first["version"], int) and version < first["version"]):
                evidence.append(i)
        result = "not_proven_before" if replies else "no_evidence"
        if evidence:
            result = ("applied" if any(replies[i].get("applied_seq") == first["seq"] for i in evidence)
                      else "reply_before")
            if any(c["work_seq"] == first["seq"] for i in evidence for c in replies[i].get("coordinated", [])):
                result = "coordinated"
        return dict(result=result, seq=first["seq"], version=first["version"], actor=first["actor"],
                    action=first["action"], created_ms=first["created_ms"], reply_indices=evidence)

    states = db.execute("""
        SELECT 'consultation:' || state FROM chat_requests WHERE kind='plan'
          AND body->>'$.effect.action'='consult_manager'
          AND body->>'$.effect.target.project'=? AND body->>'$.effect.target.instance'=?
        UNION ALL SELECT 'advice:' || state FROM staffing_steps WHERE uid=? AND kind='advice'
        UNION ALL SELECT 'delegation:' || state FROM staffing_decisions WHERE uid=?""",
                        (project, uid, uid, uid))
    return dict(instance=uid, replies=replies, recorded_states=dict(Counter(r[0] for r in states)),
                first_team=compare(teams, board.get("seats")),
                first_order=compare(goals, board.get("orders")),
                first_assignment=compare(assignments, board.get("subtasks")))


def snapshot(lab):
    with closing(sqlite3.connect((lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro",
                                 uri=True)) as db:
        db.execute("BEGIN")
        projects = db.execute("SELECT project,uid FROM project_instances ORDER BY project").fetchall()
        people = [r[0] for r in db.execute("SELECT agent FROM person_profiles ORDER BY agent")]
        reviews = db.execute("SELECT kind,revision,state FROM chat_requests ORDER BY seq").fetchall()
        decisions = records(db, """SELECT id,kind,revision,body->>'tool' tool,decision->>'decision' decision,
                                    decision->>'choices' choices,state FROM chat_requests
                                    WHERE decision->>'decision' IS NOT NULL ORDER BY seq""")
        manager, epoch = db.execute("SELECT agent,epoch FROM director_manager WHERE slot=1").fetchone()
        # Keep the board and evidence in one read transaction. Read only
        # identifiers, lifecycle states and counters, never raw task output.
        boards, evidence = {}, {}
        for project, uid in projects:
            board = db.execute("""SELECT body->>'version',body->>'leader' FROM work_boards
                                  WHERE project=?""", (project,)).fetchone()
            seats = [r[0] for r in db.execute("""SELECT s.key FROM work_boards b,json_each(b.body,'$.seats') s
                WHERE b.project=? ORDER BY s.key""", (project,))]
            orders = db.execute("""SELECT o.value->>'id',o.value->>'state',o.value->>'owner',o.value->>'parent'
                FROM work_boards b,json_each(b.body,'$.orders') o WHERE b.project=? ORDER BY o.key""",
                                (project,)).fetchall()
            running, total = db.execute("""SELECT count(*) FILTER(WHERE ended_ms IS NULL),count(*)
                FROM work_runs WHERE project=?""", (project,)).fetchone()
            version, leader = board or (0, None)
            boards[project] = dict(instance=uid, version=version, leader=leader, seats=seats,
                                   orders=[o[:3] for o in orders], subtasks=sum(o[3] is not None for o in orders),
                                   running=running, runs=total)
            evidence[project] = manager_evidence(db, project, uid, boards[project])
    return dict(manager=manager, epoch=epoch, people=people, boards=boards, reviews=reviews, decisions=decisions,
                manager_evidence=evidence)


def record_screen(tty):
    return "\n".join(x.rstrip() for x in tty.run("capture-pane", "-p").splitlines() if x.strip())


def submit_card_text(tty, pending, text):
    # The lab opens the Chinese console. A pending request can be deferred,
    # or still be showing the option list. Never type into either state.
    if len(pending) != 1 or not text.strip() or not text.isprintable():
        return False
    card, = pending
    label = {"plan": "修改", "question": "自填"}.get(card["kind"])
    if not label:
        return False
    title = "方案核对" if card["kind"] == "plan" else ("宿主提问" if card.get("native") else "提问")
    prefix = f"│{label} › "
    footer = "│Enter 提交   Esc 返回"
    header = f"╭ {title} · "
    revision = f" · v{card['revision']} "
    lines = record_screen(tty).splitlines()
    if not (any(header in line and revision in line for line in lines)
            and any(prefix in line and not line.split(prefix, 1)[1].split("│", 1)[0].strip() for line in lines)
            and any(footer in line for line in lines)):
        return False
    tty.paste(text)
    tty.wait(prefix + text[:16], also=(header, revision, footer), timeout=3)
    tty.keys("Enter")
    return True


def card_labels(pending):
    # Keep the labels in display order. Cursor/focus may differ from the
    # pending list, so a keystroke is not itself a recorded decision.
    result = []
    for r in pending:
        effect = r.get("effect") or {}
        result.append(dict(id=r.get("id"), kind=effect.get("kind"), action=effect.get("action"),
                           choices=[label[:160] for label in r.get("choices") or [] if isinstance(label, str)]))
    return result


def work_changed(lab, state):
    # Check the local Admin API, not a SQLite polling loop. Work may
    # progress for a long time after the last visible secretary turn.
    for project, old in state["boards"].items():
        board = lab.board(project)
        if (board["instance"] != old["instance"] or board["version"] != old["version"]
                or len(board.get("active_runs", [])) != old["running"]):
            return True
    return False


def watch(lab, tty, report, emit, deadline):
    last = None
    state = None
    next_check = 0
    while (remaining := deadline - time.monotonic()) > 0:
        ready = select.select([sys.stdin], [], [], min(remaining, 1) if last else 0)[0]
        page = turns(lab)
        item = page["items"][-1] if page["items"] else {}
        pending = page["pending"]
        calls = [(c.get("tool"), c.get("state")) for c in item.get("calls", [])]
        view = dict(turn=len(page["items"]), status=item.get("status"),
                    intent=(item.get("turn_intent") or {}).get("mode"), calls=calls,
                    cards=[(r["kind"], r["tool"], r["revision"], r["state"]) for r in pending],
                    labels=card_labels(pending))
        if last != view or (time.monotonic() >= next_check and work_changed(lab, state)):
            state = snapshot(lab)
            emit("observation" if last != view else "progress", view=view, state=state)
            print("state", view, state, flush=True)
            last = view
        if time.monotonic() >= next_check:
            next_check = time.monotonic() + 5
        if not ready:
            continue
        cmd = sys.stdin.readline()
        if not cmd or cmd.strip() == "quit":
            return
        cmd = cmd.strip()
        if time.monotonic() >= deadline:
            return
        if cmd == "show":
            print(record_screen(tty), flush=True)
        elif cmd == "status":
            state = snapshot(lab)
            emit("checkpoint", state=state)
            print(json.dumps(report_counts(report), ensure_ascii=False, indent=2), flush=True)
        elif cmd == "card":
            for r in pending:
                print(json.dumps({k: r[k] for k in ("kind", "tool", "input", "effect", "choices") if k in r},
                                 ensure_ascii=False)[:5000], flush=True)
        elif cmd.startswith("say ") and not pending:
            tty.say(cmd[4:])
            emit("follow_up", text=cmd[4:], keys=["Enter"])
        elif cmd.startswith("answer "):
            if submit_card_text(tty, pending, cmd[7:]):
                emit("interaction", keys=["Enter"], cards=view["cards"], labels=view["labels"],
                     card_text=cmd[7:])
            else:
                print("Open an empty card editor first. Use show to check the active request.", flush=True)
        elif cmd.startswith("keys "):
            keys = cmd.split()[1:]
            if not all(k in {*"123456789", "Up", "Down", "Enter", "Escape", "C-o", "x", "n"} for k in keys):
                print("Only numbered choices, navigation and decision keys are available", flush=True)
                continue
            tty.keys(*keys)
            emit("interaction", keys=keys, cards=view["cards"], labels=view["labels"])
        else:
            print("show, card, status, keys <keys>, answer <text>, say <text>, quit", flush=True)


def run(lab, args):
    start = time.monotonic()
    deadline = start + args.minutes * 60

    def emit(kind, **fields):
        row = dict(seconds=round(time.monotonic() - start, 1), kind=kind, **fields)
        with (args.report / "events.jsonl").open("a", encoding="utf-8") as f:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")

    cap(lab, args.report, args.max_starts)
    with lab.serve():
        # Only account onboarding is supplied by the lab. No team provisioning.
        lab.api("models", action="create", request_id=nonce(), profile_id="local", name="Local",
                model=None, version=lab.api("models", action="list")["version"], harness="codex")
        lab.api("models", action="default.set", harness="codex", profile_id="local", revision=1,
                version=lab.api("models", action="list")["version"], request_id=nonce())
        lab.service("secretary", "local")
        before = snapshot(lab)
        assert not before["boards"] and not before["manager"] and not before["reviews"], before
        assert before["people"] == [lab.api("secretary", action="status")["agent_id"]]
        print("initial", before, flush=True)
        emit("initial", state=before, max_starts=args.max_starts, minutes=args.minutes)
        with Terminal(lab).open("zh", 154, 52) as tty:
            try:
                if time.monotonic() < deadline:
                    tty.say(REQUEST)
                    emit("request", text=REQUEST, keys=["Enter"])
                    print(REQUEST, flush=True)
                    watch(lab, tty, args.report, emit, deadline)
            finally:
                emit("end", state=snapshot(lab))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--live", action="store_true")
    mode.add_argument("--report-only", action="store_true")
    parser.add_argument("--max-starts", type=int, choices=range(1, 25), metavar="1..24")
    parser.add_argument("--minutes", type=int, default=30, choices=range(1, 181), metavar="1..180")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if args.report_only:
        print(json.dumps(report_counts(args.report), ensure_ascii=False, indent=2))
        return
    if args.max_starts is None:
        parser.error("--live requires --max-starts")
    if not __debug__:
        parser.error("enable assertions")
    os.umask(0o077)
    args.report = args.report.resolve()
    args.report.mkdir(mode=0o700, parents=True)
    with tempfile.TemporaryDirectory(prefix="gomoku-") as home:
        run(Lab(Path(home)), args)
    print(json.dumps(report_counts(args.report), ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
