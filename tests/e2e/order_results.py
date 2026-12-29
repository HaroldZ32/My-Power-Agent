"""M76. Exercise a real secretary and Leader over disposable Pi transports."""
import argparse
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile

from autonomy_lab import Gate, HostTrace
from autonomy_legacy import LegacyLab
from matter_recovery import restart, send
from personal_tools import model_input, setup, turns
from plan_lab import wait_for_dispatch
from roadmap_lab import BINS, Lab
from terminal_lab import Terminal

LEADER, REPLACEMENT = "8684", "8685"
ORIGINAL = "请给 a 工程派个任务，检查 README 并汇报检查结果。内部备注 PRIVATE-ISSUER"
QUERY = "请现在查询 a 工程的工单进度。"
OUTCOME = "Check the project README"


def script(api, messages, names):
    data = model_input(messages)
    if "order_report" in data:
        assert "PRIVATE-ISSUER" not in str(messages)
        assert not any(k in data for k in ("history", "continuation", "user", "open_matters"))
        assert "outcome" not in data["order_report"]
        assert "language of the report" in data["instructions"]
        assert not any("chat_" in n or "secretary_" in n for n in names)
        result = data["order_report"]
        assert result["status"] == "current"
        if result["kind"] == "root_question":
            assert "Which format" in result["question"]
            return "Please choose a format"
        assert result["kind"] == "root_submitted"
        assert "README-CHECKED-" in result["evidence"]
        return "Report " + result["evidence"]
    if data.get("user") == QUERY:
        if any(m["role"] == "tool" for m in messages):
            return "CURRENT-PROGRESS"
        return "chat_lookup", dict(view="progress", project="a")
    assert data["user"] == ORIGINAL
    if api.legacy and data.get("continuation"):
        return "DISPATCH-RECEIVED"
    assert not data.get("continuation"), "dispatch resumed the issuing secretary"
    assert not any(m["role"] == "tool" for m in messages), "unexpected tool result"
    return "chat_goal", dict(action="create", project="a", dispatch="queue" if api.legacy else "execute", outcome=OUTCOME,
                             work_kind="read_only", scope="README.md", acceptance="Report findings",
                             verification="Read the file")


def post(lab, text, tty=None):
    if tty is None:
        return send(lab, text)
    tty.paste(text)
    tty.keys("Enter")
    return lab.until(lambda: turns(lab), lambda p: p["items"] and p["items"][-1].get("text") == text,
                     timeout=25)["items"][-1]


def issue(lab, legacy, tty=None):
    issued = post(lab, ORIGINAL, tty)
    key = issued["request_id"]
    state, pending = wait_for_dispatch(lab, lambda t: t["request_id"] == key, timeout=45)
    approvals = 0
    if state["status"] == "waiting":
        assert legacy, "an ordinary handoff must not require user approval"
        approvals += 1
        plan, = pending
        assert plan["tool"] == "chat_goal" and plan["kind"] == "plan"
        assert plan["state"] == "pending" and plan["turn"] == key
        if tty is not None:
            tty.wait("方案核对", also=("批准本版",), timeout=25)
            tty.keys("1", "Enter")
        else:
            lab.api("secretary", action="personal.decide", id=plan["id"], revision=plan["revision"],
                    review_id=plan["review_id"], decision="approve")
        state = lab.until(lambda: lab.api("secretary", action="personal.receipt", request_id=key),
                          lambda t: t["status"] in ("done", "interrupted"), timeout=45)
    else:
        assert not pending
    assert state["status"] == "done" and state["starts"] == (2 if legacy else 1), state.get("reason")
    if not legacy:
        plan = lab.api("secretary", action="personal.request", id=state["decision_id"])
        assert plan["turn"] == key and plan["state"] == "done" and plan["decision"]["decision"] == "dispatch"
    assert state["business"]["confirmed"] and not state["progress"].get("wake")
    if tty is not None:
        tty.wait("平台回执", timeout=25)
    return state["business"]["result"]["goal"], approvals


def cards(lab):
    return [t for t in turns(lab)["items"] if t.get("source") == "order_result"]


def current(lab, count):
    return lab.until(lambda: cards(lab), lambda rows: len(rows) == count and
                     all(t["status"] == "done" for t in rows), timeout=55)[-1]


