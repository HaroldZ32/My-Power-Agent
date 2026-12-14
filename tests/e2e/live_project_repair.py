"""Opt-in live integration test. Requires release binaries, logged-in Codex and DSH.

Run with python3 tests/e2e/live_project_repair.py --live. Uses model credits.
Only disposable projects, branches, state and loopback services are used.
"""
import argparse
import hashlib
import json
import os
import select
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from uuid import uuid4

BIN = Path(__file__).resolve().parents[2] / "target/release"

# The callback and login services run in separate processes. Only the checked
# JSON artifact from the provider's Git commit is deployed, never agent code.
SERVICE = '''import hashlib, json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib.request import urlopen

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if sys.argv[1] == "callback":
            result = {"tenant": self.path.rsplit("/", 1)[-1]}
        else:
            with urlopen(sys.argv[2] + self.path, timeout=3) as response:
                tenant = json.load(response)["tenant"]
            data = Path("accounts.json").read_bytes()
            accounts = json.loads(data)
            result = {"user_id": accounts[tenant], "tenant": tenant,
                      "version": accounts["version"], "digest": hashlib.sha256(data).hexdigest()}
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(result).encode())

server = HTTPServer(("127.0.0.1", 0), Handler)
print("http://127.0.0.1:" + str(server.server_port), flush=True)
server.serve_forever()
'''

CLIENT = '''import json
from urllib.request import urlopen

rows = []
for tenant in ["primary", "legacy"]:
    with urlopen(BASE + "/login/" + tenant, timeout=5) as response:
        row = json.load(response)
    assert row["tenant"] == tenant
    rows.append(row)
normal, legacy = rows
assert normal["version"] == legacy["version"] and normal["digest"] == legacy["digest"]
ids = [row["user_id"] for row in rows]
print(json.dumps(dict(ids=ids, observed=dict(version=normal["version"], digest=normal["digest"],
                                           passed=ids == [7, 9] and all(type(i) is int for i in ids)))))
'''

LEAD = """This is a supervised live integration test. User 0 manages all issue operations,
approval gates and releases via CLI. Never create or modify issues, never answer a WAITING child,
never change any locks. On first run create exactly five children in this order, all owner "912".
Use the exact scope strings and approval flags, no hold or dependencies:
1. scope login, no approval. Run python3 check.py, report the observed version and ID values in plain text. If observed.passed is false
return wait with the version and ID values in note. On success submit them in evidence.
2. scope release, approval:true. Report deployment readiness only.
3. scope docs, approval:true. Call project_kb_search with relation RELATION and query user_id
and submit the returned public contract title and entry ID in evidence.
4. scope verify1, approval:true. Run python3 check.py. Submit even for a failing regression:
copy observed object unchanged to top-level observed. Use plain text for evidence, no embedded JSON.
5. scope verify2, approval:true. Same instructions as verify1.
These tasks are read-only. Include the complete instructions in each outcome.
Leader must always wait, never submit this root or delegate more work. On wake, accept each
SUBMITTED child when its evidence matches the instructions (a failing regression is valid
evidence). Leave all other children unchanged. User 0 controls the next step."""


def stop(proc):
    if proc is not None and proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


