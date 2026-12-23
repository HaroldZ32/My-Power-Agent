"""G3. Local links across secretary, task, group, person and meeting pages."""
from pathlib import Path
import tempfile

from roadmap_lab import Lab, Local, nonce
from terminal_lab import Terminal
from work_groups import member


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
        lab.new_project("a")
        for agent in ("7411", "7412"):
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi")
        lab.write(action="leader", agent="7411")
        scope = dict(project="a", instance=lab.board()["instance"])

        def goal(outcome, **fields):
            return lab.write(action="create", outcome=outcome, scope="api", acceptance="Tests", **fields)["id"]

        upstream = goal("Check upstream", approval=True)
        task = goal("Run dependent tests", depends_on=[upstream])
        meeting_goal = goal("Review lock policy", input_baseline="policy-v1")
        spec = dict(goal=meeting_goal, topic="Login policy", question="How long should the lock last?",
                    impact="Unlock tests", options=["10 minutes", "30 minutes"])
        preview = lab.work(action="meeting.preview", expected_instance=scope["instance"], **spec)
        meeting = lab.write(action="meeting.open", preview=preview["preview"], **spec)["meeting_id"]

        def groups():
            return lab.api("secretary", action="groups.list", **scope)

        def apply(plan):
            request = dict(version=groups()["version"], plan=plan, **scope)
            review = lab.api("secretary", action="groups.preview", **request)
            return lab.api("secretary", action="groups.apply", request_id=nonce(),
                           review_id=review["review_id"], **request)["group_id"]

        leader = member(next(row for row in groups()["roster"] if row["agent_id"] == "7411"))
        group = apply(dict(kind="create", name="Release", members=[leader], contact="7411"))
        apply(dict(kind="assign", group_id=group, order_id=task, collaborators=[]))
        assert "work.links.v1" in lab.api("secretary", action="status")["capabilities"]
        query = dict(action="work.answer", topic="progress", **scope)
        lab.request("secretary", query, token=lab.pair("links"), code=401)
        lab.request("secretary", dict(query, use_host=True), code=400)
        lab.request("secretary", dict(query, instance="recreated"), code=409)
        lab.request("secretary", dict(query, meeting_id="unknown"), code=404)
        people = lab.api("secretary", **query, group_id=group)
        assert any(v.get("identity") == leader["identity"] for v in people["links"])
        linked = lab.api("secretary", **query, order_id=meeting_goal)
        assert any(v.get("view") == "meeting" and v["id"] == meeting for v in linked["links"])
        reverse = lab.api("secretary", **query, meeting_id=meeting)
        assert any(v.get("order_id") == meeting_goal for v in reverse["links"])
        before = lab.board()
        messages = lab.api("conversation", action="messages", project="a")["messages"]

        def choose(label):
            tty.keys("C-o")
            tty.wait("选择操作" if label == "查看工程" else "Choose action")
            tty.paste(label)
            tty.wait("/ " + label)
            tty.keys("Enter")

        def ask(question, answer):
            tty.paste(question)
            tty.keys("Enter")
            tty.wait(answer)

        def back(*labels):
            for label in labels:
                tty.keys("Escape")
                tty.wait(label)

        header = "Release · " + group[:8] + " · a"
        draft = "preserved question?"
        with Terminal(lab).open("en", 110, 32) as tty:
            tty.project_view()
            ask("group progress", "Release · Tasks 1")
            tty.paste(draft)
            choose("Groups Release")
            tty.wait(header)
            tty.keys("a")
            tty.wait("Local question")
            frame = tty.wait("Ctrl+R Refresh")
            assert "Auto-run off" not in frame and "Ctrl+P" not in frame
            tty.keys("C-r")
            tty.wait("Local question")
            ask("why is this blocked?", "Wait for upstream")
            choose(task)
            tty.wait("Task details")
            tty.keys("a")
            tty.wait("Local question")
            choose("Upstream")
            tty.wait("Check upstream")
            back("Local question", "Task details", "Local question", header, draft)
            print("Secretary → group → local question → task → upstream → original draft")
        with Terminal(lab).open("en", 110, 32) as tty:
            tty.project_view()
            ask("Seat7411 #７４１２ 在做什么？", "No match")
            tty.keys("C-o")
            tty.wait("No linked work")
            ask("Seat7411 卡在哪？", "Tasks needing attention")
            choose("Run dependent tests")
            tty.wait("Task details")
            back("Tasks needing attention")
            print("Named blocker questions jump directly to a matching task")
        with Terminal(lab).open("en", 110, 32) as tty:
            tty.project_view()
            ask("Seat7411 在做什么？", "Latest work")
            tty.paste(draft)
            choose("View person")
            tty.wait("#7411 · a")
            tty.keys("a")
            tty.wait("Local question")
            choose(meeting_goal)
            tty.wait("Task details")
            tty.keys("a")
            tty.wait("Local question")
            choose("Open meeting")
            tty.wait("Meeting room")
            tty.keys("a")
            tty.wait("Local question")
            tty.wait("Login policy")
            back("Meeting room", "Local question", "Task details", "Local question", "#7411 · a", draft)
            print("Named progress → verified person → task → meeting → scoped question and back")
        with Terminal(lab).open("en", 32, 12) as tty:
            tty.project_view()
            ask("Seat7411 卡在哪？", "Ctrl+O")
            tty.keys("C-o")
            tty.wait("Choose action")
            tty.paste("Run dependent")
            tty.wait("/ Run dependent")
            tty.wait(task)
            tty.keys("Enter")
            tty.wait("Task details")
            print("Filtering a narrow link picker retains the full task ID and destination")
        with Terminal(lab).open("zh", 38, 13) as tty:
            tty.project_view()
            ask("哪些工程卡住了？", "Ctrl+O")
            tty.paste("原稿?")
            choose("查看工程")
            tty.wait("工程概况")
            tty.keys("a")
            tty.wait("本机追问")
            ask("/ask 不要外发", "请问进度")
            back("工程概况", "原稿?")
            print("Narrow Chinese screen · local follow-up cannot send a model request")
        assert before == lab.board()
        assert messages == lab.api("conversation", action="messages", project="a")["messages"]


