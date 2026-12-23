"""Select a thinking level for one seat without modifying the shared login."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab):
    lab.env.update(TERM="xterm-256color")
    with ExitStack() as stack:
        api = lab.account(stack, "reasoning", "8521", "pi")
        source = lab.home / "private-reasoning" / "models.json"
        spec = json.loads(source.read_text())
        spec["providers"]["fixture"]["models"][0]["reasoning"] = True
        source.write_text(json.dumps(spec))
        lab.refs["reasoning"] = lab.import_login("reasoning")
        with lab.serve():
            lab.new_project("a")
            lab.profile("reasoning")
            for agent in ["8521", "8522"]:
                lab.spawn(agent)
                lab.write(action="join", agent=agent, harness="pi", profile_id="reasoning", revision=1)
            lab.write(action="leader", agent="8521")
            before = lab.board()
            with Terminal(lab).open("en", 104, 30) as tty:
                tty.project_view()
                tty.keys("BTab", "Down", "Down", "Down", "Enter")
                tty.wait("On demand")
                tty.keys("Enter")
                tty.wait("Change model")
                tty.wait("Change effort", 3)
                tty.paste("Change effort")
                tty.keys("Enter")
                tty.wait("high")
                tty.keys("Escape")
                tty.wait("Change effort")
                assert lab.board()["version"] == before["version"]
                tty.keys("Enter")
                tty.wait("high")
                tty.paste("high")
                tty.keys("Enter")
                review = tty.wait("New settings")
                assert "high" in review and api.secret not in review
                tty.keys("Y")
                tty.wait("Profile saved")
                assert lab.board()["version"] == before["version"]
                tty.keys("Enter")
                assert "high" in tty.wait("Review changes")
                tty.keys("Y")
                tty.wait("batch")
            after = lab.board()
            first = after["seats"]["8521"]
            assert first["effort"] == "high" and first["model"] == "fixture/bench"
            assert first["source_ref"] == before["seats"]["8521"]["source_ref"]
            assert first["profile_id"] != "reasoning"
            assert after["seats"]["8522"] == before["seats"]["8522"]
            assert len(lab.api("models", action="list")["profiles"]) == 2
            assert api.calls == 0
        with lab.serve():
            assert lab.board()["seats"] == after["seats"]
            lab.spawn("8523")
            with Terminal(lab).open("en", 104, 30) as tty:
                tty.project_view()
                tty.type("/staff")
                tty.keys("Enter")
                tty.wait("Project team")
                tty.keys("/")
                tty.paste("8523")
                tty.keys("Enter", "m")
                tty.wait("Choose a model")
                tty.keys("d")
                tty.wait("Choose harness")
                tty.paste("pi")
                tty.keys("Enter")
                tty.wait("Choose login")
                # Reimporting the changed SDK catalog created a second
                # login with the same alias. Pin the reviewed one by ID.
                tty.paste(lab.refs["reasoning"]["source_id"])
                tty.keys("Enter")
                tty.wait("fixture/bench")
                tty.keys("Enter")
                tty.wait("Effort")
                tty.paste("high")
                tty.keys("Enter")
                staged = tty.wait("Member @")
                assert "fixture/bench" in staged and "high" in staged
                assert "host default" not in next(line for line in staged.splitlines() if "Member @" in line)
                assert "8523" not in lab.board()["seats"]
                tty.keys("Enter")
                reviewed = tty.wait("Y Apply")
                assert "8523" in reviewed and "high" in reviewed, reviewed
                assert "8523" not in lab.board()["seats"]
                tty.keys("Y")
                tty.wait("Receipt")
            assert lab.board()["seats"]["8523"] == first
            assert len(lab.api("models", action="list")["profiles"]) == 2
            assert api.calls == 0
        print("Private Pi effort, cancel, isolated revision, two reviews, restart and team reuse OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="effort-ui-") as home:
        exercise(Lab(Path(home)))
