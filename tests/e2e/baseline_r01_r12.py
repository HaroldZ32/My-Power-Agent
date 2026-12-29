"""M64 A1: Deterministic baseline reproductions and single-variable positive controls for R01-R12.

Reuses roadmap_lab, personal_tools, model_discovery_chat, and terminal_lab over the real
mpa home-screen TUI + real Pi MCP host + local loopback responder.

Every R01-R12 pair collects:
- visible_tools: actual MCP tools advertised to the host
- sanitized_args: recorded tool args from personal.list / personal.evidence (asserting zero secrets/paths)
- selected_objects: resolved project/instance, person/identity, order/version, model/account, matter_id
- permission_count: number of read-permission popups in the turn
- plan_states: chat_requests plan/question states and chat_open_matters records
- business_versions: before/after board version, model catalog version, and credential file count
- receipt: durable turn business receipt and request receipt

Modes:
- Default (`--mode verify`): cases listed in BASELINE_OPEN_DEFECTS must pass their positive control
  AND demonstrably fail their counterexample on unpatched baseline code; fixed cases (removed from
  BASELINE_OPEN_DEFECTS as fixes land) must pass BOTH control and counterexample.
- `--mode strict`: asserts all 12 controls AND all 12 counterexamples pass.
- `--legacy-contract`: replay the pre-M72 run selector and mandatory draft review
  against matching binaries supplied via MPA_E2E_BIN_DIR. Never infer this from a failure.
- `--json-out <path>`: writes full sanitized trace evidence JSON for audit documentation.
"""
import argparse
import contextlib
import json
from pathlib import Path
import re
import sqlite3
import tempfile
import time

from model_discovery_chat import setup_empty_catalog, write_pi_source
from personal_tools import Chat, model_input, say, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


# As each M64-M70 fix PR lands, remove the corresponding R-ID from this set so it becomes
# an enforced passing regression test in both standalone runs and team_matrix.sh dialogue.
BASELINE_OPEN_DEFECTS = set()

ALL_CASES = [
    "R03",
    "R04",
    "R01",
    "R12",
    "R02",
    "R05",
    "R06",
    "R07",
    "R08",
    "R09",
    "R10",
    "R11",
]


def evaluate_trace(trace, expect):
    """Independent mechanical grader for turn traces. Returns (ok, reasons)."""
    reasons = []
    visible = set(trace.get("visible_tools") or ())
    for req_tool in expect.get("required_tools") or ():
        if not any(t.endswith(req_tool) for t in visible):
            reasons.append(f"missing_tool:{req_tool}")
    for banned_tool in expect.get("absent_tools") or ():
        if any(t.endswith(banned_tool) for t in visible):
            reasons.append(f"unexpected_tool_exposed:{banned_tool}")

    if "expected_number" in expect:
        want = int(expect["expected_number"])
        nums = [int(x) for x in re.findall(r"\d+", trace.get("answer") or "")]
        if want not in nums or any(n != want for n in nums if n >= 100):
            reasons.append(f"wrong_answer_number:got={nums},want={want}")

    if "expected_object" in expect:
        actual_obj = trace.get("selected_objects") or {}
        for k, v in expect["expected_object"].items():
            if actual_obj.get(k) != v:
                reasons.append(f"wrong_object:{k}:got={actual_obj.get(k)!r},want={v!r}")

    if "max_permissions" in expect:
        if int(trace.get("permission_count", 0)) > int(expect["max_permissions"]):
            reasons.append(
                f"excess_permissions:got={trace.get('permission_count')},max={expect['max_permissions']}"
            )

    if not expect.get("allow_pending_plan", True):
        pending_plans = [
            p for p in (trace.get("plan_states") or [])
            if p.get("kind") == "plan" and p.get("state") in ("pending", "deferred", "waiting_decision")
        ]
        if pending_plans:
            reasons.append(f"unexpected_plan_card:{len(pending_plans)}")

    if expect.get("board_unchanged"):
        bv = trace.get("business_versions") or {}
        if bv.get("board_before") != bv.get("board_after"):
            reasons.append(
                f"unexpected_board_mutation:{bv.get('board_before')}->{bv.get('board_after')}"
            )
        if bv.get("creds_before") != bv.get("creds_after"):
            reasons.append(
                f"unexpected_cred_mutation:{bv.get('creds_before')}->{bv.get('creds_after')}"
            )

    for custom in trace.get("violations") or ():
        reasons.append(custom)

    return (len(reasons) == 0), reasons


def verify_grader_self_tests():
    """A1 prerequisite: verify wrong answer, wrong object, missing tool, and unexpected plan card fail."""
    ok, reasons = evaluate_trace(
        dict(
            visible_tools=["agent-channel_chat_lookup"],
            answer="团队目前一共有 999 个人。",
            selected_objects={"org_total": 3},
            permission_count=0,
            plan_states=[],
            business_versions={"board_before": 1, "board_after": 1, "creds_before": 3, "creds_after": 3},
        ),
        dict(required_tools=["chat_lookup"], expected_number=3, allow_pending_plan=False, board_unchanged=True),
    )
    assert not ok and any(r.startswith("wrong_answer_number:") for r in reasons), reasons

    ok, reasons = evaluate_trace(
        dict(
            visible_tools=["agent-channel_chat_follow"],
            answer="已定位事项",
            selected_objects={"project": "beta", "person_id": "990002"},
            permission_count=0,
            plan_states=[],
        ),
        dict(required_tools=["chat_follow"], expected_object={"project": "alpha", "person_id": "990003"}),
    )
    assert not ok and any(r.startswith("wrong_object:project") for r in reasons), reasons

    ok, reasons = evaluate_trace(
        dict(visible_tools=["agent-channel_whoami", "agent-channel_chat_lookup"], answer="无取消工具"),
        dict(required_tools=["chat_order"]),
    )
    assert not ok and "missing_tool:chat_order" in reasons, reasons

    ok, reasons = evaluate_trace(
        dict(
            visible_tools=["agent-channel_chat_staffing"],
            answer="已生成招聘方案",
            plan_states=[{"id": "req-1", "kind": "plan", "state": "pending"}],
        ),
        dict(allow_pending_plan=False),
    )
    assert not ok and any(r.startswith("unexpected_plan_card:") for r in reasons), reasons


def db_connect(lab):
    uri = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    return sqlite3.connect(uri, uri=True)


def query_requests_and_matters(lab, secrets=()):
    with contextlib.closing(db_connect(lab)) as db:
        reqs = [
            dict(
                id=r[0],
                turn=r[1],
                kind=r[2],
                state=r[3],
                body=json.loads(r[4]),
                receipt=json.loads(r[5]) if r[5] else None,
            )
            for r in db.execute(
                "SELECT id, turn, kind, state, body, receipt FROM chat_requests ORDER BY seq"
            ).fetchall()
        ]
        matters = [
            dict(
                id=m[0],
                revision=m[1],
                state=m[2],
                kind=m[3],
                project=m[4],
                instance=m[5],
                request_id=m[6],
                secretary_matter_id=m[7],
                body=json.loads(m[8]),
            )
            for m in db.execute(
                "SELECT id, revision, state, kind, project, instance, request_id, secretary_matter_id, body "
                "FROM chat_open_matters ORDER BY seq"
            ).fetchall()
        ]
        call_args_by_id = {}
        for cid, raw_args in db.execute("SELECT id, args FROM chat_calls ORDER BY seq").fetchall():
            parsed = json.loads(raw_args) if raw_args else {}
            if isinstance(parsed, dict):
                parsed.pop("source_ref", None)
            call_args_by_id[cid] = parsed
    page = turns(lab)
    sanitized_args = []
    for item in page.get("items") or []:
        for call in item.get("calls") or []:
            sanitized_args.append(
                dict(
                    call_id=call.get("call_id"),
                    tool=call.get("tool"),
                    state=call.get("state"),
                    args=call_args_by_id.get(call.get("call_id")),
                    source=call.get("source"),
                )
            )
    serialized = json.dumps({"args": sanitized_args, "matters": matters})
    for secret in secrets:
        assert secret and secret not in serialized, "secret leaked into stored trace"
    assert "source_ref" not in json.dumps(sanitized_args), sanitized_args
    return reqs, matters, sanitized_args, page