def stale_link(lab):
    # Keep the picker open while a second local client replaces its target.
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
        for project in ("a", "b"):
            lab.new_project(project)
        old = lab.board()["instance"]
        with Terminal(lab).open("en", 105, 30) as tty:
            tty.desk()
            tty.paste("all projects")
            tty.keys("Enter")
            tty.wait("Ctrl+O Open related work")
            tty.paste("unsubmitted global draft?")
            tty.keys("C-o")
            tty.wait("View project")
            conn = Local(str(lab.home / "state/admin.sock"))
            try:
                conn.request("DELETE", "/api/v1/projects/a?force=true")
                response = conn.getresponse()
                response.read()
                assert response.status == 200
            finally:
                conn.close()
            cfg = dict(project="a", location=str(lab.home / "input-a"))
            digest = lab.api("snapshots", action="preview_import", **cfg)["digest"]
            lab.api("snapshots", action="import", digest=digest, request_id=nonce(), **cfg)
            assert lab.board()["instance"] != old
            tty.keys("Enter")
            tty.wait("Project changed")
            tty.keys("Escape")
            tty.wait("unsubmitted global draft?")
        print("Stale project link rejected and global draft restored")




def runtime_receipts(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
        lab.new_project("a")
        for agent in ("6611", "6612"):
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi", model="old")
        lab.write(action="leader", agent="6611")
        lab.api("models", action="create", profile_id="office", name="office", harness="pi", model="Y",
                version=lab.api("models", action="list")["version"], request_id=nonce())
        before = lab.board()
        scope = dict(action="draft", project="a", expected_instance=before["instance"])
        draft = lab.api("secretary", step="edit", request_id=nonce(), text="@6612 的模型换 Y，账号照旧", **scope)
        assert draft["status"] == "review"
        assert "binding" not in draft
        target = draft["preview"]["effects"][0]
        assert target["identity"] and target["agent"] == "6612"

        def visit_member(heading):
            tty.wait(heading)
            tty.keys("C-o")
            tty.wait("Seat6612 #6612")
            tty.paste("#6612")
            tty.wait("/ #6612")
            tty.keys("Enter")
            # The link picker already contains the member's name. Only
            # the member page has these navigation hints.
            tty.wait("#6612 · a", also=["Enter Open  Esc Back"])
            tty.keys("Escape")
            tty.wait(heading, also=["Enter Send"])

        with Terminal(lab).open("en", 110, 32) as tty:
            tty.project_view()
            visit_member("Ctrl+Y Review")
            assert lab.board() == before
            fields = dict(draft_id=draft["draft_id"], revision=draft["revision"],
                          request_id=nonce(), review_id=draft["review_id"])
            receipt = lab.api("secretary", step="apply", **scope, **fields)
            assert receipt["receipt"]["effects"][0]["identity"] == target["identity"]
            after = lab.board()
            assert after["seats"]["6612"]["model"] == "Y"
            tty.keys("C-r")
            visit_member("Completed · receipt")
            assert lab.board() == after
        print("Runtime preview and receipt → frozen member → original context")

if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-links-") as tmp:
        exercise(Lab(Path(tmp)))
    with tempfile.TemporaryDirectory(prefix="mpa-link-") as tmp:
        stale_link(Lab(Path(tmp)))
    with tempfile.TemporaryDirectory(prefix="mpa-r-") as tmp:
        runtime_receipts(Lab(Path(tmp)))
