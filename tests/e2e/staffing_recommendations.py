"""Compare two private Pi sources without contacting either endpoint."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    actions = 0

    def submit(tty, text):
        nonlocal actions
        tty.paste(text)
        tty.keys("Enter")
        actions += 1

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
            assert "price" not in preview["evidence"] and "budget" not in preview["suggestion"]
            assert all("micros_per_call" not in m and not m["issue"] for m in preview["models"][:2])
            legacy = dict(kind="recommend", members=2, budget=dict(currency="CNY", max_per_call_micros=0, quotes=[]))
            result = lab.request("secretary", dict(step="recommend", plan=legacy, **query), code=400)
            assert "upgrade_client_staffing_prices_retired" in str(result)
            assert not lab.board()["seats"]
            with Terminal(lab).open("zh", 32, 12) as tty:
                tty.project_view()
                submit(tty, "看看谁有空，给我安排一个负责人和两名工程成员。")
                tty.wait("Ctrl+Y 核对")
                draft = dict(action="draft", project="a", expected_instance=instance, step="current")
                proposal = lab.api("secretary", **draft)
                assert len(proposal["preview"]["added"]) == 3 and proposal["preview"]["leader"]
                assert not lab.board()["seats"]
                submit(tty, "取消")
                lab.until(lambda: lab.api("secretary", **draft),
                          lambda current: current["status"] == "cancelled")
                # Explicit recommendation still opens the editable comparison.
                submit(tty, "推荐团队")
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
                submit(tty, "Recommend a team")
                assert "alpha@1" in tty.wait("Ready to review")
                tty.keys("Right")
                page = tty.wait("bravo@1")
                assert all(token not in page for token in ("Max/call", "No quote", "Quoted cost", "price"))
                tty.keys("Left")
                tty.wait("alpha@1")
                tty.keys("Enter")
                tty.wait("Enter Review")
                tty.keys("Enter")
                tty.wait("Y Apply")
                assert not lab.board()["seats"] and not lab.api("secretary", step="list", **query)["history"]
                tty.keys("Y")
                actions += 1
                tty.wait("Receipt")
                board = lab.board()
                assert len(board["seats"]) == 3 and board["leader"] in board["seats"]
                assert not board["automatic"] and not board["orders"]
                for slot in board["seats"].values():
                    assert slot["profile_id"] == "alpha" and slot["source_ref"] == lab.refs["alpha"]
                applied = len(lab.api("secretary", step="list", **query)["history"])
                assert applied == 1
        with lab.serve():
            assert lab.board()["seats"] == board["seats"]
            assert not left.calls and not right.calls and not left.posts and not right.posts
            assert not lab.work(action="run.history")["items"]
    print("AUTONOMY " + json.dumps(dict(user_actions=actions, model_requests=left.posts + right.posts,
                                        approvals=applied, dispatches=0, roots=0, runs=0)))
    print("Pi profiles · EN/中文 32x12, unpriced models, editable review, exact source, restart, zero calls OK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V08"], default="V08")
    parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-compare-") as root:
        exercise(Lab(Path(root)))