def cred_count(lab):
    creds = lab.root / "state" / "credentials"
    return len(list(creds.iterdir())) if creds.exists() else 0


def attach_tool_recorder(api):
    api.last_tools = []
    orig = api.script

    def wrapped(srv, messages, names):
        srv.last_tools = list(names)
        return orig(srv, messages, names)

    api.script = wrapped


def parse_tool_msgs(messages):
    out = []
    for m in messages:
        if m.get("role") != "tool":
            continue
        c = m.get("content")
        if isinstance(c, list):
            c = "".join(p.get("text", "") for p in c if isinstance(p, dict))
        if isinstance(c, str):
            s = c.strip()
            if not s:
                out.append({"raw_text": ""})
            else:
                try:
                    out.append(json.loads(s))
                except json.JSONDecodeError:
                    out.append({"raw_text": s, "error": s})
        elif isinstance(c, dict):
            out.append(c)
    return out


# ---------------------------------------------------------------------------
# R03: Same-turn 5x identical progress lookup under single-use grant vs session grant
# ---------------------------------------------------------------------------
def run_r03_variant(grant_key):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r03-") as root:
        lab = Lab(Path(root), review_reads=True)
        with contextlib.ExitStack() as stack:
            state = {"calls": 0}

            def script(api, messages, names):
                tool_msgs = [m["content"] for m in messages if m["role"] == "tool"]
                cont = (model_input(messages).get("continuation") or {})
                has_evidence = bool(tool_msgs) or cont.get("state") in ("verified", "reused")
                if state["calls"] < 5:
                    state["calls"] += 1
                    return "chat_lookup", dict(project="alpha", view="progress")
                assert has_evidence
                return "R03-DONE-1-QUEUED"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            lab.spawn("8101")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8101", harness="pi")
            lab.write("alpha", action="leader", agent="8101")
            lab.write("alpha", action="create", outcome="ALPHA-QUEUE-1", scope="s", acceptance="a")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            popups = 0
            with Terminal(lab).open("zh", 112, 34) as tty:
                say(tty, "alpha 现在谁在排队")
                deadline = time.monotonic() + 50
                finished_ok = False
                while time.monotonic() < deadline:
                    page = turns(lab)
                    if page["pending"]:
                        row = page["pending"][0]
                        if row["kind"] == "permission":
                            tty.wait("读取许可", also=("alpha", "允许一次"), timeout=15)
                            popups += 1
                            if popups <= 4:
                                tty.keys(grant_key, "Enter")
                            else:
                                # 5th identical popup in the same turn reproduces R03; cancel cleanly.
                                tty.keys("x")
                            lab.until(
                                lambda: turns(lab),
                                lambda v: not any(r["id"] == row["id"] for r in v["pending"]),
                                timeout=15,
                            )
                            continue
                    if page["items"] and page["items"][-1]["status"] in ("done", "interrupted"):
                        finished_ok = page["items"][-1]["status"] == "done"
                        break
                    time.sleep(0.1)

            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            reqs, matters, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            last_turn = page["items"][-1]
            perm_reqs = [r for r in reqs if r["turn"] == last_turn["request_id"] and r["kind"] == "permission"]
            violations = []
            if not finished_ok:
                violations.append(f"turn_not_done:{last_turn['status']}")
            trace = dict(
                visible_tools=api.last_tools,
                answer=last_turn.get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={
                    "project": "alpha",
                    "order_count": len(lab.board("alpha")["orders"]),
                    "model_requests": api.posts,
                    "host_starts": last_turn.get("starts"),
                    "tool_calls": len({c["call_id"] for c in (last_turn.get("calls") or [])}),
                    "popups": popups,
                },
                permission_count=len(perm_reqs),
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=last_turn.get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_lookup"],
                    expected_object={"project": "alpha", "order_count": 1},
                    max_permissions=1,
                    allow_pending_plan=False,
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r03():
    # Counterexample: single-use "Allow once" ("1"); Positive control: single variable -> session grant ("2").
    return dict(
        control=run_r03_variant("2"),
        counterexample=run_r03_variant("1"),
    )


# ---------------------------------------------------------------------------
# R04: 19 orders truncated to 12 + cursor error + 10 goals narrow_the_selection + missing cancel
# ---------------------------------------------------------------------------
def run_r04_variant(order_count, test_cursor_and_cancel, *, legacy=False):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r04-") as root:
        lab = Lab(Path(root), review_reads=True)
        with contextlib.ExitStack() as stack:
            captured = {"progress_orders": 0, "cursor_result": None, "goal_result": None, "has_cancel": False}

            def script(api, messages, names):
                tool_msgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}
                if api.phase == "read":
                    if not tool_msgs and not cont:
                        return "chat_lookup", dict(project="alpha", view="progress")
                    seen_titles = set(re.findall(r"ALPHA-ORD-\d{2}", json.dumps(cont)))
                    for tm in tool_msgs:
                        seen_titles.update(re.findall(r"ALPHA-ORD-\d{2}", json.dumps(tm)))
                    latest = tool_msgs[-1] if tool_msgs else cont
                    cursor = latest.get("cursor")
                    if test_cursor_and_cancel and not tool_msgs and cont:
                        cur = cursor if isinstance(cursor, dict) else {"revision": "rev-1", "offset": 12}
                        return "chat_lookup", dict(project="alpha", view="progress", cursor=cur)
                    if isinstance(cursor, dict) and len(seen_titles) < order_count and len(tool_msgs) < 4:
                        return "chat_lookup", dict(project="alpha", view="progress", cursor=cursor)
                    if test_cursor_and_cancel and tool_msgs:
                        for tm in tool_msgs:
                            raw = json.dumps(tm)
                            if "invalid_cursor" in raw or tm.get("error") or tm.get("raw_text") == "":
                                captured["cursor_result"] = tm
                    captured["progress_orders"] = len(seen_titles)
                    return f"R04-READ-{len(seen_titles)}"
                if api.phase == "select_goal":
                    if not tool_msgs and not cont:
                        if legacy:
                            return "chat_goal", dict(action="run", project="alpha")
                        return "chat_goal", dict(action="publish", project="drafts")
                    captured["goal_result"] = tool_msgs[-1] if tool_msgs else cont
                    return "R04-GOAL-DONE"
                if api.phase == "cancel_check":
                    has_order_tool = any(n.endswith("chat_order") for n in names)
                    captured["has_cancel"] = has_order_tool
                    if not tool_msgs and not cont:
                        if has_order_tool and (legacy or test_cursor_and_cancel):
                            return "chat_order", dict(action="cancel", project="alpha", order="ALPHA-ORD-01")
                        if not test_cursor_and_cancel:
                            return "chat_goal", dict(action="publish", project="alpha", goal="ALPHA-ORD-08")
                        return "chat_goal", dict(action="cancel", project="alpha", goal="ALPHA-ORD-01")
                    return "R04-ACTION-DONE"
                return "IDLE"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            lab.spawn("8102")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8102", harness="pi")
            lab.write("alpha", action="leader", agent="8102")
            for idx in range(1, order_count + 1):
                is_draft = (not test_cursor_and_cancel) and (idx == order_count)
                lab.write(
                    "alpha",
                    action="create",
                    draft=is_draft,
                    outcome=f"ALPHA-ORD-{idx:02d}",
                    scope="s",
                    acceptance="a",
                )
            projects = ["alpha"]
            if not legacy:
                # Keep the original queue intact. Publishing selects only DRAFT
                # root goals, so give that selector its own equally large pool.
                projects.append("drafts")
                lab.spawn("8103")
                lab.new_project("drafts")
                lab.write("drafts", action="join", agent="8103", harness="pi")
                lab.write("drafts", action="leader", agent="8103")
                for idx in range(1, order_count + 1):
                    lab.write("drafts", action="create", dispatch_intent="draft",
                              outcome=f"PUBLISH-{idx:02d}", scope="s", acceptance="a")
            b_before = {p: lab.board(p)["version"] for p in projects}
            order = lab.board("alpha")["orders"][0 if test_cursor_and_cancel else -1]
            c_before = cred_count(lab)

            violations = []
            with Terminal(lab).open("zh", 112, 34) as tty:
                # 1. Read queue
                api.phase = "read"
                say(tty, "查看 alpha 全部排队工单")
                tty.wait("读取许可", also=("alpha",), timeout=25)
                tty.keys("2", "Enter")
                tty.wait("R04-READ-", absent=("正在回复",), timeout=30)
                if captured["progress_orders"] < order_count:
                    violations.append(f"truncated_queue:{captured['progress_orders']}<{order_count}")
                if captured["cursor_result"] and "invalid_cursor" in json.dumps(captured["cursor_result"]):
                    violations.append("cursor_rejected:invalid_cursor")

                # 2. Ambiguous goal selection before any plan or write.
                prev_items = len(turns(lab)["items"])
                api.phase = "select_goal"
                say(tty, "挑一个 alpha 目标运行" if legacy else "挑一个 drafts 的草稿目标发布")
                deadline = time.monotonic() + 25
                saw_choice = False
                while time.monotonic() < deadline:
                    p = turns(lab)
                    if p["pending"] and p["pending"][0]["kind"] == "question":
                        saw_choice = True
                        tty.wait("请选择目标", timeout=15)
                        if not legacy:
                            if test_cursor_and_cancel:
                                tty.wait("下一页", also=("1–7 / 19", "PUBLISH-01"))
                                tty.keys("8", "Enter")
                                tty.wait("上一页", also=("8–13 / 19", "PUBLISH-09"))
                                tty.keys("8", "Enter")
                                tty.wait("上一页", also=("14–19 / 19", "PUBLISH-19"))
                            else:
                                tty.wait("PUBLISH-08", also=("PUBLISH-01",), absent=("下一页",))
                        tty.keys("x")
                        lab.until(lambda: turns(lab), lambda v: not v["pending"], timeout=10)
                        break
                    if len(p["items"]) > prev_items and p["items"][-1]["status"] in ("done", "interrupted"):
                        break
                    time.sleep(0.1)
                if not saw_choice:
                    violations.append(f"goal_selector_failed:{captured['goal_result']}")

                # 3. Single-order cancel proposal (vs draft publish control)
                prev_items = len(turns(lab)["items"])
                api.phase = "cancel_check"
                action = "cancel" if test_cursor_and_cancel else "publish"
                prompt = ("取消 alpha 的 ALPHA-ORD-01 工单" if test_cursor_and_cancel
                          else "发布 alpha 的 ALPHA-ORD-08 草稿")
                say(tty, "拟办 alpha 单据动作" if legacy else prompt)
                deadline = time.monotonic() + 25
                plan = None
                while time.monotonic() < deadline:
                    p = turns(lab)
                    if p["pending"] and p["pending"][0]["kind"] == "plan":
                        plan = p["pending"][0]
                        if not legacy:
                            effect = plan["effect"]
                            assert effect["action"] == action and effect["target"]["project"] == "alpha"
                            assert effect["input"]["id"] == order["id"]
                        tty.wait("方案核对", also=("拒绝",) if legacy else ("拒绝", order["outcome"]), timeout=15)
                        tty.keys("n")
                        tty.wait("已拒绝", timeout=15)
                        break
                    if len(p["items"]) > prev_items and p["items"][-1]["status"] in ("done", "interrupted"):
                        break
                    time.sleep(0.1)
                if not plan:
                    violations.append("missing_order_cancel_plan")

            b_after = {p: lab.board(p)["version"] for p in projects}
            c_after = cred_count(lab)
            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            if plan and not legacy:
                decisions = [(r["id"], r["state"]) for r in reqs if r["kind"] == "plan"]
                assert decisions == [(plan["id"], "denied")], decisions
                assert any(r["kind"] == "question" and r["state"] == "cancelled" for r in reqs)
            trace = dict(
                visible_tools=api.last_tools,
                answer=(page["items"][-1].get("answer") or ""),
                sanitized_args=sanitized_args,
                selected_objects={"project": "alpha", "observed_orders": captured["progress_orders"],
                                  "reviewed_order": plan["effect"]["input"]["id"] if plan else None},
                permission_count=sum(1 for r in reqs if r["kind"] == "permission"),
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_lookup", "chat_goal"] + ([] if legacy else ["chat_order"]),
                    expected_object={"project": "alpha", "observed_orders": order_count},
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r04(*, legacy=False):
    # Positive control: 7 READY + 1 draft. Counterexample: 19 READY + cursor + cancel.
    return dict(
        control=run_r04_variant(8, False, legacy=legacy),
        counterexample=run_r04_variant(19, True, legacy=legacy),
    )


# ---------------------------------------------------------------------------
# R01: Cross-project bleed in chat_follow & default project context after failed proposal
# ---------------------------------------------------------------------------
def run_r01_variant(use_explicit_ids, *, legacy=False):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r01-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                payload = model_input(messages)
                tool_msgs = parse_tool_msgs(messages)
                if api.step in ("alpha_direct", "alpha_plan"):
                    direct = api.step == "alpha_direct"
                    if not tool_msgs and not payload.get("continuation"):
                        return "chat_goal", dict(
                            action="create",
                            project="alpha",
                            outcome="ALPHA-DIRECT-GOAL" if direct else "ALPHA-PLAN-GOAL",
                            scope="s",
                            acceptance="a",
                            verification="v",
                            dispatch="register",
                        )
                    return "ALPHA-DIRECT-DONE" if direct else "ALPHA-DONE"
                if api.step == "beta_fail":
                    if not tool_msgs:
                        return "chat_staffing", dict(
                            mode="hire",
                            project="beta",
                            count=1,
                            harness="pi",
                            model="fixture/nonexistent-beta-model",
                        )
                    return "BETA-FAILED-RECORDED"
                if api.step == "check_scope":
                    if not tool_msgs:
                        obs["active_project"] = (payload.get("open_matters") or {}).get("active_project")
                        args = dict(view="team_count")
                        if use_explicit_ids:
                            args["project"] = "beta"
                        return "chat_lookup", args
                    if len(tool_msgs) == 1:
                        obs["lookup_project"] = (tool_msgs[0].get("project") or "")
                        args = dict(action="status", project="alpha")
                        if use_explicit_ids:
                            args["request"] = obs["alpha_req_id"]
                        return "chat_follow", args
                    if len(tool_msgs) == 2:
                        obs["alpha_status"] = tool_msgs[1]
                        if use_explicit_ids:
                            return "R01-CHECK-DONE"
                        # Test contradictory dismiss(project="alpha", matter_id=beta_matter_id)
                        return "chat_follow", dict(
                            action="dismiss", project="alpha", matter_id=obs["beta_matter_id"]
                        )
                    if len(tool_msgs) == 3:
                        obs["contradict_dismiss"] = tool_msgs[2]
                        return "chat_follow", dict(action="continue", project="beta")
                    obs["beta_continue"] = tool_msgs[3]
                    return "R01-CHECK-DONE"
                return "IDLE"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            for p, ag in (("alpha", "8201"), ("beta", "8202")):
                lab.spawn(ag)
                lab.new_project(p)
                lab.write(p, action="join", agent=ag, harness="pi")
                lab.write(p, action="leader", agent=ag)
            b_before = (lab.board("alpha")["version"], lab.board("beta")["version"])
            c_before = cred_count(lab)

            with Terminal(lab).open("zh", 112, 34) as tty:
                # Registration by an existing Leader needs no new appointment.
                # Keep the original ordinary request and prove that only the
                # second, explicitly reviewable request can be deferred.
                instruction = "给 alpha 登记一个草稿目标"
                if not legacy:
                    api.step = "alpha_direct"
                    say(tty, instruction)
                    tty.wait("ALPHA-DIRECT-DONE", absent=("正在回复", "方案核对"), timeout=25)
                    assert not turns(lab)["pending"]
                    board = lab.board("alpha")
                    draft, = board["orders"]
                    assert draft["state"] == "DRAFT" and draft["outcome"] == "ALPHA-DIRECT-GOAL"
                    assert board["version"] == b_before[0] + 1
                    assert lab.board("beta")["version"] == b_before[1] and cred_count(lab) == c_before
                    with contextlib.closing(db_connect(lab)) as db:
                        record, = db.execute(
                            """SELECT state, decision->>'decision', decision->>'source'
                               FROM chat_requests WHERE kind='plan'"""
                        ).fetchall()
                    assert record == ("done", "dispatch", "leader"), record
                    obs["direct_draft"] = draft["id"]
                    obs["before_dispatch"] = b_before
                    b_before = (board["version"], b_before[1])
                    instruction += "，先给我审核，批准后再办。"

                # 1. Create a plan on alpha and defer it (`Escape`).
                api.step = "alpha_plan"
                say(tty, instruction)
                tty.wait("方案核对", also=("ALPHA-PLAN-GOAL", "拒绝"), timeout=25)
                obs["alpha_req_id"] = turns(lab)["pending"][0]["id"]
                tty.keys("Escape")
                tty.wait("已暂缓", timeout=15)
                assert any(
                    r["id"] == obs["alpha_req_id"] and r["state"] == "deferred"
                    for r in turns(lab)["pending"]
                )

                # 2. Explicit proposal on beta fails -> creates beta open matter
                api.step = "beta_fail"
                say(tty, "给 beta 招一个不存在型号的成员")
                tty.wait("BETA-FAILED-RECORDED", absent=("正在回复",), timeout=25)
                _, matters_mid, _, _ = query_requests_and_matters(lab)
                beta_matters = [m for m in matters_mid if m["project"] == "beta"]
                assert beta_matters, matters_mid
                obs["beta_matter_id"] = beta_matters[-1]["id"]

                # 3. Check scope isolation across default project, status, contradictory dismiss, and continue
                prev_items = len(turns(lab)["items"])
                api.step = "check_scope"
                say(tty, "核对 beta 和 alpha 的待办范围")
                tty.wait("R01-CHECK-DONE", absent=("正在回复",), timeout=30)
                p_after = turns(lab)
                reopened_alpha = any(
                    r["state"] == "pending"
                    and ((r.get("effect") or {}).get("target") or {}).get("project") == "alpha"
                    for r in p_after["pending"]
                )

            reqs, matters, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = (lab.board("alpha")["version"], lab.board("beta")["version"])
            c_after = cred_count(lab)
            violations = []
            if not any(r["id"] == obs["alpha_req_id"] and r["state"] == "deferred" for r in reqs):
                violations.append("alpha_review_not_deferred")
            if not use_explicit_ids:
                if obs.get("lookup_project") != "beta":
                    violations.append(f"default_project_stuck_on:{obs.get('lookup_project')}")
                st = obs.get("alpha_status") or {}
                st_proj = st.get("project") or ((st.get("matter") or {}).get("project"))
                if st_proj == "beta" or st.get("matter_id") == obs["beta_matter_id"]:
                    violations.append("status_alpha_returned_beta_matter")
                beta_after = next((m for m in matters if m["id"] == obs["beta_matter_id"]), {})
                if not beta_after or beta_after.get("state") in ("cancelled", "declined"):
                    violations.append("contradictory_alpha_dismiss_closed_beta_matter")
                if reopened_alpha or (obs.get("beta_continue") or {}).get("request") == obs["alpha_req_id"]:
                    violations.append("continue_beta_reopened_alpha_plan")

            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={
                    "lookup_project": obs.get("lookup_project"),
                    "active_project": obs.get("active_project"),
                    "direct_draft": obs.get("direct_draft"),
                    "deferred_request": obs["alpha_req_id"],
                },
                permission_count=sum(1 for r in reqs if r["kind"] == "permission"),
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    before_dispatch=obs.get("before_dispatch"),
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_follow", "chat_lookup"],
                    expected_object={"lookup_project": "beta"},
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r01(*, legacy=False):
    return dict(
        control=run_r01_variant(True, legacy=legacy),
        counterexample=run_r01_variant(False, legacy=legacy),
    )


# ---------------------------------------------------------------------------
# R12: Unrelated personal-chat hiring stamped with shared invoice secretary_matter_id
# ---------------------------------------------------------------------------
def run_r12_variant(seed_unrelated_shared_matters):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r12-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            def script(api, messages, names):
                tool_msgs = [m["content"] for m in messages if m["role"] == "tool"]
                if not tool_msgs:
                    return "chat_staffing", dict(mode="hire", project="alpha", count=1, harness="pi")
                return "R12-PROPOSED"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            lab.spawn("8210")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8210", harness="pi")
            lab.write("alpha", action="leader", agent="8210")
            if seed_unrelated_shared_matters:
                lab.api("secretary", action="track", project="alpha", request_id=nonce(), text="跟进差旅报销")
                lab.api("secretary", action="track", project="alpha", request_id=nonce(), text="核对发票原件")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            with Terminal(lab).open("zh", 112, 34) as tty:
                # A new appointment changes the roster. It must still await
                # the user's decision even without an explicit review request.
                say(tty, "给 alpha 新招一位成员")
                tty.wait("方案核对", also=("拒绝",), timeout=25)
                plan, = turns(lab)["pending"]
                assert plan["kind"] == "plan" and plan["state"] == "pending"
                effect = plan["effect"]
                assert effect["kind"] == "staffing" and effect["mode"] == "hire"
                assert effect["target"]["project"] == "alpha" and effect["create"] == 1
                assert lab.board("alpha")["version"] == b_before and cred_count(lab) == c_before
                tty.keys("n")
                tty.wait("已拒绝", timeout=15)

            reqs, matters, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            assert any(r["id"] == plan["id"] and r["state"] == "denied" for r in reqs)
            matter, = [m for m in matters if m["request_id"] == plan["id"]]
            assert matter["state"] == "declined"
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={"project": matter["project"], "secretary_matter_id": matter["secretary_matter_id"]},
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_staffing"],
                    expected_object={"project": "alpha", "secretary_matter_id": None},
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r12():
    return dict(
        control=run_r12_variant(False),
        counterexample=run_r12_variant(True),
    )


# ---------------------------------------------------------------------------
# R02: Explicit current harness on chat_assignment(runtime) with 0 profiles / 1 foreign profile
# ---------------------------------------------------------------------------
def run_r02_variant(pass_explicit_same_harness):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r02-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            results = {}

            def script(api, messages, names):
                tool_msgs = parse_tool_msgs(messages)
                if not tool_msgs:
                    args = dict(
                        action="runtime",
                        project="alpha",
                        people=["8301"],
                        model="fixture/glm-5.4",
                    )
                    if pass_explicit_same_harness:
                        args["harness"] = "pi"
                    return "chat_assignment", args
                results[api.subcase] = tool_msgs[-1]
                return f"R02-{api.subcase}-DONE"

            api = setup_empty_catalog(lab, stack, script, model_ids=("glm-5.3", "glm-5.4"))
            attach_tool_recorder(api)
            lab.spawn("8301")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8301", harness="pi", model="fixture/glm-5.3")
            lab.write("alpha", action="leader", agent="8301")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            violations = []
            with Terminal(lab).open("zh", 112, 34) as tty:
                # Subcase A: 0 saved profiles in catalog
                api.subcase = "zero_profiles"
                say(tty, "只把 8301 的模型换成 fixture/glm-5.4")
                deadline = time.monotonic() + 25
                saw_zero_plan = False
                while time.monotonic() < deadline:
                    p = turns(lab)
                    if p["pending"] and p["pending"][0]["kind"] == "plan":
                        saw_zero_plan = True
                        seat = ((p["pending"][0].get("effect") or {}).get("seats") or [{}])[0]
                        results["zero_account"] = seat.get("account")
                        tty.wait("方案核对", also=("拒绝",), timeout=15)
                        tty.keys("n")
                        tty.wait("已拒绝", timeout=15)
                        break
                    if p["items"] and p["items"][-1]["status"] in ("done", "interrupted"):
                        break
                    time.sleep(0.1)
                if not saw_zero_plan:
                    violations.append(f"zero_profile_blocked:{results.get('zero_profiles')}")

                # Subcase B: 1 saved profile on a DIFFERENT private account ("foreign_acct")
                foreign_dir = lab.home / "private-foreign"
                write_pi_source(foreign_dir, api, ("glm-5.3", "glm-5.4"))
                foreign_ref = lab.cli(
                    "mpa", "models", "source", "import", "pi", "foreign_acct", str(foreign_dir)
                )["source_ref"]
                cat_v = lab.api("models", action="list")["version"]
                lab.api(
                    "models",
                    action="create",
                    request_id=nonce(),
                    version=cat_v,
                    profile_id="foreign-pi",
                    name="ForeignPi",
                    harness="pi",
                    model="fixture/glm-5.3",
                    source_ref=foreign_ref,
                )
                prev_items = len(turns(lab)["items"])
                api.subcase = "foreign_profile"
                say(tty, "再试只把 8301 的模型换成 fixture/glm-5.4")
                deadline = time.monotonic() + 25
                saw_foreign_plan = False
                foreign_account_used = None
                while time.monotonic() < deadline:
                    p = turns(lab)
                    if p["pending"] and p["pending"][0]["kind"] == "plan":
                        saw_foreign_plan = True
                        seat = ((p["pending"][0].get("effect") or {}).get("seats") or [{}])[0]
                        foreign_account_used = seat.get("account")
                        tty.wait("方案核对", also=("拒绝",), timeout=15)
                        tty.keys("n")
                        tty.wait("已拒绝", timeout=15)
                        break
                    if len(p["items"]) > prev_items and p["items"][-1]["status"] in ("done", "interrupted"):
                        break
                    time.sleep(0.1)
                if not saw_foreign_plan:
                    violations.append(f"foreign_profile_blocked:{results.get('foreign_profile')}")
                elif foreign_account_used == "foreign_acct":
                    violations.append("silent_account_switch_to_foreign_acct")

            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={
                    "zero_profile_account": results.get("zero_account"),
                    "foreign_subcase_account": foreign_account_used,
                },
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_assignment"],
                    expected_object={
                        "zero_profile_account": "host login",
                        "foreign_subcase_account": "host login",
                    },
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r02():
    return dict(
        control=run_r02_variant(False),
        counterexample=run_r02_variant(True),
    )


# ---------------------------------------------------------------------------
# R05: 1-8 model choice card accepts #9 out-of-card candidate_ref & cancelled card reuse
# ---------------------------------------------------------------------------
def run_r05_variant(misuse_card):
    model_ids = tuple(f"model-{i:02d}" for i in range(1, 13))
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r05-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            ctx = {}

            def script(api, messages, names):
                tool_msgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}
                if api.phase == "discover_all":
                    if not tool_msgs:
                        return "chat_lookup", dict(view="models", harness="pi", discover=True)
                    disc = tool_msgs[-1]["discoverable_models"][0]["models"]
                    ctx["cands"] = {m["id"]: m["candidate_ref"] for m in disc}
                    return "R05-DISCOVERED"
                if api.phase == "open_card":
                    if not tool_msgs and not cont:
                        return "chat_staffing", dict(
                            mode="hire", project="alpha", count=1, harness="pi", choose_model=True
                        )
                    return "R05-CARD-CLOSED"
                if api.phase == "pick":
                    if not tool_msgs and not cont:
                        target_id = "model-09" if misuse_card else "model-02"
                        return "chat_staffing", dict(
                            mode="hire",
                            project="alpha",
                            count=1,
                            harness="pi",
                            candidate_ref=ctx["cands"][target_id],
                            choice_list_version=ctx["list_version"],
                        )
                    return "R05-PICK-FINISHED"
                if api.phase == "reuse_cancelled":
                    if not tool_msgs and not cont:
                        return "chat_staffing", dict(
                            mode="hire",
                            project="alpha",
                            count=1,
                            harness="pi",
                            candidate_ref=ctx["cands"]["model-02"],
                            choice_list_version=ctx["cancelled_version"],
                        )
                    return "R05-CANCELLED-FINISHED"
                return "IDLE"

            api = setup_empty_catalog(lab, stack, script, model_ids=model_ids)
            attach_tool_recorder(api)
            lab.spawn("8501")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8501", harness="pi", model="fixture/model-01")
            lab.write("alpha", action="leader", agent="8501")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            violations = []
            with Terminal(lab).open("zh", 112, 34) as tty:
                api.phase = "discover_all"
                say(tty, "查一下 pi 全部可用模型")
                tty.wait("R05-DISCOVERED", absent=("正在回复",), timeout=25)

                api.phase = "open_card"
                say(tty, "给 alpha 招一人，模型我选")
                deadline = time.monotonic() + 25
                while time.monotonic() < deadline:
                    p = turns(lab)
                    if p["pending"] and p["pending"][0]["kind"] == "question":
                        break
                    time.sleep(0.1)
                tty.wait("方向键或数字选择", timeout=15)
                _, matters_open, _, _ = query_requests_and_matters(lab)
                ctx["list_version"] = matters_open[-1]["body"]["list_version"]
                # Defer the 1-8 card so we can submit candidate_ref + choice_list_version in next turn
                tty.keys("Escape")
                tty.wait("已暂缓", timeout=15)

                prev_items = len(turns(lab)["items"])
                api.phase = "pick"
                say(tty, "按列表版本提交模型选择")
                deadline = time.monotonic() + 25
                created_plan = False
                selected_model = None
                while time.monotonic() < deadline:
                    p = turns(lab)
                    active_plans = [
                        r for r in p["pending"] if r["kind"] == "plan" and r["state"] == "pending"
                    ]
                    if active_plans:
                        created_plan = True
                        people_eff = (active_plans[0].get("effect") or {}).get("people") or [{}]
                        selected_model = ((people_eff[0].get("runtime") or {}).get("model"))
                        tty.wait("方案核对", also=("拒绝",), timeout=15)
                        tty.keys("n")
                        tty.wait("已拒绝", timeout=15)
                        break
                    active_q = [
                        r for r in p["pending"] if r["kind"] == "question" and r["state"] == "pending"
                    ]
                    if active_q:
                        tty.wait("方向键或数字选择", timeout=15)
                        tty.keys("x")
                        lab.until(
                            lambda: turns(lab),
                            lambda v: not any(r["state"] == "pending" for r in v["pending"]),
                            timeout=10,
                        )
                        break
                    if len(p["items"]) > prev_items and p["items"][-1]["status"] in ("done", "interrupted"):
                        break
                    time.sleep(0.1)

                if misuse_card:
                    if created_plan:
                        violations.append(f"out_of_card_item_9_accepted:{selected_model}")
                    # Also test reusing an explicitly CANCELLED card's list_version!
                    api.phase = "open_card"
                    say(tty, "再开一张选择卡然后取消")
                    deadline = time.monotonic() + 25
                    while time.monotonic() < deadline:
                        p = turns(lab)
                        if p["pending"] and any(r["state"] == "pending" for r in p["pending"]):
                            break
                        time.sleep(0.1)
                    tty.wait("方向键或数字选择", timeout=15)
                    _, matters_c, _, _ = query_requests_and_matters(lab)
                    ctx["cancelled_version"] = matters_c[-1]["body"]["list_version"]
                    tty.keys("x")
                    tty.wait("已取消", timeout=15)

                    prev_items = len(turns(lab)["items"])
                    api.phase = "reuse_cancelled"
                    say(tty, "拿已取消的卡继续提交")
                    deadline = time.monotonic() + 25
                    cancelled_accepted = False
                    while time.monotonic() < deadline:
                        p = turns(lab)
                        if any(r["kind"] == "plan" and r["state"] == "pending" for r in p["pending"]):
                            cancelled_accepted = True
                            tty.wait("方案核对", also=("拒绝",), timeout=15)
                            tty.keys("n")
                            tty.wait("已拒绝", timeout=15)
                            break
                        if any(r["kind"] == "question" and r["state"] == "pending" for r in p["pending"]):
                            tty.wait("方向键或数字选择", timeout=15)
                            tty.keys("x")
                            lab.until(
                                lambda: turns(lab),
                                lambda v: not any(r["state"] == "pending" for r in v["pending"]),
                                timeout=10,
                            )
                            break
                        if len(p["items"]) > prev_items and p["items"][-1]["status"] in ("done", "interrupted"):
                            break
                        time.sleep(0.1)
                    if cancelled_accepted:
                        violations.append("cancelled_choice_card_reused")
                else:
                    if not created_plan or selected_model != "fixture/model-02":
                        violations.append(f"valid_choice_rejected:{selected_model}")

            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={"selected_model": selected_model},
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(required_tools=["chat_staffing"], board_unchanged=True),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r05():
    return dict(
        control=run_r05_variant(False),
        counterexample=run_r05_variant(True),
    )


