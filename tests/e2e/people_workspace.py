"""F1–F5. Local-only directory, one identity in two teams and a Chinese narrow TUI."""
import re
from pathlib import Path
import json
import shutil
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def edit_assignment(lab):
    before = [lab.board(name) for name in ("a", "b")]
    with Terminal(lab).open("en", 112, 32) as tty:
        tty.keys("Tab", "Tab")
        tty.wait("Directory")
        tty.keys("/")
        tty.wait("Search")
        tty.paste("#8412")
        tty.keys("Enter")
        tty.wait("Alex #8412")
        tty.keys("Enter")
        tty.wait("Overview")
        tty.keys("5")
        view = tty.wait("Configuration · Alex #8412")
        assert "a · Member" in view and "b · Leader" in view, view
        tty.keys("Home", "Enter")
        tty.wait("Change model")
        tty.paste("Enter model ID")
        tty.keys("Enter")
        tty.wait("Model ID (blank")
        tty.paste("fixture/user-picked")
        tty.keys("Enter")
        review = tty.wait("Review changes")
        assert "#8412" in review and "#8411" not in review, review
        assert "fixture/bench" in review and "fixture/user-picked" in review, review
        assert before == [lab.board(name) for name in ("a", "b")]
        tty.keys("Y")
        tty.wait("Applied batch")
        tty.keys("Escape")
        tty.wait("Configuration · Alex #8412")
        tty.wait("fixture/user-picked")
    after = lab.board("a")
    assert after["version"] == before[0]["version"] + 1
    assert after["seats"]["8412"]["model"] == "fixture/user-picked"
    assert after["seats"]["8411"] == before[0]["seats"]["8411"]
    assert after["orders"] == before[0]["orders"]
    assert lab.board("b") == before[1]


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off", MPA_PI_BIN=shutil.which("true"))
    with lab.serve():
        for project in ("a", "b"):
            lab.new_project(project)
        for agent in ("8411", "8412", "8413"):
            lab.spawn(agent)
            edit = lab.api("people", action="preview_rename", id=agent,
                           display_name="Alex" if agent != "8413" else "空闲成员")
            lab.api("people", request_id=nonce(), **edit["apply"])
        for project, leader in (("a", "8411"), ("b", "8412")):
            for actor in ("8411", "8412"):
                lab.write(project, action="join", agent=actor, harness="pi")
            lab.write(project, action="leader", agent=leader)
            lab.write(project, action="create", outcome="Work for " + project,
                      scope="code", acceptance="Reviewed")
        before = [lab.board(name) for name in ("a", "b")]
        status = lab.api("secretary", action="status")
        assert "people.workspace.v1" in status["capabilities"]
        directory = lab.api("secretary", action="people.list", q="Alex")
        alex = [p for p in directory["items"] if p["display_name"] == "Alex"]
        assert [p["id"] for p in alex] == ["8411", "8412"]
        identity = alex[1]["identity"]
        query = dict(action="people.workspace", agent_id="8412", identity=identity)
        person = lab.api("secretary", **query)
        assert len(person["appointments"]) == 2 and person["counts"]["queued"] == 1
        assert person["current"]["project"] == "b"
        scoped = lab.api("secretary", **query, project="a", instance=before[0]["instance"])
        assert not scoped["items"] and len(scoped["appointments"]) == 1
        assert before[1]["instance"] not in json.dumps(scoped)
        lab.request("secretary", dict(query, project="a", instance=before[1]["instance"]), code=409)
        lab.request("secretary", dict(query, identity="reused"), code=409)
        lab.request("secretary", query, token=lab.pair("people"), code=401)
        lab.request("secretary", query, token=(lab.root / "state" / "admin.token").read_text().strip(), code=400)

        with Terminal(lab).open("en", 100, 28) as tty:
            tty.paste("preserve draft")
            tty.keys("Tab", "Tab")
            tty.wait("Directory")
            tty.keys("/")
            tty.wait("Search")
            tty.paste("#8412")
            tty.keys("Enter")
            tty.wait("Alex #8412")
            tty.keys("Enter")
            tty.wait("Overview")
            tty.keys("4")
            view = tty.wait("Appointments · Alex #8412")
            assert "a · Member" in view and "b · Leader" in view
            tty.keys("Down", "Enter")
            view = tty.wait("Overview")
            assert "Work for b" in view and "a · Member" not in view, view
            tty.keys("2")
            tty.wait("Orders")
            tty.keys("f")
            tty.wait("Order status")
            tty.keys("Escape")
            tty.wait("Orders · Alex #8412 · b")
            tty.keys("3")
            tty.wait("No verified Runs")
            tty.keys("5")
            tty.wait("Configuration")
            for label in ("Overview · Alex #8412 · b", "Appointments · Alex #8412",
                          "Overview · Alex #8412 · All", "Directory", "preserve draft"):
                tty.keys("Escape")
                tty.wait(label)
        with Terminal(lab).open("zh", 32, 12) as tty:
            tty.paste("keep my draft")
            tty.keys("Tab")
            view = tty.wait("全部工程  1/2")
            assert re.search(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}", view), view
            tty.keys("Tab")
            view = tty.wait("人员目录")
            assert "? 帮助" in view.splitlines()[-1], view
            tty.keys("/")
            tty.wait("╭ 搜索")
            tty.paste("#8412")
            tty.keys("Enter")
            tty.wait("Alex #8412")
            tty.keys("Enter")
            view = tty.wait("╭ 工作概况")
            assert "? 帮助" in view and "←→" in view, view
            tty.keys("Down", "Enter")
            view = tty.wait("╭ 工单列表")
            assert "Work for b" in view and "Alex #8412" in view, view
            tty.keys("Enter")
            view = tty.wait("╭ 工单详情")
            assert re.search(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}", view), view
            assert "PgUp/PgDn" in view and "? 帮助" in view, view
            tty.keys("l")
            view = tty.wait("╭ Task details")
            assert "? Help" in view.splitlines()[-1], view
            tty.type("?")
            tty.wait("PgUp/PgDn Details")
            tty.keys("Escape")
            tty.wait("╭ Task details")
            tty.run("resize-window", "-x", "80", "-y", "24")
            tty.wait("PgUp/PgDn Read")
            tty.run("resize-window", "-x", "32", "-y", "12")
            tty.wait(" Chat ")
            for label in ("╭ Orders", "╭ Overview", "╭ Directory", "keep my draft"):
                tty.keys("Escape")
                view = tty.wait(label)
                if label.startswith("╭"):
                    assert "? Help" in view.splitlines()[-1], view
        with Terminal(lab).open("zh", 32, 12) as tty:
            tty.keys("Tab", "Tab")
            tty.wait("人员目录")
            tty.keys("/")
            tty.wait("╭ 搜索")
            tty.paste("空闲成员")
            tty.keys("Enter")
            tty.wait("空闲成员 #8413")
            view = tty.wait("/staff")
            assert "本机" in view, view
            tty.keys("Enter")
            view = tty.wait("工作概况")
            assert "本机" in view and "/staff" in view, view
            tty.keys("4")
            view = tty.wait("暂无任职")
            assert "本机" in view and "/staff" in view, view
            tty.keys("3")
            tty.wait("执行记录")
        assert before == [lab.board(p) for p in ("a", "b")]
        # Apply only to the exact assignment selected on the page.
        seat, = scoped["appointments"]
        preview, _, _ = lab.batch([dict(agent=seat["agent_id"], harness="pi", model="fixture/bench")],
                                  project=seat["project"])
        assert preview["version"] == seat["version"] and preview["instance"] == seat["instance"]
        assert lab.board("a")["seats"]["8412"]["model"] == "fixture/bench"
        assert lab.board("b") == before[1]
        edit_assignment(lab)
    with lab.serve():
        again = lab.api("secretary", **query)
        assert again["person"] == person["person"]
        assert again["counts"] == person["counts"]
    print("People · scoped workspaces, ID disambiguation, local-only API and bilingual navigation OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-people-") as tmp:
        exercise(Lab(Path(tmp)))
