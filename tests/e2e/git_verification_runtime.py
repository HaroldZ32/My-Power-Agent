"""D1. Normal Python imports in a clean Git verifier, with Pi on loopback."""
from contextlib import ExitStack
from pathlib import Path
import re
import subprocess
import tempfile

from roadmap_lab import Lab
from run_tool_profiles import RunTools

LEAD, AUTHOR, PEER = "8561", "8562", "8563"


def exercise(lab, stack):
    lab.env.update(GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                   GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_EMAIL="test@example.invalid")
    source = lab.home / "source"
    source.mkdir()
    (source / "answer.py").write_text("value = 0\n")
    (source / "check.py").write_text("import answer\nassert answer.value == 42\nprint('peer verified')\n")
    for args in [["init", "-q", "-b", "develop"], ["add", "answer.py", "check.py"],
                 ["commit", "-qm", "test input"]]:
        subprocess.run(["git", *args], cwd=source, env=lab.env, check=True, timeout=10)

    def respond(api, request, turns):
        if api.owner == AUTHOR:
            if len(turns) == 1:
                return "write", dict(path="answer.py", content="value = 42\n")
            if len(turns) == 2:
                return "mpa_git_sync", dict(action="push", paths=["answer.py"])
            sha = re.search(r'"commit"\s*:\s*"([a-f0-9]{40,64})"', str(turns[-1]))
            assert sha
            return dict(action="submit", commit=sha.group(1), evidence="ready for verification")
        if api.owner == PEER:
            assert "mpa_git_sync" not in str(request["tools"])
            if len(turns) == 1:
                return "bash", dict(command="python3 check.py")
            assert "peer verified" in str(turns[-1])
            return dict(action="submit", evidence="python3 check.py passed", passed=True)
        orders = lab.board()["orders"]
        if len(orders) == 1:
            return dict(action="wait", note="implement", actions=[
                dict(action="create", owner=AUTHOR, outcome="Set the value", scope="module",
                     write_paths=["answer.py"], acceptance="the value is 42")])
        child = orders[-1]
        if child["state"] != "SUBMITTED":
            return dict(action="wait", note="awaiting delivery")
        accept = dict(action="accept", id=child["id"], note="checked")
        if len(orders) == 2:
            return dict(action="wait", note="verify", actions=[accept, dict(
                action="create", owner=PEER, outcome="Run check.py", scope="verify", acceptance="passes",
                independent=True, verify_order=child["id"], verify_run=child["delivery_run"])])
        assert child["git_check"]["passed"] and child["git_check"]["independent"]
        return dict(action="submit", actions=[accept], evidence="peer checked", commit=orders[1]["commit"])

    for key, owner in [("lead", LEAD), ("author", AUTHOR), ("peer", PEER)]:
        api = lab.account(stack, key, owner, "pi")
        api.RequestHandlerClass = RunTools
        api.required = "project_candidate"
        api.script = respond

    with lab.serve():
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(source))
        lab.write(action="enable")
        for key, api in lab.apis.items():
            lab.profile(key)
            lab.spawn(api.owner)
            lab.write(action="join", agent=api.owner, harness="pi", profile_id=key, revision=1)
        lab.write(action="leader", agent=LEAD)
        lab.write(action="create", outcome="Fix answer", scope="module", write_paths=["answer.py"],
                  require_independent=True, acceptance="Run check.py independently")
        lab.write(action="automatic", on=True)
        b = lab.until(lab.board, lambda v: v["orders"][0]["state"] == "SUBMITTED" and not v["active_runs"])
        goal, author, peer = b["orders"]
        assert author["state"] == peer["state"] == "ACCEPTED"
        assert peer["owner"] != author["owner"] and peer["result"] == "python3 check.py passed"
        assert goal["commit"] == author["commit"] == peer["git_check"]["commit"] and not peer.get("commit")
        assert all(api.checked and not api.error for api in lab.apis.values())
        print("Pi leader, author and independent verifier. Normal Python import passed on the same Git commit.")


if __name__ == "__main__":
    with ExitStack() as stack:
        exercise(Lab(Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="verify-")))), stack)
