"""V25 and W29: create old mailboxes through real daemons, upgrade and roll back.

Each --writer argument points to a directory containing agent-channel and mpa.
Only public, non-conversational operations create business records. SQLite
connections are read-only and are opened only after the daemon has stopped.
"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import resource
import secrets
import select
import signal
import subprocess
import tempfile
import time

from roadmap_lab import Lab, nonce
from writer_checks import CURRENT_WRITER, check_counts, check_mailbox, check_report, digest, read, writer


class Rehearsal(Lab):
    def __init__(self, home):
        super().__init__(home)
        self.roots(home / "source")
        self.root.mkdir()
        self.env.pop("MPA_PI_HOST_SCRIPT")
        self.env.update(PATH=os.defpath, MPA_HOST_MODE="off", MPA_PERSONAL_CHAT="off", MPA_CHAT_TOOLS="off",
                        MPA_CHAT_PLANS="off", MPA_NATIVE_REQUESTS="off", TMPDIR=str(home),
                        XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"),
                        XDG_DATA_HOME=str(home / "xdg"))

    @property
    def mailbox(self):
        return self.root / "state/mailbox.sqlite3"

    def environment(self, binary):
        return dict(self.env, AGENT_CHANNEL_BIN=str(binary))

    def storage(self, binary, action="storage-check", *, rejection=None):
        process = subprocess.run([binary, "--state-dir", self.root / "state", action],
                                 cwd=self.home, env=self.environment(binary),
                                 stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        if rejection:
            assert process.returncode > 0 and rejection in process.stderr, (action, process.stderr[:180])
            return None
        assert process.returncode == 0, (action, process.stderr[:180])
        return json.loads(process.stdout)

    def doctor(self, bins, *args):
        return self.cli("mpa", "doctor", *args, bins=bins, timeout=20,
                        env=self.environment(bins / "agent-channel"))

    @contextmanager
    def daemon(self, binary):
        with subprocess.Popen([binary, "serve"], cwd=self.home, env=self.environment(binary),
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.PIPE) as daemon:
            try:
                assert select.select([daemon.stderr], [], [], 12)[0], "startup timeout"
                line = daemon.stderr.readline()
                assert line.startswith(b"Listening on"), line[:200]
                yield daemon
            finally:
                if daemon.poll() is None:
                    daemon.terminate()
                try:
                    daemon.communicate(timeout=10)
                except subprocess.TimeoutExpired:
                    daemon.kill()
                    daemon.wait(5)
                    raise

    def sample(self, version):
        agent = str(secrets.randbelow(10**12) + 100000)
        self.request("orchestrator/agents/spawn", dict(id=agent, name=nonce()), code=201)
        projects = ("a", "paused", "stopped", "automatic")
        for project in projects:
            self.new_project(project)
            self.write(project, action="join", agent=agent, harness="pi")
            self.write(project, action="leader", agent=agent)
        self.api("secretary", action="subscribe", project="a", request_id=nonce(),
                 kind="blocked", enabled=True)
        spec = dict(action="create", outcome=nonce(), scope=nonce(), acceptance=nonce())
        orders = {}
        for label, flags in [("one", {}), ("two", {}), ("held", dict(hold=True)),
                             ("manual", dict(approval=True)), ("draft", dict(draft=True)),
                             ("cancelled", {}), ("limited", dict(hold=True))]:
            orders[label] = self.write(**spec, **flags)["id"]
        self.write(action="cancel", id=orders["cancelled"])
        self.write("paused", **spec)
        self.api("projects/paused/pause")
        self.write("stopped", action="automatic", on=False)
        self.write("stopped", **spec)
        self.write("automatic", action="automatic", on=True)
        self.write("automatic", **spec, hold=True)
        grant = None
        if version < 57:
            cfg = dict(expected_instance=self.board()["instance"], goal=orders["limited"],
                       max_calls=3, children="none", meetings=False,
                       deadline_ms=int(time.time() * 1000) + 3600000)
            view = self.work(action="grant.preview", **cfg)
            grant = dict(action="grant.apply", request_id=nonce(), review_id=view["review_id"], **cfg)
            assert self.work(**grant)["state"] == "active"
            page = self.api("secretary", action="personal.list")
            self.api("secretary", action="personal.budget", request_id=nonce(), turns=0,
                     to=page["peer"]["address"], expected=page["budget"])
            assert self.api("secretary", action="personal.list")["budget"]["remaining"] == 0
        boards = {name: self.board(name) for name in projects}
        assert boards["paused"]["status"] == "paused"
        assert [p for p, b in boards.items() if b["automatic"]] == ["automatic"]
        assert len(boards["a"]["orders"]) == len(orders)
        assert all(not o.get("run") for b in boards.values() for o in b["orders"])
        a = boards["a"]["orders"]
        assert a[0]["id"] != a[1]["id"] and a[0]["outcome"] == a[1]["outcome"]
        states = ["READY", "READY", "LOCKED", "LOCKED", "DRAFT", "CANCELLED", "LOCKED"]
        assert [o["state"] for o in a] == states
        return boards, orders, grant


def logical_board(board):
    fields = ("id", "parent", "owner", "state", "hold", "approval", "version",
              "outcome", "scope", "acceptance", "depends_on", "run")
    records = []
    for row in board["orders"]:
        # API-only LOCKED projects a READY row with independent blockers.
        if row["state"] == "LOCKED":
            assert row["blockers"]
            row = dict(row, state="READY")
        records.append(tuple(row.get(k) for k in fields))
    return board["automatic"], records


def notices(db):
    # The cursor may already have advanced. Each blocked item must exist
    # exactly once across enqueued and delivered notifications.
    return sorted(key for (key,) in db.execute("""
        SELECT json_extract(body,'$.order_id') FROM secretary_events WHERE kind='blocked'
        UNION ALL
        SELECT json_extract(body,'$.order_id') FROM secretary_messages WHERE kind='blocked'"""))


def verify_records(path, boards):
    with read(path) as db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert db.execute("PRAGMA foreign_key_check").fetchall() == []
        assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (0,)
        assert db.execute("SELECT count(*) FROM secretary_subscriptions WHERE kind='blocked' AND enabled").fetchone() == (1,)
        assert notices(db) == sorted(o["id"] for o in boards["a"]["orders"] if o["hold"] or o["approval"])
        for project, expected in boards.items():
            saved, uid, status = db.execute("""
                SELECT b.body,i.uid,p.status FROM work_boards b
                JOIN project_instances i ON i.project=b.project
                JOIN projects p ON p.name=b.project WHERE b.project=?""", [project]).fetchone()
            assert uid == expected["instance"] and status == expected["status"], project
            assert logical_board(json.loads(saved)) == logical_board(expected), project


def schema(path):
    with read(path) as db:
        return {name: (kind, table, sql) for name, kind, table, sql in
                db.execute("SELECT name,type,tbl_name,sql FROM sqlite_schema")}


def same_schema(path, fresh):
    upgraded = schema(path)
    diff = sorted(name for name in set(upgraded) | set(fresh) if upgraded.get(name) != fresh.get(name))
    assert not diff, diff


def refused(lab, binary):
    version = writer(lab.mailbox)
    before = digest(lab.mailbox)
    report = lab.storage(binary)
    check_report(report, version)
    assert report["writable"] is False and digest(lab.mailbox) == before
    reason = b"experimental mailbox writer 58" if version == 58 else b"newer writer required"
    for action in ("storage-migrate", "serve"):
        lab.storage(binary, action, rejection=b"unsupported_storage_format: " + reason)
        assert digest(lab.mailbox) == before, action


def interrupt_57(lab, binary, boards):
    # Limit only this single-use migration process. The idle reader keeps
    # the shared-memory index allocated. The limit cuts through the second
    # WAL frame before commit.
    limit = 8192

    def interrupt_wal():
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
        resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))

    wal = lab.mailbox.with_name("mailbox.sqlite3-wal")
    with read(lab.mailbox) as db:
        assert db.execute("PRAGMA page_size").fetchone() == (4096,)
        assert db.execute("PRAGMA journal_mode").fetchone() == ("wal",)
        assert wal.stat().st_size == 0
        process = subprocess.run([binary, "--state-dir", lab.root / "state", "storage-migrate"],
                                 env=lab.environment(binary), cwd=lab.home, preexec_fn=interrupt_wal,
                                 stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        assert process.returncode == -signal.SIGXFSZ, process.returncode
        assert wal.stat().st_size == limit
        # A non-commit first frame followed by an interrupted second frame.
        with wal.open("rb") as f:
            f.seek(32 + 4)
            assert f.read(4) == bytes(4)
    assert writer(lab.mailbox) == 57 and "dispatch_call_items" not in schema(lab.mailbox)
    verify_records(lab.mailbox, boards)


def snapshots(path, boards):
    """Each sample project has exactly one imported baseline and no promotion."""
    with read(path) as db:
        rows = db.execute("""
            SELECT s.uid,s.id,s.root FROM snapshots s
            JOIN snapshot_operations o USING(uid,id)
            JOIN snapshot_projects p ON p.uid=s.uid AND p.baseline=s.id AND p.head=s.id
            JOIN snapshot_imports i ON i.uid=s.uid AND i.id=s.id
            WHERE o.state='available' AND i.state='created'""").fetchall()
    assert len(rows) == len(boards)
    assert {uid for uid, _, _ in rows} == {b["instance"] for b in boards.values()}
    return {uid: {key: root} for uid, key, root in rows}


def backup(lab, bins, bundle, version, expected):
    saved = lab.doctor(bins, "--backup", bundle)
    checksum = saved["sha256"]
    verified = lab.doctor(bins, "--verify-backup", bundle, "--digest", checksum)
    assert verified["verified"] is True and verified["sha256"] == checksum
    assert verified["snapshots"] == expected
    check_report(verified["source"], version)
    check_counts(version, verified["source"]["counts"], verified["records"]["mailbox.sqlite3"])
    return checksum


def isolated(lab, bins, bundle, checksum, dest, version, expected):
    args = ("--restore", bundle, "--into", dest, "--digest", checksum)
    result = lab.doctor(bins, *args)
    assert result["phase"] == "isolated" and lab.doctor(bins, *args) == result
    assert result["digest"] == checksum
    audit = result["audit"]
    assert audit["writable"] is False and audit["checked_snapshots"] == expected
    check_counts(version, audit["counts"], audit["records"]["mailbox.sqlite3"])
    path = dest / "copy/state/mailbox.sqlite3"
    check_mailbox(path, version)
    prior = lab.root
    try:
        lab.roots(dest / "copy")
        binary = bins / "agent-channel"
        before = digest(path)
        status = lab.storage(binary)
        check_report(status, version)
        assert status["writable"] is False and status["maintenance"]["phase"] == "isolated"
        assert status["maintenance"]["id"] == result["id"] and digest(path) == before
        for action in ("storage-migrate", "serve", "admin-serve"):
            lab.storage(binary, action, rejection=b"maintenance_active")
            assert digest(path) == before, action
    finally:
        lab.roots(prior)
    return path


def restore(lab, bins, bundle, checksum, dest, version, boards, expected):
    path = isolated(lab, bins, bundle, checksum, dest, version, expected)
    verify_records(path, boards)
    assert snapshots(path, boards) == expected
    return path


def inventory(report, boards, orders, limited):
    data = {item["project"]: item for item in report["dispatch_inventory"]}
    assert set(data) == set(boards)
    for name, board in boards.items():
        item = data[name]
        assert item["instance"] == board["instance"]
        ids = [row["id"] for group in ("held", "closed", "continue", "reconcile")
               for row in item[group]]
        assert sorted(ids) == sorted(o["id"] for o in board["orders"])
        assert not item["continue"]
    assert data["stopped"]["project_stopped"]
    assert data["paused"]["status"] == "paused"
    assert data["automatic"]["held"][0]["reason"] == "manual"
    assert not data["automatic"]["project_stopped"]
    primary = data["a"]
    assert [o["id"] for o in primary["closed"]] == [orders["cancelled"]]
    held = {o["id"]: o["reason"] for o in primary["held"]}
    for key in ("one", "two"):
        assert held[orders[key]] == ("previous_queue" if limited else "current_dispatch")
    assert held[orders["held"]] == "manual" and held[orders["manual"]] == "approval"
    assert held[orders["draft"]] == "draft"
    if limited:
        assert primary["retired"]["finite_goal_permissions"] == [orders["limited"]]
        assert [o["id"] for o in primary["reconcile"]] == [orders["limited"]]
    return data


def verify_inventory(lab, candidate, path, boards, expected_snapshots):
    """Inspect the original instance/order pairs, including pre-dispatch boards."""
    prior = lab.root
    before = digest(path)
    try:
        lab.roots(path.parent.parent)
        assert lab.mailbox == path
        report = lab.doctor(candidate, "--assignments")
        assert report == lab.doctor(candidate, "--assignments")
    finally:
        lab.roots(prior)
    assert digest(path) == before
    imports = report["snapshots"]
    assert len(imports) == len(expected_snapshots)
    assert all(row["matched"] and row["state"] == "created" for row in imports)
    assert {(r["uid"], r["operation"]) for r in imports} == {
        (uid, key) for uid, group in expected_snapshots.items() for key in group}
    expected = {(b["instance"], order["id"]) for b in boards.values() for order in b["orders"]}
    actual = [(order["uid"], order["order_id"]) for order in report["orders"]]
    assert len(actual) == len(expected) and set(actual) == expected
    # This fixture uses direct board controls, never a dispatch source. A
    # backfill may add order_dispatch rows but cannot infer any delegation.
    exceptions = [(r["uid"], r["order_id"]) for r in report["without_operation"]
                  if r["entry"] == "root" and r["disposition"]["status"] == "unlinked"]
    assert len(exceptions) == len(expected) and set(exceptions) == expected
    assert not report["assignments"] and not report["attempts"] and not report["runs"]
    assert not any(row["disposition"]["reason"] == "issued_root" for row in report["decisions"])


def rehearse(version, old, candidate, experiment, fresh, target, audit):
    old_binary = old / "agent-channel"
    binary = candidate / "agent-channel"
    with tempfile.TemporaryDirectory(prefix="v25-") as tmp:
        lab = Rehearsal(Path(tmp))
        with lab.daemon(old_binary) as daemon:
            boards, orders, grant = lab.sample(version)
            pause = lab.doctor(old, "--pause")["maintenance"]
            assert daemon.wait(timeout=10) == 0 and pause["phase"] == "paused"
        check_mailbox(lab.mailbox, version)
        verify_records(lab.mailbox, boards)
        original_schema = schema(lab.mailbox)
        expected = snapshots(lab.mailbox, boards)
        bundle = lab.home / "backup"
        checksum = backup(lab, old, bundle, version, expected)
        before = digest(lab.mailbox)
        check = lab.storage(binary)
        check_report(check, version)
        assert check["writable"] is False and check["maintenance"]["phase"] == "paused"
        assert check["maintenance"]["id"] == pause["id"]
        inventory(check, boards, orders, grant)
        if audit:
            verify_inventory(lab, candidate, lab.mailbox, boards, expected)
        assert digest(lab.mailbox) == before
        assert lab.doctor(old, "--resume", pause["id"])["writable"]
        assert lab.storage(binary)["writable"]
        if version == 57:
            interrupt_57(lab, binary, boards)
        updated = lab.storage(binary, "storage-migrate")
        check_report(updated, target)
        check_mailbox(lab.mailbox, target)
        check_counts(target, updated["counts"])
        assert snapshots(lab.mailbox, boards) == expected
        inventory(updated, boards, orders, grant)
        if audit:
            verify_inventory(lab, candidate, lab.mailbox, boards, expected)
        verify_records(lab.mailbox, boards)
        same_schema(lab.mailbox, fresh)
        assert lab.storage(binary, "storage-migrate")["counts"] == updated["counts"]
        refused(lab, old_binary)
        if experiment:
            refused(lab, experiment)
        with lab.daemon(binary) as live:
            for project, original in boards.items():
                current = lab.board(project)
                assert current["instance"] == original["instance"]
                assert logical_board(current) == logical_board(original)
            if grant:
                assert lab.work(**grant)["state"] == "active"
            assert lab.board("stopped")["stopped"]
            indexed = {o["id"]: o for o in lab.board()["orders"]}
            for key in ("one", "two"):
                item = indexed[orders[key]]
                assert item["dispatch_intent"] == ("historical" if grant else "queued")
                assert item["dispatch_blocker"] == ("historical_hold" if grant else "queued")
            sub = lab.api("secretary", action="subscriptions", project="a")["subscriptions"]
            assert any(s["kind"] == "blocked" and s["enabled"] for s in sub)
            made = lab.write(action="create", outcome=nonce(), scope=nonce(), acceptance=nonce(), hold=True)
            updated_boards = {**boards, "a": lab.board()}
            view = updated_boards["a"]["orders"]
            assert len(view) == len(orders) + 1 and view[-1]["id"] == made["id"]
            assert all(not row.get("run") for row in view)
            assert lab.doctor(candidate, "--pause")["maintenance"]["phase"] == "paused"
            assert live.wait(timeout=10) == 0
        # Preserve the post-upgrade result before opening the old backup.
        current_copy = lab.home / "after"
        check_mailbox(lab.mailbox, target)
        assert snapshots(lab.mailbox, updated_boards) == expected
        sha = backup(lab, candidate, current_copy, target, expected)
        with read(lab.mailbox) as db:
            assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (0,)
            assert notices(db) == sorted([orders["held"], orders["manual"], orders["limited"], made["id"]])
            if grant:
                assert db.execute("SELECT turns FROM chat_budgets").fetchall() == [(0,)]
                assert db.execute("SELECT goal,json_extract(body, '$.remaining') FROM goal_grants").fetchall() == [
                    (orders["limited"], 3)
                ]
        before = digest(lab.mailbox)
        current = restore(lab, candidate, current_copy, sha, lab.home / "current", target, updated_boards, expected)
        same_schema(current, fresh)
        if audit:
            verify_inventory(lab, candidate, current, updated_boards, expected)
        rollback = restore(lab, old, bundle, checksum, lab.home / "rollback", version, boards, expected)
        same_schema(rollback, original_schema)
        path = restore(lab, candidate, bundle, checksum, lab.home / "forward", target, boards, expected)
        same_schema(path, fresh)
        if audit:
            verify_inventory(lab, candidate, path, boards, expected)
        assert digest(lab.mailbox) == before
        total = sum(len(v["orders"]) for v in boards.values())
        print(json.dumps(dict(writer=version, orders=total, projects=len(boards), snapshots=len(expected),
                              legacy_grant=bool(grant), upgrade=target, historical_runs=0,
                              inventory_checks=4 if audit else 0, interrupted=(version == 57),
                              rollback=version, isolated_restore=target, isolated_copies=3,
                              experimental_58_checked=bool(experiment),
                              restored_current_orders=total + 1)), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--writer", nargs=2, action="append", metavar=("VERSION", "BIN_DIR"), required=True)
    parser.add_argument("--candidate", type=Path, required=True, help="Candidate binary directory")
    parser.add_argument("--candidate-writer", type=int, choices=range(59, CURRENT_WRITER + 1),
                        default=CURRENT_WRITER)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--experimental", type=Path, help="Writer 58 agent-channel binary (full V25)")
    mode.add_argument("--released-only", action="store_true",
                      help="Run only the selected released writers. Excludes the V25 experimental 58 check.")
    parser.add_argument("--audit-assignments", action="store_true",
                        help="Check the candidate's offline inventory before and after migration and restores")
    args = parser.parse_args()
    if not __debug__:
        parser.error("run with Python assertions enabled")
    candidate = args.candidate.resolve(strict=True)
    experiment = args.experimental and args.experimental.resolve(strict=True)
    if experiment and (not experiment.is_file() or not os.access(experiment, os.X_OK)):
        parser.error("experimental must be an executable file")
    target = args.candidate_writer
    old = {int(version): Path(path).resolve(strict=True) for version, path in args.writer}
    if len(old) != len(args.writer) or not set(old) <= set(range(54, target)) - {58}:
        parser.error("supply each earlier released writer from 54 onward once at most, excluding experimental 58")
    for bins in [candidate, *old.values()]:
        for name in ("mpa", "agent-channel"):
            if not os.access(bins / name, os.X_OK):
                parser.error(f"missing {name} in {bins}")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="v25-") as tmp:
        lab = Rehearsal(Path(tmp))
        with lab.daemon(candidate / "agent-channel"):
            lab.api("secretary", action="status")
        check_mailbox(lab.mailbox, target)
        fresh = schema(lab.mailbox)
    if experiment:
        with tempfile.TemporaryDirectory(prefix="v25-") as tmp:
            lab = Rehearsal(Path(tmp))
            with lab.daemon(experiment):
                lab.api("secretary", action="status")
            assert writer(lab.mailbox) == 58
            refused(lab, candidate / "agent-channel")
            print(json.dumps(dict(writer=58, rejected_by=target)), flush=True)
    for version, bins in sorted(old.items()):
        rehearse(version, bins, candidate, experiment, fresh, target, args.audit_assignments)


if __name__ == "__main__":
    main()
