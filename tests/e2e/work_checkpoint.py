"""Real Pi, local protocol fixture. A draft never commits a work result."""
from contextlib import ExitStack
import json
from pathlib import Path
import subprocess
import tempfile

from roadmap_lab import Lab, nonce
from run_tool_profiles import RunTools


def work_actions(request):
    tools = [t.get("function", t) for t in request["tools"]]
    work, = [t for t in tools if t["name"].endswith("project_work")]
    return work["parameters"]["properties"]["action"]["enum"]


def receipt(turn):
    if isinstance(turn, list):
        turn, = turn
    if isinstance(turn, dict):
        turn = turn["text"]
    return json.loads(turn)


def exercise():
    with tempfile.TemporaryDirectory(prefix="draft-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        lead = lab.account(stack, "lead", "8191", "pi")
        worker = lab.account(stack, "worker", "8192", "pi")
        print(subprocess.check_output(["pi", "--version"], env=lab.env, cwd=folder,
                                      text=True, timeout=15).strip(), flush=True)
        for api in (lead, worker):
            api.RequestHandlerClass = RunTools
            api.required = "project_work"
        source, draft, final = nonce(), nonce(), nonce()
        result = dict(action="submit", evidence=nonce())
        path = "report.csv"

        def member(api, req, turns):
            n = len(turns)
            if n == 1:
                assert "checkpoint" in work_actions(req)
                return "write", dict(path=path, content=draft)
            if n == 2:
                return "project_work", dict(action="checkpoint", request_id="first")
            if n == 3:
                saved = receipt(turns[-1])
                assert saved["status"] == "saved"
                api.file = saved["file_checkpoint"]
                assert api.file["changed"] == 1
                return "write", dict(path=path, content=final)
            if n == 4:
                return "project_work", dict(action="checkpoint", request_id="first")
            if n == 5:
                assert receipt(turns[-1])["file_checkpoint"] == api.file
                return "project_work", dict(action="preview", result=result)
            if n == 6:
                preview = receipt(turns[-1])
                assert preview["status"] == "preflight"
                return "project_work", dict(action="confirm", request_id="end", result=result,
                                            review_id=preview["review_id"])
            assert n == 7 and receipt(turns[-1])["status"] == "accepted"
            return dict(action="wait", note=nonce())

        def leader(api, req, turns):
            assert "checkpoint" not in work_actions(req)
            orders = lab.board()["orders"]
            if len(orders) == 1:
                return dict(action="wait", note=nonce(), actions=[
                    dict(action="create", owner=worker.owner, outcome=nonce(), acceptance=nonce(),
                         scope=nonce(), write_paths=[path])])
            return dict(action="wait", note=nonce())

        worker.script = member
        lead.script = leader
        stack.enter_context(lab.serve())
        lab.new_project("a", {path: source})
        for agent, profile in ((lead.owner, "lead"), (worker.owner, "worker")):
            lab.profile(profile)
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi", profile_id=profile, revision=1)
        lab.write(action="leader", agent=lead.owner)
        lab.write(action="create", outcome=nonce(), scope=nonce(), acceptance=nonce(),
                  dispatch_intent="execute", write_paths=[path])
        board = lab.until(lab.board, lambda b: any(o["state"] == "FAILED" for o in b["orders"])
                          or len(b["orders"]) == 2 and b["orders"][1]["state"] == "SUBMITTED", 45)
        assert len(board["orders"]) == 2, board["orders"][0]["state"]
        child = board["orders"][1]
        assert child["state"] == "SUBMITTED" and child["result"] == result["evidence"], child["state"]
        history, = lab.work(action="run.history", order_id=child["id"])["items"]
        saved = history["attempt"]["file_checkpoint"]
        assert saved["pinned"] is False and saved["draft"] == worker.file["draft"]
        assert saved["root"] == worker.file["root"] and saved["input"] == history["claim"]["input"]
        assert saved["draft"] != child["snapshot_id"]
        for key, text in [(saved["draft"], draft), (child["snapshot_id"], final)]:
            view = lab.api("snapshots", action="restore", project="a", id=key, request_id=nonce())
            assert (Path(view["path"]) / path).read_text() == text
        assert (lab.home / "input-a" / path).read_text() == source
        print("Scoped discovery, authenticated checkpoint, replay, independent restore and final result passed")


if __name__ == "__main__":
    exercise()
