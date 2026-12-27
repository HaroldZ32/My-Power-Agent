"""Empty home project to a reviewed local export. Pi and tmux, no external providers."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from assignment_chat import LEAD
from first_project import PROJECT, login_workflow
from model_meeting import CHECK, CHECKS, DEV, MODULE, QA
from personal_tools import setup
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        api = setup(lab, stack, proposed)
        lab.profile("engineering")
        api.tool = "chat_project"
        with Terminal(lab).open("zh", 145, 52) as tty:
            for accept in (False, True):
                send(api, tty, "从零新建 my-app，我要能交到本机的版本。", project=PROJECT,
                     action="create", versioned=True)
                req = pending(lab, tty)
                tty.wait("空白快照项目", also=("本机导出",))
                assert req["effect"]["workspace_mode"] == "managed_snapshot"
                assert not lab.cli("mpa_project", "--json", "list")["projects"]
                if not accept:
                    tty.keys("n")
                    tty.wait("已拒绝")
                    assert not lab.cli("mpa_project", "--json", "list")["projects"]
            ready = approve(lab, api, tty, req)["result"]
            assert ready["workspace_mode"] == "managed_snapshot"
            lab.api("secretary", action="personal.decide", id=req["id"], revision=req["revision"],
                    decision="approve", review_id=req["review_id"])
            board = lab.board(PROJECT)
            assert not board["orders"] and not board["automatic"] and not engine.posts
            assert ready["instance"] == board["instance"]
            assert not (lab.root / "data" / "workspaces" / PROJECT).exists()
            baseline = lab.work(PROJECT, action="version.get", revision=1)
            assert not baseline.get("approved_revision")
            print("PASS empty baseline, refusal, approval and replay", flush=True)

            # Use the existing verification fixture to exercise real file writes and QA.
            for agent in (LEAD, DEV, QA):
                lab.spawn(agent)
                lab.write(PROJECT, action="join", agent=agent, harness="pi", profile_id="engineering", revision=1)
            lab.write(PROJECT, action="leader", agent=LEAD)
            api.tool = "chat_goal"
            send(api, tty, "给 my-app 安排登录锁定和独立复验。", project=PROJECT,
                 action="create", outcome="Implement lockout",
                 scope="Login and test", write_paths=["login.py", "verify_login.py"],
                 acceptance="Lock for ten minutes after five failures", verification=CHECKS,
                 require_independent=True)
            goal = approve(lab, api, tty, pending(lab, tty))["result"]["goal"]
            stages, evidence = login_workflow(lab, engine, goal, LEAD, DEV, QA, add_checks=True)
            send(api, tty, "开工，最多五次。", action="run", project=PROJECT, max_calls=5)
            approve(lab, api, tty, pending(lab, tty))
            order = lab.until(lambda: lab.board(PROJECT)["orders"][0],
                              lambda o: o["state"] == "SUBMITTED", timeout=90)
            assert order["result"] == evidence and len(stages) == 5
            send(api, tty, "验收 my-app 这版。", project=PROJECT, action="accept", note="Tests verified")
            approved = approve(lab, api, tty, pending(lab, tty))["result"]
            assert approved["approved_revision"] == 2
            print("PASS independent verification and version promotion", flush=True)

            api.tool = "chat_delivery"
            dest = lab.home / (PROJECT + "-v2")
            send(api, tty, "把 my-app 验收的版本交到本机。", project=PROJECT, action="publish", method="directory")
            req = pending(lab, tty)
            assert not dest.exists()
            assert req["effect"]["order"]["destination"] == str(dest)
            assert req["effect"]["order"]["source"]["revision"] == 2
            result = approve(lab, api, tty, req)["result"]
            assert result["status"] == "SUCCEEDED" and result["method"] == "directory"
            assert (dest / "login.py").read_text() == MODULE.format(revision="first")
            assert (dest / "verify_login.py").read_text() == CHECK
            print("PASS reviewed local delivery of the verified files", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-empty-delivery-") as home:
        exercise(Lab(Path(home)))