def metrics(lab, db, actions, approvals, gate, desk, work):
    board = lab.board()
    roots = [o["id"] for o in board["orders"] if not o.get("parent")]
    assert len(roots) == len(board["orders"]) == 1 and not board["active_runs"]
    runs = db.execute("SELECT order_id,owner,started_ms,ended_ms FROM work_runs "
                      "WHERE project='a' ORDER BY started_ms").fetchall()
    assert len(runs) == work.accepted and gate.interval()[1] > gate.interval()[0]
    assert all(order == roots[0] and owner == LEADER and start < end for order, owner, start, end in runs)
    assert all(earlier[3] <= later[2] for earlier, later in zip(runs, runs[1:]))
    intervals = [[start * 1_000_000, end * 1_000_000] for _, _, start, end in runs]
    dispatches = len({order for order, *_ in runs})
    received = db.execute("SELECT request_id FROM personal_turns WHERE body->>'source'='order_result' "
                          "ORDER BY seq").fetchall()
    assert received == [(t["request_id"],) for t in cards(lab)]
    if received:
        visible = db.execute("SELECT visible_ref FROM order_events WHERE order_id=? "
                             "AND kind GLOB 'root_*' ORDER BY seq", roots).fetchall()
        assert received == visible
        assert db.execute("SELECT count(*) FROM dispatch_actions a JOIN dispatch_attempts p "
                          "USING(action,operation,attempt) WHERE a.action='root' AND p.state='completed'"
                          ).fetchone() == (dispatches,)
    print("AUTONOMY " + json.dumps(dict(user_actions=actions, approvals=approvals,
                                        dispatches=dispatches, roots=len(roots), runs=len(runs),
                                        model_requests=desk.posts + work.posts,
                                        notifications=len(received), intervals=intervals)))


