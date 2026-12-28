"""V09–V12. Real Pi sessions and mailbox evidence. No project start on the happy path.

This drives the local order API directly. The integrated Home journey also
checks that a natural-language message reaches this boundary exactly once.
"""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import re
import subprocess
import tempfile
import threading

from autonomy_lab import Gate
from harness_profiles import MODELS
from roadmap_lab import Lab, nonce
from run_tool_profiles import RunTools
from workbench_upgrade import readonly

LEAD, AUTHOR, PEER, OTHER = "8961", "8962", "8963", "8964"


def sandbox(stack, lab_type=Lab):
    root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="orders-")))
    lab = lab_type(root)
    lab.env.pop("MPA_WORK_CONCURRENCY", None)
    lab.env.update(GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                   GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_EMAIL="test@example.invalid",
                   PI_SKIP_VERSION_CHECK="1")
    return lab


def session(lab, stack, key, agent, script, required="project_work"):
    api = lab.account(stack, key, agent, "pi")
    api.RequestHandlerClass, api.script, api.required = RunTools, script, required
    return api


def setup(lab, stack, agents, script):
    for key, agent in agents.items():
        session(lab, stack, key, agent, script)
    stack.enter_context(lab.serve())
    for key, agent in agents.items():
        lab.profile(key)
        lab.spawn(agent)


def project(lab, name, people, git=False, files=None):
    files = files or {"answer.py": "value = 0\n",
             "check.py": "import answer\nassert answer.value == 42\nprint('peer verified')\n"}
    if git:
        source = lab.home / ("source-" + name)
        source.mkdir()
        for path, body in files.items():
            (source / path).write_text(body)
        for args in [["init", "-q", "-b", "develop"], ["add", "."], ["commit", "-qm", "input"]]:
            subprocess.run(["git", *args], cwd=source, env=lab.env, check=True, timeout=10)
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", name,
                "--location", str(source))
    else:
        lab.new_project(name, files)
    if not lab.board(name)["enabled"]:
        lab.write(name, action="enable")
    for agent in people:
        profile = next(key for key, api in lab.apis.items() if api.owner == agent)
        lab.write(name, action="join", agent=agent, harness="pi", profile_id=profile, revision=1)
    lab.write(name, action="leader", agent=people[0])
    assert not lab.board(name).get("stopped", False)


def issue(lab, project, title, **fields):
    req = dict(action="create", outcome=title, scope=title, acceptance="verified evidence",
               dispatch_intent="execute")
    return lab.write(project, **(req | fields))["id"]


def dbrows(lab, sql, *args):
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        return db.execute(sql, args).fetchall()


def counters(lab, user_actions, intervals=None):
    rows = dbrows(lab, "SELECT state,count(*) FROM order_attempts GROUP BY state")
    roots, = dbrows(lab, "SELECT count(*) FROM order_dispatch")
    attempts = sum(n for _, n in rows)
    posts = sum(api.posts for api in lab.apis.values())
    assert all(not api.error for api in lab.apis.values())
    (approvals,), = dbrows(lab, "SELECT count(*) FROM chat_requests")
    assert not approvals
    assert dbrows(lab, "SELECT count(*) FROM work_log WHERE actor='0' AND request->>'action'='create' "
                       "AND request->>'parent' IS NULL") == [roots]
    print("claims", rows, "requests", posts, flush=True)
    return dict(user_actions=user_actions, model_requests=posts, roots=roots[0], runs=attempts,
                approvals=approvals, dispatches=roots[0], intervals=intervals or [])


def submitted(lab, name="a", timeout=90):
    return lab.until(lambda: lab.board(name),
                     lambda b: b["orders"][0]["state"] == "SUBMITTED" and not b["active_runs"], timeout)


