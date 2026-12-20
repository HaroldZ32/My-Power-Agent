"""H1. A new local installation, three utterances and an accepted project snapshot."""
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import tempfile
import threading

from model_fields import Catalog
from model_meeting import CHECK, CHECKS, MODULE
from roadmap_lab import Lab, Local
from terminal_lab import Terminal

IMPORT = "帮我把 ~/projects/my-app 加进来。"
TEAM = "看看谁有空，给我安排一个负责人和两名工程成员。"
GOAL = "先把登录功能做好，有问题再来问我。"
PROJECT = "my-app"


def internal(lab, server):
    # Fixture endpoint only. The user chooses the protocol and model in the TUI.
    conn = Local(str(lab.home / "state/admin.sock"))
    url = f"http://127.0.0.1:{server.server_port}/llm/v1"
    data = dict(llm=dict(base_url=url, enabled=False, model=""))
    conn.request("PUT", "/api/v1/config", json.dumps(data), {"Content-Type": "application/json"})
    assert conn.getresponse().status == 200
    conn.close()
    with Terminal(lab).open("en", 100, 30, args=["memory"], ready="Model Config") as tty:
        tty.keys("Down", "Down", "Down", "Enter")
        tty.wait("Responses")
        tty.keys(*(["Down"] * 5), "Enter")
        tty.wait("Beta")
        tty.keys("Down", "Enter")
        tty.wait("Beta")
        tty.keys("s")
        state = lab.until(lambda: lab.request("config")["config"]["llm"],
                          lambda v: v["model"] == "Beta", timeout=5)
        assert state["protocol"] == "responses" and not state["enabled"]
    assert server.requests == ["/llm/v1/models"]
    print("Configured Responses from the list without inference", flush=True)


def onboard(lab, tty):
    tty.paste(IMPORT)
    tty.keys("Enter")
    assert "my-app" in tty.wait("Y Import")
    tty.keys("w")
    tty.wait("Relative paths")
    tty.type("login.py")
    tty.keys("Enter")
    tty.wait("Y Import")
    tty.keys("Y")
    tty.wait("t Team")
    tty.keys("Enter")
    tty.wait("Conversation")
    tty.paste(TEAM)
    tty.keys("Enter")
    tty.wait("Waiting for people or a model")
    for name in ["Ethan", "Sophia", "Lucas"]:
        tty.keys("n")
        tty.wait("blank for auto")
        tty.keys("Enter")
        tty.wait("Display name")
        tty.type(name)
        tty.keys("Enter")
        assert name in tty.wait("Y Apply")
        tty.keys("Y")
        tty.wait("Receipt")
        tty.keys("Enter")
        tty.wait("Project team")
        tty.keys("v")
        tty.wait("Team suggestions")
    assert "localpi@1" in tty.wait("Ready to review")
    tty.keys("Enter")
    tty.wait("Enter Review")
    tty.keys("Enter")
    tty.wait("Y Apply")
    assert not lab.board(PROJECT)["seats"]
    tty.keys("Y")
    tty.wait("Receipt")
    tty.keys("Escape")
    tty.wait("Project team")
    tty.keys("Escape")
    tty.wait("Conversation")
    team = lab.board(PROJECT)
    leader = team["leader"]
    engineer, verifier = sorted(a for a in team["seats"] if a != leader)
    assert not team["automatic"] and not team["orders"]
    print("Imported, created three people by name and reviewed the team", flush=True)
    tty.paste(GOAL)
    tty.keys("Enter")
    tty.wait("How to verify")
    tty.type("Login only. Lock for 10 minutes after five failures. " + CHECKS)
    tty.keys("Enter", "q")
    assert "login.py" in tty.wait("Y Apply")
    tty.keys("Y")
    tty.wait("Receipt")
    b = lab.board(PROJECT)
    assert not b["automatic"] and len(b["orders"]) == 1
    goal = b["orders"][0]
    assert goal["outcome"] == GOAL and goal["state"] == "READY" and not goal.get("run")
    return goal["id"], leader, engineer, verifier


