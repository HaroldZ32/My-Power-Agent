"""Exercise the local pre-acceptance copy with a structured submission and no chat turn."""
import argparse
from contextlib import ExitStack, closing
from pathlib import Path
import re
import shlex
import sqlite3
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


def desk(lab, stack, with_session):
    if not with_session:
        return setup(lab, stack, None)
    # The no-chat control has no session to reauthorize. Seed only an opaque
    # empty session for the second run, while its disposable daemon is down.
    chat = lab.account(stack, "desk", "0", "pi")
    with lab.serve() as daemon:
        lab.profile("desk")
        lab.service("secretary", "desk")
        page = lab.api("secretary", action="personal.list")
    assert daemon.poll() is not None and not page["session"]
    session = nonce()
    addr = page["peer"]["address"]
    fingerprint = page["model"]["fingerprint"]
    db_path = lab.home / "state/mailbox.sqlite3"
    with closing(sqlite3.connect(db_path.as_uri() + "?mode=rw", uri=True)) as db, db:
        db.execute("INSERT INTO chat_sessions(identity,session,fingerprint) VALUES(?,?,?)",
                   (addr["identity"], session, fingerprint))
    stack.enter_context(lab.serve())
    fresh = lab.api("secretary", action="personal.list")
    assert fresh["session"] == session and fresh["peer"]["address"] == addr
    assert fresh["model"]["fingerprint"] == fingerprint and not fresh["items"]
    return chat


def unrelated_write(lab, tty, other, submitted, view, with_session):
    before = lab.board(PROJECT)
    other_before = lab.board(other)
    if with_session:
        # Capture the intervening masked frame, even if the next redraw wins
        # the race with capture-pane. A match on the old trial alone is stale.
        wire = lab.home / "screens"
        wire.touch(mode=0o600)
        tty.run("pipe-pane", "-O", "cat > " + shlex.quote(str(wire)))
    lab.write(other, action="automatic", on=not other_before["automatic"])
    assert lab.board(other)["version"] > other_before["version"]
    if with_session:
        def masked():
            # Ratatui may reposition the cursor between wide characters.
            plain = re.sub(rb"\x1b\[[0-9;:?]*[a-zA-Z]", b"", wire.read_bytes())
            return "重新核对验收".encode() in plain

        try:
            lab.until(masked, bool, timeout=6)
        finally:
            tty.run("pipe-pane")
        tty.wait("本机试用目录", also=(view.parent.name[:12], submitted["id"], "仍待验收", "退回"),
                 absent=("立即交付", "验收通过"))
    else:
        tty.wait("验收页已失效", absent=("本机试用目录", view.parent.name[:12], "立即交付"))
    after = lab.board(PROJECT)
    assert after["instance"] == before["instance"] and after["version"] == before["version"]
    assert after["project_version"] == before["project_version"] and after["orders"][0] == submitted
    assert not lab.work(PROJECT, action="delivery.list")["items"]
    assert list((lab.home / "data/snapshots/views").glob("*/*/login.py")) == [view]
    assert not (lab.home / (PROJECT + "-v2")).exists()


def exercise(lab, with_session=False):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        chat = desk(lab, stack, with_session)
        goal = create_goal(lab)
        other, agent = "other", "724567"
        lab.new_project(other)
        lab.spawn(agent)
        lab.write(other, action="join", agent=agent, harness="pi", profile_id="engineering", revision=1)
        lab.write(other, action="leader", agent=agent)
        start_goal(lab, engine, goal)
        with Terminal(lab).open("zh", 146, 48) as tty:
            draft = nonce()
            tty.paste(draft)
            submitted = submitted_goal(lab)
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
            edit = nonce()
            view.write_text(edit)
            unrelated_write(lab, tty, other, submitted, view, with_session)
            assert view.read_text() == edit
            tty.keys("Escape")
            tty.wait(draft, also=("待你验收 1",), absent=("验收页已失效", "本机试用目录", "重新核对验收"))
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
            print("Unrelated write, review", "restored" if with_session else "retired",
                  "and edited trial isolated from approved delivery", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--with-session", action="store_true")
    with TemporaryDirectory(prefix="mpa-home-trial-") as tmp:
        exercise(Lab(Path(tmp)), parser.parse_args().with_session)
