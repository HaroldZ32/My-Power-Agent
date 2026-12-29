"""M73. Disposable personal Pi conversations and an independent Manager transport.

The loopback providers choose tools and reply to their authenticated prompts.
Authority, routing, approvals, receipts and all board writes go through the daemon.
"""
import argparse
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile

from autonomy_lab import HostTrace
from autonomy_legacy import LegacyLab
from manager_handoff import initial, pause_claims, LEADER, MANAGER, MEMBER, SPEC
from order_results import script as report_order
from personal_tools import model_input
from roadmap_lab import BINS, nonce


def records(lab, sql, *args):
    mailbox = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(mailbox, uri=True)) as db:
        return db.execute(sql, args).fetchall()


def select(lab, binaries):
    # A release bundle ships the Pi integration next to the binaries, a
    # worktree ships it at the root. Both belong to the tested version.
    binaries = binaries.resolve()
    if binaries == BINS and not hasattr(lab,"select"):
        return  # An ordinary Lab already uses its own release directory.
    if (binaries / "plugins/pi/host.mjs").is_file():
        lab.select(binaries)
    else:
        host = binaries.parents[1] / "plugins/pi/host.mjs"
        assert host.is_file()
        lab.bins = binaries
        lab.env.update(AGENT_CHANNEL_BIN=str(binaries / "agent-channel"),
                       MPA_PI_HOST_SCRIPT=str(host),
                       MPA_PI_EXTENSION_SCRIPT=str(host.parent / "extensions/agent-channel.js"))


def propose(api, messages, names):
    available = {name.split("__")[-1] for name in names}
    if api.direct:
        assert not any(name.endswith(("chat_assignment", "chat_staffing", "chat_import",
                                     "chat_model_config")) for name in available)
    results = [m for m in messages if m["role"] == "tool"]
    continuation = model_input(messages).get("continuation") or {}
    if continuation.get("state") == "answered" and not results:
        return api.tool, api.params
    if continuation.get("state") == "denied" and getattr(api, "independent", None):
        if not results:
            return "chat_staffing", api.params
        if len(results) == 1:
            assert "denied" in str(results[-1]) or "declined" in str(results[-1])
            return "chat_order", api.independent
    if results or continuation:
        return "RECEIPT"
    if not any(name.endswith(api.tool) for name in available):
        assert api.expect_read_only
        return "READ-ONLY"
    return api.tool, api.params


