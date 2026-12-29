"""V09. The M72–M78 joint journey on the normal Home screen.

Real Pi transports, deterministic model streams and disposable input projects.
The example feature belongs to these fixtures. V28 exercises independent real
models separately. No model reply can set the project switch or approve a plan.
"""
import argparse
from contextlib import ExitStack
import json
import re
from pathlib import Path

from autonomy_lab import Gate, HostTrace
from autonomy_legacy import LegacyLab, doctor
from harness_profiles import BINS, MODELS
from roadmap_lab import nonce
from workbench_upgrade import writer
from manager_handoff import MANAGER, PROJECT, SPAWN
from order_dispatch import AUTHOR, LEAD, PEER, dbrows, project, sandbox, session, submitted
from personal_tools import model_input, setup, turns
from terminal_lab import Terminal

SMALL_TALK = "先聊一句，向日葵是什么颜色？"
GOAL = "Configure a new Agent's Harness and model at spawn time"
BEFORE = 'def spawn():\n    return ("default", "default")\n'
AFTER = 'def spawn(harness="default", model="default"):\n    return (harness, model)\n'
CHECK = """from spawn import spawn
assert spawn() == ("default", "default")
assert spawn(harness="Pi", model="Example") == ("Pi", "Example")
assert spawn(model="Preview") == ("default", "Preview")
print("SPAWN-CHECK-PASSED")
"""
MULTI = "给 MPA 项目派两项独立任务，分别检查 spawn.py 和 check.py，只读调查并各交一份报告。"
HOLD = "请给 MPA 项目派个任务，改进 spawn.py。先排队别做。"
RECORD = "请给 MPA 项目先记下来一个改进 spawn.py 的需求。"
INVESTIGATE = "请帮我先查清楚 MPA 项目 spawn.py 无法选择模型的原因，别写文件。"
SEATS = dict(lead=LEAD, implement=AUTHOR, verify=PEER)
RESIDENT = "请给 My-Power-Agent 项目派一个只读任务，核对负责人的工程名和工作分支并提交结果。"


def engineer(lab, gate, git, managed):
    def reply(api, req, tools):
        if api.owner != LEAD:
            assert SPAWN not in json.dumps(req["messages"], ensure_ascii=False), "private Leader brief leaked"
        if api.owner == AUTHOR:
            if len(tools) == 1:
                return "write", dict(path="spawn.py", content=AFTER)
            if git:
                if len(tools) == 2:
                    return "mpa_git_sync", dict(action="push", paths=["spawn.py"])
                sha = re.search(r'"commit"\s*:\s*"([a-f0-9]{40,64})"', str(tools[-1]))
                assert sha
                return dict(action="submit", commit=sha.group(1), evidence="spawn.py ready")
            assert "spawn.py" in str(tools[-1])
            return dict(action="submit", evidence="spawn.py ready")
        if api.owner == PEER:
            assert "mpa_git_sync" not in str(req["tools"])
            if len(tools) == 1:
                return "bash", dict(command="python3 -B check.py")
            assert "SPAWN-CHECK-PASSED" in str(tools[-1])
            return dict(action="submit", passed=True, evidence="SPAWN-CHECK-PASSED")
        assert api.owner == LEAD
        if not tools or len(tools) == 1:
            prompt = json.dumps(req["messages"], ensure_ascii=False)
            assert SPAWN in prompt, "the original user requirements did not reach the Leader"
            assert ("At next availability" in prompt) == managed, "Leader scheduling advice"
        orders = lab.board(PROJECT)["orders"]
        if len(orders) == 1:
            assert orders[0]["owner"] == LEAD and not orders[0].get("write_paths")
            if len(tools) == 1:
                gate.hold()
                return "project_candidate", dict(action="file", path="spawn.py")
            assert "def spawn()" in str(tools[-1])
            return dict(action="wait", note="implementation requested",
                        plan=dict(scope="spawn helper", write_paths=["spawn.py"],
                                  acceptance="configurable with defaults", verification="check.py"),
                        actions=[dict(action="create", owner=AUTHOR, outcome=GOAL,
                                      scope="spawn.py", acceptance="check.py passes",
                                      write_paths=["spawn.py"])])
        child = orders[-1]
        assert child["state"] == "SUBMITTED"
        accept = dict(action="accept", id=child["id"], note="reviewed")
        if len(orders) == 2:
            if git:
                return dict(action="wait", note="verify commit", actions=[accept, dict(
                    action="create", owner=PEER, scope="check", outcome="Run check.py",
                    acceptance="passes", independent=True, verify_order=child["id"],
                    verify_run=child["delivery_run"])])
            return dict(action="wait", note="verify integration", actions=[accept],
                        integrate=dict(orders=[child["id"]], verifier=PEER,
                                       independent=True, checks="run check.py"))
        assert child["git_check" if git else "integration_check"]["passed"]
        citation = dict(commit=orders[1]["commit"]) if git else dict(integration_id=orders[0]["integration"]["id"])
        return dict(action="submit", actions=[accept], evidence="SPAWN-CHECK-PASSED", **citation)

    return reply