def deliver(lab, tty, api, goal, leader, engineer, verifier):
    stages = []
    def read():
        return lab.board(PROJECT)

    signature = "Verified login module · " + CHECKS

    def work(server, request, _identity):
        assert "~/projects/my-app" not in json.dumps(request, ensure_ascii=False)
        board = read()
        active, = [o for o in board["orders"] if o.get("run")]
        assert active["owner"] == server.owner
        tools = [m["content"] for m in request["messages"] if m.get("role") == "tool"]
        if server.owner == engineer:
            assert active["parent"] == goal and active["write_paths"] == ["login.py"]
            if len(tools) == 1:
                return dict(tool="write", args=dict(path="login.py", content=MODULE.format(revision="first")))
            assert "login.py" in str(tools[-1])
            stages.append("implemented")
            server.owner = leader
            return dict(action="submit", evidence="Login module implemented")
        if server.owner == verifier:
            assert active["integration_check"]
            if len(tools) == 1:
                return dict(tool="bash", args=dict(command="python3 -B verify_login.py"))
            assert "login contract passed first" in str(tools[-1])
            stages.append("tested")
            server.owner = leader
            return dict(action="submit", passed=True, evidence=signature)
        assert server.owner == leader and active["id"] == goal
        children = [o for o in board["orders"] if o.get("parent") == goal]
        if not children:
            stages.append("planned")
            server.owner = engineer
            task = dict(action="create", owner=engineer, outcome="Implement the agreed lock policy",
                        acceptance=CHECKS, scope="login module", write_paths=["login.py"])
            return dict(action="wait", note="Implement then verify", actions=[task])
        approvals = [dict(action="accept", id=o["id"], note="Reviewed")
                     for o in children if o["state"] == "SUBMITTED"]
        if not active.get("integration"):
            assert len(approvals) == 1 and children[0]["result"] == "Login module implemented"
            stages.append("reviewed code")
            server.owner = verifier
            check = dict(orders=[children[0]["id"]], verifier=verifier, checks=signature)
            return dict(action="wait", note="Verify assembled project", actions=approvals, integrate=check)
        group = active["integration"]
        assert group["state"] == "ready"
        check, = [o for o in children if o["id"] == group["check_id"]]
        assert check["integration_check"]["passed"] and check["result"] == signature
        stages.append("reviewed tests")
        return dict(action="submit", actions=approvals, integration_id=group["id"], evidence=signature)

    api.owner, api.workflow = leader, work
    tty.keys("r")
    tty.wait("Run one goal")
    tty.keys("Enter")
    tty.wait("Review goal grant")
    assert not api.calls
    tty.keys("Y")
    tty.wait("Grant receipt")
    tty.keys("Escape")
    tty.wait("Receipt")
    tty.keys("Enter")
    tty.wait("Conversation")
    b = lab.until(read, lambda v: v["orders"][0]["state"] == "SUBMITTED", timeout=90)
    assert not b["automatic"] and stages == ["planned", "implemented", "reviewed code", "tested", "reviewed tests"]
    assert b["orders"][0]["result"] == signature and api.checked == 7
    print("Five Pi runs · plan, code, review, verify, submit", flush=True)
    tty.type("/tasks")
    tty.keys("Enter")
    tty.keys("Down", "Down")
    tty.wait("You can accept")
    tty.keys("Enter")
    tty.wait("Approve project version")
    tty.keys("Enter")
    tty.wait("Review note for this version")
    tty.type("Login behavior verified")
    tty.keys("Enter")
    tty.wait("Login behavior verified")
    assert read()["orders"][0]["state"] == "SUBMITTED"
    tty.keys("Y")
    final = lab.until(read, lambda v: v["orders"][0]["state"] == "ACCEPTED", timeout=8)
    assert final["orders"][0]["integration"]["promoted_revision"] == 2
    assert not final["automatic"]
    print("Accepted revision 2 in the conversation", flush=True)


def exercise(lab, server):
    lab.env.update(TERM="xterm-256color")
    source = lab.home / "projects/my-app"
    source.mkdir(parents=True)
    (source / "verify_login.py").write_text(CHECK)
    (source / "login.py").write_text("# stub")
    with ExitStack() as stack:
        api = lab.account(stack, "localpi", "pending", "pi")
        with lab.serve():
            internal(lab, server)
            lab.profile("localpi")
            with Terminal(lab).open("en", 110, 30) as tty:
                goal, leader, engineer, verifier = onboard(lab, tty)
                index, = lab.api("secretary", action="intake", step="list")["drafts"]
                draft = lab.api("secretary", action="intake", step="get", draft_id=index["draft_id"])
                assert draft["status"] == "ordered" and draft["order"] == goal
                assert [v["action"] for v in draft["steps"][1:]] == ["person"] * 3 + ["team", "goal"]
                assert api.calls == 0
                print("Queued · no automatic execution or host calls", flush=True)
                deliver(lab, tty, api, goal, leader, engineer, verifier)
                assert (source / "login.py").read_text() == "# stub"


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Catalog) as server:
        server.requests = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="first-") as root:
                exercise(Lab(Path(root)), server)
        finally:
            server.shutdown()
            thread.join(5)