def deliver(git):
    with ExitStack() as stack:
        lab = sandbox(stack)

        def respond(api, request, turns):
            if api.owner == AUTHOR:
                if len(turns) == 1:
                    return "write", dict(path="answer.py", content="value = 42\n")
                if git:
                    if len(turns) == 2:
                        return "mpa_git_sync", dict(action="push", paths=["answer.py"])
                    sha = re.search(r'"commit"\s*:\s*"([a-f0-9]{40,64})"', str(turns[-1]))
                    assert sha
                    return dict(action="submit", commit=sha.group(1), evidence="answer.py ready")
                assert "answer.py" in str(turns[-1])
                return dict(action="submit", evidence="snapshot candidate ready")
            if api.owner == PEER:
                assert "mpa_git_sync" not in str(request["tools"])
                if len(turns) == 1:
                    return "bash", dict(command="python3 -B check.py")
                assert "peer verified" in str(turns[-1])
                return dict(action="submit", evidence="independent check.py passed", passed=True)
            orders = lab.board()["orders"]
            if len(orders) == 1:
                return dict(action="wait", note="independent implementation",
                            plan=dict(scope="module", acceptance="returns 42", verification="check.py",
                                      write_paths=["answer.py"]), actions=[dict(
                                action="create", owner=AUTHOR, outcome="Set answer to 42", scope="answer",
                                write_paths=["answer.py"], acceptance="run check.py")])
            child = orders[-1]
            assert child["state"] == "SUBMITTED"
            accept = dict(action="accept", id=child["id"], note="inspected")
            if len(orders) == 2:
                if git:
                    return dict(action="wait", note="verify", actions=[accept, dict(
                        action="create", owner=PEER, outcome="Run check.py", scope="check", acceptance="passes",
                        independent=True, verify_order=child["id"], verify_run=child["delivery_run"])])
                return dict(action="wait", note="assemble", actions=[accept],
                            integrate=dict(orders=[child["id"]], verifier=PEER,
                                           independent=True, checks="run check.py"))
            check = child["git_check" if git else "integration_check"]
            assert check["passed"] and child["owner"] != orders[1]["owner"]
            citation = dict(commit=orders[1]["commit"]) if git else dict(integration_id=orders[0]["integration"]["id"])
            return dict(action="submit", actions=[accept], evidence="independent peer verified", **citation)

        setup(lab, stack, dict(lead=LEAD, author=AUTHOR, peer=PEER), respond)
        project(lab, "a", [LEAD, AUTHOR, PEER], git)
        receipt = lab.write(action="create", outcome="Return 42", dispatch_intent="execute",
                            work_kind="change", planning=True, require_independent=True)
        board = submitted(lab)
        root, author, peer = board["orders"]
        assert root["id"] == receipt["id"] and author["state"] == peer["state"] == "ACCEPTED"
        assert peer["result"] == "independent check.py passed"
        if git:
            assert root["commit"] == author["commit"] == peer["git_check"]["commit"]
            assert (lab.home / "source-a/answer.py").read_text() == "value = 0\n"
        else:
            assert root["snapshot_id"] and root["integration"]["state"] == "ready"
            assert (lab.home / "input-a/answer.py").read_text() == "value = 0\n"
        assert all(api.checked for api in lab.apis.values())
        assert dbrows(lab, "SELECT count(*) FROM order_attempts a JOIN work_runs w ON a.run=w.id "
                           "WHERE w.ended_ms IS NOT NULL AND a.ended_ms IS NOT NULL") == [(5,)]
        print("V09", "git" if git else "snapshot", "one dispatch, original unchanged, five receipts")
        return counters(lab, 1)