def upgrade(lab, stack, secretary):
    """Start the project on the selected previous release, preserving its instance."""
    before = lab.board(PROJECT)
    box = lab.root / "state/mailbox.sqlite3"
    old = writer(box)
    assert old in (54, 55)
    pause = doctor(lab, "--pause")["maintenance"]
    assert secretary.process.wait(25) == 0
    backup = lab.home / "previous"
    digest = doctor(lab, "--backup", backup)["sha256"]
    assert doctor(lab, "--verify-backup", backup, "--digest", digest)["verified"]
    doctor(lab, "--resume", pause["id"])
    lab.select(BINS)
    preview = lab.cli("agent-channel", "storage-check")
    assert writer(box) == old and not preview["dispatch_inventory"][0]["continue"]
    assert lab.cli("agent-channel", "storage-migrate")["writable"] and writer(box) == 58
    secretary.process = stack.enter_context(lab.serve())
    after = lab.board(PROJECT)
    assert after["instance"] == before["instance"] and after["leader"] == before["leader"]
    assert not after["orders"] and not after["stopped"]
    print("Upgraded", old, "→", writer(box), "before Home opened", flush=True)


def resident(lab, request, tools):
    board = lab.board(PROJECT)
    if not board["orders"]:
        return dict(status="idle")
    order, = board["orders"]
    args = dict(id=order["id"], version=board["version"], request_id=nonce())
    if order["state"] == "READY":
        return "project_plan", dict(action="work", request=dict(args, action="start"))
    if order["state"] == "RUNNING":
        (run,), = dbrows(lab, "SELECT run FROM order_attempts WHERE ended_ms IS NULL")
        if "branch_name" not in str(tools[-1]):
            assert run in str(tools[-1])
            assert RESIDENT in str(tools[-1]) and "At next availability" in str(tools[-1])
            return "project_info", {}
        assert PROJECT in str(tools[-1]) and LEAD in str(tools[-1])
        branch = re.search(r'"branch_name"\s*:\s*"([^"]+)"', str(tools[-1]))
        assert branch
        evidence = f"RESIDENT-CHECK-PASSED {PROJECT} {branch.group(1)}"
        return "project_plan", dict(action="work", request=dict(args, action="submit", attempt=run,
                                                              evidence=evidence))
    assert order["state"] == "SUBMITTED"
    return dict(status="done")