class Dispatch:
    def __init__(self, lab, stack, old=None):
        self.lab, self.stack = lab, stack
        select(lab, old or BINS)
        manager, api = initial(lab, stack)
        if old is None:
            pause_claims(lab)
        self.manager, self.api = manager, api
        self.trace = stack.enter_context(HostTrace(manager))
        api.script = propose
        manager.advice = dict(outcome="Repair export", schedule="After import", recipient=LEADER)
        self.sent, self.decisions, self.approved, self.before = 0, 0, 0, (0, 0)
        self.legacy = old is not None

    def restart(self):
        self.api.process.terminate()
        self.api.process.wait(25)
        self.api.process = self.stack.enter_context(self.lab.serve())

    def bind(self):
        self.lab.api("secretary", action="personal.bind", scope="default", version=0,
                     binding=dict(profile_id="desk", revision=1), request_id=nonce())

    def appoint(self, level=2, **policy):
        current = self.lab.api("director", action="manager")
        self.lab.api("director", action="appoint", epoch=current["epoch"], agent=MANAGER,
                     projects=["a"], level=level, **policy)
        return self.lab.api("director", action="manager")

    def target(self):
        p, = [person for person in self.lab.api("people", action="list")["people"]
              if person["id"] == MANAGER]
        active = self.lab.api("director", action="manager")
        return dict(role="manager", id=MANAGER, identity=p["identity"], term=str(active["epoch"]))

    def page(self):
        return self.lab.api("secretary", action="personal.list", to=self.to)

    def send(self, text, *, direct=False, limited=False, tool="chat_goal", args=None):
        self.sent += 1
        self.to = self.target() if direct else None
        self.api.tool, self.api.direct, self.api.expect_read_only = tool, direct, limited
        self.api.params = args or dict(project="a", action="create", outcome="Repair export")
        page = self.page()
        self.key = nonce()
        self.lab.api("secretary", action="personal.send", request_id=self.key, text=text,
                     to=page["peer"]["address"], fingerprint=page["model"]["fingerprint"])
        return self.key

    def wait(self, *, offline=False):
        def complete(page):
            if not page["items"] or page["items"][-1]["request_id"] != self.key:
                return False
            turn = page["items"][-1]
            if turn["status"] in ("done", "interrupted"):
                return True
            if turn["status"] != "waiting":
                return False
            if any(p["state"] == "pending" for p in page["pending"]):
                return True
            return offline and (turn.get("progress") or {}).get("wait", {}).get("kind") == "manager_service"

        page = self.lab.until(self.page, complete, timeout=50)
        turn = page["items"][-1]
        print("turn", self.sent, turn["status"], turn.get("reason"),
              [(p["kind"], p["state"], p.get("effect", {}).get("action")) for p in page["pending"]],
              "manager", self.trace.accepted, "orders", len(self.lab.board()["orders"]), flush=True)
        return turn, page["pending"]

    def inspect(self, request):
        return self.lab.api("secretary", action="personal.request", id=request["id"])

    def decide(self, request, decision):
        self.decisions += 1
        req = dict(action="personal.decide", id=request["id"], revision=request["revision"],
                   decision=decision)
        if decision == "approve":
            req["review_id"] = request["review_id"]
        applied = self.lab.api("secretary", **req)
        state = "done" if decision == "approve" else "denied"
        assert applied["state"] in (state, "executing"), (applied["state"], applied.get("reason"))
        receipt = self.lab.until(lambda: self.inspect(request), lambda r: r["state"] != "executing")
        assert receipt["state"] == state, (receipt["state"], receipt["receipt"].get("reason"))
        self.approved += int(decision == "approve")
        replay = self.lab.api("secretary", **req)
        assert replay["replay"] and replay["state"] == state
        return receipt

    def task(self, text, *, route, **options):
        before = self.lab.board()
        calls = self.trace.accepted
        self.send(text, **options)
        turn, pending = self.wait()
        assert turn["status"] == "done" and not pending
        assert self.trace.accepted - calls == int(route == "manager")
        after = self.lab.board()
        assert len(after["orders"]) == len(before["orders"]) + 1
        assert before["leader"] == after["leader"] and before["seats"] == after["seats"]
        [(source, decision)] = records(self.lab, """SELECT body->>'$.effect.coordination.source',
                   decision->>'decision' FROM chat_requests WHERE turn=? AND state='done'
                   AND body->>'$.effect.kind'='goal' AND body->>'$.effect.action'='create'""", self.key)
        assert source == route and decision != "approve", (route, source, decision)
        return after["orders"][-1]

    def report(self, expected_roots=None):
        prior_posts, prior_dispatches = self.before
        if self.legacy:
            roots = len(self.lab.board()["orders"])
        else:
            # Exclude held administrative fixtures while retaining all
            # assignments from Home, the workbench and paired devices.
            [(roots,)] = records(self.lab, """SELECT count(*) FROM order_dispatch d
                JOIN dispatch_sources s ON s.id=d.source WHERE s.device!='local-admin'""")
        if expected_roots is not None:
            assert roots == expected_roots, (roots, expected_roots)
        print("AUTONOMY " + json.dumps(dict(user_actions=self.sent+self.decisions,
              model_requests=self.trace.posts+self.api.posts-prior_posts, dispatches=self.trace.accepted-prior_dispatches,
              approvals=self.approved, denials=self.decisions-self.approved, roots=roots)))


