"""Exercise old and new binaries in a disposable HOME without using a model account."""
import argparse
from contextlib import closing, contextmanager
from hashlib import sha256
import json
import os
from pathlib import Path
import random
import sqlite3
import subprocess
import tempfile
import time


def files(root):
    return {
        path.relative_to(root).as_posix(): sha256(path.read_bytes()).digest()
        for path in root.rglob("*") if path.is_file()
    }


def size(root):
    return sum(p.stat().st_size for p in root.rglob("*") if p.is_file())


def exercise(root, old, new, earlier_writers, migrate_hub=False):
    state, memory, data, repo, worker = (
        root / name for name in ("state", "memory", "data", "repo", "worker")
    )
    # Use an allowlist so the subprocesses cannot inherit service endpoints,
    # credentials, Git configuration or data directories from the operator.
    env = {
        "PATH": os.environ["PATH"], "HOME": str(root),
        "AGENT_CHANNEL_STATE_DIR": str(state), "AGENT_MEMORY_DIR": str(memory),
        "MPA_DATA_DIR": str(data), "MPA_HOST_MODE": "off",
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
    }
    metrics = {}

    def run(exe, *args, at=root, fail=None, extra=None):
        out = subprocess.run(
            [exe, *args], cwd=at, env={**env, **(extra or {})}, timeout=60,
            capture_output=True, stdin=subprocess.DEVNULL,
        )
        if fail is not None:
            if not out.returncode or fail.encode() not in out.stderr:
                raise RuntimeError(f"{Path(exe).name} expected rejection {fail}")
            return None
        if out.returncode:
            raise RuntimeError(f"{Path(exe).name} failed with exit code {out.returncode}")
        return out.stdout

    def git(at, *args):
        return run(
            "git", "-c", "user.name=Fixture", "-c", "user.email=fixture@local",
            "-c", "commit.gpgsign=false", *args, at=at,
            extra={"GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
                   "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z"},
        )

    def project(*args, legacy=False, fail=None):
        exe = (old if legacy else new) / "mpa_project"
        result = run(exe, "--no-auto-launch", "--json", *args, fail=fail)
        return None if fail else json.loads(result)

    @contextmanager
    def serving(binary):
        with subprocess.Popen(
            [binary, "serve"], cwd=root, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        ) as process:
            try:
                deadline = time.monotonic() + 15
                while not (state / "admin.sock").is_socket():
                    if process.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("daemon did not start")
                    time.sleep(0.01)
                yield
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        raise

    repo.mkdir()
    git(repo, "init", "-qb", "develop")
    for i in range(256):
        (repo / f"small-{i}").write_text(f"line {i}\n")
    binary = random.Random(17).randbytes(8 * 1024 * 1024)
    (repo / "binary").write_bytes(binary)
    (repo / "tool").write_bytes(b"#!/bin/sh\nexit 0\n")
    (repo / "tool").chmod(0o755)
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "fixture")
    legacy_apply = ["apply", "--name", "demo", "--branch", "mpa/work"]
    target = "refs/heads/delivery/demo"
    prepare = [*legacy_apply, "--target-ref", target, "--request-id", "delivery-v1"]
    with serving(old / "agent-channel"):
        start = time.monotonic()
        project("new", "--name", "demo", "--location", repo, legacy=True)
        metrics["legacy_import_ms"] = round(1000 * (time.monotonic() - start))
        project("work", "--name", "demo", '{"action":"enable","version":0,"request_id":"start"}')
        run(new / "mpa_agent", "--no-auto-launch", "spawn", "--name", "Fixture", "--id", "801")
        credentials = json.loads((state / "credentials/agent-801.json").read_text())
        memory_result = run(
            old / "agent-channel", "call",
            '{"op":"memory_add","tier":"l1","title":"fixture","content":"sample","request_id":"m1"}',
            extra={"AGENT_CHANNEL_ID": "801", "AGENT_CHANNEL_TOKEN": credentials["token"]},
        )
        assert json.loads(memory_result)["ok"]
        git(root, "clone", data / "workspaces/demo/hub.git", worker)
        git(worker, "checkout", "-qb", "mpa/work")
        for i in (0, 73, 255):
            (worker / f"small-{i}").write_text("revised")
        git(worker, "commit", "-qam", "revision")
        git(worker, "push", "origin", "mpa/work")
        tip = git(worker, "rev-parse", "HEAD").decode().strip()
        git(repo, "checkout", "-qb", "unrelated")
        (repo / "small-13").write_text("staged")
        git(repo, "add", "small-13")
        (repo / "small-13").write_text("unstaged")
        (repo / ".git/FETCH_HEAD").write_text("untouched")
        before = files(repo)
        project(*legacy_apply, fail="git_apply_target_required")
        project(*prepare, fail="HTTP 404")
        project("new", "--name", "other", "--location", repo, "--snapshot",
                "--request-id", "no-fallback", fail="HTTP 404")
        assert files(repo) == before

    mailbox = state / "mailbox.sqlite3"
    with closing(sqlite3.connect(mailbox)) as db, db:
        db.execute(
            "INSERT INTO git_grants(id,project_name,scope,branch,operation,created_ms) "
            "VALUES('legacy','demo','once','mpa/work','merge_to_origin',1)"
        )

    def stored():
        return tuple(files(path) for path in (state, data, memory))

    saved = stored()
    for _ in range(2):
        run(new / "mpa", "install", "--harnesses", "none")
        assert stored() == saved
    installed = root / ".local/bin"
    current = installed / "agent-channel"
    report = json.loads(run(installed / "mpa", "doctor", "--storage"))
    assert report["writable"] and report["counts"]["projects"] == 1
    assert len(report["databases"]) == 3
    assert all(db["format"] == 0 for db in report["databases"])
    assert stored() == saved

    start = time.monotonic()
    versions = []
    for writer in [*earlier_writers, current, current]:
        report = json.loads(run(writer, "storage-migrate"))
        versions.append(report["databases"][0]["min_writer"])
    assert versions[-1] == versions[-2] >= 3 and versions == sorted(versions)
    metrics["writer_versions"] = versions
    metrics["upgrade_and_replay_ms"] = round(1000 * (time.monotonic() - start))
    saved = stored()
    for writer in earlier_writers:
        assert not json.loads(run(writer, "storage-check"))["writable"]
        run(writer, "storage-migrate", fail="newer writer required")
        assert stored() == saved
    run(new / "mpa_project", "list", fail="unknown option: --require-storage-format",
        extra={"AGENT_CHANNEL_BIN": str(old / "agent-channel")})
    assert not (state / "admin.sock").exists()
    assert files(repo) == before

    with serving(current):
        run(current, "storage-migrate", fail="storage_busy")
        run(current, "admin-serve", "--listen", "127.0.0.1:0", fail="storage_busy")
        project(*legacy_apply, legacy=True, fail="git_apply_target_required")
        plan = project(*prepare)
        assert plan["binding"]["source_commit"] == tip
        op = ["apply", "--name", "demo", "--operation-id", plan["operation_id"]]
        project(*op, "--execute", fail="git_grant_required")
        project(*op, "--approve", plan["digest"])
        assert files(repo) == before
        start = time.monotonic()
        result = project(*op, "--execute")
        metrics["delivery_ms"] = round(1000 * (time.monotonic() - start))
        assert result["state"] == "applied" and result["receipt"]["commit"] == tip
        after = files(repo)
        assert all(after.get(key) == value for key, value in before.items())
        added = after.keys() - before.keys()
        assert all(key.startswith(".git/objects/") or key in
                   {f".git/{target}", f".git/logs/{target}"} for key in added)
        metrics["added_object_bytes"] = sum(
            (repo / k).stat().st_size for k in added if k.startswith(".git/objects/")
        )
        assert metrics["added_object_bytes"] < len(binary)
        assert git(repo, "show", target + ":binary") == binary
        assert git(repo, "ls-tree", target, "tool").startswith(b"100755")
        assert git(repo, "symbolic-ref", "--short", "HEAD").strip() == b"unrelated"
        assert git(repo, "diff", "--name-only", "HEAD", target, "--").splitlines() == [
            b"small-0", b"small-255", b"small-73"
        ]

    start = time.monotonic()
    with serving(current):
        assert result == project(*op, "--execute")
        metrics["restart_and_replay_ms"] = round(1000 * (time.monotonic() - start))
        assert len(git(repo, "reflog", "show", target).splitlines()) == 1
        history = project("work", "--name", "demo", '{"action":"history"}')
        assert [e["response"] for e in history["events"]
                if e["request"]["action"] == "git.apply"] == [result["receipt"]]
        assert "801" in run(new / "mpa_agent", "--no-auto-launch", "list").decode()
    with closing(sqlite3.connect(mailbox)) as db:
        assert db.execute("SELECT used,revoked FROM git_grants WHERE id='legacy'").fetchone() == (0, 0)
    with closing(sqlite3.connect(memory / "agents/801/memory.sqlite3")) as db:
        assert db.execute("SELECT content FROM memories").fetchall() == [("sample",)]

    if migrate_hub:
        def snapshot(action, **fields):
            response = project("snapshots", json.dumps(dict(project="demo", action=action, **fields)))
            # "ok" belongs to the transport, including on receipt replay.
            assert response.pop("ok") is True
            return response

        hub = data / "workspaces/demo/hub.git"
        saved_origin, saved_hub = files(repo), files(hub)
        mapping = None
        for attempt in range(2):
            with serving(current):
                uid = snapshot("migration_status")["uid"]
                pause = snapshot("pause_migration", uid=uid, request_id=f"legacy-{attempt}")
                key = dict(uid=uid, id=pause["id"])
                preview = snapshot("preview_migration", **key)
                assert preview["digest"] and not preview["missing"]
                assert any(x["kind"] == "delivery" and x["commit"] == tip
                           for x in preview["references"])
                approved = dict(key, digest=preview["digest"])
                started = time.monotonic()
                prepared = snapshot("import_migration", **approved)
                metrics[f"import_{attempt}_ms"] = round(1000 * (time.monotonic() - started))
                if attempt:
                    assert mapping == prepared["mapping"]
                mapping = prepared["mapping"]
                assert len(mapping) == 2
                assert prepared == snapshot("import_migration", **approved)
                metrics[f"import_{attempt}_bytes"] = size(data / "snapshots")
                if not attempt:
                    snapshot("cancel_migration", **key)
        with serving(current):
            active = snapshot("activate_migration", **approved)
            assert active["uid"] == uid and active["head"] == mapping[preview["baseline"]]
            assert active == snapshot("activate_migration", **approved)
            assert result == project(*op, "--execute")
            assert not snapshot("preview_gc")["ids"]
            started = time.monotonic()
            view = Path(snapshot("restore", id=mapping[tip], request_id="original")["path"])
            metrics["restore_delivery_ms"] = round(1000 * (time.monotonic() - started))
            assert (view / "binary").read_bytes() == binary
            assert (view / "tool").stat().st_mode & 0o111
            assert not (view / ".git").exists()
            for i in range(256):
                expected = "revised" if i in (0, 73, 255) else f"line {i}\n"
                assert (view / f"small-{i}").read_text() == expected
        with serving(current):
            assert snapshot("migration_status")["activation"] == active
            plan_back = snapshot("preview_rollback", **key)
            back = snapshot("rollback_migration", digest=plan_back["digest"], **key)
            assert back["state"] == "rolled_back" and not back["automatic"]
            assert result == project(*op, "--execute")
            assert snapshot("verify", id=mapping[tip])["root"] == preview["roots"][tip]
        assert files(repo) == saved_origin and files(hub) == saved_hub
        metrics["migrated_snapshots"] = mapping

    # Only the disposable fixture is repacked, after preservation checks.
    objects = repo / ".git/objects"
    metrics["before_gc_bytes"] = size(objects)
    git(repo, "gc", "--quiet")
    metrics["after_gc_bytes"] = size(objects)
    git(repo, "fsck", "--connectivity-only", target)
    assert git(repo, "show", target + ":binary") == binary
    assert git(repo, "ls-tree", target, "tool").startswith(b"100755")
    metrics["binary_sha256"] = sha256(binary).hexdigest()
    metrics["operation_id"] = plan["operation_id"]
    metrics["receipt_commit"] = tip
    return metrics


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("This check requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path, required=True,
                        help="M16 agent-channel and mpa_project")
    parser.add_argument("--bin-dir", type=Path, default=Path("target/release"))
    parser.add_argument("--migrate-hub", action="store_true",
                        help="exercise two legacy imports, cutover, restart and rollback")
    parser.add_argument("--earlier-writer", type=Path, action="append", default=[],
                        help="optional preflight-capable agent-channel, in upgrade order")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa17-") as tmp:
        print(json.dumps(exercise(
            Path(tmp), args.legacy_bin_dir.resolve(), args.bin_dir.resolve(),
            [p.resolve() for p in args.earlier_writer], args.migrate_hub,
        ), indent=2))