def team(lab, stack, mode, gate, legacy):
    # No global launch/concurrency override and no project start at any point.
    lab.env.pop("MPA_HOST_MODE", None)
    assignment = dict(hold=HOLD, record=RECORD, investigate=INVESTIGATE,
                      multi=MULTI, resident=RESIDENT).get(mode, SPAWN)
    items = []

    def desk(api, messages, names):
        data = model_input(messages)
        if "order_report" in data:
            assert not any(k in data for k in ("history", "continuation", "user"))
            assert not any("chat_" in name for name in names)
            report = data["order_report"]
            assert report["kind"] == "root_submitted" and report["status"] == "current"
            assert "CHECK-PASSED" in report["evidence"]
            return "READY-FOR-REVIEW " + report["evidence"]
        if data["user"] == SMALL_TALK:
            return "SUNFLOWER-YELLOW"
        assert data["user"] == assignment and not any(m["role"] == "tool" for m in messages)
        if mode == "resident":
            return "chat_goal", dict(action="create", project=PROJECT, work_kind="read_only",
                                     outcome="Check project name and branch", scope="Project metadata",
                                     acceptance="Report project and branch", verification="Use project_info")
        if mode == "multi":
            if items:
                assert data["continuation"]["state"] == "done"
            assert len(items) < 2
            topic = ("spawn.py", "check.py")[len(items)]
            items.append(topic)
            return "chat_goal", dict(action="create", project=PROJECT, item=len(items),
                                     outcome="Inspect " + topic, work_kind="read_only",
                                     scope=topic, acceptance="Report", verification="Read the file")
        assert not data.get("continuation")
        if mode in ("record", "investigate"):
            # Neither the model nor the manager repeats the scope or timing.
            outcome = "Inspect spawn.py" if mode == "investigate" else GOAL
            return "chat_goal", dict(action="create", project=PROJECT, outcome=outcome)
        # No technical plan, dispatch mode, paths or account choice.
        return "chat_goal", dict(action="create", project=PROJECT, outcome=GOAL,
                                 work_kind="change", require_independent=True)

    def advice(api, request, identity):
        prompt = json.dumps(request["messages"], ensure_ascii=False)
        assert assignment in prompt
        # A dispatch summary is deliberately less specific than the human request.
        outcome = "Check project name and branch" if mode == "resident" else "Update the agent factory"
        if mode == "investigate":
            outcome = "Inspect spawn.py"
        return dict(outcome="Inspect " + items[-1] if items else outcome, recipient=LEAD,
                    schedule="On hold" if mode == "hold" else "At next availability")

    def inspect(api, req, tools):
        assert mode in ("multi", "investigate") and api.owner == LEAD
        assert "mpa_git_sync" not in str(req["tools"])
        if len(tools) == 1:
            return "project_candidate", dict(action="file", path="spawn.py" if "Inspect spawn.py" in str(req) else "check.py")
        assert "spawn" in str(tools[-1])
        if mode == "investigate":
            assert "def spawn():" in str(tools[-1])
            return dict(action="submit", evidence="CHECK-PASSED: spawn() has no model parameter",
                        plan=dict(scope="spawn.py", acceptance="Identify the limitation",
                                  verification="Read the function signature", write_paths=[]))
        return dict(action="submit", evidence=f"CHECK-PASSED-{api.checked}")

    script = (inspect if mode in ("hold", "record", "investigate", "multi")
              else engineer(lab, gate, mode == "git", mode != "leader"))
    if mode == "resident":
        session(lab, stack, "captain", LEAD, lambda api, req, turns: resident(lab, req, turns), "project_plan")
        lab.env["MPA_PI_SOURCE_AGENT_DIR"] = str(lab.home / "private-captain")
    else:
        for key, agent in SEATS.items():
            session(lab, stack, key, agent, script)
    manager = lab.account(stack, "director", MANAGER, "pi")
    manager.workflow = advice
    secretary = setup(lab, stack, desk)
    if mode == "resident":
        source = lab.home / "original"
        source.mkdir()
        (source / "README.md").write_text("Isolated resident\n")
        lab.invoke("mpa_project", "--no-auto-launch", "new", "--name", PROJECT, "--location", str(source))
        lab.spawn(LEAD)
        lab.api(f"orchestrator/agents/{LEAD}/hire", project_name=PROJECT, harness="pi",
                model=MODELS["pi"], is_leader=True)
        lab.until(lambda: lab.request(f"orchestrator/agents/{LEAD}/status"),
                  lambda state: lab.apis["captain"].checked and state["agent"]["lifecycle_status"] == "idle")
    else:
        for key, agent in SEATS.items():
            lab.profile(key)
            lab.spawn(agent)
        project(lab, PROJECT, list(SEATS.values()), git=mode == "git",
                files={"spawn.py": BEFORE, "check.py": CHECK})
    if mode != "leader":
        lab.profile("director")
        lab.service("manager", "director")
        lab.spawn(MANAGER)
        prior = dict(expires_ms=4102444800000, advice_calls=4) if legacy else {}
        lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=[PROJECT], level=2, **prior)
    if legacy:
        upgrade(lab, stack, secretary)
    return assignment, stack.enter_context(HostTrace(secretary)), stack.enter_context(HostTrace(manager))


