"""V12 O48. Paired local User-0 and home staffing, including a real outstanding request."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import datetime, timezone
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from hiring_chat import files
from personal_tools import setup, turns
from plan_lab import proposed, send
from roadmap_lab import Lab
from team_config_parity import (LEAD, MEMBER, PROJECT, SPARES, disabled, home_action, identities, same, staffing)
from terminal_lab import Terminal

MANAGER, RESERVE = SPARES[:2]
DEADLINE = int(datetime(2098, 1, 1, 23, 59, 59, tzinfo=timezone.utc).timestamp()) * 1000


def leader_work(server, request, _result):
    prompt = json.dumps(request["messages"])
    assert "Coverage" in prompt
    if server.checked == 1:
        assert "staffing.request" in prompt
        return dict(action="staffing.request", role="tester", count=2, priority="high", reason="Cover both platforms")
    assert server.checked == 2 and "staffing_result" in prompt and "declined" in prompt
    return dict(action="submit", evidence="Replanned with existing seats")


def prepare(stack, plans):
    lab = Lab(Path(stack.enter_context(TemporaryDirectory(prefix="mpa-delegation-"))))
    lab.env["TZ"] = "UTC"
    if not plans:
        lab.env["MPA_CHAT_PLANS"] = "off"
    leader = lab.account(stack, "lead", LEAD, "pi")
    leader.workflow = leader_work
    lab.account(stack, "manager", MANAGER, "pi")
    api = setup(lab, stack, proposed if plans else disabled)
    for agent in (LEAD, MEMBER, MANAGER, RESERVE):
        lab.spawn(agent)
    lab.new_project(PROJECT)
    lab.profile("lead")
    lab.profile("manager")
    lab.service("manager", "manager")
    lab.write(PROJECT, action="join", agent=LEAD, harness="pi", profile_id="lead", revision=1)
    lab.write(PROJECT, action="leader", agent=LEAD)
    lab.write(PROJECT, action="join", agent=MEMBER, harness="pi")
    lab.api("director", action="appoint", agent=MANAGER, epoch=0, level=1,
            projects=[PROJECT], expires_ms=DEADLINE + 86400000)
    lab.initial_manager = lab.api("director", action="manager")
    lab.expected_people = identities(lab)
    lab.initial_files = files(lab)
    lab.new_project("other")
    lab.other = lab.board("other")
    lab.capture = snapshot
    return lab, api


def ledger(lab):
    return lab.api("secretary", action="staffing", step="delegations", project=PROJECT,
                   expected_instance=lab.board(PROJECT)["instance"])


def shortage(lab):
    lab.write(PROJECT, action="create", outcome="Coverage", scope="testing", acceptance="Report")
    lab.write(PROJECT, action="automatic", on=True)
    lab.until(lambda: lab.board(PROJECT), lambda b: b["staffing_needs"] and not b["active_runs"], timeout=45)
    lab.write(PROJECT, action="automatic", on=False)
    return lab.board(PROJECT)["staffing_needs"][0]


def snapshot(lab):
    board = lab.board(PROJECT)
    assert not board["automatic"] and not board["active_runs"] and board["leader"] == LEAD
    assert lab.board("other") == lab.other
    assert lab.api("director", action="manager") == lab.initial_manager
    assert identities(lab) == lab.expected_people and files(lab) == lab.initial_files
    assert not lab.apis["manager"].calls and not lab.apis["lead"].error
    audit = ledger(lab)
    assert audit["instance"] == board["instance"] and not audit["decisions"]
    history = []
    for item in audit["history"]:
        assert item["instance"] == board["instance"] and item["approved_by"] == "0"
        assert item["agent"] == MANAGER and item["epoch"] == 1 and item["leader"] == LEAD
        assert item["roles"] == ["tester"] and item["deadline_ms"] == DEADLINE
        assert item["max_people"] == 1 and item["max_calls"] == 2
        assert item["calls_used"] == item["people_used"] == 0 and not item["added"]
        candidate, = item["pool"]
        assert candidate["agent"] == RESERVE and candidate["identity"] == lab.expected_people[RESERVE]["identity"]
        assert candidate["runtime"]["profile_id"] == "lead" and candidate["runtime"]["revision"] == 1
        history.append(item["state"])
    orders = []
    for order in board["orders"]:
        result = order.get("staffing_result", {})
        orders.append((order["outcome"], order["state"], order["owner"], order["version"], result.get("state")))
    needs = []
    for need in board["staffing_needs"]:
        assert need["requested_by"] == LEAD and need["instance"] == board["instance"]
        needs.append((need["role"], need["remaining"], need["added"], need["state"], need["version"]))
    seats = {key: (seat.get("profile_id"), seat["harness"], seat.get("model")) for key, seat in board["seats"].items()}
    view = dict(seats=seats, version=board["version"], orders=orders, needs=needs, history=history,
                active=bool(audit["active"]), lead_calls=lab.apis["lead"].checked)
    return view, board, audit


def home_assignment(manual, home, api, prompt, action, **params):
    args = dict(project=PROJECT, action=action, **params)
    effect, receipt = home_action(manual, home, api, "chat_assignment", prompt, args)
    result = receipt["result"]
    assert result["project"] == PROJECT and result["instance"] == home.board(PROJECT)["instance"]
    assert result["action"] == effect["action"] == action
    return effect, result


def mandate(manual, home, api):
    effect, granted = home_assignment(
        manual, home, api,
        "给 atlas 授予增员委托，到 2098-01-01，候选 Seat9014 用 lead，仅限测试，最多一人两次调用",
        "staffing_delegate", people=[RESERVE], roles=["tester"], profile="lead",
        max_people=1, max_calls=2, until="2098-01-01")
    ref = staffing(manual, kind="delegate", agent=MANAGER, epoch=1, roles=["tester"],
                   pool=[dict(agent=RESERVE, harness="pi", profile_id="lead", revision=1)],
                   max_people=1, max_calls=2, deadline_ms=DEADLINE)
    assert effect["execution_impact"]["may_trigger_paid_runs"]
    assert granted["agent"] == MANAGER and granted["delegation_state"] == ref["state"] == "active"
    assert granted["expires_ms"] == ref["deadline_ms"] == DEADLINE and granted["count"] == 1
    for key in ("max_people", "max_calls", "version", "epoch"):
        assert granted[key] == ref[key]
    for lab, grant in ((manual, ref), (home, granted)):
        assert ledger(lab)["active"]["delegation_id"] == grant["delegation_id"]
    same(snapshot(manual)[0], snapshot(home)[0])
    print("PASS staffing_delegate", flush=True)

    effect, stopped = home_assignment(manual, home, api, "停止 atlas 当前的增员委托", "staffing_delegate_stop")
    end = staffing(manual, kind="delegate.stop", delegation_id=ref["delegation_id"])
    assert not effect["execution_impact"]["may_trigger_paid_runs"]
    assert stopped["delegation_id"] == granted["delegation_id"]
    assert stopped["delegation_state"] == end["state"] == "revoked" and stopped["version"] == end["version"]
    for lab, grant in ((manual, ref), (home, granted)):
        audit = ledger(lab)
        record, = audit["history"]
        assert audit["active"] is None and record["delegation_id"] == grant["delegation_id"]
        assert record["state"] == "revoked" and record["stopped_by"] == "0"
    same(snapshot(manual)[0], snapshot(home)[0])
    print("PASS staffing_delegate_stop", flush=True)


def prepare_need(lab, partial):
    need = shortage(lab)
    assert need["state"] == "open" and need["remaining"] == 2
    if partial:
        ref = staffing(lab, kind="team", need_id=need["id"], add=[dict(agent=RESERVE, harness="pi")])
        need = ref["need"]
        assert need["state"] == "partial" and need["remaining"] == 1 and need["added"] == [RESERVE]
        assert lab.expected_people[RESERVE]["role"] == "agent"
        lab.expected_people[RESERVE]["role"] = "member"
    b = lab.board(PROJECT)
    assert b["staffing_needs"] == [need] and lab.apis["lead"].checked == 1
    order, = b["orders"]
    assert order["id"] == need["goal"] and order["state"] == "LOCKED"
    assert order["blockers"] == ["staffing:" + need["id"]]
    return need, b["seats"]


def wrong_request(home, api, other_id):
    before = snapshot(home)
    api.tool = "chat_assignment"
    with Terminal(home).open("zh", 134, 44) as tty:
        send(api, tty, "驳回 atlas 的缺员申请 " + other_id, action="shortage_decline", project=PROJECT, need_id=other_id)
        tty.wait("TOOL-RESULT", absent=("正在回复",), timeout=30)
        report = json.loads(api.last_error)
        assert report["state"] == "unavailable" and report["reason"] == "no_open_staffing_shortage"
        assert not turns(home)["pending"] and snapshot(home) == before


def exercise(partial):
    with ExitStack() as stack:
        manual, _ = prepare(stack, False)
        home, api = prepare(stack, True)
        if not partial:
            mandate(manual, home, api)
        left, left_seats = prepare_need(manual, partial)
        right, right_seats = prepare_need(home, partial)
        assert left["id"] != right["id"]
        wrong_request(home, api, left["id"])
        prompt = "驳回 atlas 唯一的缺员申请" if partial else "驳回 atlas 的缺员申请 " + right["id"]
        args = {} if partial else dict(need_id=right["id"])
        effect, result = home_assignment(manual, home, api, prompt, "shortage_decline", **args)
        assert effect["shortage"]["need_id"] == result["need_id"] == right["id"]
        assert effect["shortage"]["remaining"] == right["remaining"] and effect["shortage"]["role"] == "tester"
        assert not effect["execution_impact"]["may_trigger_paid_runs"]
        ref = staffing(manual, kind="decline", need_id=left["id"])
        assert ref["need"]["state"] == "declined" and ref["version"] == result["version"]
        assert ref["need"]["id"] == left["id"] and not ref["may_start"]
        for lab, need, seats in ((manual, left, left_seats), (home, right, right_seats)):
            b = lab.board(PROJECT)
            assert b["seats"] == seats and not b["staffing_needs"] and b["version"] == ref["version"]
            order, = b["orders"]
            assert order["state"] == "READY" and not order["blockers"]
            assert order["staffing_result"] == dict(need, state="declined", version=need["version"] + 1)
            assert lab.apis["lead"].checked == 1
        same(snapshot(manual)[0], snapshot(home)[0])
        for lab, seats in ((manual, left_seats), (home, right_seats)):
            lab.write(PROJECT, action="automatic", on=True)
            completed = lab.until(lambda: lab.board(PROJECT), lambda b: b["orders"][0]["state"] == "SUBMITTED", 45)
            assert completed["seats"] == seats and not completed["staffing_needs"]
            assert lab.apis["lead"].checked == 2 and not lab.apis["manager"].calls
            lab.write(PROJECT, action="automatic", on=False)
        same(snapshot(manual)[0], snapshot(home)[0])
        print("PASS shortage_decline", "single partial" if partial else "named open", flush=True)


def ambiguous():
    """One partial and one untouched need must yield two distinct choices."""
    def request_more(server, request, _result):
        assert server.checked == 2 and "Review" in json.dumps(request["messages"])
        return dict(action="staffing.request", role="reviewer", count=1, priority="normal", reason="Audit review")

    with ExitStack() as stack:
        lab, api = prepare(stack, True)
        partial, _ = prepare_need(lab, True)
        lab.apis["lead"].workflow = request_more
        lab.write(PROJECT, action="create", outcome="Review", scope="audit", acceptance="Report")
        lab.write(PROJECT, action="automatic", on=True)
        b = lab.until(lambda: lab.board(PROJECT),
                      lambda b: len(b["staffing_needs"]) == 2 and not b["active_runs"], timeout=35)
        lab.write(PROJECT, action="automatic", on=False)
        first, second = b["staffing_needs"]
        assert first == partial and second["state"] == "open"
        before = snapshot(lab)
        api.tool = "chat_assignment"
        with Terminal(lab).open("zh", 134, 44) as tty:
            send(api, tty, "驳回 atlas 的缺员申请", action="shortage_decline", project=PROJECT)
            tty.wait("请选择要驳回的增员请求", also=(first["id"], second["id"]), timeout=30)
            question, = turns(lab)["pending"]
            assert question["kind"] == "question"
            assert lab.api("secretary", action="personal.revoke", session=question["session"])["revoked"]
            assert snapshot(lab) == before and not turns(lab)["pending"]
        print("PASS ambiguous shortage clarification", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("staffing_delegation_parity requires enabled assertions")
    with ThreadPoolExecutor(max_workers=3) as pool:
        checks = [pool.submit(exercise, partial) for partial in (False, True)]
        checks.append(pool.submit(ambiguous))
        for run in checks:
            run.result()