def resident(recovery=None):
    with ExitStack() as stack:
        lab = sandbox(stack)
        started = threading.Event()

        def respond(api, request, turns):
            b = lab.board()
            if not b["orders"]:
                return dict(status="idle")
            order, = b["orders"]
            req = dict(id=order["id"], version=b["version"], request_id=nonce())
            if order["state"] == "READY":
                assert not started.is_set()
                started.set()
                return "project_plan", dict(action="work", request=dict(req, action="start"))
            if order["state"] == "RUNNING":
                run, = dbrows(lab, "SELECT run FROM order_attempts WHERE ended_ms IS NULL")
                assert run[0] in str(turns[-1])
                return "project_plan", dict(action="work", request=dict(
                    req, action="submit", evidence="resident inspected the plan", attempt=run[0]))
            assert order["state"] == "SUBMITTED"
            return dict(status="done")

        api = session(lab, stack, "captain", LEAD, respond, "project_plan")
        lab.env.update(MPA_PI_SOURCE_AGENT_DIR=str(lab.home / "private-captain"))
        with ExitStack() as servers:
            servers.enter_context(lab.serve())
            source = lab.home / "source"
            source.mkdir()
            (source / "README.md").write_text("resident fixture\n")
            lab.invoke("mpa_project", "--no-auto-launch", "new", "--name", "a", "--location", str(source))
            lab.spawn(LEAD)
            lab.api(f"orchestrator/agents/{LEAD}/hire", project_name="a", harness="pi",
                    model=MODELS["pi"], is_leader=True)
            status = lambda: lab.request(f"orchestrator/agents/{LEAD}/status")
            lab.until(status, lambda state: api.checked and state["agent"]["lifecycle_status"] == "idle", 45)
            before = api.posts
            current = status()
            agent = current["agent"]
            if recovery == "offline":
                # Dispatch while host launch is disabled. Reopening with
                # hosts available must replay the durable inbox on startup.
                servers.close()
                lab.env["MPA_HOST_MODE"] = "off"
                servers.enter_context(lab.serve())
            if recovery == "stopped":
                result = lab.api(f"orchestrator/agents/{LEAD}/stop", confirm_id=LEAD,
                                 expected_identity=agent["identity"], expected_project="a",
                                 expected_instance=lab.board()["instance"],
                                 expected_host_session_id=agent["host_session_id"],
                                 expected_pid=current["captain_pid"], expected_status="idle")
                assert result["status"] == "stopped"
            order = issue(lab, "a", "Report on the current plan", work_kind="read_only")
            if recovery:
                servers.close()
                lab.env["MPA_HOST_MODE"] = "on"
                assert not started.is_set() and api.posts == before
                assert dbrows(lab, "SELECT state FROM order_events WHERE kind='resident_inbox'") == [("pending",)]
                servers.enter_context(lab.serve())
                if recovery == "stopped":
                    assert not started.wait(1) and api.posts == before
                    assert status()["agent"]["lifecycle_status"] == "stopped"
                    assert not dbrows(lab, "SELECT run FROM order_attempts")
                    lab.invoke("mpa_agent", "--no-auto-launch", "restart", "--id", LEAD)
            b = submitted(lab)
            if recovery:
                assert status()["agent"]["host_session_id"] != agent["host_session_id"]
            assert started.is_set() and b["orders"][0]["id"] == order
            assert not b["enabled"] and b["orders"][0]["result"] == "resident inspected the plan"
            assert dbrows(lab, "SELECT count(*) FROM work_runs") == [(0,)]
            assert dbrows(lab, "SELECT count(*) FROM order_events e JOIN order_attempts a "
                               "ON e.visible_ref=a.run WHERE e.kind='resident_inbox' AND e.state='claimed' "
                               "AND a.state='completed' AND a.order_id=?", order) == [(1,)]
            lab.until(status, lambda state: state["agent"]["lifecycle_status"] == "idle", 25)
            print("V10" if recovery else "V09", recovery or "resident",
                  "· durable notice, authenticated start and submission, no on-demand run", flush=True)
            return counters(lab, 3 if recovery == "stopped" else 1) | dict(model_requests=api.posts - before)


def controls():
    with ExitStack() as stack:
        lab = sandbox(stack)
        gate = Gate()
        titles = []

        def respond(api, request, turns):
            o, = [o for o in lab.board()["orders"] if o.get("run")]
            titles.append(o["outcome"])
            if o["outcome"] == "cancel-active":
                gate.hold()
            return dict(action="submit", evidence="checked")

        class CancellableTools(RunTools):
            def write_events(self, reply):
                try:
                    super().write_events(reply)
                except (BrokenPipeError, ConnectionResetError):
                    # A cancelling host can close the socket before the held
                    # response is flushed. Only the revoked attempt may do so.
                    if not gate.release.is_set() or titles != ["cancel-active"]:
                        raise

        setup(lab, stack, dict(lead=LEAD), respond)
        lab.apis["lead"].RequestHandlerClass = CancellableTools
        project(lab, "a", [LEAD])
        lab.write(action="automatic", on=False)
        draft = issue(lab, "a", "draft", dispatch_intent="draft")
        held = issue(lab, "a", "later", dispatch_intent="hold")
        cancelled = issue(lab, "a", "cancel-before")
        lab.write(action="cancel", id=cancelled)
        active = issue(lab, "a", "cancel-active")
        assert not lab.board()["active_runs"] and not titles
        try:
            lab.write(action="automatic", on=True)
            assert gate.entered.wait(30)
            assert titles == ["cancel-active"]
            lab.write(action="cancel", id=active)
            assert dbrows(lab, "SELECT state FROM order_attempts WHERE order_id=?", active) == [("cancelled",)]
        finally:
            gate.release.set()
        finished = lab.until(lab.board, lambda b: not b["active_runs"])
        assert [o["state"] for o in finished["orders"]] == ["DRAFT", "LOCKED", "CANCELLED", "CANCELLED"]
        assert dbrows(lab, "SELECT count(*) FROM order_attempts WHERE order_id IN (?,?,?)",
                      draft, held, cancelled) == [(0,)]
        lab.write(action="release", id=held)
        lab.until(lab.board, lambda b: b["orders"][1]["state"] == "SUBMITTED" and not b["active_runs"])
        assert titles == ["cancel-active", "later"]
        print("V10 · cancellation revoked active attempt, one explicit release, zero accidental starts")
        return counters(lab, 9)