def talk(lab, tty, text):
    tty.paste(text)
    tty.keys("Enter")
    page = lab.until(lambda: turns(lab), lambda page: any(
        t.get("text") == text and t["status"] in ("done", "interrupted")
        for t in page["items"]), timeout=70)
    turn, = [t for t in page["items"] if t.get("text") == text]
    assert turn["status"] == "done" and not page["pending"], (turn["status"], turn.get("reason"))
    return turn


def reports(lab, n):
    def current():
        return [t for t in turns(lab)["items"] if t.get("source") == "order_result"]

    return lab.until(current, lambda rows: len(rows) == n and all(
        t["status"] == "done" for t in rows), timeout=90)


def verify(lab, mode):
    root, author, peer = submitted(lab, PROJECT)["orders"]
    assert root["state"] == "SUBMITTED" and author["state"] == peer["state"] == "ACCEPTED"
    assert author["owner"] == AUTHOR and peer["owner"] == PEER and peer["result"] == "SPAWN-CHECK-PASSED"
    assert author["write_paths"] == ["spawn.py"]
    if mode == "git":
        assert root["commit"] == author["commit"] == peer["git_check"]["commit"]
    else:
        assert root["snapshot_id"] and root["integration"]["state"] == "ready"
    origin = lab.home / (("source-" if mode == "git" else "input-") + PROJECT)
    assert (origin / "spawn.py").read_text() == BEFORE and (origin / "check.py").read_text() == CHECK
    assert all(lab.apis[key].checked for key in SEATS)