def roles(d, baseline=False):
    user = "秘书，请把 a 工程的导出问题交给团队看看，修好后回报。"
    d.bind()
    if baseline:
        d.send(user)
        turn, pending = d.wait()
        assert not d.lab.board()["orders"] and not d.trace.accepted
        assert pending or turn["status"] != "done" or turn.get("calls")
        d.report()
        return

    # The existing L1, an L0 observer and an absent official all leave
    # scheduling with the current Leader. Their direct chats cannot delegate.
    for level in (1, 0):
        if level == 0:
            d.appoint(level)
        d.task(user, route="leader")
        before = d.lab.board()
        d.send(user, direct=True, limited=True)
        _, pending = d.wait()
        assert not pending and d.lab.board() == before and not d.trace.accepted
    d.lab.api("director", action="dismiss", epoch=d.lab.api("director", action="manager")["epoch"])
    d.task(user, route="leader")
    active = d.appoint()
    assert "expires_ms" not in active["policy"]
    d.task(user, route="manager")
    d.task("Please route this directly to the project lead for a. Fix the export.", route="leader")
    d.task("请给 a 安排解决导出失败的问题。", direct=True, route="manager_chat")
    before = d.lab.board("other")
    d.send("请给 other 工程安排解决导出失败的问题。", direct=True, limited=True,
           args=dict(project="other", action="create", outcome="Repair export"))
    _, pending = d.wait()
    assert not pending and d.lab.board("other") == before
    # Losing the runtime never changes the appointed dispatcher.
    d.lab.api("secretary", action="profile", role="manager", profile=None,
              version=d.lab.api("secretary", action="status")["version"])
    before = d.lab.board()
    key = d.send(user)
    turn, _ = d.wait(offline=True)
    assert turn["status"] == "waiting" and d.lab.board() == before and d.trace.accepted == 1
    d.restart()
    parked, _ = d.wait(offline=True)
    assert parked["request_id"] == key and d.lab.board() == before and d.trace.accepted == 1
    d.lab.service("manager", "director")
    continued, pending = d.wait()
    assert continued["request_id"] == key and continued["status"] == "done" and not pending
    assert len(d.lab.board()["orders"]) == len(before["orders"])+1 and d.trace.accepted == 2
    workbench(d)
    d.report(expected_roots=10)


def workbench(d):
    """The old workbench and paired device keep their authenticated audience."""
    lab = d.lab
    lab.api("secretary", action="access", project="a", enabled=True,
            instance=lab.board()["instance"], version=lab.api("secretary", action="status")["version"])
    mobile = lab.api("conversation", action="pair", project="a", label="mobile",
                     permissions=["read", "create"])
    viewer = lab.api("conversation", action="pair", project="a", label="reader", permissions=["read"])
    key = nonce()
    base = dict(project="a", action="send", text="给 a 下单，修复导出功能", request_id=key)
    calls = d.trace.accepted
    previous = len(lab.board()["orders"])
    lab.request("conversation", base, token=viewer["token"], code=403)
    assert d.trace.accepted == calls and len(lab.board()["orders"]) == previous
    local = lab.api("secretary", **base)
    d.sent += 1
    assert local["status"] == "done" and local["order_id"]
    assert d.trace.accepted == calls + 1
    assert lab.api("conversation", **base)["order_id"] == local["order_id"]
    assert d.trace.accepted == calls + 1
    remote = lab.request("conversation", base, token=mobile["token"])
    d.sent += 1
    assert remote["status"] == "done" and remote["order_id"] != local["order_id"]
    assert d.trace.accepted == calls + 2
    assert lab.request("conversation", base, token=mobile["token"])["order_id"] == remote["order_id"]
    assert d.trace.accepted == calls + 2 and len(lab.board()["orders"]) == previous + 2
    assert "_dispatch_source" not in remote and "_manager" not in remote
    for text in ("请不要给 a 下单。", '他说“请给 a 下单修复导出”，这是原话。',
                 "只讨论一下 a 项目是否应该修复导出。"):
        result = lab.api("conversation", **dict(base, text=text, request_id=nonce()))
        d.sent += 1
        assert result["status"] == "clarify"
        assert d.trace.accepted == calls + 2 and len(lab.board()["orders"]) == previous + 2
    direct = lab.api("conversation", **dict(base, text="给 a 下单，直接交给项目负责人修复导出功能",
                                             request_id=nonce()))
    d.sent += 1
    assert direct["status"] == "done" and direct["order_id"]
    assert d.trace.accepted == calls + 2 and len(lab.board()["orders"]) == previous + 3
    board = lab.board()
    orders = board["orders"][previous:]
    assert [o["id"] for o in orders] == [r["order_id"] for r in (local, remote, direct)]
    if board.get("dispatch_protocol") == "order.dispatch.v1":
        assert all(o["dispatch_intent"] == "execute" for o in orders)
    elif "stopped" in board:
        assert all(o["dispatch_intent"] == "queued" for o in orders)


