"""V28. Set up a disposable Home for an independent operator.

Requires an already logged-in Codex and an operator who may use the real
service. Uses the stock host adapter. Only synthetic projects are provisioned.
The observer never types in Home, answers a question, chooses a tool or
modifies a task. Use tmux to interact with the displayed socket. The separate
observer prompt accepts 'open', 'record', 'inspect' or 'finish' only.
"""
import argparse
import hashlib
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import secrets
import shutil
import sqlite3
import subprocess
import tempfile
import threading

from autonomy_matrix import revision
from roadmap_lab import Lab, REPO, nonce
from terminal_lab import Terminal

PROJECTS = {
    "Orchid": {
        "factory.py": 'def spawn(name):\n    return dict(name=name, harness="local", model="default")\n',
        "test_factory.py": '''import unittest
from factory import spawn


class FactoryTests(unittest.TestCase):
    def test_new(self):
        self.assertEqual(spawn("A"), dict(name="A", harness="local", model="default"))
''',
    },
    "Kestrel": {
        "units.py": "def days(hours):\n    return hours / 24\n",
        "test_units.py": '''import unittest
from units import days


class UnitTests(unittest.TestCase):
    def test_day(self):
        self.assertEqual(days(24), 1)
''',
    },
}


def configure(lab):
    source = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
    codex = shutil.which("codex")
    if not (codex and (source / "auth.json").is_file()):
        raise SystemExit("This exercise requires the normal, signed-in Codex CLI.")
    for key in ("MPA_HOST_MODE", "MPA_WORK_CONCURRENCY"):
        lab.env.pop(key, None)
    lab.env.update(MPA_CODEX_BIN=codex, MPA_CODEX_SOURCE_HOME=str(source.resolve()),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
    return subprocess.check_output([codex, "--version"], env=lab.env, cwd=lab.home,
                                   text=True, timeout=10).strip()


def provision(lab):
    def models(action, **fields):
        lab.api("models", action=action, request_id=nonce(), harness="codex",
                version=lab.api("models", action="list")["version"], profile_id="team", **fields)

    models("create", name="Team", model=None)
    models("default.set", revision=1)
    lab.service("secretary", "team")
    lab.service("manager", "team")
    seats = [str(i) for i in secrets.SystemRandom().sample(range(81000, 89999), 7)]
    for agent in seats:
        lab.spawn(agent)
    projects = {}
    for i, (label, files) in enumerate(PROJECTS.items()):
        project = label + "-" + secrets.token_hex(2)
        team = seats[i * 3:i * 3 + 3]
        lab.new_project(project, files)
        if not lab.board(project)["enabled"]:
            lab.write(project, action="enable")
        for agent in team:
            lab.write(project, action="join", agent=agent, harness="codex", profile_id="team", revision=1)
        lab.write(project, action="leader", agent=team[0])
        projects[project] = dict(team=team, sources=list(files))
    lab.api("director", action="appoint", epoch=0, agent=seats[-1], projects=list(projects), level=2)
    return dict(projects=projects, manager=seats[-1])


class Usage:
    """Count completed provider replies, without guessing network retries."""

    def __init__(self, home):
        self.home = home
        self.lock = threading.Lock()
        self.active = {}
        self.total = dict(sessions=0, usage_increases=0, incomplete_records=0)

    def _read(self, path, stream, previous):
        # A service removes its private directory on exit. Reading the open
        # descriptor to EOF once more then captures its last completed turn.
        ended = os.fstat(stream.fileno()).st_nlink == 0
        while line := stream.readline():
            if not line.endswith(b"\n") and not ended:
                stream.seek(-len(line), os.SEEK_CUR)
                break
            try:
                item = json.loads(line).get("payload") or {}
            except ValueError:
                self.total["incomplete_records"] += 1
                continue
            if item.get("type") == "token_count":
                usage = (item.get("info") or {}).get("total_token_usage") or {}
                total = usage.get("total_tokens", 0)
                if total > previous:
                    self.total["usage_increases"] += 1
                    previous = total
        if ended:
            self.active.pop(path)
            stream.close()
        else:
            self.active[path] = stream, previous

    def capture(self):
        with self.lock:
            # Search only host directories. Never traverse an assigned project.
            roots = ("state/service-hosts/*/*", "data/work-hosts/*/*", "data")
            for root in roots:
                for prefix in ("", "model-sources/*/*/"):
                    pattern = f"{root}/{prefix}runtime/codex/*/*/sessions/**/rollout-*.jsonl"
                    for path in self.home.glob(pattern):
                        if path in self.active or path.resolve() != path:
                            continue
                        try:
                            stream = path.open("rb")
                        except FileNotFoundError:
                            continue
                        self.active[path] = stream, 0
                        self.total["sessions"] += 1
            for path, (stream, previous) in list(self.active.items()):
                self._read(path, stream, previous)
            return dict(self.total)


@contextmanager
def observe(home):
    usage = Usage(home)
    stop = threading.Event()

    def follow():
        while not stop.wait(.1):
            usage.capture()

    with ThreadPoolExecutor(max_workers=1) as pool:
        observer = pool.submit(follow)
        try:
            yield usage
        finally:
            stop.set()
            try:
                observer.result()
            finally:
                for stream, _ in usage.active.values():
                    stream.close()


def observed_orders(db):
    # A single-order hold does not add a project pause or change the
    # original dispatch intent. A READY order may still be on hold.
    rows = db.execute("""SELECT project,o.value->>'id' AS id,o.value->>'parent' AS parent,
        o.value->>'owner' AS owner,o.value->>'version' AS version,
        coalesce(o.value->>'hold',0) AS hold,
        coalesce(o.value->>'planning',0) AS planning,
        o.value->>'state' AS state,o.value->>'snapshot_id' AS snapshot,
        o.value->>'commit' AS git_commit,
        o.value->>'$.integration.verification.passed' AS passed
        FROM work_boards b,json_each(b.body,'$.orders') o""")
    return [dict(row) for row in rows]


def snapshot(home, provider):
    path = home / "state/mailbox.sqlite3"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        db.execute("BEGIN")

        def rows(query):
            return [dict(r) for r in db.execute(query)]

        # Whitelist business metadata only. Keep transcripts, request arguments,
        # storage paths, provider data and bearer credentials out of the report.
        return dict(
            captured_ms=time.time_ns() // 1_000_000,
            pauses=rows("SELECT uid,created_ms FROM project_pauses ORDER BY created_ms"),
            turns=rows("""SELECT seq,status,created_ms,updated_ms,body->>'source' AS source,
                         body->>'starts' AS starts FROM personal_turns ORDER BY seq"""),
            approvals=rows("""SELECT seq,kind,state,body->>'tool' AS tool,
                             decision->>'decision' AS decision FROM chat_requests ORDER BY seq"""),
            dispatch=rows("""SELECT action,state,created_ms,updated_ms FROM dispatch_attempts
                            ORDER BY created_ms"""),
            roots=rows("""SELECT uid,order_id,slot,intent,created_ms,updated_ms FROM order_dispatch
                         ORDER BY created_ms"""),
            orders=observed_orders(db),
            runs=rows("""SELECT project,owner,order_id,started_ms,ended_ms,
                        CASE WHEN json_valid(result) THEN result ELSE '{}' END->>'action' AS result FROM work_runs ORDER BY started_ms"""),
            reports=rows("""SELECT seq,uid,order_id,kind,object,version,state,created_ms,ack_ms,
                           visible_ref IS NOT NULL AS delivered FROM order_events ORDER BY seq"""),
            provider=provider)


def artifacts(lab, setup, observation):
    """Check submitted snapshots in private views without running supplied code.

    The observer can inspect the view while the disposable environment exists.
    Only known fixture filenames and digests may go into the saved report.
    """
    records = []
    for row in observation["orders"]:
        project = row["project"]
        if (project not in setup["projects"] or row["parent"] is not None
                or row["state"] not in {"SUBMITTED", "ACCEPTED"} or not row["snapshot"]):
            continue
        restored = lab.api("snapshots", project=project, action="restore",
                           id=row["snapshot"], request_id=nonce())
        folder = Path(restored["path"]).resolve(strict=True)
        if not folder.is_relative_to(lab.home.resolve()):
            raise ValueError("snapshot view outside the exercise")
        print("Read-only view", project, row["id"], folder, flush=True)
        files = {}
        for name in setup["projects"][project]["sources"]:
            path = folder / name
            if path.is_symlink() or not path.is_file() or path.stat().st_size > 1_048_576:
                files[name] = {"verified": False}
                continue
            original = PROJECTS[project.rsplit("-", 1)[0]][name].encode()
            content = path.read_bytes()
            files[name] = dict(verified=True, changed=content != original,
                               sha256=hashlib.sha256(content).hexdigest())
        records.append(dict(project=project, order=row["id"], version=row["version"],
                            snapshot=row["snapshot"], files=files))
    return records


def trial(home, report):
    lab = Lab(home)
    version = configure(lab)
    with lab.serve(), observe(home) as usage:
        setup = provision(lab)
        info = dict(case="V28", cli=version, **revision(), **setup)
        (report / "setup.json").write_text(json.dumps(info, indent=2) + "\n")
        tty = Terminal(lab)
        print(json.dumps(info), flush=True)
        index = 0

        def record(inspect=False):
            nonlocal index
            data = snapshot(home, usage.capture())
            if inspect:
                data["artifacts"] = artifacts(lab, setup, data)
            with (report / f"observation-{index:03d}.json").open("x") as out:
                json.dump(data, out, indent=2)
                out.write("\n")
            index += 1
            print("Saved", {k: len(v) for k, v in data.items() if isinstance(v, list)}, flush=True)

        while True:
            with tty.open(lang=None, width=144, height=45, clear_language=True) as ui:
                print("Home ready. tmux -S", ui.args[2], "attach", flush=True)
                while True:
                    try:
                        command = input("Observer [open after exit / record / inspect / finish] ").strip()
                    except EOFError:
                        command = "finish"
                    if command == "record":
                        record()
                    elif command == "inspect":
                        record(inspect=True)
                    elif command == "finish":
                        record()
                        return
                    elif command == "open":
                        if tty.run("list-sessions", check=False).strip():
                            print("Close Home before reopening.", flush=True)
                            continue
                        record()
                        break


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("--case", choices=["V28"], default="V28")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    os.umask(0o077)
    args.report.mkdir(mode=0o700, parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="home-") as root:
        trial(Path(root).resolve(), args.report.resolve())
