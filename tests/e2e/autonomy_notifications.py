"""V25. Compare a pending subscription across an upgrade and two cold starts."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import tempfile

from autonomy_legacy import LegacyLab
from matter_upgrade import migrate
from roadmap_lab import BINS, nonce
from workbench_upgrade import readonly, writer


def messages(lab):
    page = lab.api("secretary", action="messages", project="a")
    return [m for m in page["messages"] if m["kind"] == "blocked"]


def snapshot(lab, target, req):
    # Pin an actual commit between the old board update and the old watcher.
    # SQLite's online backup copies that entire read transaction. Never insert
    # a synthetic event, rewind a cursor or copy a live WAL file.
    source = lab.root / "state/mailbox.sqlite3"
    query = "SELECT seq FROM secretary_events WHERE kind='blocked'"
    with readonly(source) as db, ThreadPoolExecutor(max_workers=1) as pool:
        assert db.execute(query).fetchone() is None
        response = pool.submit(lab.work, **req)
        while True:
            finished = response.done()
            db.execute("BEGIN")
            pending = db.execute(query).fetchone()
            if pending:
                with closing(sqlite3.connect(target)) as dest:
                    db.backup(dest)
                break
            db.rollback()
            if finished:
                break
        return response.result()["id"], pending


def capture(lab, old, target):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.7.1"
    lab.roots(lab.home / "source")
    with lab.serve():
        lab.new_project("a")
        lab.spawn("8693")
        lab.write(action="join", agent="8693", harness="pi")
        lab.write(action="leader", agent="8693")
        uid = lab.board()["instance"]
        lab.api("secretary", action="access", project="a", enabled=True, instance=uid,
                version=lab.api("secretary", action="status")["version"])
        lab.api("secretary", action="subscribe", project="a", kind="blocked", enabled=True,
                timezone="UTC", minute=540, request_id=nonce())
        goal = dict(action="create", scope="Local inspection", acceptance="Review", hold=True)
        first = lab.write(outcome="Already seen", **goal)
        seen, = lab.until(lambda: messages(lab), lambda rows: len(rows) == 1, timeout=15)
        assert seen["body"]["order_id"] == first["id"]

        # If the watcher wins the race, read its receipt too. It becomes
        # another historical control. Require one genuinely pending event.
        # Stay within the old 50-message page, including the subscription.
        for number in range(2, 25):
            board = lab.board()
            req = dict(expected_instance=uid, version=board["version"], request_id=nonce(),
                       outcome=f"Held order {number}", **goal)
            order, pending = snapshot(lab, target, req)
            reference = lab.until(lambda: messages(lab), lambda rows: len(rows) == number, timeout=15)
            assert reference[-1]["body"]["order_id"] == order
            if pending:
                assert pending == (reference[-1]["body"]["event_id"],)
                return reference
        raise AssertionError("old watcher consumed all events before a snapshot was pinned")


def verify(box, reference, *, pending):
    visible = reference[:-1] if pending else reference
    event = visible[-1]["body"]["event_id"]
    uid = reference[0]["instance"]
    with readonly(box) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert db.execute("SELECT uid FROM project_instances WHERE project='a'").fetchone() == (uid,)
        assert db.execute("SELECT seq FROM secretary_cursor").fetchall() == [(event,)]
        subscriptions = db.execute("SELECT uid,kind,enabled,after_seq,notified_seq "
                                   "FROM secretary_subscriptions").fetchall()
        assert subscriptions == [(uid, "blocked", 1, 0, event)]
        rows = db.execute("SELECT seq,body FROM secretary_messages WHERE uid=? AND kind='blocked' "
                          "ORDER BY seq", (uid,)).fetchall()
        assert [(seq, json.loads(body)) for seq, body in rows] == [
            (m["message_id"], m["body"]) for m in visible]
        queued = db.execute("SELECT seq,uid,project,kind,body FROM secretary_events").fetchall()
        if pending:
            (seq, instance, project, kind, body), = queued
            last = reference[-1]["body"]
            assert (seq, instance, project, kind) == (last["event_id"], uid, "a", "blocked")
            assert seq > event and json.loads(body) == {
                k: v for k, v in last.items() if k not in ("event_id", "summary")}
        else:
            assert queued == []
        board, = db.execute("SELECT body FROM work_boards WHERE project='a'").fetchone()
        orders = json.loads(board)["orders"]
        assert [(o["id"], o["version"]) for o in orders] == [
            (r["body"]["order_id"], r["body"]["version"]) for r in reference]
        assert all(o["hold"] and not o.get("run") for o in orders)
        for table in ("work_runs", "personal_turns"):
            assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (0,)
        if db.execute("SELECT min_writer FROM mpa_format WHERE slot=1").fetchone() == (58,):
            assert db.execute("SELECT count(*) FROM dispatch_attempts").fetchone() == (0,)
            assert db.execute("SELECT count(*) FROM order_events WHERE kind GLOB 'root_*'").fetchone() == (0,)


def exercise(old):
    with tempfile.TemporaryDirectory(prefix="v25-alert-") as folder:
        lab = LegacyLab(Path(folder))
        target = lab.home / "pending.sqlite3"
        reference = capture(lab, old, target)
        # The old project is bound to this exact workspace. With the daemon
        # stopped, archive the delivered mailbox and all its sidecars first.
        box = lab.root / "state/mailbox.sqlite3"
        verify(box, reference, pending=False)
        for file in list(box.parent.glob("mailbox.sqlite3*")):
            file.rename(lab.home / file.name)
        target.rename(box)
        version = writer(box)
        assert version in (54, 55)
        verify(box, reference, pending=True)
        lab.select(BINS)
        migrate(lab, box, dict(writer=version, bins=old))
        assert writer(box) == 58
        verify(box, reference, pending=True)
        delivered = None
        for _ in range(2):
            with lab.serve():
                rows = lab.until(lambda: messages(lab), lambda result: len(result) >= len(reference),
                                 timeout=15)
                assert rows[:-1] == reference[:-1]
                for k in ("message_id", "instance", "project", "origin", "kind", "body"):
                    assert rows[-1][k] == reference[-1][k]
                if delivered is not None:
                    assert rows == delivered
                delivered = rows
            verify(box, reference, pending=False)
        print("V25 subscription", version, "→ 58.", len(reference) - 1, "historical,",
              "one pending, one delivered across two starts, no runs or dispatches. Cursor",
              reference[-2]["body"]["event_id"], "→", reference[-1]["body"]["event_id"], flush=True)
        return dict(roots=len(reference), runs=0, notifications=1, dispatches=0, intervals=[])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", required=True, type=Path)
    args = parser.parse_args()
    print("AUTONOMY " + json.dumps(exercise(args.legacy_bin_dir.resolve())))