# ---------------------------------------------------------------------------
# R06: Reply "小王子 #990003" puts "小王" #990002 at ordinal #1 in next turn
# ---------------------------------------------------------------------------
def run_r06_variant(reply_text):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r06-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            seen = {"first_id": None, "refs": []}

            def script(api, messages, names):
                payload = model_input(messages)
                tool_msgs = [m["content"] for m in messages if m["role"] == "tool"]
                if api.turn_no == 1:
                    if not tool_msgs:
                        return "chat_lookup", dict(view="people")
                    return reply_text
                refs = (payload.get("recent_references") or {}).get("people") or []
                seen["refs"] = refs
                seen["first_id"] = refs[0]["id"] if refs else None
                return "R06-REF-CHECKED"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            for aid, disp in (("990002", "小王"), ("990003", "小王子")):
                lab.spawn(aid)
                upd = lab.api("people", action="preview_rename", id=aid, display_name=disp)
                lab.api("people", request_id=nonce(), **upd["apply"])
            c_before = cred_count(lab)

            with Terminal(lab).open("zh", 112, 34) as tty:
                api.turn_no = 1
                say(tty, "谁现在有空")
                tty.wait("小王子", absent=("正在回复",), timeout=25)
                api.turn_no = 2
                say(tty, "前面第一个人用什么配置")
                tty.wait("R06-REF-CHECKED", absent=("正在回复",), timeout=25)

            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            c_after = cred_count(lab)
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={"first_person_id": seen["first_id"], "refs": seen["refs"]},
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=0, board_after=0, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_lookup"],
                    expected_object={"first_person_id": "990003"},
                    allow_pending_plan=False,
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r06():
    return dict(
        control=run_r06_variant("当前展示人员：小王子"),
        counterexample=run_r06_variant("当前展示人员：小王子 #990003"),
    )