def parallel(reverse=False):
    slow_owner, peer = (PEER, AUTHOR) if reverse else (AUTHOR, PEER)
    with ExitStack() as stack:
        lab = sandbox(stack)
        a = Gate(timeout=100)
        order_ids = {}

        def respond(api, request, turns):
            if api.owner == LEAD:
                orders = lab.board()["orders"]
                if len(orders) == 1:
                    return dict(action="wait", note="both members", actions=[
                        dict(action="create", owner=slow_owner, outcome="read-A", scope="A",
                             write_paths=["answer.py"], acceptance="A evidence"),
                        dict(action="create", owner=peer, outcome="read-B", scope="B",
                             write_paths=["check.py"], acceptance="B evidence"),
                        dict(action="create", owner=peer, outcome="wait-C", scope="C",
                             write_paths=["answer.py"], acceptance="C evidence")])
                decisions = [dict(action="accept", id=o["id"], note="checked")
                             for o in orders[1:] if o["state"] == "SUBMITTED"]
                if all(o["state"] in ("ACCEPTED", "SUBMITTED") for o in orders[1:]):
                    return dict(action="submit", actions=decisions, evidence="A B C")
                return dict(action="wait", note="remaining tasks", actions=decisions)
            if api.owner == OTHER:
                assert a.entered.is_set() and not a.release.is_set()
                assert "read-A" not in str(request["messages"]) and "other-project" in str(request["messages"])
                return dict(action="submit", evidence="project b only")
            if api.owner == slow_owner:
                if "same-owner" in str(request["messages"]):
                    assert a.release.is_set()
                    return dict(action="submit", evidence="serial")
                assert "other-project" not in str(request["messages"])
                a.hold()
                return dict(action="submit", evidence="A done")
            assert a.entered.wait(20)
            current, = [o for o in lab.board()["orders"] if o["owner"] == peer and o.get("run")]
            if current["outcome"] == "wait-C":
                assert a.release.is_set()
            return dict(action="submit", evidence=current["outcome"] + " done")

        setup(lab, stack, dict(lead=LEAD, author=AUTHOR, peer=PEER, other=OTHER), respond)
        project(lab, "a", [LEAD, AUTHOR, PEER])
        project(lab, "b", [OTHER])
        project(lab, "c", [slow_owner])
        try:
            issue(lab, "a", "parallel", write_paths=["answer.py", "check.py"])
            assert a.entered.wait(30), [api.error for api in lab.apis.values()]
            issue(lab, "c", "same-owner")
            other = issue(lab, "b", "other-project")
            submitted(lab, "b", timeout=45)
            board = lab.until(lab.board, lambda b: b["orders"][2]["state"] == "ACCEPTED", 35)
            order_ids = {o["outcome"]: o["id"] for o in board["orders"]}
            assert board["orders"][1]["state"] == "RUNNING"
            assert board["orders"][3]["state"] == "LOCKED" and "write_conflict" in board["orders"][3]["blockers"]
            assert not lab.board("c")["active_runs"] and not a.release.is_set()
        finally:
            a.release.set()
        submitted(lab, "a")
        c = submitted(lab, "c")
        order_ids.update(other=other, same=c["orders"][0]["id"])
        spans = []
        for title in ["read-A", "read-B", "other", "wait-C", "same"]:
            row, = dbrows(lab, "SELECT started_ms,ended_ms FROM work_runs WHERE order_id=?", order_ids[title])
            spans.append([t * 1_000_000 for t in row])
        slow, quick, other, conflict, serial = spans
        assert slow[0] < quick[1] <= slow[1] and slow[0] < other[0] < other[1] <= slow[1], spans
        assert slow[1] <= conflict[0] and slow[1] <= serial[0], spans
        print("V11 · slow owner", slow_owner, "intervals [A, B, b, C, c] ns", spans, "gate ns", a.interval())
        return counters(lab, 3, spans)