def language(d):
    d.bind()
    d.appoint()
    for task in ("秘书，请给 a 工程捎个话，把导出问题处理好，行吗？",
                 "Could you get the team on project a to take care of export and test it?",
                 "修复 a 项目的导出问题并补齐测试。",
                 "Repair the export in a.",
                 "修复 a 的导出问题。",
                 "Fix export in a.",
                 "请在 a 工程实现导出并测试功能。"):
        d.task(task, route="manager")
    for question in ("请不要给 a 下单。", "只讨论一下 a 的技术方案可行吗？",
                     "他说“请给 a 下单修复导出”，这是原话。", "Do not assign any work to a.",
                     'They said "Please fix export in a." This is only a quote.',
                     "Can we just discuss export for project a?"):
        before, calls = d.lab.board(), d.trace.accepted
        d.send(question)
        _, pending = d.wait()
        assert not pending and d.lab.board() == before and d.trace.accepted == calls
    for task in ("请调查 a 工程导出失败的原因，只读，不要改文件。",
                 "Please investigate export for project a. Do not edit files."):
        report = d.task(task, route="manager")
        # Empty write scopes are omitted from the public board. The durable
        # creation request still contains the exact empty array.
        assert report.get("write_paths", []) == []
        [(kind, paths)] = records(d.lab, """SELECT body->>'$.effect.input.work_kind',
                      body->>'$.effect.input.write_paths' FROM chat_requests
                      WHERE turn=? AND body->>'$.effect.kind'='goal' AND body->>'$.effect.action'='create'""", d.key)
        assert (kind, paths) == ("read_only", "[]"), (kind, paths)
    projects = ["My-Power-Agent", "My-Project-Atlas"]
    for name in projects:
        d.lab.new_project(name)
        d.lab.write(name, action="join", agent=LEADER, harness="pi", profile_id="desk", revision=1)
        d.lab.write(name, action="leader", agent=LEADER)
        pause_claims(d.lab, name)
    d.lab.api("director", action="appoint", epoch=d.lab.api("director", action="manager")["epoch"],
              agent=MANAGER, level=2, projects=projects)
    calls = d.trace.accepted
    d.send("请给 MPA 工程处理导出问题。", args=dict(project=projects[1], action="create", outcome="Repair export"))
    _, (question,) = d.wait()
    assert question["kind"] == "question" and d.trace.accepted == calls
    assert all(not d.lab.board(name)["orders"] for name in projects)
    d.api.params["project"] = projects[0]
    d.lab.api("secretary", action="personal.decide", id=question["id"], revision=question["revision"],
              decision="answer", choices=[1])
    d.sent += 1
    done, pending = d.wait()
    assert done["status"] == "done" and not pending and d.trace.accepted == calls+1
    assert len(d.lab.board(projects[0])["orders"]) == 1 and not d.lab.board(projects[1])["orders"]

    # A direct, authenticated Manager is still bound to the actual choice.
    # Repeating the original abbreviation cannot undo a selection.
    d.send("请给 MPA 工程登记一个独立验证目标。", direct=True,
           args=dict(project="MPA", action="create", outcome="Verify export"))
    _, (question,) = d.wait()
    assert question["kind"] == "question" and question["choices"] == projects
    assert d.trace.accepted == calls + 1 and not d.lab.board(projects[1])["orders"]
    d.lab.api("secretary", action="personal.decide", id=question["id"], revision=question["revision"],
              decision="answer", choices=[2])
    d.sent += 1
    done, pending = d.wait()
    assert done["status"] == "done" and not pending and d.trace.accepted == calls + 1
    assert [len(d.lab.board(p)["orders"]) for p in projects] == [1, 1]
    assert records(d.lab, """SELECT body->>'$.effect.coordination.source' FROM chat_requests
                 WHERE turn=? AND body->>'$.effect.action'='create'""", d.key) == [("manager_chat",)]
    d.report(expected_roots=11)


