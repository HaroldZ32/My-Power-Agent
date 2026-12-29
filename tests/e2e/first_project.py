"""H1/J1. From first conversation to independent delivery regression."""
import argparse
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import tempfile
import threading
import time

from model_fields import Catalog
from model_meeting import CHECK, CHECKS, DEV, LEAD, MODULE, QA, change
from roadmap_lab import BINS, Local, nonce
from terminal_lab import Terminal
from workbench_upgrade import UpgradeLab, readonly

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


def onboard(lab, tty, api, create_people):
    tty.desk()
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
    if create_people:
        tty.wait("Waiting for people or a model")
    for name in create_people:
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
    if not create_people:
        assert set(team["seats"]) == {LEAD, DEV, QA}
    print("Imported and reviewed the team", flush=True)
    if create_people:
        for q, labels in [
                ("这个工程一共有几个人", ["3 people, including 1 leader"]),
                ("分别是谁", create_people),
                ("不算带队的呢", ["2 people, excluding the leader"]),
                ("先别动他们", ["No changes made to the team"])]:
            tty.paste(q)
            tty.keys("Enter")
            tty.wait(labels[0], also=labels[1:])
        assert lab.board(PROJECT) == team
        print("Four local questions, no dispatch or change", flush=True)
    tty.paste(GOAL)
    tty.keys("Enter")
    tty.wait("How to verify")
    tty.type("Login only. Lock for 10 minutes after five failures. " + CHECKS)
    tty.keys("Enter", "q")
    assert "login.py" in tty.wait("Y Apply")
    # The Leader can claim work before the terminal displays the receipt.
    # Install the loopback responder before dispatch.
    assert not api.calls and not api.posts and not lab.board(PROJECT)["orders"]
    stages, signature = login_workflow(lab, api, None, leader, engineer, verifier)
    tty.keys("Y")
    tty.wait("Receipt")
    b = lab.board(PROJECT)
    assert not b["automatic"] and not b["stopped"]
    goal, = [o for o in b["orders"] if not o.get("parent")]
    assert goal["outcome"] == GOAL and goal["owner"] == leader
    assert goal["dispatch_intent"] == "execute" and goal["write_paths"] == ["login.py"]
    return goal["id"], stages, signature


def login_workflow(lab, api, goal, leader, engineer, verifier, *, add_checks=False):
    stages = []
    paths = ["login.py", "verify_login.py"] if add_checks else ["login.py"]
    def read():
        return lab.board(PROJECT)

    signature = "Verified login module · " + CHECKS

    def work(server, request, _identity):
        assert "~/projects/my-app" not in json.dumps(request, ensure_ascii=False)
        nonlocal goal
        board = read()
        if goal is None:
            root, = [o for o in board["orders"] if not o.get("parent")]
            goal = root["id"]
        active, = [o for o in board["orders"] if o.get("run")]
        assert active["owner"] == server.owner
        tools = [m["content"] for m in request["messages"] if m.get("role") == "tool"]
        if server.owner == engineer:
            assert active["parent"] == goal and active["write_paths"] == paths
            if len(tools) == 1:
                return dict(tool="write", args=dict(path="login.py", content=MODULE.format(revision="first")))
            if add_checks and len(tools) == 2:
                assert "login.py" in str(tools[-1])
                return dict(tool="write", args=dict(path="verify_login.py", content=CHECK))
            assert paths[-1] in str(tools[-1])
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
                        acceptance=CHECKS, scope="login module", write_paths=paths)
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
    return stages, signature


def deliver(lab, tty, api, goal, stages, signature):
    def read():
        return lab.board(PROJECT)

    tty.keys("Enter")
    tty.wait("Conversation")
    b = lab.until(read, lambda v: v["orders"][0]["state"] == "SUBMITTED" and not v["active_runs"], timeout=90)
    root, implementation, verification = b["orders"]
    assert not b["automatic"] and not b["stopped"] and root["id"] == goal
    assert implementation["parent"] == verification["parent"] == goal
    assert implementation["owner"] != verification["owner"]
    assert stages == ["planned", "implemented", "reviewed code", "tested", "reviewed tests"]
    assert root["result"] == signature and api.checked == 7
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        runs = db.execute("SELECT order_id,owner FROM work_runs WHERE ended_ms IS NOT NULL "
                          "ORDER BY started_ms").fetchall()
    assert runs == [(o["id"], o["owner"]) for o in (root, implementation, root, verification, root)]
    print("Five Pi runs · plan, code, review, verify, submit", flush=True)
    tty.paste("还有哪些要我处理？")
    tty.keys("Enter")
    # The full outcome can wrap after a double-width character. Still
    # require every character in order on one screen before opening it.
    frame = tty.wait("Ctrl+O Open related work", also=("Awaiting your review",))
    assert GOAL in "".join(frame.splitlines()), frame
    tty.keys("C-o")
    tty.wait("Choose action")
    tty.paste(GOAL)
    tty.wait("/ " + GOAL)
    tty.keys("Enter")
    tty.wait("Task details")
    tty.keys("End", "Enter")
    # Both task detail and the action view carry this summary. Wait for
    # the action view to take focus before opening the version review.
    tty.wait("You can accept", also=("Enter Choose action",), absent=("Working…",))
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


