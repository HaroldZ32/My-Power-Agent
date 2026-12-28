"""Public M72 regression cases. Only the disposable mailbox is queried directly."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
import json
import sqlite3
import threading

from autonomy_lab import Gate, HostTrace
from manager_handoff import initial, LEADER, MANAGER, MEMBER, PROJECT, SPEC
from personal_tools import model_input, say, turns
from roadmap_lab import nonce
from terminal_lab import Terminal


def read_rows(lab, sql):
    path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(path, uri=True)) as db:
        return db.execute(sql).fetchall()


def independent_goals(lab):
    """V02. A new item needs evidence in the human instruction."""
    two = "请给 MPA 项目登记两项同名的独立成果，分别交给甲乙两组各做一版。"
    one = "请给 MPA 项目下单，实现并测试这个功能。"
    state = {}

    def script(api, messages, names):
        payload = model_input(messages)
        if "order_report" in payload:
            assert payload["order_report"]["kind"] == "root_submitted" and "chat_goal" not in names
            return "Review the result"
        reply = payload.get("continuation") or {}
        if any(m["role"] == "tool" for m in messages):
            return "REPLAY-CHECKED"
        if reply.get("state") == "done":
            state["orders"].append(reply["result"]["goal"])
            if len(state["orders"]) == state["expected"]:
                return "ALL-DISPATCHED"
        return "chat_goal", dict(project=PROJECT, action="create",
                                 dispatch="queue" if state["expected"] == 1 else "register",
                                 item=len(state["orders"]) + 1, work_kind="change", write_paths=["check.py"], **SPEC)

    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        worker = lab.account(stack, "eng", LEADER, "pi")
        gate = Gate(timeout=60)
        stack.callback(gate.release.set)

        def submit(engine, *_):
            if engine.checked == 1:
                gate.hold()
            return dict(action="submit", evidence="CHECKED-" + str(engine.checked))

        worker.workflow = submit
        lab.profile("eng")
        lab.new_project(PROJECT)
        lab.write(PROJECT, action="join", agent=LEADER, harness="pi", profile_id="eng", revision=1)
        lab.write(PROJECT, action="leader", agent=LEADER)
        lab.api("director", action="appoint", epoch=1, agent=MANAGER, projects=[PROJECT],
                level=2, expires_ms=4102444800000, advice_calls=4)
        api.script = script
        trace = stack.enter_context(HostTrace(manager))
        with Terminal(lab).open("zh", 144, 48) as tty:
            for text, expected in [(two, 2), (one, 1)]:
                state.update(expected=expected, orders=[])
                prior = api.posts
                say(tty, text)
                page = lab.until(lambda: turns(lab), lambda p: p["items"] and p["items"][-1]["text"] == text
                                 and ((any(r["state"] == "pending" for r in p["pending"]) and p["items"][-1]["status"] == "waiting") or p["items"][-1]["status"] in ("done", "interrupted")),
                                 timeout=60)
                last = page["items"][-1]
                assert not page["pending"] and last["status"] == "done", (
                    last["status"], last.get("reason"), last.get("progress"), [(p["effect"]["action"],p["effect"].get("dispatch_item"),p["state"]) for p in page["pending"]])
                orders = lab.board(PROJECT)["orders"]
                if expected == 2:
                    assert len(set(state["orders"])) == expected
                    assert state["orders"] == [o["id"] for o in orders[-expected:]]
                else:
                    assert not state["orders"] and api.posts == prior + 1
                    assert read_rows(lab, """SELECT body->>'$.continuation.result.goal',status
                                     FROM personal_turns WHERE body->>'source'='local_human_composer'
                                     ORDER BY seq DESC LIMIT 1""") == [(orders[-1]["id"], "done")]
                assert len(orders) == trace.accepted == (2 if expected == 2 else 3)
                assert orders[0]["outcome"] == orders[1]["outcome"]
        slots = read_rows(lab, """SELECT i.slot, o.order_id FROM dispatch_items i
            JOIN order_dispatch o USING(uid,source,slot) JOIN dispatch_sources s ON i.source=s.id
            ORDER BY s.created_ms,i.slot""")
        assert slots == list(zip([0, 1, 0], [o["id"] for o in orders]))
        # A first submission cannot race the check for a separate
        # issuing-turn continuation above, even under immediate dispatch.
        legacy_queue = orders[-1]["dispatch_intent"] == "queued"
        if legacy_queue:
            lab.write(PROJECT, action="automatic", on=True)
        else:
            assert orders[-1]["dispatch_intent"] == "execute"
        assert gate.entered.wait(40)
        gate.release.set()

        def submitted():
            return lab.until(lambda: lab.board(PROJECT),
                             lambda b: b["orders"][2]["state"] == "SUBMITTED")["orders"][2]

        def reports():
            return read_rows(lab, """SELECT e.order_id,e.version,e.state,p.status FROM order_events e
                              JOIN personal_turns p ON p.request_id=e.visible_ref
                              WHERE e.kind='root_submitted' ORDER BY e.seq""")

        def delivered(count):
            return lab.until(reports, lambda rows: len(rows) == count and rows[-1][2:] == ("acked", "done"))

        original = submitted()
        delivered(1)
        lab.write(PROJECT, action="rework", id=original["id"], note="Repeat with another example")
        revised = submitted()
        assert original["id"] == revised["id"] and original["version"] < revised["version"]
        assert original["delivery_run"] != revised["delivery_run"]
        assert revised["feedback"][-1]["version"] == original["version"]
        assert len(lab.board(PROJECT)["orders"]) == 3 and worker.checked == 2
        assert trace.accepted == 3 and not turns(lab)["pending"]
        notices = delivered(2)
        assert notices == [(original["id"], original["version"], "superseded", "done"),
                           (revised["id"], revised["version"], "acked", "done")]
        runs = read_rows(lab, "SELECT order_id,started_ms,ended_ms FROM work_runs ORDER BY started_ms")
        assert len(runs) == worker.checked and runs[0][2] <= runs[1][1]
        assert all(order == original["id"] and start < end for order, start, end in runs)
        print("V02", dict(steps=slots, manager_events=trace.events(), reworked=revised["id"],
                          runs=[(o["delivery_run"], o["version"]) for o in (original, revised)]))
        print("AUTONOMY " + json.dumps(dict(user_actions=3+int(legacy_queue), model_requests=trace.posts+api.posts+worker.posts,
              dispatches=trace.accepted, approvals=0, roots=len(slots), runs=len(runs), notifications=len(notices),
              intervals=[[start*1_000_000, end*1_000_000] for _, start, end in runs])))


def device_races(lab):
    """V03. Request keys are in device namespaces. Operation references are scoped."""
    with lab.serve():
        lab.new_project("a")
        for agent in (LEADER, MEMBER):
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi")
        lab.write(action="leader", agent=LEADER)
        uid = lab.board()["instance"]
        lab.api("secretary", action="access", project="a", enabled=True,
                instance=uid, version=lab.api("secretary", action="status")["version"])

        def pair(name):
            return lab.api("conversation", action="pair", project="a",
                           label=name, permissions=["read", "create"])

        phone, tablet = pair("mobile"), pair("tablet")
        key = nonce()
        req = dict(project="a", action="send", text="给 a 下单，做一份导出报告", request_id=key)
        first_posts = threading.Barrier(3)

        def submit(_index):
            first_posts.wait(timeout=15)
            return lab.request("conversation", req, token=phone["token"])

        with ThreadPoolExecutor(max_workers=3) as pool:
            first, *duplicates = pool.map(submit, range(3))
        assert all(d["order_id"] == first["order_id"] and d["operation_id"] == first["operation_id"]
                   for d in duplicates)
        left = first
        right = lab.request("conversation", req, token=tablet["token"])
        assert left["status"] == right["status"] == "done"
        assert left["order_id"] != right["order_id"] and left["operation_id"] != right["operation_id"]
        assert "_dispatch_source" not in left
        lab.request("conversation", dict(req, text="给 a 下单，扩大范围"), token=phone["token"], code=409)
        lab.write(action="leader", agent=MEMBER)
        ref = dict(action="matters", project="a", matter_id=left["operation_id"])
        barrier = threading.Barrier(6)

        def retry(index):
            barrier.wait(timeout=15)
            if index % 2 == 0:
                return lab.request("conversation", req, token=phone["token"])
            row, = lab.request("conversation", ref, token=tablet["token"])["matters"]
            return row["receipt"]

        with ThreadPoolExecutor(max_workers=6) as pool:
            replies = list(pool.map(retry, range(6)))
        assert all(r["operation_id"] == left["operation_id"] and r["order_id"] == left["order_id"]
                   for r in replies)
        assert len(lab.board()["orders"]) == 2
        rows = read_rows(lab, """SELECT s.device,s.request,o.order_id FROM order_dispatch o
                         JOIN dispatch_sources s ON s.id=o.source ORDER BY o.created_ms""")
        assert {d for d, _, _ in rows} == {phone["device_id"], tablet["device_id"]}
        assert {k for _, k, _ in rows} == {key}
        local = lab.api("secretary", **req)
        assert local["order_id"] not in {left["order_id"], right["order_id"]}
        assert lab.api("conversation", **req)["order_id"] == local["order_id"]
        assert len(lab.board()["orders"]) == 3
        lab.api("conversation", action="unpair", project="a", device_id=phone["device_id"])
        lab.request("conversation", req, token=phone["token"], code=401)
        lab.request("conversation", dict(req, request_id=nonce()), token=phone["token"], code=401)
        assert len(lab.board()["orders"]) == 3
        lab.invoke("mpa_project", "delete", "--name", "a", "--force")
        (lab.home / "input-a").rename(lab.home / "prior-a")
        lab.new_project("a", {"check.txt": "replacement"})
        assert lab.board()["instance"] != uid
        fresh = pair("new")
        lab.request("conversation", ref, token=fresh["token"], code=403)
        lab.request("conversation", req, token=tablet["token"], code=401)
        assert not lab.board()["orders"]
        print("V03", dict(original_ids=[left["order_id"], right["order_id"], local["order_id"]],
                          concurrent_first_posts=1+len(duplicates),
                          authorized_retries=len(replies), prior_owners_revoked=True,
                          recreated_project_roots=0))
        print("AUTONOMY " + json.dumps(dict(user_actions=3, model_requests=0, dispatches=0,
                                            approvals=0, roots=3, runs=0)))