def personnel(d):
    """An owner selection changes the task. A rejected appointment changes no roster."""
    d.appoint()
    alternate = "8534"
    d.lab.spawn(alternate)
    d.lab.write(action="join", agent=alternate, harness="pi", profile_id="desk", revision=1)
    root = d.lab.write(action="create", outcome="Review export", scope="Export", acceptance="Works")
    board = d.lab.board()
    d.manager.advice = dict(owner=MEMBER, outcome="Test export", scope="Export", acceptance="No duplicates")
    d.send(f"请给 a 工程的 {root['id']} 分个子任务，指定 Seat{MEMBER} 测导出功能。", tool="chat_order",
           args=dict(project="a", action="create", parent=root["id"], owner=MEMBER,
                     outcome="Test export", scope="Export", acceptance="No duplicates"))
    turn, pending = d.wait()
    assert not pending and turn["status"] == "done" and d.trace.accepted == 1
    _, order = d.lab.board()["orders"]
    assert order["owner"] == MEMBER
    d.manager.advice = dict(owner=alternate, note="Reassigned at the user's request")
    d.send(f"请把 a 工程的 {order['id']} 改派给 Seat{alternate} 做。", tool="chat_order",
           args=dict(project="a", action="reassign", order=order["id"], owner=alternate))
    turn, pending = d.wait()
    assert not pending and turn["status"] == "done" and d.trace.accepted == 2
    after = d.lab.board()
    assert after["orders"][1]["owner"] == alternate
    assert after["leader"] == board["leader"] and after["seats"] == board["seats"]
    assert records(d.lab, """SELECT count(*) FROM chat_requests
                 WHERE decision->>'decision' = 'approve'""") == [(0,)]
    assert records(d.lab, """SELECT count(*) FROM chat_requests
                 WHERE body->>'tool'='chat_order' AND decision->>'decision'='manager_execute'""") == [(2,)]

    d.manager.advice = dict(positions=["QA"], people=[], alternatives=[],
                            reason="Independent testing", impact="Hire one tester")
    for text, tool, params in (
            (f"让 Seat{MEMBER} 当 a 工程负责人。", "chat_assignment",
             dict(action="leader", project="a", person=MEMBER)),
            ("请给 a 工程招聘一个测试。", "chat_staffing",
             dict(mode="hire", count=1, project="a", profile="desk", harness="pi")),
            ("撤掉总经理的职务。", "chat_assignment", dict(action="dismiss"))):
        current = d.lab.api("director", action="manager")
        people = d.lab.api("people", action="list")["people"]
        d.send(text, tool=tool, args=params)
        turn, (review,) = d.wait()
        assert turn["status"] == "waiting" and review["state"] == "pending"
        assert review["tool"] == tool
        assert review["effect"].get("action", review["effect"].get("mode")) == params.get(
            "action", params.get("mode"))
        assert review["requester"]["id"] == d.api.owner
        assert review["effect"]["personnel_changes"]
        d.decide(review, "deny")
        assert d.lab.board() == after and d.lab.api("director", action="manager") == current
        assert d.lab.api("people", action="list")["people"] == people
        assert records(d.lab, """SELECT count(*) FROM chat_requests WHERE turn=?
                       AND state='denied'""", d.key) == [(1,)]
    # A denial is durable across the resumed tool sequence. The unrelated
    # assignment uses an existing seat and never creates another hiring card.
    d.api.independent = dict(project="a", action="reassign", order=order["id"], owner=MEMBER)
    d.send(f"请给 a 工程招聘测试；另外请把 a 的 {order['id']} 改派给 Seat{MEMBER}。", tool="chat_staffing",
           args=dict(mode="hire", count=1, project="a", profile="desk", harness="pi"))
    _, (staffing,) = d.wait()
    assert staffing["effect"]["personnel_changes"]
    calls = d.trace.accepted
    d.manager.advice = dict(owner=MEMBER, note="Independent review")
    d.decide(staffing, "deny")
    turn, pending = d.wait()
    assert turn["status"] == "done" and not pending and d.trace.accepted == calls + 1
    assert d.lab.board()["orders"][1]["owner"] == MEMBER and d.lab.board()["seats"] == after["seats"]
    assert records(d.lab, """SELECT count(*) FROM chat_requests WHERE turn=?
                   AND body->>'tool'='chat_staffing' AND state='denied'""", d.key) == [(1,)]
    d.report(expected_roots=0)


