"""Interrupt a disposable Pi run at a receipt barrier, then verify its real workspace."""
from contextlib import ExitStack
from pathlib import Path
import tempfile
import threading

from roadmap_lab import Lab, nonce
from run_tool_profiles import RunTools
from work_checkpoint import receipt, work_actions


def trial(changed):
    with tempfile.TemporaryDirectory(prefix="resume-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        lead = lab.account(stack, "lead", "8291", "pi")
        member = lab.account(stack, "worker", "8292", "pi")
        for api in (lead, member):
            api.RequestHandlerClass = RunTools
            api.required = "project_work"
        source, draft, final = nonce(), nonce(), nonce()
        path = "report.csv"
        saved, release = threading.Event(), threading.Event()
        result = dict(action="submit", evidence=nonce())
        started = []

        def leader(api, req, turns):
            if len(lab.board()["orders"]) == 1:
                return dict(action="wait", note=nonce(), actions=[
                    dict(action="create", owner=member.owner, outcome=nonce(), acceptance=nonce(),
                         scope=nonce(), write_paths=[path])])
            return dict(action="wait", note=nonce())

        def worker(api, req, turns):
            n = len(turns)
            if n == 1:
                assert "checkpoint" in work_actions(req)
                b = lab.board()
                child = b["orders"][1]
                started.append(child["run"])
                if len(started) == 1:
                    return "write", dict(path=path, content=draft)
                assert len(started) == 2 and started[0] != started[1]
                assert (workspace(b["instance"], started[1]) / path).read_text() == (source if changed else draft)
                return "write", dict(path=path, content=final)
            if len(started) == 1:
                if n == 2:
                    return "project_work", dict(action="checkpoint", request_id=nonce())
                assert n == 3
                api.file = receipt(turns[-1])["file_checkpoint"]
                saved.set()
                assert release.wait(30)
                return dict(action="wait", note=nonce())
            if n == 2:
                return "project_work", dict(action="preview", result=result)
            if n == 3:
                preview = receipt(turns[-1])
                return "project_work", dict(action="confirm", request_id=nonce(), result=result,
                                            review_id=preview["review_id"])
            assert n == 4 and receipt(turns[-1])["status"] == "accepted"
            return dict(action="wait", note=nonce())

        def workspace(uid, run):
            return lab.root / "data" / "snapshots" / "runs" / uid / run

        lead.script, member.script = leader, worker
        with lab.serve() as daemon:
            lab.new_project("a", {path: source})
            for agent, profile in ((lead.owner, "lead"), (member.owner, "worker")):
                lab.profile(profile)
                lab.spawn(agent)
                lab.write(action="join", agent=agent, harness="pi", profile_id=profile, revision=1)
            lab.write(action="leader", agent=lead.owner)
            lab.write(action="create", outcome=nonce(), scope=nonce(), acceptance=nonce(),
                      dispatch_intent="execute", write_paths=[path])
            try:
                board = lab.until(lab.board, lambda _: saved.is_set(), 35)
                child = board["orders"][1]
                original = workspace(board["instance"], started[0]) / path
                assert original.read_text() == draft
                daemon.kill()
                daemon.wait(10)
            finally:
                release.set()

        with lab.serve():
            board = lab.until(lab.board, lambda b: b["orders"][1].get("reconciliation"), 12)
            assert board["orders"][1]["reconciliation"] == started[0]
            history = lambda: lab.work(action="run.history", order_id=child["id"])["items"]
            first, = history()
            assert first["attempt"]["state"] == "unknown"
            held = first["attempt"]["retry"]
            assert held["phase"] == "unknown" and held["spent_micros"] is None and not held["extra"]
            assert first["attempt"]["file_checkpoint"]["pinned"] and len(started) == 1
            if changed:
                original.write_text(nonce())
            req = dict(action="run.reconcile", id=child["id"], run=started[0], no_effect=True,
                       note=nonce(), version=board["version"], expected_instance=board["instance"], request_id=nonce())
            ready = lab.work(**req)
            assert ready["state"] == "READY" and lab.work(**req) == ready
            board = lab.until(lab.board, lambda b: b["orders"][1]["state"] == "SUBMITTED", 30)
            first, second = history()
            assert len(started) == 2 and second["run"] == started[1]
            assert first["attempt"]["retry"] == held
            assert second["attempt"]["retry"]["phase"] == "finished"
            assert second["attempt"]["retry"]["extra"] is False
            assert second["claim"]["input"] == first["claim"]["input"]
            restored = second["claim"]["file_resume"]
            if changed:
                assert restored == dict(status="original_input", reason="files_changed")
            else:
                assert restored["status"] == "restored" and restored["from_run"] == started[0]
                assert restored["draft"] == member.file["draft"]
            assert first["attempt"]["file_checkpoint"]["pinned"] == changed
            submitted = board["orders"][1]["snapshot_id"]
            out = lab.api("snapshots", action="restore", project="a", id=submitted, request_id=nonce())
            assert (Path(out["path"]) / path).read_text() == final
            assert (lab.home / "input-a" / path).read_text() == source
            print("Unknown, explicit check, one successor, verified", restored["status"], "and submitted", flush=True)


if __name__ == "__main__":
    trial(False)
    trial(True)