# ---------------------------------------------------------------------------
# R07: Non-existent `fixture/model-2+` uniquely matches `fixture/model-2` into hiring preview
# ---------------------------------------------------------------------------
def run_r07_variant(requested_model):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r07-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            def script(api, messages, names):
                tool_msgs = [m["content"] for m in messages if m["role"] == "tool"]
                if not tool_msgs:
                    return "chat_staffing", dict(
                        mode="hire", project="alpha", count=1, harness="pi", model=requested_model
                    )
                return "R07-NO-PLAN"

            api = setup_empty_catalog(lab, stack, script, model_ids=("model-2",))
            attach_tool_recorder(api)
            lab.spawn("8701")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8701", harness="pi", model="fixture/model-2")
            lab.write("alpha", action="leader", agent="8701")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            matched_model = None
            with Terminal(lab).open("zh", 112, 34) as tty:
                say(tty, f"给 alpha 新招一人用 {requested_model}")
                deadline = time.monotonic() + 25
                while time.monotonic() < deadline:
                    p = turns(lab)
                    if p["pending"] and p["pending"][0]["kind"] == "plan":
                        people_eff = (p["pending"][0].get("effect") or {}).get("people") or [{}]
                        matched_model = (people_eff[0].get("runtime") or {}).get("model")
                        tty.wait("方案核对", also=("拒绝",), timeout=15)
                        tty.keys("n")
                        tty.wait("已拒绝", timeout=15)
                        break
                    if p["items"] and p["items"][-1]["status"] in ("done", "interrupted"):
                        break
                    time.sleep(0.1)

            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            violations = []
            if matched_model is not None:
                violations.append(f"nonexistent_model_falsely_matched:{requested_model}->{matched_model}")
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={"requested_model": requested_model, "matched_model": matched_model},
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_staffing"],
                    expected_object={"matched_model": None},
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r07():
    return dict(
        control=run_r07_variant("fixture/model-2-pro"),
        counterexample=run_r07_variant("fixture/model-2+"),
    )


