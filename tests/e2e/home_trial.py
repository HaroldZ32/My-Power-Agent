"""Exercise the local pre-acceptance copy with a structured submission and no chat turn."""
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory

from assignment_chat import LEAD
from first_project import PROJECT, login_workflow
from model_meeting import CHECK, DEV, QA
from personal_tools import setup
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def create_goal(lab):
    lab.profile("engineering")
    lab.new_project(PROJECT, {"verify_login.py": CHECK, "login.py": "# stub"})
    for agent in (LEAD, DEV, QA):
        lab.spawn(agent)
        lab.write(PROJECT, action="join", agent=agent, harness="pi", profile_id="engineering", revision=1)
    lab.write(PROJECT, action="leader", agent=LEAD)
    return lab.write(PROJECT, action="create", outcome=nonce(), scope=nonce(), acceptance=nonce(),
                     write_paths=["login.py"], require_independent=True)["id"]


def start_goal(lab, engine, goal):
    login_workflow(lab, engine, goal, LEAD, DEV, QA)
    lab.write(PROJECT, action="automatic", on=True)


def submitted_goal(lab):
    b = lab.until(lambda: lab.board(PROJECT), lambda v: v["orders"][0]["state"] in
                  ("SUBMITTED", "FAILED", "CANCELLED"), timeout=45)
    goal = b["orders"][0]
    assert goal["state"] == "SUBMITTED", goal.get("note")
    return goal


def exercise(lab):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        chat = setup(lab, stack, None)
        start_goal(lab, engine, create_goal(lab))
        with Terminal(lab).open("zh", 146, 48) as tty:
            draft = nonce()
            tty.paste(draft)
            submitted_goal(lab)
            tty.wait("待你验收 1", also=(draft,))
            tty.keys("F6")
            tty.wait("生成本机试用副本", also=("仅验收", "退回"))
            tty.keys("t")
            screen = tty.wait("本机试用目录", also=("仍待验收", "退回"))
            view, = (lab.home / "data/snapshots/views").glob("*/*/login.py")
            assert view.parent.name[:12] in screen and view.read_text() != "# stub"
            assert not lab.work(PROJECT, action="delivery.list")["items"]
            assert lab.board(PROJECT)["orders"][0]["state"] == "SUBMITTED"
            # The disposable copy is never used as the approved version.
            original = view.read_bytes()
            view.write_text(nonce())
            tty.keys("Escape")
            tty.wait(draft, also=("待你验收 1",))
            tty.keys("F6")
            tty.wait("待批目录交付单")
            tty.keys("d")
            tty.wait("立即交付", also=("已验收版本",))
            tty.keys("y")
            dst = lab.home / (PROJECT + "-v2")
            tty.wait("本机交付完成", timeout=25, also=(draft, dst.name))
            order, = lab.work(PROJECT, action="delivery.list")["items"]
            assert order["state"] == "SUCCEEDED" and order["attempt"] == 1
            assert order["receipt"]["operation_id"] == order["operation_id"]
            assert (dst / "login.py").read_bytes() == original
            assert (lab.home / ("input-" + PROJECT) / "login.py").read_text() == "# stub"
            assert not chat.posts and engine.checked == 7
            print("Private trial before acceptance, edited trial isolated from approved delivery", flush=True)


if __name__ == "__main__":
    with TemporaryDirectory(prefix="mpa-home-trial-") as tmp:
        exercise(Lab(Path(tmp)))
