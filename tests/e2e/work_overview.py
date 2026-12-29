"""A5, D3, E1–E4. Local daemon, tmux, disposable identities and no model calls."""
from pathlib import Path
import argparse
import json
import socket
import subprocess
import tempfile
import time

from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    tty = Terminal(lab)
    with lab.serve() as daemon:
        def overview(view, **args):
            return lab.api("secretary", action="work.overview", view=view, **args)

        assert not overview("projects")["items"]
        with tty.open("zh", 32, 12):
            tty.keys("Tab")
            tty.wait("暂无记录")
            tty.keys("Escape")
            tty.wait("发消息给秘书")
        for project in ["a", "b"]:
            lab.new_project(project)
        for agent in ["8121", "8122"]:
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi")
        lab.write(action="leader", agent="8121")
        scope = dict(project="a", instance=lab.board()["instance"])

        def goal(title, **fields):
            return lab.write(action="create", outcome=title, scope="docs", acceptance="Verify fixtures", **fields)["id"]

        pending = goal("Review scope", approval=True)
        waiting = goal("Wait for upstream", depends_on=[pending])
        for n in range(65):
            goal(f"Batch {n:03d}")
        device = lab.pair("read-only")
        for route, data in [("secretary", dict(action="work.overview", view="projects")),
                            ("secretary/work/events", None)]:
            lab.request(route, data, token=device, code=401)
        lab.request("secretary", dict(action="work.overview", view="order", project="b",
                                     instance=scope["instance"], order_id=waiting), code=409)
        lab.request("secretary", dict(action="work.overview", view="projects", use_host=True), code=400)
        assert "work.overview.v1" in lab.api("secretary", action="status")["capabilities"]
        def memory_kib():
            status = Path(f"/proc/{daemon.pid}/status")
            if status.exists():
                return next(line.split()[1] for line in status.read_text().splitlines()
                            if line.startswith("VmRSS:"))
            return "unknown"

        before_kib = memory_kib()
        start = time.monotonic()
        summary = overview("projects")["items"]
        elapsed = time.monotonic() - start
        assert len(summary) == 2 and summary[0]["total"] == 67 and summary[0]["decisions"] == 1
        assert "Verify fixtures" not in json.dumps(summary)
        print(f"Two projects, 67 tasks, first summary {elapsed * 1000:.1f} ms, "
              f"{len(json.dumps(summary).encode())} bytes, daemon RSS {before_kib} → {memory_kib()} KiB")
        first = overview("orders", **scope)
        assert len(first["items"]) == 32
        rejected = lab.request("secretary", dict(action="work.overview", view="orders", query="other",
                                                  cursor=first["cursor"], **scope), code=409)
        assert "work_cursor_expired" in str(rejected)
        original = {o["id"] for o in lab.board()["orders"]}
        goal("Inserted between pages")
        seen = [v["id"] for v in first["items"]]
        page = first
        while "cursor" in page:
            page = overview("orders", cursor=page["cursor"], **scope)
            seen.extend(v["id"] for v in page["items"])
        assert len(seen) == len(set(seen)) and original <= set(seen)
        assert overview("decisions", **scope)["items"][0]["id"] == pending
        check = overview("order", order_id=waiting, **scope)["order"]
        assert check["dependencies"] == [pending] and check["actor"] == "8121"
        before = lab.board()
        with tty.open("en", 106, 30):
            tty.desk()
            tty.type("?")
            tty.wait("History")
            tty.keys("Escape")
            lab.until(lambda: dict(frame=tty.run("capture-pane", "-p")),
                      lambda r: "History" not in r["frame"] and "Enter Send" in r["frame"], timeout=5)
            tty.paste("保留我的草稿\nReview?")
            frame = tty.wait("Review?", also=["保留我的草稿"])
            assert "[200~" not in frame
            tty.keys("Tab")
            tty.wait("Projects  1/2")
            tty.keys("b")
            tty.wait("Issues  1/1")
            tty.keys("Enter")
            # The offline fixture has multiple pages of blocked orders.
            # Find the dependency across the issue set, regardless of ID order.
            tty.wait("Tasks · Issues  1/32+", also=("Batch ",))
            tty.keys("/")
            tty.paste("Wait for")
            tty.wait("/ Wait for")
            tty.keys("Enter")
            tty.wait("Wait for  1/1", also=("Wait for upstream",))
            tty.keys("Enter")
            tty.wait("Task details")
            tty.keys("Down", "Enter")
            tty.wait("Review scope")
            tty.keys("End", "Enter")
            tty.wait("Activity")
            tty.keys("Escape")
            tty.wait("Task details")
            tty.keys("Escape")
            tty.wait("Wait for upstream")
            tty.keys("Escape")
            tty.wait("Wait for  1/1")
            tty.keys("Escape")
            tty.wait("Issues  1/1")
            tty.keys("Escape")
            tty.wait("Projects  1/2")
            tty.keys("Escape")
            tty.wait("Review?")
            tty.keys("C-p")
            tty.wait("Choose action")
            tty.type("a")
            tty.wait("/ a")
            tty.keys("Escape")
            # The draft is also visible behind the picker. Wait until Esc
            # has actually closed it before sending another control key.
            lab.until(lambda: dict(frame=tty.run("capture-pane", "-p")),
                      lambda r: "Choose action" not in r["frame"] and "Review?" in r["frame"], timeout=5)
            tty.keys("C-k")
            tty.type("team")
            tty.keys("Enter")
            tty.wait("Choose project")
            tty.keys("Enter")
            tty.wait("Team  1/2")
            tty.keys("Escape")
            tty.wait("Choose project")
            tty.keys("Escape")
            tty.wait("Review?")
            assert lab.board() == before
            assert not lab.api("conversation", action="messages", project="a")["messages"]
            print("Issue → task → upstream → review → search → original input, no writes")
        with tty.open("zh", 32, 12):
            tty.type("原稿?")
            tty.keys("Tab")
            tty.wait("全部工程")
            tty.keys("d")
            tty.wait("待我处理")
            tty.keys("Enter")
            tty.wait("Review scope")
            tty.keys("Enter")
            tty.wait("工单详情")
            tty.keys("PageDown")
            tty.keys("Escape")
            tty.wait("Review scope")
            assert lab.board() == before
            print("32×12 Chinese task and decision navigation")
        with tty.open(legacy=True):
            tty.wait("Workspace")
        with tty.open("en", 80, 24):
            tty.keys("Tab")
            tty.wait("Projects  1/2")
            tty.keys("Enter")
            tty.wait("Overview")
            tty.keys("o")
            tty.wait("Tasks  1/32+")
            tty.keys("/")
            tty.type("Event probe")
            tty.keys("Enter")
            tty.wait("No results")
            goal("Event probe 1")
            tty.wait("Event probe 1")
            daemon.terminate()
            daemon.wait(timeout=10)
            tty.wait("Disconnected")
            with lab.serve():
                goal("Event probe 2")
                tty.keys("r")
                tty.wait("Event probe 2")
                assert not lab.board()["automatic"]
                print("Live invalidation, disconnect, refresh with filter preserved")


