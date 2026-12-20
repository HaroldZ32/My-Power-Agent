"""Exercise a genuine v0.2.0 upgrade, model settings and old-client readback.

All IDs and repositories live in a disposable directory. No model is launched.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


def exercise(root, old, new):
    state = root / "state"
    env = dict(PATH=os.environ["PATH"], HOME=str(root), GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=os.devnull, AGENT_CHANNEL_STATE_DIR=str(state),
               AGENT_MEMORY_DIR=str(root / "memory"), MPA_DATA_DIR=str(root / "data"),
               MPA_HOST_MODE="off", MPA_PI_BIN=shutil.which("true"),
               MPA_DSH_BIN=shutil.which("true"), MPA_CODEX_BIN=str(root / "missing"))

    def call(*cmd, fail=False):
        process = subprocess.run(cmd, cwd=root, env=env, timeout=20, stdin=subprocess.DEVNULL,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if (process.returncode != 0) != fail:
            raise RuntimeError(f"unexpected status {process.returncode} for {Path(cmd[0]).name} "
                               f"{process.stderr.decode()[:350]}")
        return process.stdout

    @contextlib.contextmanager
    def serve(bins):
        with subprocess.Popen([bins / "agent-channel", "serve"], cwd=root, env=env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.PIPE) as daemon:
            try:
                deadline = time.monotonic() + 10
                while True:
                    assert daemon.poll() is None and time.monotonic() < deadline
                    if daemon.stderr.readline().startswith(b"Listening on"):
                        break
                yield
            finally:
                daemon.terminate()
                daemon.wait(10)

    def work(bins, fail=False, **req):
        out = call(bins / "mpa_project", "--no-auto-launch", "--json", "work", "--name",
                   "login", json.dumps(req), fail=fail)
        if not fail:
            return json.loads(out)

    def write(**req):
        version = work(old, action="list")["version"]
        return work(old, version=version, request_id=f"setup-{version}", **req)

    def models(fail=False, **req):
        out = call(new / "mpa", "models", json.dumps(req), fail=fail)
        if not fail:
            return json.loads(out)

    call("git", "init", "-q", "-b", "develop", "repo")
    call("git", "-C", "repo", "-c", "user.name=Fixture", "-c",
         "user.email=f@example.invalid", "commit", "-qm", "sample", "--allow-empty")
    with serve(old):
        call(old / "mpa_project", "--no-auto-launch", "--json", "new", "--name", "login",
             "--location", root / "repo")
        write(action="enable")
        for agent, model in [("751", "example/explicit"), ("752", None)]:
            call(old / "mpa_agent", "--no-auto-launch", "spawn", "--name", f"Seat{agent}",
                 "--id", agent)
            write(action="join", agent=agent, harness="pi", model=model)
        write(action="leader", agent="751")
        before = work(old, action="list")
        models(action="list", fail=True)
        assert work(old, action="list") == before

    def offline(bins, action="storage-check"):
        return json.loads(call(bins / "agent-channel", action))

    assert offline(old)["writable"]
    assert offline(new)["databases"][0]["min_writer"] == 25
    preserved = root / "legacy-state"
    shutil.copytree(state, preserved, ignore=shutil.ignore_patterns("*.sock"))
    offline(new, "storage-migrate")
    migrated = offline(new, "storage-migrate")
    assert migrated["databases"][0]["min_writer"] >= 26
    assert not offline(old)["writable"]
    call(old / "agent-channel", "storage-migrate", fail=True)
    print("v0.2.0 upgrade and repeat migration passed, legacy writer refused")
    with serve(new):
        board = work(new, action="list")
        assert board["seats"] == before["seats"] == work(old, action="list")["seats"]
        assert models(action="list")["profiles"] == []
        assert board["preferences"]["751"]["pi"]["model"] == "example/explicit"
        assert board["preferences"]["752"]["pi"]["model"] is None
        create = dict(action="create", version=0, profile_id="fast", name="Fast",
                      harness="dsh", model="example/test", request_id="new")
        receipt = models(**create)
        assert receipt == models(**create)
        models(**{**create, "name": "Other"}, fail=True)
        preview = dict(action="runtime.preview", version=board["version"],
                       expected_instance=board["instance"],
                       changes=[dict(agent=a, profile_id="fast", revision=1)
                                for a in ("751", "752")])
        work(new, fail=True, **{**preview, "changes": [preview["changes"][0],
             dict(agent="752", harness="codex", model=None)]})
        assert work(new, action="list") == board
        effects = work(new, **preview)
        assert len(effects["effects"]) == 2
        commit = {**preview, "action": "runtime.batch", "request_id": "batch",
                  "preview": effects["preview"]}
        applied = work(new, **commit)
        assert applied == work(new, **commit)
        assert applied["version"] == board["version"] + 1
    with serve(new):
        assert work(new, **commit) == applied
        board = work(new, action="list")
        assert board["seats"]["751"]["model"] == "example/test"
        restore = {**preview, "version": board["version"],
                   "changes": [dict(agent=a, harness="pi") for a in ("751", "752")]}
        effects = work(new, **restore)
        work(new, **{**restore, "action": "runtime.batch", "request_id": "back",
                     "preview": effects["preview"]})
        assert work(new, action="list")["seats"] == before["seats"]
    env["AGENT_CHANNEL_STATE_DIR"] = str(preserved)
    assert offline(old)["writable"]
    with serve(old):
        assert work(old, action="list")["seats"] == before["seats"]
        write(action="runtime.set", expected_instance=before["instance"], agent="752",
              harness="pi", model="example/old")
        assert work(old, action="list")["seats"]["752"]["model"] == "example/old"
    env["AGENT_CHANNEL_STATE_DIR"] = str(state)
    with serve(new):
        assert work(new, action="list")["seats"] == before["seats"]
    print("two seats, absent host, atomic change, daemon restart, preferences and compatible copy passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--legacy-bin-dir", required=True, type=Path)
    parser.add_argument("--bin-dir", default=Path("target/release"), type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        exercise(Path(temp), args.legacy_bin_dir.resolve(), args.bin_dir.resolve())
