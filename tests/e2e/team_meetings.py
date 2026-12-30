"""M75 V13–V15. Real Pi seats, private daemon, local model streams and signed identities.

V14 normally takes more than 30 minutes. --short exercises all dispatches
and the actual restart, without claiming any wall-clock coverage.
"""
import argparse
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile
import threading
import time

from harness_profiles import Model
from manager_coordination import recommend_move
from roadmap_lab import Lab, nonce

LEAD, MEMBER, MANAGER = "8771", "8772", "8780"


class InterruptedAttendance(Exception):
    """The disposable daemon was killed before this one response."""


class MeetingProvider(Model):
    def do_POST(self):
        try:
            super().do_POST()
        except InterruptedAttendance:
            # No reply exists after the deliberately lost attendance call.
            # All other errors, including socket errors, remain observable.
            self.close_connection = True
            self.server.dropped_attendance.set()


def data(lab, sql, *params):
    path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(path, uri=True)) as db:
        return db.execute(sql, params).fetchall()


def count(lab, sql, *params):
    return data(lab, sql, *params)[0][0]


def timed(stage, r, owner, short):
    if short or r != 1:
        return
    # One execution slot and eight named participants. A complete round is
    # 17 signed responses. The member's opinion alone takes over 120 s.
    seconds = 135 if stage == "opinion" and owner == MEMBER else 110
    time.sleep(seconds)


def until(lab, fn, timeout=120):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        for key, api in lab.apis.items():
            assert not api.error, (key, api.error)
        current = fn()
        if current:
            return current
        time.sleep(.3 if timeout < 800 else 2)
    raise AssertionError("missing expected meeting transition")


def fixture(lab, stack, people, workflow, manager):
    names = [(f"seat{i}", person) for i, person in enumerate(people)]
    if manager:
        names.append(("coordinator", MANAGER))
    for key, person in names:
        api = lab.account(stack, key, person, "pi")
        api.workflow = workflow
        api.dropped_attendance = threading.Event()
        api.RequestHandlerClass = MeetingProvider
    process = stack.enter_context(lab.serve())
    lab.new_project("a")
    for key, person in names:
        lab.spawn(person)
        lab.profile(key)
        if person == MANAGER:
            lab.service("manager", key)
            lab.api("director", action="appoint", agent=person, projects=["a"],
                    level=1, epoch=0, expires_ms=4102444800000)
        else:
            lab.write(action="join", agent=person, harness="pi", profile_id=key, revision=1)
    lab.write(action="leader", agent=LEAD)
    return process


def card(lab, project, owner):
    ref = lab.board(project)["instance"]
    items = lab.work(project, action="meeting.list", expected_instance=ref)["items"]
    for m in items:
        if m["phase"] in ("CLOSED", "CANCELLED"):
            continue
        item = lab.work(project, action="meeting.get", expected_instance=ref, meeting_id=m["meeting_id"])
        for task in item["active"]:
            if task["owner"] == owner:
                return item, task
    raise AssertionError("active meeting not found for authenticated agent")


def opinion(m, owner):
    return dict(action="opinion", position="Atomic update", basis="Independent concurrency test",
                fact=f"Reproduced trace {m['round']} on seat {owner}")


def conclude(m):
    return dict(action="conclude", kind="technical", conclusion="Use an atomic update",
                conditions="Preserve the original contract", basis="Independent traces agree",
                sources=m["draft"]["sources"])


def choose_meeting(subject, project="a"):
    return dict(action="meeting.open", topic=subject, question="Which update preserves the contract?",
                kind="technical", impact="Controls concurrency tests", options=["Row lock", "Atomic update"])