def waiting():
    """A real user question retires only its own claim. B stays runnable."""
    with ExitStack() as stack:
        lab = sandbox(stack)

        def respond(api, request, turns):
            if api.owner == LEAD:
                return dict(action="wait", note="Which sample was intended?")
            assert api.owner == OTHER and lab.board()["orders"][0]["state"] == "WAITING"
            assert "Which sample" not in str(request["messages"])
            return dict(action="submit", evidence="independent result")

        setup(lab, stack, dict(lead=LEAD, other=OTHER), respond)
        project(lab, "a", [LEAD])
        project(lab, "b", [OTHER])
        issue(lab, "a", "ask about sample")
        lab.until(lab.board, lambda b: b["orders"][0]["state"] == "WAITING" and not b["active_runs"])
        issue(lab, "b", "independent")
        assert submitted(lab, "b")["orders"][0]["result"] == "independent result"
        assert lab.board()["orders"][0]["state"] == "WAITING"
        assert dbrows(lab, "SELECT project,count(*) FROM work_runs GROUP BY project") == [("a", 1), ("b", 1)]
        return counters(lab, 2)


def repeated():
    """Cross 12 real claims. The Rust v12 test also advances the store clock."""
    with ExitStack() as stack:
        lab = sandbox(stack)
        injected = threading.Event()

        def respond(api, request, turns):
            if api.owner == AUTHOR:
                orders = lab.board()["orders"]
                if len(orders) == 4 and not injected.is_set():
                    injected.set()
                    # Invalid evidence is rejected; the Leader recovers the
                    # member without having to reactivate the whole goal.
                    return dict(action="submit", evidence="")
                return dict(action="submit", evidence="verified case")
            orders = lab.board()["orders"]
            actions = []
            if len(orders) > 1:
                child = orders[-1]
                if child["state"] == "FAILED":
                    return dict(action="wait", note="repeat failed case",
                                actions=[dict(action="retry", id=child["id"])])
                assert child["state"] == "SUBMITTED"
                actions.append(dict(action="accept", id=child["id"], note="reviewed evidence"))
            if len(orders) == 8:
                return dict(action="submit", actions=actions, evidence="seven cases verified")
            actions.append(dict(action="create", owner=AUTHOR, scope=f"case-{len(orders)}",
                                outcome="verify", acceptance="report"))
            return dict(action="wait", actions=actions, note="collect evidence")

        setup(lab, stack, dict(lead=LEAD, author=AUTHOR), respond)
        project(lab, "a", [LEAD, AUTHOR])
        order = issue(lab, "a", "long work")
        def progress():
            view = lab.board()
            return view["orders"][0]["state"], len(view["active_runs"])
        state, _ = lab.until(progress, lambda result: result in [("FAILED", 0), ("SUBMITTED", 0)], 180)
        assert state == "SUBMITTED" and injected.is_set()
        board = lab.board()
        assert len(board["orders"]) == 8 and board["orders"][0]["id"] == order
        assert all(o["state"] == "ACCEPTED" for o in board["orders"][1:])
        result = counters(lab, 1)
        assert result["runs"] > 12 and result["roots"] == 1
        return result


CASES = {"V09": [lambda: deliver(True), lambda: deliver(False), resident],
         "V10": [controls, lambda: resident("offline"), lambda: resident("stopped")], "V11": [parallel, lambda: parallel(True), waiting], "V12": [repeated]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=CASES)
    parser.add_argument("--mode", choices=("git", "snapshot", "resident"))
    args = parser.parse_args()
    tests = CASES[args.case]
    if args.mode:
        assert args.case == "V09"
        tests = [tests[("git", "snapshot", "resident").index(args.mode)]]
    samples = [test() for test in tests]
    counts = {key: sum(s[key] for s in samples) for key in samples[0] if key != "intervals"}
    counts["intervals"] = [span for sample in samples for span in sample["intervals"]]
    print("AUTONOMY " + json.dumps(counts))