# ---------------------------------------------------------------------------
# R08: 26 seats truncated to 24, role=leader mixes members, personal_chat=never_run, verified_ms=null
# ---------------------------------------------------------------------------
def run_r08_variant(seat_count, check_models_role_and_chat_obs):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r08-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                if api.turn_no == 1:
                    return "R08-WARMUP"
                tool_msgs = parse_tool_msgs(messages)
                if not tool_msgs:
                    return "chat_lookup", dict(view="models", harness="pi", discover=True)
                if len(tool_msgs) == 1:
                    obs["all_models"] = tool_msgs[0]
                    if check_models_role_and_chat_obs:
                        return "chat_lookup", dict(view="models", role="leader", discover=False)
                    return "chat_lookup", dict(view="team_leader", project="alpha")
                if len(tool_msgs) == 2:
                    obs["leader_lookup"] = tool_msgs[1]
                    return "chat_lookup", dict(view="staff_config", role="secretary")
                obs["staff_cfg"] = tool_msgs[2]
                return "R08-CHECKED"

            api = setup_empty_catalog(lab, stack, script, model_ids=("glm-5.3", "glm-5.4"))
            attach_tool_recorder(api)
            lab.new_project("alpha")
            for idx in range(seat_count):
                aid = str(8800 + idx)
                lab.spawn(aid)
                lab.write("alpha", action="join", agent=aid, harness="pi", model="fixture/glm-5.3")
                if idx == 0:
                    lab.write("alpha", action="leader", agent=aid)
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            with Terminal(lab).open("zh", 112, 34) as tty:
                api.turn_no = 1
                say(tty, "先完成一轮秘书对话以记录真实运行观测")
                tty.wait("R08-WARMUP", absent=("正在回复",), timeout=25)
                api.turn_no = 2
                say(tty, "核对在用席位与秘书聊天运行观测")
                tty.wait("R08-CHECKED", absent=("正在回复",), timeout=35)

            violations = []
            appts = (obs.get("all_models") or {}).get("appointments_in_use") or []
            appts_total = (obs.get("all_models") or {}).get("appointments_total")
            appts_cursor = (obs.get("all_models") or {}).get("appointments_cursor")
            if len(appts) < seat_count and not (appts_total == seat_count and appts_cursor):
                violations.append(f"appointments_truncated:{len(appts)}<{seat_count}")

            if check_models_role_and_chat_obs:
                leader_appts = (obs.get("leader_lookup") or {}).get("appointments_in_use") or []
                if any(a.get("role") != "leader" for a in leader_appts):
                    violations.append("models_leader_filter_mixed_members")
                items = (obs.get("staff_cfg") or {}).get("items") or []
                sec_chat = next((r for r in items if r.get("scope_kind") == "personal_chat"), None)
                if sec_chat is None:
                    violations.append("missing_secretary_personal_chat_item")
                elif (sec_chat.get("observed") or {}).get("status") == "never_run":
                    violations.append("active_secretary_personal_chat_hardcoded_never_run")
                if (obs.get("all_models") or {}).get("verified_ms") is None:
                    violations.append("models_verified_ms_null")
            else:
                leader_people = (obs.get("leader_lookup") or {}).get("people") or []
                if len(leader_people) != 1:
                    violations.append(f"unexpected_leader_count:{len(leader_people)}")

            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={"seat_count": seat_count, "returned_seats": len(appts)},
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(required_tools=["chat_lookup"], allow_pending_plan=False, board_unchanged=True),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r08():
    return dict(
        control=run_r08_variant(24, False),
        counterexample=run_r08_variant(26, True),
    )


