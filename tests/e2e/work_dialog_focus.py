"""Exercise rework focus in a real terminal using Pi loopback and no chat turn."""
import argparse
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory

from first_project import PROJECT, login_workflow
from lib.dialog_refresh import refresh_gate
from model_meeting import CHECK, DEV, LEAD, OPS, QA
from personal_tools import setup
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


OTHER = "other"


def prepare(lab, engine):
    lab.profile("engineering")
    lab.new_project(OTHER)
    lab.new_project(PROJECT, {"verify_login.py": CHECK, "login.py": "# stub"})
    for project, agents in ((OTHER, (OPS,)), (PROJECT, (LEAD, DEV, QA))):
        for agent in agents:
            lab.spawn(agent)
            lab.write(project, action="join", agent=agent, harness="pi",
                      profile_id="engineering", revision=1)
        lab.write(project, action="leader", agent=agents[0])
        assert not lab.board(project)["automatic"]
    goal = lab.write(PROJECT, action="create", outcome=nonce(), scope=nonce(),
                     acceptance=nonce(), write_paths=["login.py"], require_independent=True)
    login_workflow(lab, engine, goal["id"], LEAD, DEV, QA)
    lab.write(PROJECT, action="automatic", on=True)
    board = lab.until(lambda: lab.board(PROJECT), lambda b: b["orders"][0]["state"] in
                      ("SUBMITTED", "FAILED", "CANCELLED"), timeout=45)
    assert board["orders"][0]["state"] == "SUBMITTED"
    # The final confirmation must only return the original submission, never
    # start a second host or depend on the timing of a follow-up run.
    lab.write(PROJECT, action="automatic", on=False)
    return lab.board(PROJECT)


def edit(tty, marker):
    tty.wait("选择操作", also=("退回修改",), absent=("仅验收",))
    tty.keys("Down", "Enter")
    tty.wait("退回修改", also=("Enter 继续",), absent=("处理中…",))
    tty.paste(marker)
    tty.wait(marker, also=("退回修改", "Enter 继续"), absent=("已刷新",))


def confirm(tty, marker, order):
    tty.keys("Enter")
    tty.wait("Y 确认", also=("退回修改", marker, order), absent=("已刷新", "Enter 继续"))


def rotate_epoch(lab, tty, marker, gate=None):
    # A work_boards commit rotates the global view epoch even when the open
    # project's authorization, order and version have not changed. The
    # refresh receipt is our barrier, so a stale frame cannot pass the test.
    if gate:
        gate.armed.set()
    lab.write(OTHER, action="create", outcome=nonce(), scope=nonce(),
              acceptance=nonce(), write_paths=[nonce()])
    if gate:
        assert gate.blocked.wait(8), "terminal did not reach the refresh barrier"
        tty.wait("处理中…", timeout=4, absent=("已刷新", marker, "Y 确认"))
        tty.keys("Enter", "Y")
        gate.release.set()
    frame = tty.wait("已刷新", absent=("处理中…",))
    assert all(s in frame for s in ("退回修改", marker, "Enter 继续")), frame[-1800:]
    assert "Y 确认" not in frame


def exercise(lab, changed, queued):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        chat = setup(lab, stack, None)
        before = prepare(lab, engine)
        root = before["orders"][0]
        gate = stack.enter_context(refresh_gate(lab)) if queued else None
        env = [f"MPA_ADMIN_SOCKET={gate.server_address}"] if gate else []
        with Terminal(lab).open("zh", 162, 46, pane_env=env) as tty:
            tty.wait("待你验收 1", also=("F6", PROJECT))
            tty.keys("F6")
            tty.wait("仅验收", also=("退回", root["id"]))
            tty.keys("r")
            draft = nonce()
            edit(tty, draft)
            if changed:
                # A different client returns this exact version first. None
                # of the terminal's pending approval can follow the new state.
                confirm(tty, draft, root["id"])
                winner = nonce()
                lab.write(PROJECT, action="rework", id=root["id"], note=winner)
                tty.wait("工单已变化，请重新选择", absent=(draft, "Y 确认", "Enter 继续", "处理中…"))
                tty.keys("y", "F8")
                # Wait for a receipt after y, not another capture of the same frame.
                tty.wait("F8 恢复鼠标", absent=(draft, "Y 确认", "Enter 继续", "处理中…"))
                after = lab.board(PROJECT)
                order = after["orders"][0]
                assert order["id"] == root["id"] and order["state"] == "READY"
                feedback, = order["feedback"]
                assert feedback["note"] == winner and feedback["version"] == root["version"]
                assert after["orders"][1:] == before["orders"][1:]
                assert after["project_version"] == before["project_version"]
                assert not chat.posts and engine.checked == 7
                print("Changed submission retired the old editor and confirmation")
                return
            rotate_epoch(lab, tty, draft)
            confirm(tty, draft, root["id"])
            tty.keys("Escape")
            tty.wait(root["id"], absent=("Y 确认", draft, "Enter 继续"))
            assert lab.board(PROJECT)["orders"] == before["orders"]

            tty.keys("Enter")
            # Opaque, random multi-byte input exercises UTF-8 cursor restoration.
            note = "".join(chr(0x4E00 + int(d, 16)) for d in nonce()[:10])
            edit(tty, note)
            confirm(tty, note, root["id"])
            # Revalidating a draft must not carry an old approval forward.
            rotate_epoch(lab, tty, note, gate)
            # This fresh edit must follow the queued keys and append to the
            # exact old text. A transient editor frame alone proves neither.
            suffix = nonce()[:8]
            tty.paste(suffix)
            note += suffix
            tty.wait(note, also=("退回修改", "Enter 继续"), absent=("Y 确认", "处理中…"))
            assert lab.board(PROJECT)["orders"] == before["orders"]
            confirm(tty, note, root["id"])
            tty.keys("y")
            # This fixture intentionally pauses automatic claims. Poll only
            # the submitted order, not the board's scheduler health.
            lab.until(lambda: lab.board(PROJECT)["orders"][0]["state"],
                      lambda state: state != "SUBMITTED", timeout=8)
            after = lab.board(PROJECT)
            order = after["orders"][0]
            assert order["id"] == root["id"] and order["state"] == "READY"
            feedback, = order["feedback"]
            assert feedback["note"] == note and feedback["version"] == root["version"]
            assert feedback["snapshot"] == root["snapshot_id"]
            assert after["orders"][1:] == before["orders"][1:]
            assert after["project_version"] == before["project_version"]
            assert not chat.posts and engine.checked == 7
            if queued:
                print("Enter and Y during inbox refresh inert, fresh edit and confirmation applied")
            print("Rework draft preserved, old confirmation retired, cancel inert, one return")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--changed", action="store_true",
                       help="check invalidation when another client returns this submission")
    modes.add_argument("--queued", action="store_true",
                       help="queue Enter and Y while the terminal waits for a fresh inbox")
    args = parser.parse_args()
    with TemporaryDirectory(prefix="mpa-work-dialog-") as tmp:
        exercise(Lab(Path(tmp)), args.changed, args.queued)