def term(d, stack, execute=False):
    assert d.legacy
    d.appoint(expires_ms=4102444800000, advice_calls=1)
    d.manager.advice = SPEC
    d.send("给 a 工程登记一个目标，检查导出功能。", args=dict(
           project="a", action="create", dispatch="register", **SPEC))
    turn, pending = d.wait()
    if pending:
        d.decide(pending[0], "approve")
        turn, pending = d.wait()
    assert turn["status"] == "done" and not pending
    exhausted = d.lab.api("director", action="manager")
    assert exhausted["policy"]["advice_used"] == exhausted["policy"]["advice_calls"] == 1
    d.api.process.terminate()
    d.api.process.wait(25)
    select(d.lab, BINS)
    d.api.process = stack.enter_context(d.lab.serve())
    original = d.lab.api("director", action="manager")
    assert original["epoch"] == exhausted["epoch"]
    for key in ("advice_used", "advice_calls", "advice_per_matter"):
        assert key not in original["policy"]
    d.manager.advice = dict(outcome="Verify export")
    if execute:
        lab = d.lab
        assert not lab.board()["stopped"]
        pause_claims(lab)
        leader = lab.account(stack, "worker", LEADER, "pi")
        leader.max_calls = 2 * 66
        leader.workflow = lambda api, *_: dict(action="submit", evidence=f"README-CHECKED-{api.checked}")
        work = stack.enter_context(HostTrace(leader))
        lab.profile("worker")
        lab.batch([dict(agent=LEADER, profile_id="worker", revision=1)])
        d.api.script = report_or_propose
    # Loopback assertions bound unexpected host traffic independently from
    # business authorization. The desk also receives tool results.
    d.manager.max_calls = 2 * 66 + 1
    d.api.max_calls = 4 * 66 + 1
    before, calls = d.lab.board(), d.trace.accepted
    d.before = d.trace.posts + d.api.posts, calls
    d.sent, d.decisions, d.approved, d.legacy = 0, 0, 0, False
    dispatched = set()
    for n in range(1, 66):
        if execute:
            order = d.task(f"请给 a 工程安排第 {n} 次独立的只读检查，核查导出说明后提交报告。",
                           route="manager", args=dict(project="a", action="create", work_kind="read_only",
                           outcome="Verify export", scope="README.md", acceptance="Report findings",
                           verification="Check the export instructions"))
            assert order["id"] not in dispatched and not order.get("write_paths")
            dispatched.add(order["id"])
            continue
        d.task(f"请给 a 工程登记第 {n} 个独立的导出验证目标。", route="manager",
               args=dict(project="a", action="create", dispatch="register", outcome="Verify export"))
    assert d.decisions == 0 and d.trace.accepted == calls + 65
    assert len(d.lab.board()["orders"]) == len(before["orders"]) + 65
    assert d.lab.api("director", action="manager") == original
    print("V07 Current term after M71 migration", dict(new_dispatches=d.trace.accepted-calls, new_approvals=d.approved))
    if execute:
        finish_term(d, dispatched, work)
        assert lab.api("director", action="manager") == original
    else:
        d.report(expected_roots=65)


