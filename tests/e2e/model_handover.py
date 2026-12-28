"""D2. Upgrade a legacy project, interrupt restore and rebind after handover."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import contextlib
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import time

from model_meeting import DEV, LEAD, MGR, automatic_reply, change, events, question_args
from roadmap_lab import BINS, Lab, nonce


def upgrade(lab, old, expected):
    lab.env["MPA_HOST_MODE"] = "off"
    with lab.serve(old):
        lab.new_project("a")
        for agent, model in [(LEAD, "fixture/explicit"), (DEV, None)]:
            lab.spawn(agent, old)
            lab.write(action="join", agent=agent, harness="pi", model=model)
        lab.write(action="leader", agent=LEAD)
        before = lab.board()
    previous = lab.root / "old-state"
    shutil.copytree(lab.root / "state", previous, ignore=shutil.ignore_patterns("*.sock"))
    legacy = dict(lab.env, AGENT_CHANNEL_STATE_DIR=str(previous))
    report = lab.cli("agent-channel", "storage-check")
    assert report["databases"][0]["min_writer"] == expected
    for _ in range(2):
        upgraded = lab.cli("agent-channel", "storage-migrate")
        assert upgraded["writable"] and upgraded["databases"][0]["min_writer"] >= max(56, expected + 1)
    assert not lab.cli("agent-channel", "storage-check", bins=old)["writable"]
    lab.invoke("agent-channel", "storage-migrate", bins=old, fail=True)
    lab.invoke("agent-channel", "serve", bins=old, fail=True, timeout=10)
    assert lab.cli("agent-channel", "storage-check", bins=old, env=legacy)["writable"]
    print("writer", expected, "→", upgraded["databases"][0]["min_writer"], "old writer refused, copy usable")
    lab.env["MPA_HOST_MODE"] = "on"
    return before


def open_meeting(lab, label):
    scope = dict(expected_instance=lab.board()["instance"])
    goal = lab.write(action="create", scope=label, hold=True, dispatch_intent="hold",
                     work_kind="read_only", outcome="Login " + label,
                     acceptance="Lock on fifth attempt")
    spec = dict(goal=goal["id"], topic=label, kind="reserved",
                include_manager=label == "delegated", question="Duration?", impact="Unlock time",
                options=["10 minutes", "30 minutes"])
    preview = lab.work(action="meeting.preview", **spec, **scope)
    return lab.write(action="meeting.open", preview=preview["preview"], **spec)


def get(lab, m):
    return lab.work(action="meeting.get", expected_instance=m["instance"], meeting_id=m["meeting_id"])


def doctor(lab, *args):
    return lab.cli("mpa", "doctor", *args, timeout=90)


def credentials(lab):
    return json.loads((lab.root / "state" / "credentials" / f"agent-{LEAD}.json").read_text())


def whoami(lab, credential, fail=False):
    env = dict(lab.env, AGENT_CHANNEL_ID=LEAD, AGENT_CHANNEL_TOKEN=credential["token"])
    result = subprocess.run([BINS / "agent-channel", "call", '{"op":"whoami"}'], env=env,
                            cwd=lab.home, timeout=10, stdin=subprocess.DEVNULL, capture_output=True)
    assert bool(result.returncode) == fail
    return json.loads(result.stdout)


def prepare(lab, before):
    hold, release = threading.Event(), threading.Event()
    cards = {}
    current = None

    def respond(api, request, identity):
        assert "meeting" in str(identity)
        m = get(lab, cards[current])
        active = m["active"]
        assert len(active) == 1 and active[0]["owner"] == api.owner
        if current == "half" and active[0]["stage"] == "ready" and not release.is_set():
            hold.set()
            assert release.wait(50)
        return automatic_reply(m, active[0]["stage"], api.owner)

    for api in lab.apis.values():
        api.workflow = respond
    with lab.serve() as process:
        board = lab.board()
        assert board["seats"] == before["seats"]
        assert board["preferences"][LEAD]["pi"]["model"] == "fixture/explicit"
        assert board["preferences"][DEV]["pi"]["model"] is None
        secret = credentials(lab)
        assert whoami(lab, secret)["agent_id"] == LEAD
        for agent in (LEAD, DEV):
            path = lab.root / "state" / "credentials" / f"agent-{agent}.json"
            env = dict(lab.env, AGENT_CHANNEL_ID=agent, AGENT_CHANNEL_TOKEN=json.loads(path.read_text())["token"])
            req = dict(op="memory_add", tier="l1", title="handover", content="fixture", request_id=nonce())
            assert lab.cli("agent-channel", "call", json.dumps(req), env=env)["ok"]
        for key in lab.apis:
            lab.profile(key)
        lab.batch([change(LEAD, "review"), change(DEV, "daily")])
        token = lab.pair("old", "meeting_decide")
        current = "waiting"
        cards[current] = open_meeting(lab, current)
        lab.write(action="release", id=cards[current]["goal"])
        waiting = lab.until(lambda: get(lab, cards[current]), lambda m: m["phase"] == "WAITING_USER")
        lab.write(action="automatic", on=False)
        current = "half"
        cards[current] = open_meeting(lab, current)
        try:
            lab.write(action="release", id=cards[current]["goal"])
            lab.write(action="automatic", on=True)
            m = lab.until(lambda: get(lab, cards[current]), lambda c: hold.is_set())
            lab.write(action="automatic", on=False)
            owner, run = m["active"][0]["owner"], m["active"][0]["run"]
            lab.apis["replace"].owner = owner
            plan, batch, receipt = lab.batch([change(owner, "replace")])
            assert plan["effects"][0]["after_run"] == run and lab.board()["pending_after"][owner] == run
            # One extra meeting is bound to a Manager appointment which
            # must be invalidated on activation, even with no live run.
            lab.spawn(MGR)
            lab.service("manager", "manager")
            lab.api("director", action="appoint", agent=MGR, projects=["a"], level=1, epoch=0,
                    expires_ms=4102444800000)
            cards["delegated"] = open_meeting(lab, "delegated")
            assert cards["delegated"]["manager"]["agent"] == MGR
            with ThreadPoolExecutor(max_workers=1) as pool:
                drain = pool.submit(doctor, lab, "--pause")
                try:
                    marker = lab.root / "state" / ".mpa-maintenance"
                    deadline = time.monotonic() + 10
                    while not marker.exists():
                        assert not drain.done() and time.monotonic() < deadline
                        time.sleep(.01)
                finally:
                    release.set()
                pause = drain.result()["maintenance"]
        finally:
            release.set()
        assert process.wait(20) == 0 and pause["phase"] == "paused"
        path = lab.root / "state" / "mailbox.sqlite3"
        with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
            row = db.execute("SELECT json_extract(result,'$.action'), json_extract(receipt,'$.state') "
                             "FROM work_runs w JOIN meeting_runs m ON m.run=w.id "
                             "WHERE w.id=? AND w.ended_ms IS NOT NULL", (run,)).fetchone()
            assert row == ("ready", "recorded"), row
        print("drained pending batch", owner, run[:8], "ready 1/2, waiting + delegated meetings, paused")
    return dict(token=token, secret=secret, waiting=waiting, half=m, delegated=cards["delegated"],
                batch=batch, receipt=receipt, owner=owner, pause=pause)


def transfer(lab, context):
    bundle, moved = lab.home / "bundle", lab.home / "moved"
    backup = doctor(lab, "--backup", bundle)
    digest = backup["sha256"]
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest) == backup
    secrets = [api.secret for api in lab.apis.values()] + [context["secret"]["token"], context["token"]]
    for file in bundle.rglob("*"):
        if file.is_file():
            raw = file.read_bytes()
            assert all(secret.encode() not in raw for secret in secrets)
    restore = ["--restore", bundle, "--into", moved, "--digest", digest]
    with subprocess.Popen([BINS / "mpa", "doctor", *restore], cwd=lab.home, env=lab.env,
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.PIPE) as worker:
        try:
            end = time.monotonic() + 30
            journal = moved / "restore.json"
            while not journal.exists() or not json.loads(journal.read_text())["steps"]:
                assert worker.poll() is None and time.monotonic() < end
                time.sleep(.001)
        finally:
            if worker.poll() is None:
                worker.kill()
                worker.wait(timeout=5)
    stopped = doctor(lab, "--restore-status", moved)
    assert stopped["phase"] == "migrating" and not (moved / "copy").exists()
    report = doctor(lab, *restore)
    done = len(stopped["steps"])
    assert 0 < done < len(report["steps"]) and stopped["steps"] == report["steps"][:done]
    assert report["id"] == stopped["id"] and report["phase"] == "isolated"
    assert report == doctor(lab, *restore)
    receipt = doctor(lab, "--retire", bundle, "--digest", digest, "--to", report["recipient"])
    lab.invoke("mpa", "doctor", "--resume", context["pause"]["id"], fail=True)
    lab.invoke("agent-channel", "serve", fail=True, timeout=10)
    assert doctor(lab, "--storage")["maintenance"]["phase"] == "retired"
    active = doctor(lab, "--activate", moved, "--from", bundle, "--digest", digest,
                    "--proof", receipt["proof"])
    assert active["phase"] == "active"
    lab.roots(moved / "copy")
    assert not (lab.root / "state" / "model-sources").exists()
    print("restore interrupted after", done, "of", len(report["steps"]),
          "databases, resumed same session, source retired, target active")


def resume(lab, context):
    with lab.serve():
        board = lab.board()
        assert board["instance"] == context["waiting"]["instance"]
        assert not board.get("pending_after") and not board.get("pending_runtimes")
        assert board["seats"][context["owner"]]["profile_id"] == "replace"
        assert board["runtime_errors"] == {a: "model_source_unavailable" for a in (LEAD, DEV)}
        assert lab.work(**context["batch"]) == context["receipt"]
        assert whoami(lab, context["secret"], fail=True)["error"] == "unauthorized"
        assert whoami(lab, credentials(lab))["agent_id"] == LEAD
        waiting, half, former = (get(lab, context[k]) for k in ("waiting", "half", "delegated"))
        assert waiting["phase"] == "WAITING_USER" and waiting["question"] == context["waiting"]["question"]
        assert not half["active"] and half["ready"] == 1 and half["opinions"] == 0, (
            {k: half[k] for k in ("phase", "ready", "opinions", "active", "failures", "stopped")},
            [(row.get("kind"), row.get("agent")) for row in events(lab, half)])
        # Activation invalidates the appointment and removes all private
        # sources. Keep the hold until the new user can open a runnable roster.
        assert former["phase"] == "CANCELLED" and former["cancelled_for"] == "appointment_changed"
        assert not former["redirect"] and former["next"] == "reopen_or_resolve"

        def held_by():
            return next(o["meeting_waits"] for o in lab.board()["orders"] if o["id"] == former["goal"])

        reopen = dict(action="meeting.reopen", meeting_id=former["meeting_id"],
                      meeting_revision=former["revision"], expected_instance=former["instance"])
        blocked = lab.request("projects/a/work", dict(reopen, request_id=nonce()), code=409)
        assert blocked["error"] == "meeting_participant_unavailable"
        assert not get(lab, former)["redirect"] and held_by() == [former["meeting_id"]]
        decision = dict(action="meeting.decide", choice="A", **question_args(waiting))
        lab.request("conversation", decision, token=context["token"], code=401)
        assert not get(lab, waiting)["question"]["decision"]
        print("same Agent IDs and meetings, old agent + device refused, two blocked seats, manager revoked")
        for key in lab.apis:
            previous = lab.refs[key]
            lab.refs[key] = lab.import_login(key)
            assert previous["source_id"] != lab.refs[key]["source_id"]
            lab.profile(key, 1)
        assert lab.board()["runtime_errors"] == board["runtime_errors"]
        lab.batch([dict(agent=a, profile_id=s["profile_id"], revision=2)
                   for a, s in board["seats"].items()])
        assert not lab.board().get("runtime_errors")
        assert not lab.api("models", action="service.list")["seats"]["manager"]
        lab.service("manager", "manager", revision=2)
        request = dict(reopen, request_id=nonce())
        new = lab.work(**request)
        assert lab.work(**request) == new
        assert not new["manager"] and new["previous"] == former["meeting_id"]
        assert get(lab, former)["redirect"] == new["meeting_id"] and held_by() == [new["meeting_id"]]
        assert new["participants"] == 2 and not get(lab, new)["manager"]
        print("Reopened once after rebind, original hold transferred, former Manager not reappointed")
        cards = (waiting, half, new)

        submissions = []

        def respond(api, request, identity):
            if "meeting" not in str(identity):
                assert api.owner == LEAD and not submissions
                submissions.append(waiting["goal"])
                return dict(action="submit", evidence="Lock rule checked against the preserved decision")
            for card in cards:
                m = get(lab, card)
                if m["active"]:
                    active = m["active"]
                    assert len(active) == 1 and active[0]["owner"] == api.owner
                    return automatic_reply(m, active[0]["stage"], api.owner)
            raise AssertionError("no active meeting")

        for api in lab.apis.values():
            api.workflow = respond
        token = lab.pair("new", "meeting_decide")
        reply = lab.request("conversation", decision, token=token)
        assert reply == lab.request("conversation", decision, token=token)
        lab.write(action="release", id=new["goal"])
        lab.write(action="automatic", on=True)
        for original, phase in zip(cards, ["CLOSED", "WAITING_USER", "WAITING_USER"]):
            final = lab.until(lambda: get(lab, original), lambda m: m["phase"] == phase)
            assert final["ready"] == final["opinions"] == 2 and not final["active"]
            kinds = [row["kind"] for row in events(lab, final)]
            assert kinds.count("ready") == kinds.count("opinion") == 2 and "failed" not in kinds
            assert kinds.count("invitation") == 1
            assert kinds.count("decision") == kinds.count("archived") == int(phase == "CLOSED")
            print(final["meeting_id"][:11], phase, "ready/opinions 2, invitation 1, decisions",
                  kinds.count("decision"))
        lab.until(lab.board, lambda b: any(o["id"] == waiting["goal"] and o["state"] == "SUBMITTED"
                                          for o in b["orders"]))
        assert submissions == [waiting["goal"]]
        lab.write(action="automatic", on=False)
        print("private sources rebound to revision 2, same receipt", reply["message_id"],
              "no duplicate turns or old authorizations")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    parser.add_argument("--legacy-writer", type=int, choices=(25, 54, 55), default=25)
    args = parser.parse_args()
    with contextlib.ExitStack() as resources:
        home = Path(resources.enter_context(tempfile.TemporaryDirectory(prefix="d2-")))
        lab = Lab(home)
        before = upgrade(lab, args.legacy_bin_dir.resolve(), args.legacy_writer)
        for key, agent, kind in [("review", LEAD, "codex"), ("daily", DEV, "pi"),
                                 ("manager", MGR, "pi"), ("replace", DEV, "dsh")]:
            lab.account(resources, key, agent, kind)
        context = prepare(lab, before)
        transfer(lab, context)
        resume(lab, context)