def verify_delivery(lab):
    version = lab.work(PROJECT, action="version.get", revision=2)
    assert version["approved_revision"] == 2
    target = lab.home / "independent"
    order = lab.write(PROJECT, action="delivery.create", method="directory",
                      destination=str(target), snapshot_id=version["snapshot_id"], revision=2,
                      acceptance="Run the accepted version outside the import and project workspace")

    def reference(value):
        return dict(id=value["id"], serial=value["serial"], operation_id=value["operation_id"],
                    expected_instance=value["uid"])

    review = lab.work(PROJECT, action="delivery.preview", **reference(order))
    assert review["actions"] == ["restore"]
    ready = lab.work(PROJECT, action="delivery.authorize", **reference(order),
                     version=review["version"], digest=review["digest"], actions=review["actions"],
                     request_id=nonce(), expires_ms=int(time.time()*1000)+900_000)
    sent = lab.work(PROJECT, action="delivery.execute", **reference(ready))
    assert sent["state"] == "SUCCEEDED", sent.get("reason")
    assert (target / "verify_login.py").read_text() == CHECK
    result = subprocess.check_output(["python3", "-B", "verify_login.py"], cwd=target,
                                     env=lab.env, timeout=12)
    assert b"login contract passed first" in result
    print("Independent directory delivery of approved revision 2 passed its contract", flush=True)


def previous_project(lab, old):
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.2.2"
    with lab.serve(old):
        lab.new_project("a")
        lab.profile("localpi")
        for agent in [LEAD, DEV, QA]:
            lab.spawn(agent, bins=old)
            lab.write(action="join", harness="pi", **change(agent, "localpi"))
        lab.write(action="leader", agent=LEAD)
        lab.write(action="create", scope="Legacy", outcome="Keep queued", acceptance="Review")
        before = lab.board()
        pending, = before["orders"]
        assert pending["state"] == "READY" and not before["automatic"]
        return before


def exercise(lab, server, old):
    lab.env.update(TERM="xterm-256color")
    source = lab.home / "projects/my-app"
    source.mkdir(parents=True)
    (source / "verify_login.py").write_text(CHECK)
    (source / "login.py").write_text("# stub")
    with ExitStack() as stack:
        lab.select(old or BINS)
        api = lab.account(stack, "localpi", "pending", "pi")
        before = previous_project(lab, old) if old else None
        create_people = [] if old else ["Ethan", "Sophia", "Lucas"]
        lab.select(BINS)
        with lab.serve():
            internal(lab, server)
            if not old:
                lab.profile("localpi")
                lab.service("secretary", "localpi")
            with Terminal(lab).open("en", 110, 30) as tty:
                goal, stages, signature = onboard(lab, tty, api, create_people)
                index, = lab.api("secretary", action="intake", step="list")["drafts"]
                draft = lab.api("secretary", action="intake", step="get", draft_id=index["draft_id"])
                assert draft["status"] == "ordered" and draft["order"] == goal
                actions = [v["action"] for v in draft["steps"][1:]]
                assert actions == ["person"] * len(create_people) + ["team", "goal"]
                print("One dispatched goal with its reviewed scope and no project start", flush=True)
                deliver(lab, tty, api, goal, stages, signature)
                assert (source / "login.py").read_text() == "# stub"
            verify_delivery(lab)
            if old:
                after = lab.board()
                for key in ["instance", "seats", "leader", "automatic"]:
                    assert after[key] == before[key], key
                # Verify every original field. Only the ownership check and
                # per-order historical hold are new in the admin view.
                original, = before["orders"]
                assert not after["stopped"] and not after["active_runs"]
                assert after["orders"] == [dict(original, owner_verified=True,
                                                 dispatch_intent="historical", dispatch_blocker="historical_hold")]
                print("Reused the 0.2.2 team and source without disturbing its original project", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path)
    legacy = parser.parse_args().legacy_bin_dir
    with ThreadingHTTPServer(("127.0.0.1", 0), Catalog) as server:
        server.requests = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="first-") as root:
                exercise(UpgradeLab(Path(root)), server, legacy.resolve() if legacy else None)
        finally:
            server.shutdown()
            thread.join(5)