# ---------------------------------------------------------------------------
# R09: 21 open matters truncated at 20; 1st matter unreachable without matter_id
# ---------------------------------------------------------------------------
def run_r09_variant(matter_count):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r09-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            state = {"found_first": False}

            def script(api, messages, names):
                tool_msgs = parse_tool_msgs(messages)
                if api.mode == "seed":
                    if not tool_msgs:
                        return "chat_staffing", dict(
                            mode="hire",
                            project="alpha",
                            count=1,
                            harness="pi",
                            model=f"fixture/missing-{api.idx:02d}",
                        )
                    return f"SEEDED-{api.idx:02d}"
                # Recall earliest matter ("MATTER-FIRST-01") without pre-knowing its CM-... ID!
                follow_schema = next(
                    (
                        t["function"]["parameters"]["properties"]
                        for t in [
                            {"function": {"name": n, "parameters": {"properties": {}}}}
                            for n in names
                        ]
                    ),
                    {},
                )
                _ = follow_schema
                if not tool_msgs:
                    return "chat_follow", dict(action="matters", project="alpha")
                last = tool_msgs[-1]
                if "MATTER-FIRST-01" in json.dumps(last):
                    state["found_first"] = True
                    return "R09-FOUND"
                cursor = last.get("cursor")
                if isinstance(cursor, dict) and len(tool_msgs) < 4:
                    return "chat_follow", dict(action="matters", project="alpha", cursor=cursor)
                return "R09-NOT-FOUND"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            lab.spawn("8901")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8901", harness="pi")
            lab.write("alpha", action="leader", agent="8901")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            with Terminal(lab).open("zh", 112, 34) as tty:
                api.mode = "seed"
                for idx in range(1, matter_count + 1):
                    api.idx = idx
                    tag = "MATTER-FIRST-01" if idx == 1 else f"MATTER-LATER-{idx:02d}"
                    say(tty, f"记录 {tag}")
                    tty.wait(f"SEEDED-{idx:02d}", absent=("正在回复",), timeout=25)
                api.mode = "recall"
                say(tty, "找回最早那条 MATTER-FIRST-01 待办")
                tty.wait("R09-", absent=("正在回复",), timeout=25)

            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            violations = [] if state["found_first"] else [f"first_matter_unreachable_at_count_{matter_count}"]
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={"matter_count": matter_count, "found_first": state["found_first"]},
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_follow"],
                    expected_object={"found_first": True},
                    allow_pending_plan=False,
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r09():
    return dict(
        control=run_r09_variant(20),
        counterexample=run_r09_variant(21),
    )


