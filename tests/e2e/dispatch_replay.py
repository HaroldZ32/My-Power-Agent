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
    two = "请给 MPA 项目下单，交办两项同名的独立成果，分别交给甲乙两组各做一版。"
    one = "请给 MPA 项目下单，实现并测试这个功能。"
    another = "请给 MPA 项目再下一份新单，独立做一版同样的功能，实现并测试。"
    state = {}

    def script(api, messages, names):
        payload = model_input(messages)
        if "order_report" in payload:
            assert payload["order_report"]["kind"] == "root_submitted" and "chat_goal" not in names
            assert "user" not in payload and "continuation" not in payload
            return "Review the result"
        reply = payload.get("continuation") or {}
        if any(m["role"] == "tool" for m in messages):
            return "REPLAY-CHECKED"
        if reply.get("state") == "done":
            state["orders"].append(reply["result"]["goal"])
            assert len(state["orders"]) < state["expected"], "unexpected dispatch summary"
        return "chat_goal", dict(project=PROJECT, action="create", dispatch="queue",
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
                level=2, expires_ms=4102444800000)
        api.script = script
        trace = stack.enter_context(HostTrace(manager))
        with Terminal(lab).open("zh", 144, 48) as tty:
            total = 0
            for text, expected in [(two, 2), (one, 1), (another, 1)]:
                total += expected
                state.update(expected=expected, orders=[])
                prior = api.posts
                say(tty, text)
                def decided(page):
                    if not page["items"] or page["items"][-1]["text"] != text:
                        return False
                    status = page["items"][-1]["status"]
                    return (status in ("done", "interrupted") or
                            (status == "waiting" and any(r["state"] == "pending" for r in page["pending"])))

                page = lab.until(lambda: turns(lab), decided, timeout=60)
                last = page["items"][-1]
                assert not page["pending"] and last["status"] == "done", (
                    last["status"], last.get("reason"),
                    [(p["effect"]["action"], p["state"]) for p in page["pending"]])
                orders = lab.board(PROJECT)["orders"]
                assert len(orders) == trace.accepted == total
                assert len({o["id"] for o in orders}) == total
                assert orders[0]["outcome"] == orders[1]["outcome"]
                # Only unfinished items can trigger a continuation. The
                # last receipt belongs to the completed Home turn itself.
                assert state["orders"] == [o["id"] for o in orders[-expected:-1]]
                assert api.posts == prior + expected
                assert last["starts"] == expected and not last.get("progress", {}).get("wake")
                assert read_rows(lab, """SELECT body->>'$.continuation.result.goal',status
                                 FROM personal_turns WHERE body->>'source'='local_human_composer'
                                 ORDER BY seq DESC LIMIT 1""") == [(orders[-1]["id"], "done")]
                # Replaying the actual Home operation must return its last item
                # without changing the dispatch count or resuming the secretary.
                replay = lab.api("secretary", action="personal.send", request_id=last["request_id"],
                                 text=text, to=page["peer"]["address"], fingerprint=page["model"]["fingerprint"])
                assert replay["replay"] and replay["continuation"]["result"]["goal"] == orders[-1]["id"]
                assert trace.accepted == total and api.posts == prior + expected
        slots = read_rows(lab, """SELECT i.slot, o.order_id FROM dispatch_items i
            JOIN order_dispatch o USING(uid,source,slot) JOIN dispatch_sources s ON i.source=s.id
            ORDER BY s.created_ms,i.slot""")
        assert slots == list(zip([0, 1, 0, 0], [o["id"] for o in orders]))
        assert read_rows(lab, """SELECT count(distinct s.request), count(distinct i.source)
                         FROM dispatch_items i JOIN dispatch_sources s ON i.source=s.id
                         WHERE s.device='local'""") == [(3, 3)]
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
                             lambda b: all(o["state"] == "SUBMITTED" for o in b["orders"]))["orders"]

        def reports():
            return read_rows(lab, """SELECT e.order_id,e.version,e.state,p.status FROM order_events e
                              JOIN personal_turns p ON p.request_id=e.visible_ref
                              WHERE e.kind='root_submitted' ORDER BY e.seq""")

        def delivered(count):
            return lab.until(reports, lambda rows: len(rows) == count and all(
                state in ("acked", "superseded") and status == "done" for _, _, state, status in rows))

        initial_orders = submitted()
        original = initial_orders[2]
        first = delivered(len(orders))
        assert {(o["id"], o["version"], "acked", "done") for o in initial_orders} == set(first)
        lab.write(PROJECT, action="rework", id=original["id"], note="Repeat with another example")
        final_orders = submitted()
        revised = final_orders[2]
        assert original["id"] == revised["id"] and original["version"] < revised["version"]
        assert original["delivery_run"] != revised["delivery_run"]
        assert revised["feedback"][-1]["version"] == original["version"]
        for before, after in zip(initial_orders, final_orders):
            if before["id"] != revised["id"]:
                assert before["version"] == after["version"] and before["delivery_run"] == after["delivery_run"]
        assert len(final_orders) == trace.accepted == 4
        assert worker.checked == 5 and not turns(lab)["pending"]
        approvals, = read_rows(lab, "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'")[0]
        assert approvals == 0
        notices = delivered(len(orders) + 1)
        assert [row for row in notices if row[0] == original["id"]] == [
            (original["id"], original["version"], "superseded", "done"),
            (revised["id"], revised["version"], "acked", "done")]
        assert api.posts == len(orders) + len(notices)
        runs = read_rows(lab, "SELECT order_id,started_ms,ended_ms FROM work_runs ORDER BY started_ms")
        assert len(runs) == worker.checked and all(start < end for _, start, end in runs)
        assert all(a[2] <= b[1] for a, b in zip(runs, runs[1:]))
        assert sorted(o for o, *_ in runs) == sorted([o["id"] for o in final_orders] + [original["id"]])
        print("V02", dict(steps=slots, manager_events=trace.events(), reworked=revised["id"],
                          runs=[(o["delivery_run"], o["version"]) for o in (original, revised)]))
        print("AUTONOMY " + json.dumps(dict(
            user_actions=4 + int(legacy_queue), model_requests=trace.posts + api.posts + worker.posts,
            dispatches=trace.accepted, approvals=approvals, roots=len(slots), runs=len(runs),
            notifications=len(notices), intervals=[[start * 1_000_000, end * 1_000_000] for _, start, end in runs])))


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
        caps = lab.api("conversation", project="a", action="capabilities")
        assert "conversation.actions.v2" in caps["capabilities"]
        req = dict(project="a", action="work.submit", requires="conversation.actions.v2", request_id=key,
                   expected_instance=uid, expected_policy_version=caps["policy_version"],
                   operation=dict(kind="create", work_kind="read_only", outcome=nonce(), dispatch="hold"))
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
        lab.request("conversation", dict(req, operation=dict(req["operation"], outcome=nonce())), token=phone["token"], code=409)
        lab.write(action="leader", agent=MEMBER)
        ref = dict(action="receipt", project="a", request_id=key)
        assert lab.request("conversation", ref, token=tablet["token"])["operation_id"] == right["operation_id"]
        barrier = threading.Barrier(6)

        def retry(index):
            barrier.wait(timeout=15)
            if index % 2 == 0:
                return lab.request("conversation", req, token=phone["token"])
            return lab.request("conversation", ref, token=phone["token"])

        with ThreadPoolExecutor(max_workers=6) as pool:
            replies = list(pool.map(retry, range(6)))
        assert all(r["operation_id"] == left["operation_id"] and r["order_id"] == left["order_id"]
                   for r in replies)
        assert len(lab.board()["orders"]) == 2
        rows = read_rows(lab, """SELECT s.device,s.request,o.order_id FROM order_dispatch o
                         JOIN dispatch_sources s ON s.id=o.source ORDER BY o.created_ms""")
        assert {d for d, _, _ in rows} == {phone["device_id"], tablet["device_id"]}
        assert {k for _, k, _ in rows} == {key}
        local = lab.api("conversation", **req)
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
        lab.request("conversation", ref, token=fresh["token"], code=404)
        lab.request("conversation", req, token=tablet["token"], code=401)
        assert not lab.board()["orders"]
        print("V03", dict(original_ids=[left["order_id"], right["order_id"], local["order_id"]],
                          concurrent_first_posts=1+len(duplicates),
                          authorized_retries=len(replies), prior_owners_revoked=True,
                          recreated_project_roots=0))
        print("AUTONOMY " + json.dumps(dict(user_actions=3, model_requests=0, dispatches=0,
                                            approvals=0, roots=3, runs=0)))
