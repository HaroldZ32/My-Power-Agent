"""A leader delegates a scope on the same member order via actual CLI transports."""
import argparse
import contextlib
from pathlib import Path
import shutil
import subprocess
import tempfile

from run_tool_profiles import RunTools, Lab, MODELS, REPO, endpoint, login


def git_project(lab):
    lab.env.update(GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                   GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_EMAIL="test@example.invalid")
    source = lab.home / "input-a"
    (source / "src").mkdir(parents=True)
    (source / "src/data").write_text("sample\n")
    for args in [["init", "-q", "-b", "develop"], ["add", "src/data"], ["commit", "-qm", "test input"]]:
        subprocess.run(["git", *args], cwd=source, env=lab.env, check=True, timeout=10)
    lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(source))
    lab.write(action="enable")


def seats(lab, stack, kind, git):
    cli = shutil.which(kind)
    assert cli, kind
    lab.env.update(MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
    lab.env[f"MPA_{kind.upper()}_BIN"] = cli
    print(subprocess.check_output([cli, "--version"], env=lab.env,
                                  cwd=lab.home, timeout=20).decode().strip(), flush=True)
    for role, agent in [("lead", "8162"), ("dev", "8163")]:
        api = lab.apis[role] = stack.enter_context(endpoint(kind, 0))
        api.RequestHandlerClass = RunTools
        api.owner, api.lab = agent, lab
        folder = lab.home / ("private-" + role)
        login(folder, api)
        mode = "agy-gemini" if kind == "agy" else kind
        lab.refs[role] = lab.cli("mpa", "models", "source", "import", mode, role,
                                 str(folder))["source_ref"]
    stack.enter_context(lab.serve())
    if git:
        git_project(lab)
    else:
        lab.new_project("a")
    changes = []
    for role, api in lab.apis.items():
        lab.spawn(api.owner)
        lab.write(action="join", agent=api.owner, harness=kind)
        if role == "lead":
            lab.write(action="leader", agent=api.owner)
        lab.profile(role)
        changes.append(dict(agent=api.owner, profile_id=role, revision=1))
    lab.batch(changes)


def scope(api, req, turns):
    if len(turns) == 1:
        return "project_info", {}
    if len(turns) == 2:
        assert "workspace_path" in str(turns[-1])
        return "project_candidate", dict(action="file", order_id="other-goal", path="README.md")
    assert "candidate_not_in_run" in str(turns[-1])
    orders = api.lab.board()["orders"]
    if api.owner == "8162":
        if len(orders) == 1:
            act = dict(action="create", scope="parser", owner="8163", outcome="inspect parser",
                       acceptance="report")
        elif orders[1]["state"] == "WAITING":
            child = orders[1]
            request = child["scope_request"]
            assert not request["requires_user"] and request["scope_id"] and request["reason"] == "need src"
            act = dict(action="scope.decide", id=child["id"], scope_id=request["scope_id"],
                       approve=True, note="approval for src")
        else:
            assert orders[1]["state"] == "SUBMITTED"
            act = dict(action="accept", id=orders[1]["id"], note="read evidence")
        return dict(action="wait", note="checking result", actions=[act])
    child = orders[1]
    assert child["id"] in str(turns[1])
    if api.kind == "pi":
        names = {t.get("name") or t.get("function", {}).get("name", "") for t in req["tools"]}
        assert "read" in names
        if child.get("write_paths"):
            assert {"write", "edit", "bash"} <= names
        else:
            assert names.isdisjoint({"write", "edit", "bash", "powershell", "codemode"})
            assert not any(n.startswith(("mcp__agent_channel_exec__", "mcp__agent-channel-exec__")) for n in names)
    if not child.get("scope_request"):
        assert not child.get("write_paths")
        api.original = child["id"]
        return dict(action="scope.request", reason="need src", write_paths=["src"],
                    checkpoint="initial inspection")
    assert child["write_paths"] == ["src"] and child["id"] == api.original
    assert "approval for src" in str(turns[1])
    return dict(action="submit", evidence="same order with delegated access")


def exercise(home, kind, git=False):
    lab = Lab(home)
    with contextlib.ExitStack() as stack:
        seats(lab, stack, kind, git)
        for api in lab.apis.values():
            api.script, api.required = scope, "project_info"
        lab.write(action="create", scope="parser", outcome="inspect", acceptance="read",
                  write_paths=["src"])
        lab.write(action="automatic", on=True)
        orders = lab.until(lab.board, lambda b: any(o["state"] == "FAILED" for o in b["orders"])
                           or any(o["state"] == "ACCEPTED" for o in b["orders"]))["orders"]
        assert len(orders) == 2 and orders[1]["state"] == "ACCEPTED", [(o["state"], o["note"]) for o in orders]
        assert all(api.checked >= 6 for api in lab.apis.values())
        print(kind, "Git" if git else "snapshot", "two authenticated seats, denied foreign source,",
              "read-only to approved on original order", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    kind = parser.parse_args().kind
    with tempfile.TemporaryDirectory(prefix="scope-") as work:
        exercise(Path(work), kind)
    if kind == "pi":
        with tempfile.TemporaryDirectory(prefix="scope-git-") as work:
            exercise(Path(work), kind, git=True)