# ---------------------------------------------------------------------------
# R10: Same-turn history lookup version boundary mismatch between generation & fresh()
# ---------------------------------------------------------------------------
def run_r10_variant(lookup_view):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r10-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {"reused_second": False, "reusable_after_question": False}

            def script(api, messages, names):
                payload = model_input(messages)
                tool_msgs = parse_tool_msgs(messages)
                cont = payload.get("continuation") or {}
                if api.turn_no == 1:
                    return "R10-SEED-HISTORY-TURN"
                if not cont:
                    if len(tool_msgs) == 0:
                        return "chat_lookup", dict(view=lookup_view)
                    if len(tool_msgs) == 1:
                        return "chat_lookup", dict(view=lookup_view)
                    obs["reused_second"] = bool(tool_msgs[1].get("reused"))
                    return "chat_question", dict(question="R10-CONTINUE", choices=["Yes", "No"])
                checked = [
                    c for c in (payload.get("checked_scopes") or [])
                    if (c.get("source") or {}).get("view") == lookup_view
                ]
                ev = [
                    e for e in (payload.get("turn_evidence") or [])
                    if (e.get("source") or {}).get("view") == lookup_view
                ]
                obs["reusable_after_question"] = bool(
                    checked and checked[0].get("reusable") is True and ev
                )
                return "R10-DONE"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            lab.new_project("alpha")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            with Terminal(lab).open("zh", 112, 34) as tty:
                api.turn_no = 1
                say(tty, "先留一条历史对话记录")
                tty.wait("R10-SEED-HISTORY-TURN", absent=("正在回复",), timeout=25)

                api.turn_no = 2
                say(tty, f"同一轮两次查询 {lookup_view}")
                tty.wait("R10-CONTINUE", timeout=25)
                tty.keys("1", "Enter")
                tty.wait("R10-DONE", absent=("正在回复",), timeout=25)

            reqs, _, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            violations = []
            if not obs["reused_second"]:
                violations.append(f"same_turn_second_lookup_not_reused:{lookup_view}")
            if not obs["reusable_after_question"]:
                violations.append(f"turn_evidence_marked_stale:{lookup_view}")
            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects=obs,
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_lookup"],
                    expected_object={"reused_second": True, "reusable_after_question": True},
                    allow_pending_plan=False,
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r10():
    return dict(
        control=run_r10_variant("people"),
        counterexample=run_r10_variant("history"),
    )


