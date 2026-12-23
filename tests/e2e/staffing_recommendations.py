"""Compare two private Pi sources without contacting either endpoint."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with ExitStack() as stack:
        left = lab.account(stack, "alpha", "7911", "pi")
        right = lab.account(stack, "bravo", "7912", "pi")
        with lab.serve():
            lab.new_project("a")
            for agent in ("7911", "7912", "7913", "7914"):
                lab.spawn(agent)
            lab.profile("alpha")
            lab.profile("bravo")
            instance = lab.board()["instance"]
            query = dict(action="staffing", project="a", expected_instance=instance)
            preview = lab.api("secretary", step="recommend", plan=dict(kind="recommend", members=2), **query)
            profiles = [m["runtime"] for m in preview["models"]]
            assert profiles[0]["model"] == profiles[1]["model"]
            assert profiles[0]["source_ref"] != profiles[1]["source_ref"]
            assert preview["people"][-1]["selected"] is False
            assert preview["evidence"]["price"] is None
            assert not lab.board()["seats"]
            with Terminal(lab).open("zh", 32, 12) as tty:
                tty.project_view()
                tty.paste("看看谁有空，给我安排一个负责人和两名工程成员。")
                tty.keys("Enter")
                tty.wait("Ctrl+Y 核对")
                draft = dict(action="draft", project="a", expected_instance=instance, step="current")
                proposal = lab.api("secretary", **draft)
                assert len(proposal["preview"]["added"]) == 3 and proposal["preview"]["leader"]
                assert not lab.board()["seats"]
                tty.paste("取消")
                tty.keys("Enter")
                lab.until(lambda: lab.api("secretary", **draft),
                          lambda current: current["status"] == "cancelled")
                # Explicit recommendation still opens the editable comparison.
                tty.paste("推荐团队")
                tty.keys("Enter")
                tty.wait("人选与模型建议")
                tty.keys("Y")
                tty.wait("可选入草稿")
                assert not lab.board()["seats"]
                tty.keys("M")
                tty.wait("按需席位")
                tty.keys("Escape")
                tty.wait("人选与模型建议")
                tty.keys("Escape")
                tty.wait("项目组队")
            with Terminal(lab).open("en", 100, 32) as tty:
                tty.project_view()
                tty.paste("Recommend a team")
                tty.keys("Enter")
                assert "alpha@1" in tty.wait("Ready to review")
                tty.keys("b")
                tty.wait("Max/call")
                tty.paste("CNY 0.10")
                tty.keys("Enter")
                tty.wait("Waiting for people or a model")
                assert "No quote" in tty.wait("CNY 0.1")
                tty.keys("p")
                tty.wait("Quoted cost")
                tty.paste("0.11")
                tty.keys("Enter")
                tty.wait("Over budget")
                tty.keys("Right")
                tty.wait("bravo@1")
                tty.keys("p")
                tty.wait("Quoted cost")
                tty.paste("0.09")
                tty.keys("Enter")
                assert "bravo@1" in tty.wait("Ready to review")
                tty.keys("Enter")
                tty.wait("Enter Review")
                tty.keys("Enter")
                tty.wait("Y Apply")
                assert not lab.board()["seats"] and not lab.api("secretary", step="list", **query)["history"]
                tty.keys("Y")
                tty.wait("Receipt")
                board = lab.board()
                assert len(board["seats"]) == 3 and board["leader"] in board["seats"]
                assert not board["automatic"] and not board["orders"]
                for slot in board["seats"].values():
                    assert slot["profile_id"] == "bravo" and slot["source_ref"] == lab.refs["bravo"]
                assert len(lab.api("secretary", step="list", **query)["history"]) == 1
        with lab.serve():
            assert lab.board()["seats"] == board["seats"]
            assert not left.calls and not right.calls
    print("Pi profiles · EN/中文 32x12, quote filtering, editable review, exact source, restart, zero calls OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-compare-") as root:
        exercise(Lab(Path(root)))