def report_or_propose(api, messages, names):
    if "order_report" not in model_input(messages):
        return propose(api, messages, names)
    return report_order(api, messages, names)


def finish_term(d, dispatched, work):
    lab = d.lab
    assert len(dispatched) == 65 and not work.posts
    assert records(lab, "SELECT count(*) FROM work_runs") == [(0,)]
    routes = records(lab, "SELECT order_id,intent FROM order_dispatch WHERE source IS NOT NULL")
    assert sorted(routes) == sorted((key, "execute") for key in dispatched), routes[:3]
    lab.write("a", action="automatic", on=True)

    def submitted():
        return records(lab, """SELECT e.order_id,e.visible_ref FROM order_events e JOIN personal_turns t
                         ON t.request_id=e.visible_ref WHERE e.kind='root_submitted' AND e.state='acked'
                         AND t.body->>'source'='order_result' AND t.status='done'""")

    receipts = lab.until(submitted, lambda seen: len(seen) >= len(dispatched), timeout=650)
    assert sorted(key for key, _ in receipts) == sorted(dispatched)
    assert len(set(ref for _, ref in receipts)) == len(receipts)
    board = lab.board()
    assert not board["active_runs"]
    assert {o["id"] for o in board["orders"] if o["state"] == "SUBMITTED"} == dispatched
    runs = records(lab, "SELECT order_id,owner,started_ms,ended_ms FROM work_runs ORDER BY started_ms")
    assert sorted(key for key, *_ in runs) == sorted(dispatched)
    assert all(owner == LEADER and start < end for _, owner, start, end in runs)
    assert all(a[3] <= b[2] for a, b in zip(runs, runs[1:]))
    assert work.accepted == len(dispatched) and not d.page()["pending"]
    prior_posts, prior_dispatches = d.before
    assert d.trace.accepted - prior_dispatches == len(dispatched)
    print("AUTONOMY " + json.dumps(dict(
        user_actions=d.sent + 2, approvals=0, roots=len(dispatched), runs=len(runs),
        dispatches=d.trace.accepted - prior_dispatches, notifications=len(receipts),
        model_requests=d.trace.posts + d.api.posts - prior_posts + work.posts,
        intervals=[[s * 1_000_000, e * 1_000_000] for _, _, s, e in runs])))


