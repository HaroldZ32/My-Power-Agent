"""Stay in the secretary conversation until it reports a verified submission."""
from pathlib import Path
import tempfile

from first_project import PROJECT
from goal_chat import integrated
from personal_tools import turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def handoff(lab, api, tty):
    calls = api.posts
    draft = "leave this unsent"
    tty.paste(draft)
    tty.wait("待你验收 1", also=("F6", PROJECT, draft), timeout=90)
    assert lab.board(PROJECT)["orders"][0]["state"] == "SUBMITTED"
    dest = lab.home / (PROJECT + "-v2")
    tty.keys("F6")
    tty.wait("仅验收", also=("待批目录交付单", dest.name, "验证人", "Verified login module"))
    tty.keys("Escape")
    tty.wait(draft, also=("待你验收 1",), absent=("仅验收",))
    assert not lab.work(PROJECT, action="delivery.list")["items"]
    assert lab.board(PROJECT)["orders"][0]["state"] == "SUBMITTED"
    tty.keys("F6")
    tty.wait("待批目录交付单")
    peer = Terminal(lab)
    peer.args[2] = str(lab.home / "second.sock")
    with peer.open("zh", 130, 40):
        peer.wait("待你验收 1")
        peer.keys("F6")
        peer.wait("仅验收")
        peer.keys("r")
        peer.wait("选择操作", also=("退回修改",), absent=("仅验收",))
        tty.keys("d")
        tty.wait("立即交付", also=(dest.name, "已验收版本"))
        assert lab.work(PROJECT, action="version.get", revision=2)["approved_revision"] == 2
        tty.keys("Escape")
        tty.wait("待批交付 1", also=(draft,), absent=("立即交付", "待你验收"))
        # The linked view saved a copy of the home screen before acceptance.
        peer.keys("Escape")
        peer.wait("I 输入", also=("已验收",), absent=("选择操作", "待用户验收", "处理中…"))
        peer.keys("Escape")
        peer.wait("发消息给秘书", also=("待批交付 1",), absent=("待你验收",))
    pending, = lab.work(PROJECT, action="delivery.list")["items"]
    assert pending["state"] == "WAITING_APPROVAL" and not dest.exists()
    tty.keys("F6")
    tty.wait("立即交付", also=(dest.name, pending["id"]))
    tty.keys("y")
    tty.wait("本机交付完成", also=(dest.name, draft), absent=("待批交付", "待你验收"), timeout=30)
    done, = lab.work(PROJECT, action="delivery.list")["items"]
    assert done["id"] == pending["id"] and done["state"] == "SUCCEEDED" and done["attempt"] == 1
    assert done["source"]["revision"] == 2 and (dest / "login.py").is_file()
    assert api.posts == calls and not turns(lab)["pending"]
    print("Home review, deferred delivery and one directory receipt without another chat turn")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-home-review-") as root:
        integrated(Lab(Path(root)), home_review=handoff)
