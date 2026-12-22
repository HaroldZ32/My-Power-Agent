"""E2. Two real terminals, one persisted offline window and separate receipts."""
import contextlib
from pathlib import Path
import subprocess
import tempfile
import time

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def quit_client(tty):
    tty.keys("C-c")
    for _ in range(100):
        status = subprocess.run([*tty.args, "has-session"], cwd=tty.lab.home,
                                env=tty.lab.env, capture_output=True, timeout=4)
        if status.returncode:
            return
        time.sleep(.05)
    raise AssertionError("terminal did not exit")


def run(lab):
    one, two = Terminal(lab), Terminal(lab)
    two.args[2] = str(lab.home / "terminal-two.sock")

    def latest():
        return lab.api("secretary", action="briefing.get")

    with lab.serve():
        lab.new_project("a")
        lab.spawn("8392")
        lab.write(action="join", agent="8392", harness="pi")
        lab.write(action="leader", agent="8392")
        lab.new_project("b")
        for project in ("a", "b"):
            status = lab.api("secretary", action="status")
            lab.api("secretary", action="access", project=project, enabled=True,
                    instance=lab.board(project)["instance"], version=status["version"])
            view = lab.api("secretary", action="briefing.settings", project=project)
            lab.api("secretary", action="briefing.set", project=project,
                    expected_instance=view["instance"], version=view["version"], enabled=True,
                    policy_version=view["policy_version"], request_id=nonce())
        reader = lab.pair("read-only")
        allowed = lab.pair("orders", "briefing_read")
        admin = (lab.root / "state" / "admin.token").read_text().strip()
        enter = dict(action="presence.open", session=nonce()+nonce(), client="terminal")
        lab.request("secretary", enter, token=reader, code=401)
        lab.request("secretary", enter, token=admin, code=400)
        lab.request("conversation", dict(enter, project="a"), token=allowed, code=400)
        with one.open("zh", 108, 33):
            one.keys("C-b")
            one.wait("暂无上线简报")
            quit_client(one)
        work = lab.write(action="create", scope="test", outcome="Inspect first run", acceptance="Reviewed")
        orders = [lab.write(action="create", scope="test", outcome=f"Page {index}", acceptance="Verified")
                  for index in range(50)]
        lab.api("secretary", action="track", project="b", request_id=nonce(), text="Withdraw project B")
        # No client pulses. Background reads do not open a foreground lease.
        for _ in range(13):
            assert not latest()["items"]
            time.sleep(1)
    with lab.serve():
        board = lab.board()
        with contextlib.ExitStack() as stack:
            for tty in [one, two]:
                stack.enter_context(tty.open("zh", 108, 33))
                tty.wait("查看上线简报")
            b = lab.until(latest, lambda v: v.get("delivered_ms"), timeout=5)
            assert b["read_ms"] is None and b["next"] == 50 and len(b["items"]) == 50
            assert b["items"][0]["project"] == "b"
            resume = dict(action="briefing.get", briefing_id=b["id"], offset=b["next"])
            last = lab.api("secretary", **resume)
            assert [i["object"] for i in last["items"]] == [orders[0]["id"], work["id"]]
            assert last["next"] is None
            lookup = dict(action="briefing.get", project="a", briefing_id=b["id"])
            lab.request("conversation", lookup, token=reader, code=403)
            view = lab.request("conversation", lookup, token=allowed)
            assert view["items"][0]["object"] == orders[-1]["id"] and view["next"] == 50
            end = lab.request("conversation", dict(lookup, offset=view["next"]), token=allowed)
            assert [i["object"] for i in end["items"]] == [work["id"]] and end["next"] is None
            for page in (view, end):
                assert all(k not in str(page) for k in ["read_ms", "delivered_ms", "source", "since_ms",
                                                       "event_id", "Withdraw project B"])
            assert latest()["read_ms"] is None
            for tty in [one, two]:
                tty.type("未发送的草稿")
                tty.keys("C-b")
                tty.wait("上线简报", also=[b["id"], "下一页"])
                tty.keys("Escape")
                tty.wait("未发送的草稿")
            assert latest()["read_ms"] is None
            # A different client removes the first row. Both readers must
            # retain their place and see both unseen orders in project A.
            status = lab.api("secretary", action="status")
            lab.api("secretary", action="access", project="b", enabled=False,
                    instance=lab.board("b")["instance"], version=status["version"])
            assert all(row["project"] == "a" for row in latest()["items"])
            resumed = lab.api("secretary", **resume)
            assert [i["object"] for i in resumed["items"]] == [orders[0]["id"], work["id"]], (
                "second page size after revocation", len(resumed["items"]))
            assert resumed == last
            for tty in [one, two]:
                tty.keys("C-b")
                tty.wait("上线简报", also=[b["id"], orders[0]["id"], work["id"]])
                tty.keys("Escape")
                tty.wait("未发送的草稿")
            opened = lab.until(latest, lambda v: v.get("read_ms"), timeout=5)
            assert opened["id"] == b["id"] and opened["delivered_ms"] == b["delivered_ms"]
            assert lab.board() == board
            for tty in [one, two]:
                quit_client(tty)
        print("Two terminals, same briefing across restart and mid-page revocation. Delivery, read and business state are independent.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="presence-") as folder:
        run(Lab(Path(folder)))