def exercise(lab, case, legacy=False):
    with ExitStack() as stack:
        gate = Gate(timeout=75)

        def workflow(server, *_):
            if server.checked == 1:
                gate.hold()
            if case == "V19":
                return dict(action="wait", note="Which format should I submit?")
            return dict(action="submit", evidence=f"README-CHECKED-{server.checked}")

        leader = lab.account(stack, "lead", LEADER, "pi")
        leader.workflow = workflow
        api = setup(lab, stack, script)
        api.legacy = legacy
        lab.profile("lead")
        lab.new_project("a")
        lab.spawn(LEADER)
        lab.write(action="join", agent=LEADER, harness="pi", profile_id="lead", revision=1)
        lab.write(action="leader", agent=LEADER)
        if case == "V18":
            lab.spawn(REPLACEMENT)
            lab.write(action="join", agent=REPLACEMENT, harness="pi", profile_id="lead", revision=1)
        db = stack.enter_context(closing(sqlite3.connect(lab.root / "state/mailbox.sqlite3",
                                                         isolation_level=None)))
        if legacy:
            # M71 requires the project switch to execute a queued goal.
            assert db.execute("SELECT min_writer FROM mpa_format").fetchone() == (55,)
            lab.write(action="automatic", on=True)
        work = stack.enter_context(HostTrace(leader))
        desk = stack.enter_context(HostTrace(api))
        stack.callback(gate.release.set)
        if case == "V16":
            with Terminal(lab).open("zh", 120, 38) as tty:
                goal, approvals = issue(lab, legacy, tty)
        else:
            goal, approvals = issue(lab, legacy)
        assert gate.entered.wait(45), "the Leader did not start"
        issued_posts = 2 if legacy else 1
        assert desk.posts == issued_posts and len(lab.board()["orders"]) == 1 and not cards(lab)
        actions = 1 + approvals

        if case in ("V16", "V19"):
            with ExitStack() as reader:
                tty = reader.enter_context(Terminal(lab).open("zh", 120, 38)) if case == "V16" else None
                follow = post(lab, QUERY, tty)
                done = lab.until(lambda: lab.api("secretary", action="personal.receipt",
                                                request_id=follow["request_id"]),
                                 lambda t: t["status"] in ("done", "interrupted"), timeout=45)
                if tty is not None:
                    tty.wait("CURRENT-PROGRESS")
            assert done["answer"] == "CURRENT-PROGRESS" and desk.posts == issued_posts + 2
            assert not cards(lab)
            actions += 1
        if case == "V17" and not legacy:
            db.execute("""CREATE TRIGGER before_publish BEFORE INSERT ON personal_turns
                         WHEN NEW.body->>'source'='order_result'
                         BEGIN SELECT RAISE(ABORT,'no delivery'); END""")
        before = desk.posts
        gate.release.set()
        if legacy:
            def completed(n):
                state = "WAITING" if case == "V19" else "SUBMITTED"
                lab.until(lab.board, lambda b: work.accepted == n and b["orders"][0]["state"] == state
                          and not b["active_runs"], timeout=45)
            completed(1)
            if case == "V18":
                lab.write(action="rework", id=goal, note="Repeat the verification")
                completed(2)
                lab.write(action="leader", agent=REPLACEMENT)
                lab.write(action="accept", id=goal, note="Checked")
                actions += 3
            if case == "V19":
                lab.api("secretary", action="personal.revoke", session=turns(lab)["session"])
                actions += 1
            for _ in range(2):
                restart(lab, stack, api)
                assert desk.posts == before and not cards(lab)
            return metrics(lab, db, actions, approvals, gate, desk, work)

        if case == "V17":
            def state():
                return db.execute("SELECT state FROM order_events WHERE order_id=? AND kind='root_submitted'",
                                  (goal,)).fetchall()

            lab.until(state, lambda rows: rows == [("pending",)], timeout=45)
            assert not cards(lab)
            # Keep both faults inside the running fixture. Schema preflight
            # rejects unknown triggers on startup, so remove them before reopen.
            db.execute("""CREATE TRIGGER before_ack BEFORE UPDATE ON order_events
                         WHEN NEW.state='acked' BEGIN SELECT RAISE(ABORT,'no ack'); END""")
            db.execute("DROP TRIGGER before_publish")
        first = current(lab, 1)
        report = first["order_receipt"]
        assert report["status"] == "current" and report["order_id"] == goal
        if case == "V19":
            assert report["kind"] == "root_question" and "Which format" in report["question"]
            assert desk.posts == before + 1 and first["answer"] == "Please choose a format"
            assert lab.api("secretary", action="personal.revoke", session=turns(lab)["session"])["revoked"]
            assert cards(lab)[0]["order_receipt"] == {"status": "unavailable"}
            for op in ("personal.list", "personal.receipt", "personal.interrupt"):
                view = cards(lab) if op == "personal.list" else lab.api(
                    "secretary", action=op, request_id=first["request_id"])
                assert all(secret not in str(view) for secret in ("Which format", "Please choose a format")), op
            actions += 1
        else:
            assert first["starts"] == 1 and "README-CHECKED-1" in first["answer"]
            assert desk.posts == before + 1 and work.accepted == 1
        if case == "V17":
            assert state() == [("visible",)]
            api.process.kill()
            api.process.wait(15)
            db.execute("DROP TRIGGER before_ack")
            api.process = stack.enter_context(lab.serve())
            lab.until(state, lambda rows: rows == [("acked",)])
            restart(lab, stack, api)
            assert cards(lab)[0]["request_id"] == first["request_id"] and desk.posts == before + 1
            for lang, label in (("zh", "已提交 · 待验收"), ("en", "Submitted · awaiting acceptance")):
                with Terminal(lab).open(lang, 110, 32) as tty:
                    frame = tty.wait(label, also=(goal, "Report README-CHECKED-1"))
                    assert frame.count("README-CHECKED-1") == 1, (lang, frame)
        if case == "V18":
            lab.write(action="rework", id=goal, note="Repeat the verification")
            second = current(lab, 2)
            assert second["order_receipt"]["revision"] > report["revision"]
            assert "README-CHECKED-2" in second["answer"]
            lab.write(action="leader", agent=REPLACEMENT)
            moved = cards(lab)[-1]["order_receipt"]
            assert moved["owner"] == REPLACEMENT and moved["version"] > second["order_receipt"]["version"]
            assert moved["status"] == "current" and moved["result_ref"] == second["order_receipt"]["result_ref"]
            assert db.execute("SELECT count(*) FROM order_events WHERE order_id=? AND kind='root_submitted'",
                              (goal,)).fetchone() == (2,)
            lab.write(action="accept", id=goal, note="Checked")
            restart(lab, stack, api)
            assert [r["order_receipt"]["status"] for r in cards(lab)] == ["superseded", "accepted"]
            assert not any(r.get("answer") for r in cards(lab))
            assert desk.posts == before + 2
            actions += 3
        assert len(lab.board()["orders"]) == 1
        assert db.execute("SELECT count(*) FROM order_dispatch WHERE order_id=?", (goal,)).fetchone() == (1,)
        metrics(lab, db, actions, approvals, gate, desk, work)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", required=True, choices=("V16", "V17", "V18", "V19"))
    parser.add_argument("--baseline", action="store_true", help="reproduce M71 with its original queue protocol")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-reports-") as root:
        fixture = LegacyLab(Path(root)) if args.baseline else Lab(Path(root))
        if args.baseline:
            fixture.select(BINS)
        exercise(fixture, args.case, args.baseline)
