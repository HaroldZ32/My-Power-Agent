"""J2. Real Pi, three disposable seats, concurrent runs and local model replies."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import re
import subprocess
import tempfile
import threading

from roadmap_lab import Lab, Local
from run_tool_profiles import RunTools

LEADER, FIRST, SECOND = "8551", "8552", "8553"
GOAL = "Round the sign-in countdown up to seconds, including the exact boundary"
SOURCES = {
    "v1": "def seconds(ms):\n    return 3  # v1\n",
    "v2": "def seconds(ms):\n    return ms // 1000 + 1  # v2\n",
    "v3": "def seconds(ms):\n    return (ms + 999) // 1000  # v3\n",
}
FILES = {
    "login.py": "# stub\n",
    "verify.py": (
        "from login import seconds\n"
        "assert seconds(2501) == 3\n"
        "print('sample passed')\n"
        "print('exact', seconds(2000))\n"
    ),
}


def disable_memory(lab):
    conn = Local(str(lab.root / "state/admin.sock"))
    params = dict(consolidation=dict(auto_capture=False, auto_recall=False))
    conn.request("PUT", "/api/v1/config", json.dumps(params), {"Content-Type": "application/json"})
    assert conn.getresponse().status == 200
    conn.close()
    assert disabled(lab)


def disabled(lab):
    config = lab.request("config")["config"]["consolidation"]
    return not config["auto_capture"] and not config["auto_recall"]


def setup(lab, mode):
    disable_memory(lab)
    if mode == "snapshot":
        lab.new_project("a", FILES)
    else:
        repo = lab.home/"git-source"
        repo.mkdir()
        for name, value in FILES.items():
            (repo / name).write_text(value)
        for args in [["init", "-q", "-b", "develop"], ["add", "login.py", "verify.py"],
                     ["commit", "-qm", "countdown"]]:
            subprocess.run(["git", *args], cwd=repo, env=lab.env, check=True, timeout=10)
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(repo))
        lab.write(action="enable")
    for key, api in lab.apis.items():
        lab.profile(key)
        lab.spawn(api.owner)
        lab.write(action="join", agent=api.owner, harness="pi", profile_id=key, revision=1)
    lab.write(action="leader", agent=LEADER)
    lab.write(action="create", scope="login", outcome=GOAL, write_paths=["login.py"],
              acceptance="2501 ms gives 3, 2000 ms gives 2")


def field(turn, key):
    match = re.search(r'"'+key+r'"\s*:\s*"([a-f0-9]{32,64})"', str(turn))
    assert match, key
    return match.group(1)


def script(lab, mode, reviewing, review, answering, answer, revisions):
    def respond(api, request, turns):
        board = lab.board()
        orders = board["orders"]
        if api.owner == LEADER:
            if len(orders) == 1:
                return dict(action="wait", note="Implement", actions=[
                    dict(action="create", owner=FIRST, outcome=GOAL, scope="display",
                         write_paths=["login.py"], acceptance="Sample and exact boundary")])
            parent, child = orders
            if child["state"] == "ACCEPTED":
                # Only the fixed V3 can become the integrated input. The
                # Leader still has a live workspace when previewing it.
                assert mode == "snapshot" and child["result"] == "v3 passed"
                group = parent["integration"]
                assert group["state"] == "ready" and group["snapshot_id"] == parent["snapshot_base"]
                result = dict(action="submit", integration_id=group["id"], evidence="Checked final values")
                if len(turns) == 1:
                    return "project_candidate", dict(action="file", path="login.py")
                if len(turns) == 2:
                    assert "# v3" in str(turns[-1])
                    return "project_work", dict(action="preview", result=result)
                if len(turns) == 3:
                    assert "preflight" in str(turns[-1])
                    return "project_work", dict(action="confirm", request_id="v3-final",
                                                result=result, review_id=field(turns[-1], "review_id"))
                assert "accepted" in str(turns[-1]) and "ticket" in str(turns[-1])
                return dict(action="wait", note="Already submitted by ticket")
            if child["state"] in ("READY", "RUNNING"):
                assert child["owner"] == SECOND
                return dict(action="wait", note="Waiting for replacement")
            if child["state"] == "WAITING":
                assert child["note"] == "Question A"
                answering.set()
                assert answer.wait(45)
                return dict(action="wait", note="Old answer", actions=[
                    dict(action="answer", id=child["id"], note="obsolete", question_id=child["question_id"])])
            assert child["state"] == "SUBMITTED"
            if len(turns) == 1:
                return "project_candidate", dict(action="file", path="login.py", order_id=child["id"])
            version = child["result"].split()[0]
            assert f"# {version}" in str(turns[-1])
            action = dict(action="accept", id=child["id"], note=f"reviewed {version}",
                          review_ref=field(turns[-1], "review_ref"))
            if version == "v1":
                reviewing.set()
                assert review.wait(45)
                return dict(action="wait", note="Old review", actions=[action])
            if version == "v2":
                return dict(action="wait", note="Repair", actions=[
                    dict(action, action="rework", note="Exact boundary still fails")])
            assert version == "v3"
            if mode == "snapshot":
                return dict(action="wait", actions=[action], note="Combine the verified file",
                            integrate=dict(orders=[child["id"]]))
            return dict(action="submit", evidence="Checked final values", actions=[action],
                        commit=child["commit"])

        assert len(orders) == 2
        child = orders[1]
        assert child["owner"] == api.owner
        note = child.get("note")
        if api.owner == SECOND:
            assert "original-seat-private" not in str(request)
            assert "Boundary pending" in str(request)
            # Git has a new branch for the replacement. Check the referenced
            # source without assuming that its worktree was copied.
            if len(turns) == 1:
                if mode == "snapshot":
                    return "bash", dict(command="cat login.py")
                sha = child["handover"]["commit"]
                assert re.fullmatch("[a-f0-9]{40,64}", sha)
                return "bash", dict(command=f"git show {sha}:login.py")
            assert "# v2" in str(turns[1])
            version = "v3"
            phase = len(turns)-1
        elif note == "Exact boundary still fails" or note == "Round up":
            q = "Question A" if note == "Exact boundary still fails" else "Question B"
            if q == "Question B":
                assert "Question A" in str(request) and "Round up" in str(request)
                assert "original-seat-private" in str(request)
            return dict(action="wait", note=q, checkpoint="original-seat-private",
                        project_handoff=dict(progress="Boundary pending", remaining="Fix exact seconds",
                                              verify="Run verify.py"))
        else:
            version = "v2" if note == "Extend coverage" else "v1"
            phase = len(turns)
        if phase == 1:
            return "write", dict(path="login.py", content=SOURCES[version])
        if phase == 2:
            return "bash", dict(command="python3 -B verify.py")
        out = str(turns[-1 if phase == 3 else -2])
        assert "sample passed" in out
        assert ("exact 2" if version == "v3" else "exact 3") in out
        if mode == "git" and phase == 3:
            return "mpa_git_sync", dict(action="push", paths=["login.py"])
        reply = dict(action="submit", evidence=version+(" passed" if version == "v3" else " sample only"))
        if mode == "git":
            reply["commit"] = field(turns[-1], "commit")
        revisions.append((api.owner, version))
        return reply
    return respond


def exercise(lab, stack, mode):
    lab.env.update(MPA_WORK_CONCURRENCY="2", GIT_AUTHOR_NAME="Fixture",
                   GIT_AUTHOR_EMAIL="sample@example.invalid", GIT_COMMITTER_NAME="Fixture",
                   GIT_COMMITTER_EMAIL="sample@example.invalid")
    reviewing, review, answering, answer = [threading.Event() for _ in range(4)]
    revisions = []
    for key, agent in [("lead", LEADER), ("first", FIRST), ("second", SECOND)]:
        api = lab.account(stack, key, agent, "pi")
        api.RequestHandlerClass = RunTools
        api.required = "project_candidate"
        api.script = script(lab, mode, reviewing, review, answering, answer, revisions)

    with lab.serve():
        setup(lab, mode)
        try:
            lab.write(action="automatic", on=True)
            old = lab.until(lab.board, lambda b: reviewing.is_set(), timeout=45)["orders"][1]
            assert old["result"].startswith("v1 ")
            lab.write(action="rework", id=old["id"], note="Extend coverage")
            new = lab.until(lab.board, lambda b: b["orders"][1]["state"] == "SUBMITTED"
                            and b["orders"][1]["delivery_run"] != old["delivery_run"], timeout=35)
            column = "commit" if mode == "git" else "snapshot_id"
            assert old[column] != new["orders"][1][column]
            lab.write(action="automatic", on=False)
            review.set()
            held = lab.until(lab.board, lambda b: not b["active_runs"])
            assert held["orders"][0]["note"] == "stale_child_review"
            assert held["orders"][1]["state"] == "SUBMITTED"
            assert held["orders"][1]["result"].startswith("v2 ")
            print(mode, "V1 review rejected against V2", flush=True)
            lab.write(action="automatic", on=True)
            first = lab.until(lab.board, lambda b: answering.is_set(), timeout=45)["orders"][1]
            assert first["note"] == "Question A"
            lab.write(action="answer", id=old["id"], note="Round up", question_id=first["question_id"])
            second = lab.until(lab.board, lambda b: b["orders"][1]["note"] == "Question B", timeout=35)
            lab.write(action="automatic", on=False)
            answer.set()
            held = lab.until(lab.board, lambda b: not b["active_runs"])
            assert held["orders"][0]["note"] == "stale_child_question"
            assert held["orders"][1]["state"] == "WAITING"
            assert held["orders"][1]["question_id"] == second["orders"][1]["question_id"]
            print(mode, "late answer to A rejected against B", flush=True)
        finally:
            review.set()
            answer.set()
    with lab.serve():
        b = lab.board()
        assert disabled(lab) and held["instance"] == b["instance"]
        child = b["orders"][1]
        assert child["id"] == old["id"]
        assert [q["question"] for q in child["questions"]] == ["Question A", "Question B"]
        assert [q["answer"] for q in child["questions"]] == ["Round up", None]
        assert child["handover"]["progress"] == "Boundary pending"
        lab.write(action="answer", id=child["id"], question_id=child["question_id"], note="Exact seconds stay exact")
        lab.write(action="reassign", owner=SECOND, id=child["id"])
        lab.write(action="automatic", on=True)
        b = lab.until(lab.board, lambda b: b["orders"][0]["state"] == "SUBMITTED" and not b["active_runs"],
                      timeout=55)
        assert len(b["orders"]) == 2
        parent, last = b["orders"]
        assert last["id"] == old["id"] and last["owner"] == SECOND
        assert last["state"] == "ACCEPTED" and last["result"] == "v3 passed"
        assert parent["result"] == "Checked final values"
        if mode == "snapshot":
            integrated = lab.work(action="integration.get", id=parent["integration"]["id"])
            source, = integrated["plan"]["members"]
            assert source["run"] == last["delivery_run"] and source["snapshot_id"] == last["snapshot_id"]
            assert parent["snapshot_base"] == integrated["output"]
        else:
            assert parent["commit"] == last["commit"]
        assert revisions == [(FIRST, "v1"), (FIRST, "v2"), (SECOND, "v3")]
        assert not any(a.error for a in lab.apis.values())
        print(mode, "same order, recovered both questions, handover of V2 only, V3 passed once.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("modes", nargs="*")
    for mode in parser.parse_args().modes or ["snapshot", "git"]:
        assert mode in ("snapshot", "git")
        with tempfile.TemporaryDirectory(prefix="repair-") as folder, ExitStack() as stack:
            exercise(Lab(Path(folder)), stack, mode)