def question_links(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
        repo = lab.home / "fixture"
        for args in [["init", "-q", "-b", "develop", str(repo)],
                     ["-C", str(repo), "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                      "commit", "-qm", "sample", "--allow-empty"]]:
            subprocess.run(["git", *args], env=lab.env, cwd=lab.home, check=True, timeout=10)
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(repo))
        lab.spawn("8114")
        lab.api("orchestrator/agents/8114/hire", project_name="a", harness="codex", is_leader=True)
        creds = json.loads((lab.home / "state/credentials/agent-8114.json").read_text())
        for n in reversed(range(105)):
            req = dict(**creds, op="ask_human", kind="decision", question_id=f"q-{n:03d}",
                       prompt=f"Decision fixture {n:03d}")
            if n == 1:
                req.update(options=["red", "blue", "yellow"], metadata=dict(recommended=2, multiple=True))
            with socket.socket(socket.AF_UNIX) as sock:
                sock.settimeout(5)
                sock.connect(str(lab.home / "state/channel.sock"))
                sock.sendall((json.dumps(req) + "\n").encode())
                with sock.makefile() as reply:
                    assert json.loads(reply.readline())["ok"]
        assert all(q["id"] != "q-000" for q in lab.api("director", project="a", action="inbox")["questions"])
        route = "projects/a/questions/q-000/answer"
        assert "stale_project_instance" == lab.request(
            route, dict(answer="stale", expected_instance="retired"), code=409)["error"]
        tty = Terminal(lab)
        with tty.open("en", 95, 26):
            tty.keys("Tab", "d", "Enter")
            tty.wait("Decision fixture 000")
            tty.keys("Enter")
            tty.wait("Text replies grant no Git permissions.")
            tty.keys("r")
            assert "Decision fixture 000" in tty.wait("Refreshed")
            tty.keys("Enter")
            tty.type("Fixture answer")
            tty.keys("Enter")
            tty.wait("Fixture answer")
            tty.keys("y")
            questions = lab.until(lambda: lab.request("projects/a/questions?status=answered"),
                                  lambda q: q["questions"], timeout=8)["questions"]
            assert len(questions) == 1 and questions[0]["id"] == "q-000"
        print("Reviewed only the selected question beyond the first 100, stale reply rejected")
        with Terminal(lab).open("en", 102, 30) as tty:
            tty.type("UNSENT-PERSONAL")
            tty.keys("C-o")
            tty.wait("104 pending")
            tty.keys("Enter")
            tty.wait("Decision fixture 001")
            tty.keys("Enter")
            tty.wait("Decision fixture 001", also=("blue", "yellow", "several"))
            tty.keys("Escape")
            tty.wait("No answer sent")
            tty.keys("Enter")
            tty.wait("blue")
            tty.keys("1", "3", "Enter")
            tty.wait("Answer recorded", absent=("UNSENT-PERSONAL",))
            tty.keys("Escape")
            tty.wait("UNSENT-PERSONAL", absent=("Decision fixture",))
            answered = lab.request("projects/a/questions?status=answered")["questions"]
            assert next(q for q in answered if q["id"] == "q-001")["answer_text"] == "red\nyellow"
            assert len(answered) == 2
            print("V5 resident options, defer, two selections, one stored answer")

        lab.new_project("b")
        for agent in ["8115", "8116"]:
            lab.spawn(agent)
            lab.write("b", action="join", agent=agent, harness="pi")
        lab.write("b", action="leader", agent="8115")
        projects = lab.api("secretary", action="work.overview", view="projects")["items"]
        teams = {p["project"]: (p["mode"], p["members"], p["leader"]["agent_id"]) for p in projects}
        assert len(projects) == 2 and teams == {
            "a": ("resident", 1, "8114"),
            "b": ("on_demand", 2, "8115"),
        }, teams
        print("One overview shows the resident and on-demand teams with their own leaders and headcounts")


def earlier_daemon(lab, bins):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve(bins=bins):
        capabilities = lab.api("secretary", action="status")["capabilities"]
        assert "work.overview.v1" not in capabilities
        assert "secretary.staffing.v1" in capabilities and "secretary.drafts.v1" not in capabilities
        tty = Terminal(lab)
        with tty.open("en", 106, 30):
            tty.paste("legacy local draft?")
            tty.keys("Tab")
            tty.wait("Work overview unavailable")
            tty.keys("Escape")
            tty.wait("legacy local draft?")
        with tty.open("en", 106, 30, legacy=True):
            tty.wait("Workspace")
        print("Earlier daemon · Work unavailable, original draft and --legacy intact")

        # v0.3.0 has the manual team form but cannot review natural-language drafts.
        lab.new_project("a")
        for agent in ("8131", "8132"):
            lab.spawn(agent, bins=bins)
        lab.write(action="join", agent="8131", harness="codex")
        lab.write(action="leader", agent="8131")
        before = lab.board()
        assert set(before["seats"]) == {"8131"} and not before["orders"] and not before["automatic"]
        request = "给这个工程加个用 Codex 的工程成员，模型用 X，effort 选 high。"
        with tty.open("zh", 128, 32):
            tty.project_view()
            tty.paste(request)
            tty.keys("Enter")
            tty.wait("项目组队 · a", also=("@8131", "@8132"))
            tty.keys("Escape")
            tty.wait("秘书对话", also=(request,))
        assert lab.board() == before
        assert not lab.api("conversation", action="messages", project="a")["messages"]
        assert not lab.api("secretary", action="staffing", step="list", project="a",
                           expected_instance=before["instance"])["history"]
        print("Earlier daemon · add request opened manual staffing, Esc kept the text, no changes or messages")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path)
    parser.add_argument("--questions", action="store_true")
    options = parser.parse_args()
    legacy = options.legacy_bin_dir
    if legacy:
        with tempfile.TemporaryDirectory(prefix="mpa-work-old-") as tmp:
            earlier_daemon(Lab(Path(tmp)), legacy.resolve())
    if not options.questions:
        with tempfile.TemporaryDirectory(prefix="mpa-work-") as tmp:
            exercise(Lab(Path(tmp)))
    with tempfile.TemporaryDirectory(prefix="mpa-q-") as tmp:
        question_links(Lab(Path(tmp)))
