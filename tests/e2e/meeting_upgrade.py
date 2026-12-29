"""V25. Keep real pre-upgrade meeting invitations distinct from automatic waits."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import socket
import tempfile

from autonomy_legacy import LegacyLab
from model_handover import doctor, get
from model_meeting import question_args
from roadmap_lab import BINS
from team_meetings import LEAD, MEMBER, card, conclude, fixture, opinion
from workbench_upgrade import readonly, writer


def details(lab, meetings):
    return {name: get(lab, m) for name, m in meetings.items()}


def receipts(box):
    with readonly(box) as db:
        events = db.execute("SELECT meeting,seq,kind,body FROM meeting_events "
                            "WHERE kind!='legacy_policy' ORDER BY seq").fetchall()
        messages = db.execute("SELECT matter,seq,revision,body FROM secretary_messages "
                              "WHERE kind='meeting' ORDER BY seq").fetchall()
        assert events and messages
        return events, messages


def legacy(lab, old, stack):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.7.1"

    def respond(api, request, subject):
        assert "meeting" in str(subject)
        meeting, task = card(lab, "a", api.owner)
        if task["stage"] == "ready":
            return dict(action="ready")
        if task["stage"] == "opinion":
            reply = opinion(meeting, api.owner)
            if meeting["topic"] == "reserved" and api.owner == LEAD:
                reply.update(reserved=True, question="Do we need a lock?", impact="Concurrency")
            return reply
        assert task["stage"] == "review"
        if meeting["topic"] == "asked":
            q = meeting["question"]
            return dict(action="ask", question=q["text"], options=q["options"], impact=q["impact"],
                        sources=meeting["draft"]["sources"])
        reply = conclude(meeting)
        if meeting["topic"] == "changed":
            reply["kind"] = "goal_change"
        return reply

    process = fixture(lab, stack, [LEAD, MEMBER], respond, False)
    meetings = {}
    uid = lab.board()["instance"]
    for label in ("automatic", "asked", "reserved", "changed", "amended", "deferred", "decided"):
        goal = lab.write(action="create", outcome=label, scope="Review locking",
                         acceptance="Check traces", hold=True)
        spec = dict(goal=goal["id"], topic=label, kind="technical", question="Which primitive?",
                    options=["Lock", "Atomic update"], impact="Concurrency")
        preview = lab.work(action="meeting.preview", expected_instance=uid, **spec)
        opened = lab.write(action="meeting.open", preview=preview["preview"], **spec)
        assert not opened["manager"] and opened["question"]["invitation"]
        meetings[label] = opened

    # Every invitation predates the discussion. The chair may explicitly ask
    # the original question without changing its wording or invitation ID.
    lab.write(action="automatic", on=True)

    def waiting(rows):
        for label, m in rows.items():
            assert not m["stopped"] and not m["failures"], (label, m["phase"], m["stopped"])
        return all(m["phase"] == "WAITING_USER" for m in rows.values())

    ready = lab.until(lambda: details(lab, meetings), waiting, 180)
    assert ready["asked"]["review"]["action"] == "ask"
    assert ready["asked"]["question"] == meetings["asked"]["question"]
    assert ready["automatic"]["review"]["action"] == "conclude"
    assert ready["changed"]["review"]["kind"] == "goal_change"
    lab.write(action="automatic", on=False)
    lab.work(action="meeting.amend", question="Which scope?", options=["Global", "Local"],
             impact="Lock scope", **question_args(ready["amended"]))
    lab.work(action="meeting.speak", kind="defer", text="Check again tomorrow.",
             **question_args(ready["deferred"]))
    lab.work(action="meeting.decide", choice="A", **question_args(ready["decided"]))
    before = details(lab, meetings)
    assert before["decided"]["question"]["decision"]["selection"] == "Lock"
    assert before["amended"]["question"]["revision"] == 2
    pause = doctor(lab, "--pause")["maintenance"]
    assert process.wait(timeout=25) == 0 and pause["phase"] == "paused"
    bundle = lab.home / "legacy-backup"
    digest = doctor(lab, "--backup", bundle)["sha256"]
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest)["verified"]
    restored = lab.home / "restored"
    result = doctor(lab, "--restore", bundle, "--into", restored, "--digest", digest)
    assert result["phase"] == "isolated"
    assert receipts(restored / "copy/state/mailbox.sqlite3") == receipts(lab.root / "state/mailbox.sqlite3")
    doctor(lab, "--resume", pause["id"])
    return before, bundle, digest


def exercise(old):
    with tempfile.TemporaryDirectory(prefix="v25-meet-") as home, ExitStack() as stack:
        lab = LegacyLab(Path(home))
        lab.roots(lab.home / "legacy")
        before, bundle, digest = legacy(lab, old, stack)
        box = lab.root / "state/mailbox.sqlite3"
        initial = writer(box)
        assert initial in (54, 55)
        historical = receipts(box)
        with readonly(box) as db:
            runs = db.execute("SELECT id FROM work_runs ORDER BY id").fetchall()
        assert len(runs) == 5 * len(before)
        posts = sum(api.posts for api in lab.apis.values())
        lab.select(BINS)
        # Both checks run before serving. A legitimate startup audit event
        # would still break the backup's fingerprints or the offline counts.
        lab.roots(lab.home / "inspect")
        restored = lab.home / "converted"
        restore = ("--restore", bundle, "--into", restored, "--digest", digest)
        result = doctor(lab, *restore)
        assert result["phase"] == "isolated" and doctor(lab, *restore) == result
        copy = restored / "copy/state/mailbox.sqlite3"
        assert writer(copy) > initial and receipts(copy) == historical
        lab.roots(lab.home / "legacy")
        prior = lab.cli("agent-channel", "storage-check")["counts"]
        for _ in range(2):
            report = lab.cli("agent-channel", "storage-migrate")
            assert report["writable"] and all(report["counts"][k] == n for k, n in prior.items())
        assert writer(box) == writer(copy) and receipts(box) == historical
        assert not lab.cli("agent-channel", "storage-check", bins=old)["writable"]
        # Fail after the live Store has opened but before the scheduler can
        # start. A retry must not append another audit event or invitation.
        with socket.socket() as occupied:
            occupied.bind(("127.0.0.1", 0))
            occupied.listen()
            address = f"127.0.0.1:{occupied.getsockname()[1]}"
            error = lab.invoke("agent-channel", "serve", "--admin-http", address, fail=True, timeout=15)
            assert b"address already in use" in error.lower()
        assert receipts(box) == historical
        for _ in range(2):
            with lab.serve():
                current = details(lab, before)
                print("V25", initial, "legacy meeting next steps",
                      {label: row["next"] for label, row in current.items()}, flush=True)
                for label, m in current.items():
                    original = before[label]
                    assert m["cells"] == original["cells"] and m["phase"] == original["phase"]
                    question = dict(m["question"])
                    review = question.pop("legacy_review", False)
                    assert question == original["question"]
                    assert review == (label == "automatic"), label
                assert current["automatic"]["next"] == "review_legacy_invitation"
                assert all(current[name]["next"] == "decision"
                           for name in ("asked", "reserved", "changed", "amended", "deferred"))
                orders = lab.board()["orders"]
                assert {o["id"] for o in orders} == {m["goal"] for m in before.values()}
                assert all(o["hold"] and not o.get("run") and not o["approval"] for o in orders)
            assert receipts(box) == historical
            assert sum(api.posts for api in lab.apis.values()) == posts
        with lab.serve():
            automatic = current["automatic"]
            request = dict(action="meeting.decide", choice="B", **question_args(automatic))
            reply = lab.work(**request)
            assert reply["selection"] == "Atomic update" and lab.work(**request) == reply
            after = details(lab, before)
            assert not after["automatic"]["question"].get("legacy_review")
            assert reply == dict(after["automatic"]["question"]["decision"], ok=True)
            for name in before.keys() - {"automatic"}:
                assert after[name]["question"] == before[name]["question"]
        for past, now in zip(historical, receipts(box)):
            assert now[:-1] == past
        with readonly(box) as db:
            assert db.execute("SELECT id FROM work_runs ORDER BY id").fetchall() == runs
            count, = db.execute("SELECT count(*) FROM meeting_events WHERE kind='legacy_policy'").fetchone()
            assert count == len(before)
        assert sum(api.posts for api in lab.apis.values()) == posts
        print("V25", initial, "→", writer(box), "automatic invitation flagged,",
              "chair requests, explicit reservation, deferral, amendment and answer preserved. No replay.")
        print("Legacy setup", len(runs), "meeting runs,", posts, "Pi requests.",
              "Offline and restored events", prior["meeting_events"], "startup audit events", count)
        # Count post-upgrade activity only. The sole new message is the
        # user's explicit choice. Every root below was created before upgrade.
        print("AUTONOMY " + json.dumps(dict(user_actions=1, roots=len(orders), dispatches=0, runs=0,
                                            approvals=0, notifications=1, intervals=[], model_requests=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=["V25"], default="V25")
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    exercise(parser.parse_args().legacy_bin_dir.resolve())
