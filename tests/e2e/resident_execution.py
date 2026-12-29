"""V09. Real resident local Git acceptance using an isolated v2 dispatch row."""
import json
from pathlib import Path
import socket
import sqlite3
import subprocess
import tempfile

from roadmap_lab import Lab, nonce


def run(lab):
    lead, member = "8961", "8962"
    lab.env.update(MPA_HOST_MODE="off", GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                   GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_EMAIL="test@example.invalid")
    source = lab.home / "repo"
    source.mkdir()

    def git(repo, *args):
        return subprocess.run(["git", *args], cwd=repo, env=lab.env, check=True,
                              capture_output=True, text=True, timeout=5).stdout.strip()

    git(source, "init", "-qb", "develop")
    (source / "src").mkdir()
    (source / "src/a").write_text("v0")
    git(source, "add", "src/a")
    git(source, "commit", "-qm", "s0")

    def channel(actor, op, fail=False, **args):
        path = lab.root / "state/credentials" / f"agent-{actor}.json"
        request = dict(json.loads(path.read_text()), op=op, **args)
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(8)
            client.connect(str(lab.root / "state/channel.sock"))
            client.sendall((json.dumps(request) + "\n").encode())
            with client.makefile() as reply:
                answer = json.loads(reply.readline())
                assert answer["ok"] == (not fail), (op, answer.get("error"))
                return answer

    def work(actor, action, fail=False, **fields):
        request = dict(action=action, request_id=nonce(), version=lab.board()["version"], **fields)
        return channel(actor, "project_plan", action="work", request=request, fail=fail)

    with lab.serve():
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(source))
        for actor in (lead, member):
            lab.spawn(actor)
            lab.api(f"orchestrator/agents/{actor}/hire", project_name="a", harness="codex", is_leader=actor == lead)
        order = lab.write(action="create", outcome="o1", work_kind="change", planning=True,
                          write_paths=["src"], dispatch_intent="execute")["id"]
        uid = lab.board()["instance"]

    dbpath = lab.root / "state/mailbox.sqlite3"
    # Seed only the issuing transport's normalized row while the daemon is off.
    create = dict(project_ref=uid, item=1, outcome="o1", work_kind="change", review="policy",
                  dispatch="execute", route="appointed", meeting_when="none", reserve_decision=False,
                  delivery="local_only", after=[], require_independent=False, no_reply=False,
                  write_scope=dict(mode="restricted", allow=["src"], exclude=["src/future"]))
    with sqlite3.connect(dbpath) as db:
        assert db.execute("UPDATE order_dispatch SET constraints_json=? WHERE uid=? AND order_id=?",
                          [json.dumps(dict(project="a", dispatch_protocol=2, create=create, inbound=["src"])),
                           uid, order]).rowcount == 1
        path, branch, hub = db.execute("SELECT workspace_path,branch_name,hub_git_path FROM project_members "
                                       "JOIN projects ON project_name=projects.name WHERE agent_id=?", [member]).fetchone()
    workspace = Path(path)
    with lab.serve():
        claim = work(lead, "start", id=order)
        assert claim["write_paths"] == []
        attempt = claim["attempt"]
        plan = work(lead, "plan", id=order, attempt=attempt,
                    plan=dict(scope="s", acceptance="a", verification="v", write_paths=["src"]))
        child = work(lead, "create", attempt=attempt, parent=order, parent_version=plan["order_version"],
                     scope="s2", acceptance="a2", outcome="o2", owner=member, write_paths=["src"])["id"]
        work(lead, "wait", id=order, attempt=attempt, note="n1")
        active = work(member, "start", id=child)
        assert active["dispatch_scope"]["exclude"] == ["src/future"]
        prior = git(workspace, "rev-parse", "HEAD")
        refs = git(hub, "show-ref")
        (workspace / "src/future").write_text("f")
        git(workspace, "add", "src/future")
        git(workspace, "commit", "-qm", "outside")
        invalid = git(workspace, "rev-parse", "HEAD")
        channel(member, "mpa_git_sync", action="push", fail=True)
        work(member, "submit", id=child, attempt=active["attempt"], commit=invalid, evidence="e", fail=True)
        assert git(hub, "show-ref") == refs and (workspace / "src/future").read_text() == "f"
        git(workspace, "branch", "-m", "kept-invalid")
        git(workspace, "switch", "-qc", branch, prior)
        (workspace / "src/a").write_text("v1")
        git(workspace, "add", "src/a")
        git(workspace, "commit", "-qm", "inside")
        candidate = git(workspace, "rev-parse", "HEAD")
        channel(member, "mpa_git_sync", action="push")
        assert git(hub, "rev-parse", f"refs/heads/{branch}") == candidate

    with lab.serve():
        work(member, "submit", id=child, attempt=active["attempt"], commit=candidate, evidence="e")
        claim = work(lead, "start", id=order)
        work(lead, "accept", id=child, note="n2")
        work(lead, "submit", id=order, attempt=claim["attempt"], evidence="e2")
        assert lab.board()["orders"][0]["state"] == "SUBMITTED"
        assert (source / "src/a").read_text() == "v0"
        print("V09 resident plan, exclusion, local hub, restart and submission passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="resident-") as directory:
        run(Lab(Path(directory)))
