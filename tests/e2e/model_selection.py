"""Use Pi's isolated catalog in the real terminal and run the chosen login."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from roadmap_lab import Lab
from terminal_lab import Terminal

OWNER = "8321"


def exercise(lab):
    lab.env["TERM"] = "xterm-256color"
    with ExitStack() as stack:
        left = lab.account(stack, "left", OWNER, "pi")
        right = lab.account(stack, "right", OWNER, "pi")
        with lab.serve():
            lab.new_project("a")
            lab.spawn(OWNER)
            lab.write(action="join", agent=OWNER, harness="pi")
            lab.write(action="leader", agent=OWNER)
            before = lab.board()
            lab.profile("left")
            catalog = lab.api("models", action="list")
            i = next(i for i, entry in enumerate(catalog["sources"])
                     if entry["source_ref"] == lab.refs["right"])
            with Terminal(lab).open("en", 105, 30) as tty:
                tty.project_view()
                tty.keys("BTab", "Down", "Down", "Down", "Enter")
                tty.wait("On demand", also=("Enter Edit",), absent=("Change model",))
                tty.keys("Enter")
                tty.wait("Change model", also=("Change settings", "Enter model ID"))
                tty.keys("Down", "Enter")
                tty.wait("Choose login")
                tty.keys(*(["Down"] * (1 + i)), "Enter")
                tty.wait("Search")
                tty.keys("Escape")
                tty.wait("Change model", also=("Change settings", "Enter model ID"))
                assert lab.board()["version"] == before["version"]
                tty.keys("Enter")
                view = tty.wait("fixture/bench", also=("Enter Select", "right"))
                assert "right" in view and lab.apis["right"].secret not in view
                tty.keys("F5")
                tty.paste("bench")
                # The previous list may still be on screen during refresh.
                # Only the new frame has both the filter and a selectable model.
                tty.wait("Search bench_", also=("fixture/bench", "Enter Select", "right"),
                         absent=("Loading…",))
                tty.keys("Enter")
                review = tty.wait("New settings")
                assert lab.refs["right"]["source_id"] in review
                assert len(lab.api("models", action="list")["profiles"]) == 1
                tty.keys("Y")
                tty.wait("Profile saved")
                assert lab.board()["version"] == before["version"]
                tty.keys("Enter")
                view = tty.wait("Review changes")
                assert "fixture/bench" in view and OWNER in view
                tty.keys("Y")
                receipt = tty.wait("Applied batch")
                assert OWNER in receipt and "unverified" in receipt, receipt
                tty.keys("Enter")
                tty.wait("On demand", also=("Enter Edit",), absent=("Change model",))
                seat = lab.board()["seats"][OWNER]
                assert seat["source_ref"] == lab.refs["right"]
                assert seat["profile_id"] != "left" and seat["model"] == "fixture/bench"
                tty.keys("Enter")
                tty.wait("Change model", also=("Change settings", "Enter model ID"))
                tty.keys("Enter")
                tty.wait("fixture/bench", also=("Search", "Enter Select", "right"))
                tty.keys("Escape")
                tty.wait("Change model", also=("Change settings", "Enter model ID"))
                tty.keys("Escape")
                tty.wait("On demand", also=("Enter Edit",), absent=("Change model",))
                tty.keys("S")
                tty.wait("#manager")
                tty.keys("Enter")
                tty.wait("Choose harness")
                tty.keys("Down", "Down", "Down", "Enter")
                tty.wait("Choose login")
                tty.keys(*(["Down"] * (1 + (1 - i))), "Enter")
                tty.wait("Search")
                tty.wait("fixture/bench", also=("Search", "Enter Select", "left"))
                tty.keys("Enter")
                tty.wait("Next service session only")
                assert not lab.api("models", action="service.list")["seats"]["manager"]
                tty.keys("Y")
                tty.wait("Receipt")
                manager = lab.api("models", action="service.list")["seats"]["manager"]
                assert manager["source_ref"] == lab.refs["left"]
                tty.keys("Escape")
                tty.wait("#manager")
                tty.keys("q")
                tty.wait("Profiles and batch changes", absent=("Working…",))
                tty.keys("Home", "Down", "Enter")
                tty.wait("Choose model")
                tty.keys("Down", "Down", "Down", "Down", "Enter")
                tty.wait("Search")
                tty.wait("fixture/bench", also=("Search", "Enter Select", "left"))
                tty.keys("Escape")
            assert left.calls == right.calls == 0
            lab.write(action="create", outcome="fixture-0", scope="documentation",
                      acceptance="Report the authenticated ID")
            lab.write(action="automatic", on=True)
            order = lab.until(lambda: lab.board()["orders"][0],
                              lambda o: o["state"] in ("SUBMITTED", "FAILED"))
            lab.write(action="automatic", on=False)
            assert order["state"] == "SUBMITTED" and not right.error, right.error
            history = lab.work(action="run.history", run=order["delivery_run"])["items"][0]
            assert history["claim"]["requested_model"] == seat["model"] == history["session"]["model"]
            assert history["claim"]["source_ref"] == lab.refs["right"]
            assert right.checked == 1 and left.calls == 0 and history["mcp_protocol"]
            print("Pi selection · distinct login, refresh, cancel, two reviews, claim and whoami OK",
                  history["mcp_protocol"])


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="model-select-") as home:
        exercise(Lab(Path(home)))
