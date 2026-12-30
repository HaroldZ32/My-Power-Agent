"""V09 protocol check with actual Git, authenticated captains and no model.

The device records a request via the public endpoint before the local project
owner enables execution. Every state transition goes through the daemon.
"""
from functools import partial
from pathlib import Path
import subprocess

from project_protocol import channel as authenticated_channel, isolated, records, work as resident_work
from roadmap_lab import nonce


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

    channel = partial(authenticated_channel, lab)
    work = partial(resident_work, lab)

    with lab.serve():
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(source))
        for actor in (lead, member):
            lab.spawn(actor)
            lab.api(f"orchestrator/agents/{actor}/hire", project_name="a", harness="codex", is_leader=actor == lead)
        uid = lab.board()["instance"]
        access = lab.api("secretary", action="access", enabled=True, project="a",
                         instance=uid, version=lab.api("secretary", action="status")["version"])
        device = lab.api("conversation", action="pair", project="a", label="form",
                         permissions=["read", "create"])
        draft = dict(action="work.preview", requires="conversation.actions.v2",
                     project="a", expected_instance=uid, expected_policy_version=access["version"],
                     request_id=nonce(), operation=dict(kind="create", outcome=nonce(), work_kind="change",
                         delivery="local_only", write_scope=dict(
                             mode="restricted", allow=["src"], exclude=["src/future"])))
        review = lab.request("conversation", draft, token=device["token"])
        assert review["status"] == "review" and not review["card"]["may_start"]
        req = dict(draft, action="work.submit", review_id=review["review_id"],
                   operation_id=review["operation_id"], revision=review["revision"])
        waiting = lab.request("conversation", req, token=device["token"])
        assert waiting["status"] == "waiting" and not lab.board()["orders"]
        assert waiting["blocked"] == "project_execution_authorization_required"
        lab.write(action="automatic", on=True)
        issued = lab.request("conversation", req, token=device["token"])
        assert issued["status"] == "done" and issued["operation_id"] == waiting["operation_id"]
        order = issued["order_id"]
        assert len(lab.board()["orders"]) == 1

    [(path, branch, hub)] = records(lab, """SELECT workspace_path,branch_name,hub_git_path FROM project_members
        JOIN projects ON project_name=projects.name WHERE agent_id=?""", member)
    workspace = Path(path)
    with lab.serve():
        claim = work(lead, "start", id=order)
        assert claim["write_paths"] == [] and claim["dispatch_scope"]["local_only"]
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
        # A sandboxed resident can edit assigned files without being able
        # to create a local commit. The gateway needs the live claim.
        (workspace / "src/future").write_text("excluded")
        git(workspace, "add", "src/future")
        sync = partial(channel, member, "mpa_git_sync")
        live = active["attempt"]
        for invalid_request in (
            dict(action="push"),
            dict(action="push", paths=["src/a"]),
            dict(action="push", attempt=attempt, paths=["src/a"]),
            dict(action="fetch", attempt=live, paths=["src/a"]),
            dict(action="push", attempt=live, paths=["src/a", "src/future"]),
            dict(action="push", attempt=live, paths=["src/a"], branch="other"),
        ):
            sync(**invalid_request, fail=True)
            assert git(workspace, "rev-parse", "HEAD") == prior
            assert git(hub, "show-ref") == refs
        pushed = sync(action="push", attempt=live, paths=["src/a"])
        candidate = git(workspace, "rev-parse", "HEAD")
        assert pushed["head_sha"] == candidate and candidate != prior
        assert git(workspace, "diff", "--name-only", prior, candidate) == "src/a"
        assert git(workspace, "diff", "--cached", "--name-only") == "src/future"
        assert git(hub, "show", candidate + ":src/a") == "v1"
        assert sync(action="push", attempt=live)["head_sha"] == candidate
        assert git(hub, "rev-parse", f"refs/heads/{branch}") == candidate

    with lab.serve():
        work(member, "submit", id=child, attempt=active["attempt"], commit=candidate, evidence="e")
        (workspace / "src/a").write_text("late")
        sync(action="push", attempt=live, paths=["src/a"], fail=True)
        assert git(workspace, "rev-parse", "HEAD") == candidate
        assert git(hub, "rev-parse", f"refs/heads/{branch}") == candidate
        claim = work(lead, "start", id=order)
        work(lead, "accept", id=child, note="n2")
        work(lead, "submit", id=order, attempt=claim["attempt"], evidence="e2")
        assert lab.board()["orders"][0]["state"] == "SUBMITTED"
        assert lab.request("conversation", req, token=device["token"]) == issued
        assert len(lab.board()["orders"]) == 2
        assert records(lab, "SELECT count(*) FROM work_runs") == [(0,)]
        assert records(lab, """SELECT m.operation_id,d.order_id FROM dispatch_call_items m
            JOIN order_dispatch d ON d.source=m.source_id AND d.slot=m.item-1
            WHERE m.op_kind='root' AND m.api_ref=m.operation_id""") == [(issued["operation_id"], order)]
        assert (source / "src/a").read_text() == "v0"
        print("V09 protocol only. Public device submission, local activation, resident plan,"
              " exclusion, Git refs, restart and final submission verified. No model exercised.")


if __name__ == "__main__":
    with isolated() as sandbox:
        run(sandbox)