def shortages(lab, stack):
    """V08. Three successive recommendations and a single reviewed appointment."""
    from delegated_staffing import base, setup, MANAGER as OFFICER, LEADER as LEAD, RESERVE
    select(lab, BINS)
    manager, leader = base(lab, stack)

    def work(api, request, _):
        if api.checked % 2:
            return dict(action="staffing.request", role="tester", count=1,
                        priority="normal", reason="Independent review")
        assert "staffing_result" in json.dumps(request["messages"])
        return dict(action="submit", evidence="Checked with available team")

    def select_candidate(api, request, _):
        brief = json.dumps(request["messages"])
        assert RESERVE in brief and "source_ref" not in brief
        return dict(members=[RESERVE])

    leader.workflow, manager.workflow = work, select_candidate
    trace = stack.enter_context(HostTrace(manager))
    stack.enter_context(lab.serve())
    params = setup(lab)

    def staff(step, **data):
        return lab.api("secretary", step=step, **params, **data)

    def approve(plan):
        card = staff("preview", plan=plan)
        request = dict(plan=plan, request_id=nonce(), review_id=card["review_id"])
        result = staff("apply", **request)
        assert staff("apply", **request) == result
        return result

    proposal = dict(kind="delegate", agent=OFFICER, epoch=1, roles=["tester"],
                    pool=[dict(agent=RESERVE, harness="pi")])
    for old in ("max_calls", "max_people", "deadline_ms"):
        lab.request("secretary", dict(params, step="preview", plan=dict(proposal, **{old:1})), code=400)
        assert staff("delegations")["active"] is None
    mandate = approve(proposal)
    assert RESERVE not in lab.board()["seats"]
    assert mandate["state"] == "active"
    board = lab.board()
    dispatch = dict(dispatch_intent="execute") if "stopped" in board else {}
    if dispatch:
        assert not board["stopped"]
    else:
        lab.write(action="automatic", on=True)
    needs = []
    for n in range(1, 4):
        order = lab.write(action="create", outcome=f"Check platform {n}", scope="test", acceptance="Verified",
                          **dispatch)
        ledger = lab.until(lambda: staff("delegations"), lambda d: len(d["decisions"]) == n
                           and d["decisions"][0]["state"] not in ("pending", "unknown"), timeout=60)
        answer = ledger["decisions"][0]
        assert ledger["active"]["delegation_id"] == mandate["delegation_id"]
        assert not set(ledger["active"]).intersection(
            ("max_calls","max_people","deadline_ms","calls_used","people_used"))
        assert trace.accepted == n and answer["state"] == "proposed"
        assert answer["members"] == [RESERVE] and answer["agent"] == OFFICER
        assert answer["need_id"] not in needs
        needs.append(answer["need_id"])
        board = lab.board()
        need, = board["staffing_needs"]
        assert need["requested_by"] == LEAD and need["id"] == answer["need_id"]
        assert need["goal"] == order["id"] and RESERVE not in board["seats"]
        if n < 3:
            rejected = approve(dict(kind="decline", need_id=need["id"]))
            assert rejected["need"]["state"] == "declined"
        else:
            reviewed = approve(dict(kind="team", need_id=need["id"], add=[dict(agent=RESERVE,harness="pi")]))
            assert reviewed["added"] == [RESERVE] and reviewed["need"]["state"] == "filled"
        board = lab.until(lab.board, lambda b: b["orders"][n-1]["state"] == "SUBMITTED"
                          and not b["active_runs"], timeout=60)
        assert not board["staffing_needs"] and (RESERVE in board["seats"]) == (n == 3)
        assert trace.accepted == n and leader.checked == 2*n
    print("V08 successive shortages", dict(need_ids=needs, manager_events=trace.events(),
                                            rejections=2, reviewed_joins=1))
    print("AUTONOMY " + json.dumps(dict(user_actions=7 + int(not dispatch), approvals=4,
          reviewed_joins=1, declined_needs=2, mandates=1,
          model_requests=leader.posts+trace.posts, dispatches=trace.accepted, roots=3, runs=leader.checked)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=("V04", "V05", "V06", "V07", "V08"), required=True)
    parser.add_argument("--legacy-bin-dir", type=Path)
    parser.add_argument("--baseline", action="store_true")
    parser.add_argument("--execute", action="store_true", help="V07 dispatch and run all 65 checks")
    opts = parser.parse_args()
    if (opts.case == "V07" or opts.baseline) and not opts.legacy_bin_dir:
        parser.error("A local M71 release is needed for this case")
    with tempfile.TemporaryDirectory(prefix="mpa-dispatch-") as root, ExitStack() as env:
        if opts.case == "V08":
            shortages(LegacyLab(Path(root)), env)
            raise SystemExit(0)
        test = Dispatch(LegacyLab(Path(root)), env, opts.legacy_bin_dir)
        if opts.case == "V04":
            roles(test, opts.baseline)
        elif opts.case == "V05":
            language(test)
        elif opts.case == "V06":
            personnel(test)
        else:
            term(test, env, opts.execute)