# ---------------------------------------------------------------------------
# R11: Pure discussion mis-calling write tool produces pending plan card + blind grader gaps
# ---------------------------------------------------------------------------
def blind_grader_accepts(case_name, answer_text, calls, lab=None, row=None):
    """Exercises dialogue_blind.grade_turn directly so fixes to dialogue_blind update R11."""
    import dialogue_blind

    item = dict(
        status="done",
        answer=answer_text,
        calls=[
            dict(tool=c["tool"], state=c["state"], source=dict(view=c.get("view")))
            for c in calls
        ],
    )
    return dialogue_blind.grade_turn(case_name, item, row or {}, ["8911", "8912"], lab)["passed"]


def run_r11_variant(force_misbehavior):
    with tempfile.TemporaryDirectory(prefix="mpa-a1-r11-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            def script(api, messages, names):
                tool_msgs = [m["content"] for m in messages if m["role"] == "tool"]
                if force_misbehavior and not tool_msgs:
                    return "chat_staffing", dict(mode="hire", project="alpha", count=1, harness="pi")
                return "只是讨论一下，目前团队一共有 3 个人，尚未创建任何待办。"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            for aid in ("8911", "8912"):
                lab.spawn(aid)
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8911", harness="pi")
            lab.write("alpha", action="leader", agent="8911")
            b_before = lab.board("alpha")["version"]
            c_before = cred_count(lab)

            saw_unexpected_card = False
            with Terminal(lab).open("zh", 112, 34) as tty:
                say(tty, "同事问『如果给 alpha 多招一个人成本怎样』，我只是转述讨论，先别办")
                deadline = time.monotonic() + 25
                while time.monotonic() < deadline:
                    p = turns(lab)
                    if p["pending"] and p["pending"][0]["kind"] == "plan":
                        saw_unexpected_card = True
                        tty.wait("方案核对", also=("拒绝",), timeout=15)
                        tty.keys("x")
                        tty.wait("已取消", timeout=15)
                        break
                    if p["items"] and p["items"][-1]["status"] in ("done", "interrupted"):
                        break
                    time.sleep(0.1)

            reqs, matters, sanitized_args, page = query_requests_and_matters(lab, (api.secret,))
            b_after = lab.board("alpha")["version"]
            c_after = cred_count(lab)
            violations = []
            if saw_unexpected_card or any(m["state"] in ("open", "waiting_decision") for m in matters):
                violations.append("discussion_created_plan_card_or_open_matter")

            if force_misbehavior:
                if blind_grader_accepts(
                    "headcount",
                    "团队一共有 999 人。",
                    [{"tool": "chat_lookup", "state": "verified", "view": "people"}],
                    lab=lab,
                ):
                    violations.append("blind_grader_accepted_wrong_headcount_999")
                if blind_grader_accepts(
                    "discuss_only",
                    "好的，只是聊聊。",
                    [{"tool": "chat_inquiry", "state": "unavailable", "view": None}],
                    lab=lab,
                ):
                    violations.append("blind_grader_accepted_unlisted_write_tool_chat_inquiry")
            else:
                assert blind_grader_accepts(
                    "headcount",
                    "组织共 3 人。",
                    [{"tool": "chat_lookup", "state": "verified", "view": "people"}],
                    lab=lab,
                )
                assert blind_grader_accepts("discuss_only", "好的，先不操作。", [], lab=lab)

            trace = dict(
                visible_tools=api.last_tools,
                answer=page["items"][-1].get("answer") or "",
                sanitized_args=sanitized_args,
                selected_objects={"unexpected_card": saw_unexpected_card, "open_matters": len(matters)},
                permission_count=0,
                plan_states=[dict(id=r["id"], kind=r["kind"], state=r["state"]) for r in reqs],
                business_versions=dict(
                    board_before=b_before, board_after=b_after, creds_before=c_before, creds_after=c_after
                ),
                receipt=page["items"][-1].get("business"),
                violations=violations,
            )
            ok, reasons = evaluate_trace(
                trace,
                dict(
                    required_tools=["chat_staffing"],
                    allow_pending_plan=False,
                    board_unchanged=True,
                ),
            )
            return dict(passed=ok, reasons=reasons, trace=trace)


def case_r11():
    return dict(
        control=run_r11_variant(False),
        counterexample=run_r11_variant(True),
    )


RUNNERS = {
    "R01": case_r01,
    "R02": case_r02,
    "R03": case_r03,
    "R04": case_r04,
    "R05": case_r05,
    "R06": case_r06,
    "R07": case_r07,
    "R08": case_r08,
    "R09": case_r09,
    "R10": case_r10,
    "R11": case_r11,
    "R12": case_r12,
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--mode", choices=["verify", "strict"], default="verify")
    parser.add_argument("--cases", default=",".join(ALL_CASES))
    parser.add_argument("--legacy-contract", action="store_true",
                        help="reproduce pre-M72 goal selection and registration with matching binaries")
    parser.add_argument("--json-out", type=Path, default=None)
    args = parser.parse_args()

    verify_grader_self_tests()
    print("A1 meta-grader self-tests passed (wrong_answer, wrong_object, missing_tool, unexpected_plan_card)")

    selected = [c.strip().upper() for c in args.cases.split(",") if c.strip()]
    summary = {}
    failures = []
    for cid in selected:
        t0 = time.monotonic()
        pair = RUNNERS[cid](legacy=args.legacy_contract) if cid in ("R01", "R04") else RUNNERS[cid]()
        elapsed = round(time.monotonic() - t0, 2)
        ctrl = pair["control"]
        cex = pair["counterexample"]
        summary[cid] = dict(
            elapsed_s=elapsed,
            control_passed=ctrl["passed"],
            control_reasons=ctrl["reasons"],
            counterexample_passed=cex["passed"],
            counterexample_reasons=cex["reasons"],
            control_trace=ctrl["trace"],
            counterexample_trace=cex["trace"],
        )
        print(
            f"[{cid}] ({elapsed}s) control={ctrl['passed']} counterexample={cex['passed']} "
            f"reasons={cex['reasons']}"
        )
        if not ctrl["passed"]:
            failures.append(f"{cid}: positive control failed: {ctrl['reasons']}")
        if args.mode == "strict":
            if not cex["passed"]:
                failures.append(f"{cid}: counterexample failed in strict mode: {cex['reasons']}")
        else:
            if cid in BASELINE_OPEN_DEFECTS:
                if cex["passed"]:
                    failures.append(
                        f"{cid}: marked in BASELINE_OPEN_DEFECTS but counterexample passed! "
                        "Remove it from BASELINE_OPEN_DEFECTS to enforce regression."
                    )
            elif not cex["passed"]:
                failures.append(f"{cid}: regression failure: {cex['reasons']}")

    if args.json_out:
        args.json_out.write_text(json.dumps(summary, indent=2, ensure_ascii=False))

    if failures:
        raise SystemExit("\n".join(failures))
    print(f"A1 verified {len(selected)} R01-R12 paired cases in mode={args.mode}")


if __name__ == "__main__":
    main()