def run(mode, legacy=None):
    with ExitStack() as stack:
        lab, gate = sandbox(stack, LegacyLab), Gate(timeout=75)
        lab.select(legacy or BINS)
        text, desk, manager = team(lab, stack, mode, gate, legacy)
        stack.callback(gate.release.set)
        n = 2 if mode == "multi" else 1
        held = mode in ("hold", "record")
        notifications = 0 if held else n
        parallel = not held and mode not in ("multi", "investigate", "resident")
        with Terminal(lab).open("zh", 139, 45) as tty:
            turn = talk(lab, tty, text)
            assert turn["business"]["confirmed"] and not turn["progress"].get("wake")
            assert manager.accepted == (0 if mode == "leader" else n)
            assert turn["starts"] == n
            if mode in ("git", "snapshot"):
                # These two tool events belong to one user assignment.
                tty.wait("咨询经理", also=("交办方案", "chat_goal"))
                assert [call["source"].get("stage") for call in turn["calls"]
                        if call["tool"] == "chat_goal"] == ["manager_consultation", "goal_plan"]
            # Validate what a user can read without opening a separate board.
            for receipt in [*turn.get("earlier_dispatches", []), turn["business"]]:
                for step in receipt["completed"]:
                    if step["kind"] != "goal":
                        continue
                    tty.wait(step["id"], also=(PROJECT, f"负责人 #{LEAD}"))
                    assert step["owner"] == LEAD and step["project"] == PROJECT
                    if mode == "investigate":
                        assert step["read_only"], step
                    if held:
                        assert step["dispatch_intent"] == "hold", step
                        tty.wait("解除这张工单的暂缓", also=("用户", step["id"]))
            # A fast read-only item can submit while the second dispatch is
            # being issued. Its report is a separate, concurrent Home turn.
            # Count the exact total below once all reports are durable.
            if mode not in ("multi", "investigate"):
                assert desk.posts == n
            if parallel:
                assert gate.entered.wait(45), "the original assignment was not claimed"
                assert lab.board(PROJECT)["active_runs"] and len(lab.board(PROJECT)["orders"]) == 1
                assert not any(t.get("source") == "order_result" for t in turns(lab)["items"])
                talk(lab, tty, SMALL_TALK)
                tty.wait("SUNFLOWER-YELLOW", timeout=15)
                assert desk.posts == 2 and gate.end_ns is None
                gate.release.set()
                verify(lab, mode)
            cards = reports(lab, notifications)
            if notifications:
                tty.wait("READY-FOR-REVIEW", timeout=20)
        rows = dbrows(lab, "SELECT order_id,intent FROM order_dispatch ORDER BY slot")
        assert len(rows) == n and len({o for o, _ in rows}) == n
        assert all(intent == ("hold" if not notifications else "execute") for _, intent in rows), rows
        assert dbrows(lab, """SELECT count(*) FROM chat_requests
                           WHERE state IN ('pending','deferred') OR decision->>'decision'='approve'""") == [(0,)]
        assert dbrows(lab, """SELECT count(*) FROM dispatch_actions a JOIN dispatch_attempts p
                          USING(action,operation,attempt) WHERE a.action='root' AND p.state='completed'""") == [(n,)]
        refs = dbrows(lab, "SELECT order_id,visible_ref FROM order_events WHERE kind='root_submitted'")
        assert len(refs) == notifications and {r for _, r in refs} == {c["request_id"] for c in cards}
        if notifications:
            assert {o for o, _ in refs} == {o for o, _ in rows}
        runs = dbrows(lab, "SELECT started_ms,ended_ms FROM order_attempts ORDER BY started_ms")
        if mode == "investigate":
            order, = lab.board(PROJECT)["orders"]
            assert order["state"] == "SUBMITTED" and order["read_only"]
            assert not order.get("write_paths") and not order.get("commit")
            assert "no model parameter" in order["result"]
            assert (lab.home / ("input-" + PROJECT) / "spawn.py").read_text() == BEFORE
        if mode == "resident":
            assert dbrows(lab, "SELECT count(*) FROM work_runs") == [(0,)]
            assert dbrows(lab, "SELECT count(*) FROM order_events WHERE kind='resident_inbox' AND state='claimed'") == [(1,)]
            order, = lab.board(PROJECT)["orders"]
            assert order["state"] == "SUBMITTED"
            assert order["result"].startswith("RESIDENT-CHECK-PASSED " + PROJECT + " ")
            assert order["result"] in cards[0]["answer"]
        assert len(runs) == (5 if parallel else notifications) and all(end and end > start for start, end in runs)
        assert desk.posts == n + int(parallel) + notifications
        assert not any(api.error for api in lab.apis.values())
        metrics = dict(user_actions=1 + int(parallel), approvals=0, dispatches=n, roots=n, runs=len(runs),
                       notifications=notifications, model_requests=sum(api.posts for api in lab.apis.values()),
                       intervals=[[s * 1000000, e * 1000000] for s, e in runs])
        print(mode, "assignments=1", "manager", manager.accepted, "extra conversation", int(parallel),
              json.dumps(metrics), flush=True)
        return metrics


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V09"], default="V09")
    parser.add_argument("--legacy-bin-dir", type=Path)
    modes = ["git", "snapshot", "resident", "leader", "hold", "multi", "record", "investigate"]
    parser.add_argument("--mode", choices=modes)
    args = parser.parse_args()
    if args.legacy_bin_dir:
        modes = ["git", "snapshot", "resident"]
    results = [run(mode, args.legacy_bin_dir.resolve() if args.legacy_bin_dir else None)
               for mode in ([args.mode] if args.mode else modes)]
    print("AUTONOMY " + json.dumps({key: sum((row[key] for row in results), [] if key == "intervals" else 0)
                                     for key in results[0]}))