def exercise(case, has_manager, short):
    with tempfile.TemporaryDirectory(prefix=f"{case.lower()}-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        interrupted, unblock = threading.Event(), threading.Event()
        people = [str(int(LEAD) + i) for i in range(8 if case == "V14" else 2)]
        key = "Independent login traces"

        def respond(api, request, subject):
            if "meeting" in str(subject):
                m, task = card(lab, "a", api.owner)
                stage, current = task["stage"], m["round"]
                assert m["participants"] == len(people) and not m.get("manager")
                assert not m["question"].get("invitation")
                if case == "V14":
                    timed(stage, current, api.owner, short)
                    if current == 2 and api.owner == MEMBER and stage == "ready" and not interrupted.is_set():
                        interrupted.set()
                        assert unblock.wait(50), "test restart did not happen"
                        assert process.returncode is not None and process.returncode < 0
                        raise InterruptedAttendance
                if stage == "ready":
                    assert not m["opinions"] and not m.get("draft")
                    return dict(action="ready")
                assert m["ready"] == len(people)
                if stage == "opinion":
                    return opinion(m, api.owner)
                assert stage == "review" and api.owner == LEAD
                assert m["opinions"] == len(people)
                if case == "V14" and current < 8:
                    return dict(action="round", question=f"Verify trace {current + 1}",
                                agent=MEMBER, impact="Next reproducible trace",
                                sources=m["draft"]["sources"])
                return conclude(m)
            assert "Independent concurrency test" not in str(request)
            board = lab.board()
            root, *children = board["orders"]
            if api.owner == MEMBER:
                if children[0].get("decisions"):
                    return dict(action="submit", evidence="Atomic update independently verified")
                proposal = choose_meeting(key)
                proposal.pop("kind")
                proposal["action"] = "meeting.propose"
                return proposal
            assert api.owner == LEAD
            if not root.get("decisions"):
                if case == "V14":
                    return choose_meeting(key)
                if not children:
                    return dict(action="wait", note="Check the implementation", actions=[
                        dict(action="create", owner=MEMBER, outcome="Check locking", scope="read",
                             acceptance="Test the proposed atomic update")])
                proposal = children[0]["meeting_proposal"]
                assert proposal["author"] == MEMBER
                return dict(action="meeting.open", proposal_id=proposal["proposal_id"], kind="technical")
            assert len(root["decisions"]) == 1
            if children and children[0]["state"] != "SUBMITTED":
                return dict(action="wait", note="Review the member's result")
            actions = [dict(action="accept", id=o["id"], note="Concurrency test checked") for o in children]
            return dict(action="submit", evidence="Contract verified by the team", actions=actions)

        process = fixture(lab, stack, people, respond, has_manager)
        stack.callback(unblock.set)
        start = time.monotonic()
        root = lab.write(action="create", dispatch_intent="execute", outcome=key, scope="read",
                         acceptance="Verify the original contract")
        actions = 1
        if case == "V14":
            # The first recipient authenticated. Lose the daemon before a
            # response is written, then verify the same frozen cell on restart.
            until(lab, interrupted.is_set, timeout=350 if short else 2400)
            process.kill()
            process.wait(15)
            unblock.set()
            assert lab.apis["seat1"].dropped_attendance.wait(5)
            stack.enter_context(lab.serve())
            ref = lab.board()["instance"]
            entry, = lab.work(action="meeting.list", expected_instance=ref)["items"]

            def idle():
                row = lab.work(action="meeting.get", expected_instance=ref, meeting_id=entry["meeting_id"])
                return row if not row["active"] and row["failures"] else None

            old = until(lab, idle)
            missing, = old["failures"]
            assert missing["agent"] == MEMBER and old["round"] == 2
            assert not old["opinions"] and not old["draft_ready"]
            check = dict(action="meeting.retry", meeting_id=old["meeting_id"], expected_instance=ref,
                         meeting_revision=old["revision"], run=missing["run"], request_id=nonce(),
                         no_effect=True, note="Isolated provider accepted only a read-only attendance request")
            receipt = lab.work(**check)
            assert lab.work(**check) == receipt
            actions += 1
        def resumed():
            board = lab.board()
            for meeting in lab.work(action="meeting.list", expected_instance=board["instance"])["items"]:
                if meeting.get("stopped") or meeting.get("failures"):
                    raise AssertionError((meeting["phase"], meeting.get("stopped"), meeting.get("failures")))
            return board

        result = lab.until(resumed, lambda b: b["orders"][0]["state"] == "SUBMITTED",
                           timeout=650 if case == "V14" else 125)
        assert result["orders"][0]["id"] == root["id"]
        assert all(not o.get("meeting_waits") for o in result["orders"])
        assert count(lab, "SELECT count(*) FROM meeting_events WHERE kind IN ('invitation','decision') OR actor='0' AND kind NOT IN ('retry','receipt_checked')") == 0
        assert count(lab, "SELECT count(*) FROM secretary_matters WHERE id LIKE 'RM-%'") == 0
        assert count(lab, "SELECT count(*) FROM meeting_events WHERE kind='archived'") == 1
        rounds = 8 if case == "V14" else 1
        assert count(lab, "SELECT count(*) FROM meeting_events WHERE kind='opinion'") == rounds * len(people)
        assert count(lab, "SELECT count(*) FROM meeting_minutes") == rounds + 1
        turns = data(lab, """SELECT m.stage,m.round,r.started_ms,r.ended_ms FROM meeting_runs m
            JOIN work_runs r ON r.id=m.run ORDER BY r.started_ms""")
        assert len(turns) == (137 if case == "V14" else 5), len(turns)
        repeated = data(lab, """SELECT cell,stage FROM meeting_runs WHERE receipt->>'state'='recorded'
            GROUP BY cell,stage HAVING count(*)>1""")
        assert not repeated, repeated
        dropped = [a.owner for a in lab.apis.values() if a.dropped_attendance.is_set()]
        assert dropped == ([MEMBER] if case == "V14" else []), dropped
        first = [r for r in turns if r[1] == 1]
        cycle = (first[-1][3] - first[0][2]) / 1000
        longest = max(end - start for stage, _, start, end in first if stage == "opinion") / 1000
        if case == "V14" and not short:
            assert cycle > 1800 and longest > 120, (cycle, longest)
        if has_manager:
            assert lab.apis["coordinator"].posts == 0
        print(case, json.dumps(dict(elapsed_seconds=round(time.monotonic()-start, 3), manager=has_manager,
              first_round_seconds=cycle, longest_opinion_seconds=longest, meeting_attempts=len(turns),
              rounds=rounds, dropped_attendance=len(dropped), user_invites=0, user_decisions=0, real_pi=True)), flush=True)
        assert count(lab, "SELECT count(*) FROM order_dispatch") == 1
        assert count(lab, "SELECT count(*) FROM chat_requests") == 0
        return dict(user_actions=actions, model_requests=sum(api.posts for api in lab.apis.values()),
                    roots=1, dispatches=1, runs=count(lab, "SELECT count(*) FROM work_runs"),
                    intervals=[[first[0][2], turns[-1][3]]], approvals=0)


def legacy(case, has_manager):
    """Run only against the previous writer, with its separate project start."""
    with tempfile.TemporaryDirectory(prefix="m71-agenda-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))

        def respond(api, request, subject):
            if "meeting" not in str(subject):
                assert api.owner == LEAD
                return choose_meeting("Login traces")
            m, task = card(lab, "a", api.owner)
            if task["stage"] == "ready":
                return dict(action="ready")
            if task["stage"] == "opinion":
                return opinion(m, api.owner)
            if case == "V14":
                return dict(action="round", question=f"Verify trace {m['round'] + 1}",
                            agent=MEMBER, impact="Next reproducible trace",
                            sources=m["draft"]["sources"])
            return conclude(m)

        fixture(lab, stack, [LEAD, MEMBER], respond, has_manager)
        lab.write(action="create", outcome="Login traces", scope="read",
                  acceptance="Verify the original contract")
        lab.write(action="automatic", on=True)

        def current():
            ref = lab.board()["instance"]
            cards = lab.work(action="meeting.list", expected_instance=ref)["items"]
            if not cards:
                state = lab.board()["orders"][0]
                assert state["state"] != "FAILED", state.get("note")
                return None
            item = lab.work(action="meeting.get", expected_instance=ref, meeting_id=cards[0]["meeting_id"])
            return item if item.get("stopped") or item["phase"] in ("WAITING_USER", "CLOSED") else None

        card_result = until(lab, current)
        row = {k: card_result.get(k) for k in ["participants", "round", "calls", "phase", "stopped", "policy"]}
        row.update(case=case, manager=has_manager, model_requests=sum(api.posts for api in lab.apis.values()),
                   user_invitations=count(lab, "SELECT count(*) FROM meeting_events WHERE kind='invitation'"),
                   runs=count(lab, "SELECT count(*) FROM work_runs"))
        print("M71", json.dumps(row), flush=True)
        if case == "V13":
            assert row["user_invitations"] == 1 and row["phase"] == "WAITING_USER"
        else:
            assert row["round"] == 3 and row["stopped"] == "discussion_limit"
        spans = data(lab, "SELECT min(started_ms),max(ended_ms) FROM work_runs")
        return dict(user_actions=2, roots=1, model_requests=row["model_requests"],
                    runs=row["runs"], intervals=spans)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V13", "V14", "V15"], required=True)
    parser.add_argument("--short", action="store_true", help="V14 protocol and restart check only")
    parser.add_argument("--legacy", action="store_true", help="V13 and V14 control with M71 binaries")
    args = parser.parse_args()
    if args.legacy:
        if args.case == "V15" or args.short:
            parser.error("use --legacy only with --case V13 or --case V14")
        results = [legacy(args.case, manager)
                   for manager in ([False, True] if args.case == "V13" else [False])]
    elif args.case == "V15":
        results = [simultaneous()]
    else:
        results = [exercise(args.case, manager, args.short)
                   for manager in ([False, True] if args.case == "V13" else [False])]
    total = {key: sum(r[key] for r in results) for key in results[0] if key != "intervals"}
    total["intervals"] = [[t * 1_000_000 for t in span] for r in results for span in r["intervals"]]
    print("AUTONOMY " + json.dumps(total), flush=True)


def simultaneous():
    """Keep both discussions live while a third seat is busy on two projects."""
    with tempfile.TemporaryDirectory(prefix="v15-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        lab.env["MPA_WORK_CONCURRENCY"] = "3"
        busy, lead, team, reviewer, product, analyst = (str(8841+i) for i in range(6))
        wait = {key: (threading.Event(), threading.Event()) for key in ["busy", "lead", "c", "d"]}

        def hold(key):
            entered, resume = wait[key]
            entered.set()
            assert resume.wait(120), "barrier timeout"

        def answer(api, request, identity):
            if api.owner == MANAGER:
                prompt = json.dumps(request)
                assert "resource_conflict" in prompt and "advance_other_ready_owner" in prompt
                assert "direction-not-for-manager" not in prompt
                return recommend_move(api, request, identity)
            if api.owner == busy:
                if api.checked == 1:
                    hold("busy")
                return dict(action="submit", evidence="Shared specialist finished")
            if api.owner == lead:
                if api.checked == 1:
                    hold("lead")
                    return dict(action="wait", note="Need the shared specialist", actions=[
                        dict(action="create", owner=busy, scope="read", outcome="Review B",
                             acceptance="Return independent test results")])
                orders = lab.board("b")["orders"]
                child, = [o for o in orders if o.get("parent")]
                root, = [o for o in orders if o["id"] == child["parent"]]
                other, = [o for o in orders if o["id"] not in (root["id"], child["id"])]
                if root.get("run"):
                    assert child["state"] == "SUBMITTED" and not other.get("run")
                    return dict(action="submit", evidence="B specialist result verified", actions=[
                        dict(action="accept", id=child["id"], note="Verified B inspection")])
                assert other.get("run")
                return dict(action="submit", evidence="Independent B work")
            technical = api.owner in (team, reviewer)
            project = "c" if technical else "d"
            if "meeting" not in str(identity):
                item = lab.board(project)["orders"][0]
                if item.get("decisions"):
                    assert technical
                    return dict(action="submit", evidence="Tests cover the update")
                discussion = choose_meeting(item["outcome"])
                if not technical:
                    discussion.update(kind="requirement", question="Do we change the product direction?",
                                      impact="This would change the current contract")
                return discussion
            m, task = card(lab, project, api.owner)
            if task["stage"] == "ready":
                return dict(action="ready")
            if task["stage"] == "opinion":
                return opinion(m, api.owner)
            assert task["stage"] == "review" and api.owner in (team, product)
            hold(project)
            if technical:
                return conclude(m)
            return dict(action="ask", question="Keep the agreed release or change direction?",
                        impact="Changing direction replaces an agreed deliverable",
                        options=["Keep release", "Change direction"], sources=m["draft"]["sources"])

        profiles = {}
        for i, who in enumerate([busy, lead, team, reviewer, product, analyst, MANAGER]):
            profiles[who] = f"seat{i}"
            lab.account(stack, profiles[who], who, "pi").workflow = answer
        stack.enter_context(lab.serve())
        for _, resume in wait.values():
            stack.callback(resume.set)
        for who, key in profiles.items():
            lab.spawn(who)
            lab.profile(key)
        lab.service("manager", profiles[MANAGER])
        for project, roster in [("a", [busy]), ("b", [lead, busy]),
                                ("c", [team, reviewer]), ("d", [product, analyst])]:
            lab.new_project(project)
            for who in roster:
                lab.write(project, action="join", agent=who, harness="pi",
                          profile_id=profiles[who], revision=1)
            lab.write(project, action="leader", agent=roster[0])
        lab.api("director", action="appoint", agent=MANAGER, projects=["a", "b"], level=2,
                epoch=0, expires_ms=4102444800000)

        def issue(project, text):
            return lab.write(project, action="create", scope="read", outcome=text,
                             acceptance="Produce a checked result", dispatch_intent="execute")

        lab.write("a", action="priority", priority=8)
        issue("b", "Check B with the shared specialist")
        until(lab, wait["lead"][0].is_set)
        issue("a", "Keep the specialist busy on A")
        until(lab, wait["busy"][0].is_set)
        wait["lead"][1].set()
        until(lab, lambda: len(lab.board("b")["orders"]) == 2)
        issue("c", "Technical detail")
        issue("d", "direction-not-for-manager")
        for project in ["c", "d"]:
            until(lab, wait[project][0].is_set)
        alternate = issue("b", "Independent B work")
        view = lab.api("director", action="coordination.list")
        row, = view["conflicts"]
        assert row["agent"] == busy and row["options"]["move"]["candidate"]["order"] == alternate["id"]
        review = lab.api("director", action="coordination.review", epoch=view["epoch"], problem=row["problem"])
        manager = lab.apis[profiles[MANAGER]]
        assert not manager.error, manager.error
        assert review["status"] == "applied" and review["mode"] == "automatic", review
        assert lab.api("director", action="coordination.receipt", problem=row["problem"]) == review
        assert manager.recommendations == 1 and manager.checked == 2
        wait["c"][1].set()
        until(lab, lambda: lab.board("c")["orders"][0]["state"] == "SUBMITTED")
        until(lab, lambda: any(o["id"] == alternate["id"] and o["state"] == "SUBMITTED"
                               for o in lab.board("b")["orders"]))
        wait["d"][1].set()
        until(lab, lambda: count(lab, "SELECT count(*) FROM requirement_meetings WHERE phase='WAITING_USER'"))
        assert count(lab, "SELECT count(*) FROM meeting_events WHERE kind='invitation'") == 1
        assert count(lab, "SELECT count(*) FROM meeting_events WHERE kind='decision'") == 0
        assert count(lab, "SELECT count(*) FROM secretary_matters WHERE state='waiting_user' AND id LIKE 'RM-%'") == 1
        assert lab.board("c")["orders"][0]["decisions"][0]["decided_by"] == team
        assert lab.board("d")["orders"][0]["meeting_waits"]
        wait["busy"][1].set()
        until(lab, lambda: lab.board("a")["orders"][0]["state"] == "SUBMITTED")
        until(lab, lambda: all(o["state"] == ("ACCEPTED" if o.get("parent") else "SUBMITTED")
                               for o in lab.board("b")["orders"]))
        assert not count(lab, "SELECT count(*) FROM work_runs WHERE ended_ms IS NULL")
        intervals = data(lab, """SELECT w.started_ms,w.ended_ms FROM work_runs w JOIN meeting_runs m
                            ON m.run=w.id WHERE m.stage='review'""")
        assert len(intervals) == 2 and all(a <= review["applied_ms"] <= b for a, b in intervals)
        print("V15 leader delivery and automatic Manager scheduling during two simultaneous reviews,"
              " one pending product question and no user decision", flush=True)
        assert count(lab, "SELECT count(*) FROM order_dispatch") == 5
        assert count(lab, "SELECT count(*) FROM chat_requests") == 0
        return dict(user_actions=6, approvals=0, roots=5, dispatches=5, runs=count(lab, "SELECT count(*) FROM work_runs"),
                    intervals=intervals, model_requests=sum(api.posts for api in lab.apis.values()))


if __name__ == "__main__":
    main()