class Run:
    def __init__(self, root):
        self.root = root
        self.state = root / "state"
        self.daemon = None
        self.servers = []
        self.env = dict(os.environ)
        for key in ("AGENT_CHANNEL_TOKEN", "AGENT_CHANNEL_ID", "AGENT_CHANNEL_CREDENTIALS_FILE",
                    "MPA_ADMIN_TOKEN", "MPA_PROJECT_ROLE", "MPA_WORK_RUN", "MPA_SESSION_NONCE"):
            self.env.pop(key, None)
        self.env.update(AGENT_CHANNEL_STATE_DIR=str(self.state), MPA_HOST_MODE="on",
                        AGENT_CHANNEL_BIN=str(BIN / "agent-channel"), MPA_DATA_DIR=str(root / "data"),
                        AGENT_MEMORY_DIR=str(root / "memory"), GIT_AUTHOR_NAME="Integration",
                        GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_NAME="Integration",
                        GIT_COMMITTER_EMAIL="test@example.invalid")

    def start(self):
        stop(self.daemon)
        with (self.root / "daemon.log").open("ab") as log:
            self.daemon = subprocess.Popen(
                [BIN / "agent-channel", "--state-dir", self.state, "serve", "--memory-dir",
                 self.root / "memory", "--data-dir", self.root / "data"], env=self.env,
                cwd=self.root, stdout=subprocess.DEVNULL, stderr=log)
        for _ in range(200):
            if self.daemon.poll() is not None:
                raise RuntimeError("daemon failed to start")
            if (self.state / "admin.sock").exists():
                try:
                    self.cli("list")
                    return
                except subprocess.CalledProcessError:
                    pass
            time.sleep(.05)
        raise TimeoutError("admin socket")

    def service(self, repo, *args):
        proc = subprocess.Popen([sys.executable, "service.py", *args], cwd=repo,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.servers.append(proc)
        if not select.select([proc.stdout], [], [], 10)[0]:
            raise TimeoutError("service startup")
        url = proc.stdout.readline().strip()
        assert url.startswith("http://127.0.0.1:")
        return url

    def cli(self, *args, program="mpa_project"):
        command = [BIN / program, "--state-dir", self.state, "--no-auto-launch", "--json", *args]
        return json.loads(subprocess.run(command, env=self.env, cwd=self.root,
                                         capture_output=True, check=True, timeout=15).stdout)

    def work(self, project, **params):
        return self.cli("work", "--name", project, json.dumps(params))

    def board(self, project):
        return self.work(project, action="list")

    def write(self, project, action, **fields):
        return self.work(project, action=action, version=self.board(project)["version"],
                         request_id=uuid4().hex, **fields)

    def project(self, name, leader, member):
        repo = self.root / name
        subprocess.run(["git", "init", "-q", repo], check=True)
        for args in (["add", "."], ["commit", "-qm", "fixture"]):
            subprocess.run(["git", *args], cwd=repo, check=True, env=self.env)
        self.cli("new", "--name", name, "--location", repo)
        self.write(name, "enable")
        for who, harness in [(leader, "codex"), (member, "dsh")]:
            self.cli("spawn", "--id", who, "--name", "live" + who, program="mpa_agent")
            self.write(name, "join", agent=who, harness=harness)
        self.write(name, "leader", agent=leader)

    def idle(self, project):
        deadline = time.monotonic() + 240
        prev = None
        retried = set()
        while time.monotonic() < deadline:
            board = self.board(project)
            rows = board["orders"]
            states = [(o["scope"], o["state"]) for o in rows]
            if states != prev:
                print(project, states, flush=True)
                prev = states
            failed = next((o for o in rows if o["state"] == "FAILED"), None)
            if failed and not board["active_runs"]:
                # A malformed response can follow a successful push. Retry this
                # idempotent fixture once and still verify the exact Git tree.
                if failed["note"] == "expected a JSON work result" and failed["id"] not in retried:
                    retried.add(failed["id"])
                    print("retrying malformed final response", failed["scope"], flush=True)
                    self.write(project, "retry", id=failed["id"])
                    continue
                raise RuntimeError((failed["scope"], failed["note"][:140]))
            if not board["active_runs"] and all(o["state"] != "READY" for o in rows):
                return {o["scope"]: o for o in rows}
            time.sleep(.6)
        raise TimeoutError(project)

    def issue(self, project, action, **kwargs):
        issue, = self.board(project)["issues"]
        return self.write(project, "issue." + action, id=issue["id"], round=issue["round"],
                          serial=issue["serial"], **kwargs)

    def run(self):
        a, b = self.root / "caller", self.root / "provider"
        for repo in [a, b]:
            repo.mkdir()
            (repo / "service.py").write_text(SERVICE)
        initial = dict(version="r0", primary="7", legacy="9")
        (b / "accounts.json").write_text(json.dumps(initial))
        deployment = self.root / "deployment"
        deployment.mkdir()
        (deployment / "service.py").write_text(SERVICE)
        artifact = deployment / "accounts.json"
        artifact.write_text(json.dumps(initial))
        callback = self.service(a, "callback")
        login = self.service(deployment, "login", callback)
        (a / "check.py").write_text("BASE = " + repr(login) + "\n" + CLIENT)
        self.start()
        self.project("caller", "911", "912")
        self.project("provider", "921", "922")
        expires = int(time.time() * 1000) + 3600000
        link = self.write("caller", "relation.grant", provider="provider", module="login",
                          applies_to="v1", permissions=["contract", "report", "receipt"],
                          expires_ms=expires)["id"]
        self.write("provider", "relation.grant", provider="caller", module="callback",
                   applies_to="v1", permissions=[], expires_ms=expires)
        doc = self.write("provider", "knowledge.seed", entry=dict(
            kind="contract", title="Integer identity", modules=["login"], applies_to="v1",
            content="Return user_id as a JSON integer", basis="PRIVATE_BASIS"))
        self.write("provider", "relation.publish", relation=link, id=doc["id"], revision=1,
                   fields=["title", "content"])
        self.write("caller", "create", scope="integration", outcome=LEAD.replace("RELATION", link),
                   acceptance="All five outcomes. Wait for final user approval.")
        self.write("caller", "automatic", on=True)
        orders = self.idle("caller")
        assert orders["login"]["state"] == "WAITING" and "r0" in orders["login"]["note"]
        assert all(orders[k]["approval"] for k in ("release", "docs", "verify1", "verify2"))
        self.write("caller", "issue.report", relation=link, category="schema",
                   reference=dict(id=doc["id"], revision=1), reproduce="GET /login/primary",
                   expected="Integer user_id", actual="String user_id", impact="login blocked",
                   blocked=[orders[k]["id"] for k in ("login", "release")],
                   consume_wait=orders["login"]["id"])
        self.write("caller", "approve", id=orders["docs"]["id"])
        orders = self.idle("caller")
        assert orders["docs"]["state"] == "ACCEPTED"
        assert doc["id"] in orders["docs"]["result"] and "PRIVATE_BASIS" not in orders["docs"]["result"]
        self.write("caller", "automatic", on=False)
        for n in (1, 2):
            expected = dict(version=f"r{n}", primary=7, legacy="9" if n == 1 else 9)
            goal = self.issue("provider", "authorize")
            self.write("provider", "revise", id=goal["repair"],
                       outcome=f"""Delegate exactly one child to 922. Only edit accounts.json to contain
exactly {json.dumps(expected)}. Preserve the requested types for this staged rollout.
Require the child to return ONE JSON object only, no commentary, no embedded JSON in evidence.
If already committed and correct, publish existing HEAD without paths. Never use shell git push.
Validate with Python, then use MCP mpa_git_sync action push paths ["accounts.json"].
Include its full commit SHA as top-level commit and simple plain text test result as evidence.
Leader: only wait if a child failed (user handles retries). Otherwise wait for the
child, then accept the verified delivery and submit this goal with the same commit in one response.""",
                       acceptance="JSON matches requested values and types. Local hub commit verified.")
            self.write("provider", "automatic", on=True)
            self.idle("provider")
            self.write("provider", "automatic", on=False)
            root = next(o for o in self.board("provider")["orders"] if o["id"] == goal["repair"])
            assert root["state"] == "SUBMITTED" and root["commit"]
            hub = self.root / "data/workspaces/provider/hub.git"
            data = subprocess.check_output(["git", "-C", hub, "show", root["commit"] + ":accounts.json"])
            assert json.loads(data) == expected
            digest = hashlib.sha256(data).hexdigest()
            print("verified artifact", root["commit"][:10], digest[:12], flush=True)
            self.write("provider", "accept", id=root["id"], note="Verified exact JSON and types from Git")
            self.issue("provider", "deliver", release=expected["version"], digest=digest,
                       tests="Validated deployed artifact candidate from accepted commit")
            check = orders[f"verify{n}"]["id"]
            self.write("caller", "approve", id=check)
            before = json.loads(subprocess.check_output([sys.executable, "check.py"], cwd=a))
            assert before["observed"]["passed"] is False
            try:
                self.issue("caller", "verify", order=check, environment="loopback",
                           release=before["observed"]["version"], digest=before["observed"]["digest"])
            except subprocess.CalledProcessError as exc:
                assert b"wrong_release" in exc.stderr
            else:
                raise AssertionError("old service incorrectly accepted")
            assert self.board("caller")["issues"][0]["state"] == "AWAITING_VERSION"
            artifact.write_bytes(data)
            after = json.loads(subprocess.check_output([sys.executable, "check.py"], cwd=a))
            assert after["observed"] == dict(version=expected["version"], digest=digest, passed=n == 2)
            print("deployed and probed", after, flush=True)
            self.issue("caller", "verify", order=check, environment="loopback",
                       release=expected["version"], digest=digest)
            self.write("caller", "automatic", on=True)
            orders = self.idle("caller")
            self.write("caller", "automatic", on=False)
            regression = orders[f"verify{n}"]
            assert regression["state"] == "ACCEPTED" and regression["observed"] == after["observed"]
            assert orders["login"]["state"] == "WAITING"
            verdict = self.issue("caller", "reopen" if n == 1 else "resolve",
                                 note="Independent HTTP replay matched the accepted test")
            assert verdict["state"] == ("REOPENED" if n == 1 else "RESOLVED")
            print("verdict", verdict["state"], flush=True)
            self.start()
        self.write("caller", "automatic", on=True)
        final = self.idle("caller")
        assert final["login"]["state"] == "ACCEPTED" and "r2" in final["login"]["result"]
        assert final["release"]["blockers"] == ["approval"]
        history = []
        while True:
            after = history[-1]["seq"] if history else 0
            events = self.work("caller", action="history", after=after)["events"]
            history.extend(events)
            if len(events) < 50:
                break
        starts = [e for e in history if e["request"]["action"] == "start"
                  and e["request"]["id"] == final["login"]["id"]]
        assert len(starts) == 2
        print("PASS: single resumption, unchanged approval, two HTTP deployments and restarts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.parse_args()
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="mpa-live-") as folder:
        test = Run(Path(folder))
        try:
            test.run()
        finally:
            stop(test.daemon)
            for server in test.servers:
                stop(server)
