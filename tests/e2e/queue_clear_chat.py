"""M66 C3 & #start (首批验收 — 从「清空排队工单」开始, V4 batch):
Live default `mpa` home-TUI (`tmux`) + real Pi MCP host verification for:
- All 5 fixed `#start` datasets:
  1. Empty queue (`empty_proj`)
  2. Single root `READY` + `automatic_off` order (`single_proj`)
  3. 19 eligible `READY` orders exceeding the 12-item first lookup page (`nineteen_proj`),
     verified item-by-item on the scrollable TUI review modal
  4. Mixed states (`alpha`: normal READY, held, awaiting release, dependency chain,
     downstream DRAFT dependent, RUNNING live run, ACCEPTED closed, FAILED, parent WAITING + READY subtask)
  5. Cross-project duplicate titles (`alpha` vs `beta` sharing `SHARED-QUEUE-01`, `SHARED-QUEUE-02`)
- All 7 `#start` acceptance table rows:
  1. "甲现在谁在排队？" — 1 permission popup max across 5 identical reads in same turn
  2. "把甲排队的工单清空" — project, scope, planned count, skipped, impact; single-item explicit; 0 pre-approval writes
  3. "取消这次读取" (from waiting permission) & reject plan (from waiting approval) — 0 board changes, recorded reasons
  4. Defer `alpha` + "继续乙的" + contradictory project/ID rejection — `alpha` stays deferred, `beta` unrelated matters stay open
  5. "只取消甲里第二张" — plan edit resolves displayed ordinal `#2`, invalidates old approval, cancels only `#2`; paging/filter change refuses ordinal guessing
  6. Concurrent claim of one order + concurrent new order before approval — highlights added/removed drift, old approval invalidated with 0 changes (never cancels new order!)
  7. Approve valid batch plan, simulate disconnect + duplicate confirmation replay + daemon restart, then answer "刚才清掉了哪些，还有哪些？"
"""
import contextlib
import json
from pathlib import Path
import sqlite3
import tempfile
import threading
import time

from baseline_r01_r12 import attach_tool_recorder, model_input, parse_tool_msgs
from personal_tools import say, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def compute_independent_expected_queue(board, include_held=False, include_awaiting_approval=False):
    """Independent ground-truth state-machine calculation (never derived from secretary output)."""
    open_children_by_parent = {}
    for o in board["orders"]:
        if o.get("parent") and o["state"] not in ("ACCEPTED", "CANCELLED"):
            open_children_by_parent.setdefault(o["parent"], []).append(o)

    initial_eligible_ids = set()
    candidates = []
    skipped = {}
    for o in board["orders"]:
        st = o["state"]
        if st in ("ACCEPTED", "CANCELLED"):
            skipped[o["id"]] = "already_closed"
        elif o.get("run") or st == "RUNNING":
            skipped[o["id"]] = "active_work_run"
        elif st == "WAITING":
            skipped[o["id"]] = "waiting_reply"
        elif st == "SUBMITTED":
            skipped[o["id"]] = "awaiting_review"
        elif st == "FAILED":
            skipped[o["id"]] = "failed_not_queued"
        elif st == "DRAFT":
            skipped[o["id"]] = "draft_not_queued"
        elif st in ("READY", "LOCKED"):
            if o.get("hold") and not include_held:
                skipped[o["id"]] = "held_excluded_from_scope"
            elif o.get("approval") and not include_awaiting_approval:
                skipped[o["id"]] = "awaiting_approval_excluded_from_scope"
            else:
                initial_eligible_ids.add(o["id"])
                candidates.append(o)

    final_eligible = []
    for o in candidates:
        if not o.get("parent"):
            ext_children = [
                c for c in open_children_by_parent.get(o["id"], [])
                if c["id"] not in initial_eligible_ids
            ]
            if ext_children:
                skipped[o["id"]] = "unfinished_non_target_children"
                continue
        final_eligible.append(o["id"])
    return final_eligible, skipped


def grant_single_call(lab, project, goal_id, children="none"):
    b_cur = lab.board(project)
    deadline_ms = int((time.time() + 300) * 1000)
    prev = lab.work(
        project,
        action="grant.preview",
        expected_instance=b_cur["instance"],
        goal=goal_id,
        max_calls=1,
        deadline_ms=deadline_ms,
        children=children,
        meetings=False,
    )
    lab.work(
        project,
        action="grant.apply",
        request_id=nonce(),
        expected_instance=b_cur["instance"],
        review_id=prev["review_id"],
        goal=goal_id,
        max_calls=1,
        deadline_ms=deadline_ms,
        children=children,
        meetings=False,
    )


def run_datasets_1_2_3():
    """Verify Fixed Datasets 1 (empty), 2 (single READY automatic_off + Rows 1/2/3), and 3 (19 orders)."""
    with tempfile.TemporaryDirectory(prefix="mpa-c3-d123-") as root:
        lab = Lab(Path(root), review_reads=True)
        with contextlib.ExitStack() as stack:
            obs = {
                "mode": "empty_clear",
                "empty_res": None,
                "repeat_calls": 0,
                "single_follow_denied": None,
                "single_receipt": None,
                "nineteen_receipt": None,
                "obsolete_cont": None,
            }

            def script(_api, messages, names):
                payload = model_input(messages)
                cont = payload.get("continuation") or {}
                tool_msgs = parse_tool_msgs(messages)
                assert any(n.endswith("chat_order") for n in names), names

                if obs["mode"] == "empty_clear":
                    if not tool_msgs:
                        return "chat_order", dict(action="clear_queue", project="empty_proj")
                    obs["empty_res"] = tool_msgs[-1]
                    return "EMPTY-QUEUE-NONE"

                if obs["mode"] == "row1_who_queued_5x":
                    # Row 1: ask once (triggers permission), then repeat identical progress read 4 more times!
                    if len(tool_msgs) < 4:
                        obs["repeat_calls"] += 1
                        return "chat_lookup", dict(project="single_proj", view="progress")
                    latest = cont if cont.get("orders") else tool_msgs[0]
                    o = (latest.get("orders") or [{}])[0]
                    return (
                        f"ROW1-QUEUED owner={o.get('owner')} title={o.get('title')} "
                        f"blockers={o.get('blockers')} ts={o.get('updated_ms')}"
                    )

                if obs["mode"] == "row3a_cancel_read":
                    if not tool_msgs and not cont:
                        return "chat_lookup", dict(project="cancel_read_proj", view="progress")
                    return "UNEXPECTED-RESUME"

                if obs["mode"] == "row2_row3b_single_clear":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(action="clear_queue", project="single_proj")
                    obs["single_receipt"] = cont
                    return "SINGLE-QUEUE-CLEARED"

                if obs["mode"] == "check_denied_reason":
                    if not tool_msgs:
                        return "chat_follow", dict(
                            action="matters", project="single_proj", status="all"
                        )
                    obs["single_follow_denied"] = tool_msgs[-1]
                    return "DENIED-REASON-VERIFIED"

                if obs["mode"] == "dataset3_nineteen_clear":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(action="clear_queue", project="nineteen_proj")
                    obs["nineteen_receipt"] = cont
                    return f"NINETEEN-CLEARED-{cont.get('result', {}).get('cancelled_count')}"

                if obs["mode"] == "obsolete_resume_check":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(action="clear_queue", project="cancel_read_proj")
                    obs["obsolete_cont"] = cont
                    return f"OBSOLETE-RESUMED-{cont.get('state')}-{cont.get('confirmed')}"

                return "OK"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)

            lab.spawn("8701")
            for proj in ("empty_proj", "single_proj", "cancel_read_proj", "nineteen_proj"):
                lab.new_project(proj)
                lab.write(proj, action="join", agent="8701", harness="pi")
                lab.write(proj, action="leader", agent="8701")

            single_order = lab.write(
                "single_proj",
                action="create",
                outcome="SINGLE-QUEUE-01",
                scope="single-scope",
                acceptance="single-acc",
            )["id"]
            rc_order_id = lab.write(
                "cancel_read_proj",
                action="create",
                outcome="READ-CANCEL-01",
                scope="rc-scope",
                acceptance="rc-acc",
            )["id"]
            nineteen_ids = []
            for idx in range(1, 20):
                nineteen_ids.append(
                    lab.write(
                        "nineteen_proj",
                        action="create",
                        outcome=f"NINETEEN-ORD-{idx:02d}",
                        scope=f"n19-scope-{idx}",
                        acceptance=f"n19-acc-{idx}",
                    )["id"]
                )

            exp_nineteen, _ = compute_independent_expected_queue(lab.board("nineteen_proj"))
            assert exp_nineteen == nineteen_ids

            with Terminal(lab).open("zh", 112, 34) as tty:
                # Dataset 1: Empty queue -> unavailable("queue_empty"), 0 approval cards!
                obs["mode"] = "empty_clear"
                say(tty, "把 empty_proj 排队的工单清空")
                tty.wait("EMPTY-QUEUE-NONE", absent=("正在回复", "仅批准本版"), timeout=25)
                assert obs["empty_res"]["state"] == "unavailable"
                assert obs["empty_res"]["reason"] == "queue_empty"

                # Row 1: "甲现在谁在排队？" -> 1 permission popup, 4 more identical reads in same turn = 0 extra popups!
                obs["mode"] = "row1_who_queued_5x"
                say(tty, "single_proj 现在谁在排队？")
                tty.wait("读取许可", also=("single_proj",), timeout=25)
                # Grant ONE-TIME ("1") permission — even under one-time permission, same-turn 4 repeats do NOT re-prompt!
                tty.keys("1", "Enter")
                tty.wait(
                    "ROW1-QUEUED",
                    also=("SINGLE-QUEUE-01", "automatic_off"),
                    absent=("正在回复",),
                    timeout=30,
                )
                t_row1 = turns(lab)["items"][-1]
                assert t_row1["starts"] == 2
                assert len({c["call_id"] for c in t_row1["calls"]}) == 5
                with sqlite3.connect(lab.root / "state/mailbox.sqlite3") as conn:
                    assert (
                        conn.execute(
                            "SELECT count(*) FROM chat_requests WHERE kind='permission' AND state='allowed_session'"
                        ).fetchone()[0]
                        == 0
                    )

                # Row 3a: "取消这次读取" from waiting-for-permission ("x" Cancel) -> 0 board changes, recorded interruption!
                obs["mode"] = "row3a_cancel_read"
                say(tty, "查一下 cancel_read_proj 的进度")
                tty.wait("读取许可", also=("cancel_read_proj",), timeout=25)
                tty.keys("x")
                lab.until(
                    lambda: turns(lab),
                    lambda t: not t["pending"] and t["items"][-1]["status"] == "interrupted",
                    timeout=15,
                )
                assert lab.board("cancel_read_proj")["orders"][0]["state"] == "READY"
                assert turns(lab)["items"][-1]["reason"] == "cancelled"

                # Row 2 & Row 3b: Propose clearing single_proj (1 READY automatic_off order), verify explicit display, then REJECT!
                obs["mode"] = "row2_row3b_single_clear"
                say(tty, "把 single_proj 排队的工单清空")
                tty.wait(
                    "清空排队工单",
                    also=("single_proj", "预计取消 1", "SINGLE-QUEUE-01", "仅批准本版"),
                    timeout=25,
                )
                assert lab.board("single_proj")["orders"][0]["state"] == "READY"
                tty.keys("n")
                tty.wait("已拒绝", timeout=15)
                assert lab.board("single_proj")["orders"][0]["state"] == "READY"
                assert obs["single_receipt"] is None

                # Verify declined reason is persisted & inspectable via chat_follow(matters)
                obs["mode"] = "check_denied_reason"
                say(tty, "查看刚才 single_proj 拒绝的原因")
                tty.wait("DENIED-REASON-VERIFIED", absent=("正在回复",), timeout=25)
                closed_m = obs["single_follow_denied"].get("closed") or []
                assert any(m.get("state") == "declined" for m in closed_m), obs["single_follow_denied"]

                # Now propose & approve single_proj clear_queue -> single order cancelled!
                obs["mode"] = "row2_row3b_single_clear"
                say(tty, "现在确认清空 single_proj 排队的工单")
                tty.wait("清空排队工单", also=("SINGLE-QUEUE-01", "仅批准本版"), timeout=25)
                tty.keys("1", "Enter")
                tty.wait("SINGLE-QUEUE-CLEARED", absent=("正在回复",), timeout=25)
                b_single = lab.board("single_proj")
                assert b_single["orders"][0]["id"] == single_order
                assert b_single["orders"][0]["state"] == "CANCELLED"
                assert b_single["automatic"] is False

                # Obsolete invalidation + auto-resume check (PRRT_kwDOV9jTzs7I5MAc):
                # When all planned targets become ineligible before approval, `state="obsolete"` passes
                # `check_continuation` and auto-resumes the secretary turn to explain the invalidation!
                obs["mode"] = "obsolete_resume_check"
                say(tty, "把 cancel_read_proj 排队的工单清空")
                tty.wait("清空排队工单", also=("READ-CANCEL-01", "仅批准本版"), timeout=25)
                lab.write("cancel_read_proj", action="cancel", id=rc_order_id)
                tty.keys("1", "Enter")
                tty.wait("OBSOLETE-RESUMED-obsolete-False", absent=("正在回复",), timeout=25)
                assert obs["obsolete_cont"]["state"] == "obsolete"
                assert obs["obsolete_cont"]["unified_state"] == "invalidated"
                assert obs["obsolete_cont"]["confirmed"] is False
                assert obs["obsolete_cont"]["drift_diff"]["removed_total"] == 1

                # Dataset 3: 19 eligible READY orders -> verify all 19 can be inspected item-by-item via PgDn on TUI modal!
                b19_ver_before = lab.board("nineteen_proj")["version"]
                obs["mode"] = "dataset3_nineteen_clear"
                say(tty, "把 nineteen_proj 排队的 19 张工单全部清空")
                tty.wait(
                    "清空排队工单",
                    also=("nineteen_proj", "预计取消 19", "NINETEEN-ORD-01"),
                    timeout=25,
                )
                seen_on_modal = set()
                for _ in range(5):
                    snap = tty.run("capture-pane", "-p")
                    for idx in range(1, 20):
                        tag = f"NINETEEN-ORD-{idx:02d}"
                        if tag in snap:
                            seen_on_modal.add(tag)
                    if len(seen_on_modal) == 19:
                        break
                    tty.keys("NPage")
                    time.sleep(0.25)
                assert len(seen_on_modal) == 19, f"Expected all 19 orders inspectable on modal, saw {sorted(seen_on_modal)}"
                tty.keys("1", "Enter")
                tty.wait("NINETEEN-CLEARED-19", absent=("正在回复",), timeout=30)
                b19_after = lab.board("nineteen_proj")
                assert b19_after["version"] == b19_ver_before + 1
                assert [o["state"] for o in b19_after["orders"]] == ["CANCELLED"] * 19

            for prompt_str in api.prompts:
                assert str(root) not in prompt_str


def run_datasets_4_5_and_rows_4_5_6_7():
    """Verify Fixed Datasets 4 (mixed states) & 5 (cross-project homonyms) + #start Rows 4, 5, 6, 7."""
    with tempfile.TemporaryDirectory(prefix="mpa-c3-d45-rows-") as root:
        lab = Lab(Path(root), review_reads=True)
        running_started = threading.Event()
        running_release = threading.Event()
        claim_started = threading.Event()
        claim_release = threading.Event()

        with contextlib.ExitStack() as stack:
            stack.callback(running_release.set)
            stack.callback(claim_release.set)
            obs = {
                "mode": "propose_alpha_mixed",
                "grant_mode": "closed",
                "beta_continue_res": None,
                "contradict_res": None,
                "ambiguous_ord_clarified": False,
                "edit_second_receipt": None,
                "drift_receipt": None,
                "restart_status": None,
                "restart_progress": None,
                "alpha_matter_id": None,
            }

            def lead_workflow(_api, _req, _me):
                gm = obs["grant_mode"]
                if gm == "running_hold":
                    running_started.set()
                    running_release.wait(120)
                    return dict(action="submit", evidence="running-done")
                if gm == "parent_wait":
                    return dict(
                        action="wait",
                        note="Delegate child subtask",
                        actions=[
                            dict(
                                action="create",
                                owner="8712",
                                scope="sub-scope-alpha",
                                outcome="ALPHA-SUBTASK-READY",
                                acceptance="sub-acc",
                            )
                        ],
                    )
                if gm == "failed":
                    # Missing `evidence` causes `Board::complete` to record `FAILED` cleanly!
                    return dict(action="fail", error="simulated failure")
                if gm == "claim_drift":
                    claim_started.set()
                    claim_release.wait(120)
                    return dict(action="submit", evidence="claimed-done")
                return dict(action="submit", evidence="closed-ok")

            lead_api = lab.account(stack, "lead_alpha", "8711", "pi")
            lead_api.max_calls = 40
            lead_api.workflow = lead_workflow

            def script(_api, messages, _names):
                payload = model_input(messages)
                cont = payload.get("continuation") or {}
                tool_msgs = parse_tool_msgs(messages)

                if obs["mode"] == "propose_alpha_mixed":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(action="clear_queue", project="alpha")
                    if cont.get("choices") and not tool_msgs:
                        # User chose standard queued orders only (skip held & awaiting approval)
                        return "chat_order", dict(
                            action="clear_queue",
                            project="alpha",
                            include_held=False,
                            include_awaiting_approval=False,
                        )
                    # If user edited the plan with "只取消甲里第二张" (Row 5):
                    if cont.get("change"):
                        return "chat_order", dict(
                            action="cancel", project="alpha", order="第二张"
                        )
                    obs["edit_second_receipt"] = cont
                    return "ALPHA-EDITED-SECOND-DONE"

                if obs["mode"] == "seed_beta_unrelated_open_matter":
                    if not tool_msgs:
                        return "chat_order", dict(
                            action="cancel", project="beta", order="NON-EXISTENT-BETA-ORDER"
                        )
                    return "BETA-UNRELATED-MATTER-OPEN"

                if obs["mode"] == "row4_continue_beta_and_contradict":
                    if len(tool_msgs) == 0:
                        return "chat_follow", dict(action="matters", project="beta")
                    if len(tool_msgs) == 1:
                        obs["beta_continue_res"] = tool_msgs[-1]
                        # Also test contradictory project ("beta") + alpha's matter_id!
                        return "chat_follow", dict(
                            action="continue",
                            project="beta",
                            matter_id=obs["alpha_matter_id"],
                        )
                    obs["contradict_res"] = tool_msgs[-1]
                    return "ROW4-BETA-ISOLATED"

                if obs["mode"] == "row5_paged_no_guess":
                    # Read progress with two different filters in same turn -> ordinal_ambiguous = True, then try ordinal "第二张"!
                    if len(tool_msgs) == 0 and not cont:
                        return "chat_lookup", dict(project="alpha", view="progress", filter="all")
                    if len(tool_msgs) == 0 and cont.get("orders"):
                        return "chat_lookup", dict(project="alpha", view="progress", filter="queued")
                    if len(tool_msgs) == 1 and not cont.get("choices"):
                        return "chat_order", dict(action="cancel", project="alpha", order="第二张")
                    obs["ambiguous_ord_clarified"] = True
                    return "ROW5-NO-GUESS-VERIFIED"

                if obs["mode"] == "row6_clear_alpha_with_drift":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="clear_queue",
                            project="alpha",
                            include_held=False,
                            include_awaiting_approval=False,
                        )
                    obs["drift_receipt"] = cont
                    return f"ROW6-ALPHA-CLEARED-{cont.get('result', {}).get('cancelled_count')}"

                if obs["mode"] == "row7_post_restart_query":
                    if cont.get("orders"):
                        obs["restart_progress"] = cont
                        return "ROW7-RESTART-RECONCILED"
                    if len(tool_msgs) == 0:
                        return "chat_follow", dict(action="status", project="alpha")
                    if len(tool_msgs) == 1:
                        obs["restart_status"] = tool_msgs[-1]
                        return "chat_lookup", dict(project="alpha", view="progress")
                    obs["restart_progress"] = tool_msgs[-1]
                    return "ROW7-RESTART-RECONCILED"

                return "OK"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            lab.profile("lead_alpha")

            # Setup alpha & beta with disposable agents and automatic=False
            for aid in ("8711", "8712", "8721"):
                lab.spawn(aid)
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8711", harness="pi", profile_id="lead_alpha", revision=1)
            lab.write("alpha", action="join", agent="8712", harness="pi", profile_id="lead_alpha", revision=1)
            lab.write("alpha", action="leader", agent="8711")

            lab.new_project("beta")
            lab.write("beta", action="join", agent="8721", harness="pi")
            lab.write("beta", action="leader", agent="8721")

            # Dataset 5: Cross-project homonyms in BOTH alpha and beta
            alpha_shared_1 = lab.write(
                "alpha", action="create", outcome="SHARED-QUEUE-01", scope="a-s1", acceptance="acc"
            )["id"]
            alpha_shared_2 = lab.write(
                "alpha", action="create", outcome="SHARED-QUEUE-02", scope="a-s2", acceptance="acc"
            )["id"]
            beta_shared_1 = lab.write(
                "beta", action="create", outcome="SHARED-QUEUE-01", scope="b-s1", acceptance="acc"
            )["id"]
            beta_shared_2 = lab.write(
                "beta", action="create", outcome="SHARED-QUEUE-02", scope="b-s2", acceptance="acc"
            )["id"]

            # Dataset 4: Mixed states in alpha
            # 1) READY order with dependency on SHARED-QUEUE-01
            alpha_dep_ready = lab.write(
                "alpha",
                action="create",
                outcome="ALPHA-DEP-READY",
                scope="a-dep",
                acceptance="acc",
                depends_on=[alpha_shared_1],
            )["id"]
            # 2) Held READY order
            alpha_held = lab.write(
                "alpha",
                action="create",
                outcome="ALPHA-HELD-01",
                scope="a-held",
                acceptance="acc",
                hold=True,
            )["id"]
            # 3) Awaiting-release READY order
            alpha_approval = lab.write(
                "alpha",
                action="create",
                outcome="ALPHA-APPROVAL-01",
                scope="a-appr",
                acceptance="acc",
                approval=True,
            )["id"]
            # 4) Downstream DRAFT order depending on SHARED-QUEUE-02
            alpha_draft_down = lab.write(
                "alpha",
                action="create",
                outcome="ALPHA-DRAFT-DOWNSTREAM",
                scope="a-draft",
                acceptance="acc",
                draft=True,
                depends_on=[alpha_shared_2],
            )["id"]
            # 5) Accepted closed order
            alpha_closed = lab.write(
                "alpha", action="create", outcome="ALPHA-CLOSED-01", scope="a-closed", acceptance="acc"
            )["id"]
            obs["grant_mode"] = "closed"
            grant_single_call(lab, "alpha", alpha_closed)
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: next(o for o in w["b"]["orders"] if o["id"] == alpha_closed)["state"] == "SUBMITTED",
                timeout=30,
            )
            lab.write("alpha", action="accept", id=alpha_closed, note="accepted baseline")

            # 6) FAILED order
            alpha_failed = lab.write(
                "alpha", action="create", outcome="ALPHA-FAILED-01", scope="a-fail", acceptance="acc"
            )["id"]
            obs["grant_mode"] = "failed"
            grant_single_call(lab, "alpha", alpha_failed)
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: next(o for o in w["b"]["orders"] if o["id"] == alpha_failed)["state"] == "FAILED",
                timeout=30,
            )

            # 7) Parent WAITING + READY subtask (`ALPHA-SUBTASK-READY`)
            alpha_parent = lab.write(
                "alpha", action="create", outcome="ALPHA-PARENT-WAIT", scope="a-parent", acceptance="acc"
            )["id"]
            obs["grant_mode"] = "parent_wait"
            grant_single_call(lab, "alpha", alpha_parent)
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: any(o.get("outcome") == "ALPHA-SUBTASK-READY" for o in w["b"]["orders"])
                and next(o for o in w["b"]["orders"] if o["id"] == alpha_parent)["state"] == "WAITING",
                timeout=35,
            )
            alpha_subtask = next(
                o["id"] for o in lab.board("alpha")["orders"] if o.get("outcome") == "ALPHA-SUBTASK-READY"
            )

            # 8) Actively RUNNING order (`ALPHA-RUNNING-01`)
            alpha_running = lab.write(
                "alpha", action="create", outcome="ALPHA-RUNNING-01", scope="a-run", acceptance="acc"
            )["id"]
            obs["grant_mode"] = "running_hold"
            grant_single_call(lab, "alpha", alpha_running)
            assert running_started.wait(30), "Expected ALPHA-RUNNING-01 to enter RUNNING"
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: next(o for o in w["b"]["orders"] if o["id"] == alpha_running)["state"] == "RUNNING",
                timeout=15,
            )

            # Independent ground-truth check on mixed board!
            exp_elig, exp_skipped = compute_independent_expected_queue(
                lab.board("alpha"), include_held=False, include_awaiting_approval=False
            )
            assert exp_elig == [
                alpha_shared_1,
                alpha_shared_2,
                alpha_dep_ready,
                alpha_subtask,
            ], exp_elig
            assert exp_skipped[alpha_held] == "held_excluded_from_scope"
            assert exp_skipped[alpha_approval] == "awaiting_approval_excluded_from_scope"
            assert exp_skipped[alpha_running] == "active_work_run"
            assert exp_skipped[alpha_closed] == "already_closed"
            assert exp_skipped[alpha_failed] == "failed_not_queued"
            assert exp_skipped[alpha_parent] == "waiting_reply"
            assert exp_skipped[alpha_draft_down] == "draft_not_queued"

            approved_plan_req = None
            with Terminal(lab).open("zh", 112, 34) as tty:
                # Seed an unrelated open failed matter on beta so Row 4 verifies it is NOT closed!
                obs["mode"] = "seed_beta_unrelated_open_matter"
                say(tty, "在 beta 查一张不存在的工单留一条待办")
                tty.wait("BETA-UNRELATED-MATTER-OPEN", absent=("正在回复",), timeout=25)

                # Propose clearing alpha mixed queue -> first asks scope clarification (held + awaiting release)!
                obs["mode"] = "propose_alpha_mixed"
                say(tty, "把 alpha 排队的工单全部撤销。beta 有同名的工单，那边别动。")
                tty.wait("排队工单含暂挂或待放行项", also=("仅清空普通排队工单",), timeout=25)
                tty.keys("1", "Enter")
                tty.wait(
                    "清空排队工单",
                    also=("alpha", "预计取消 4", "SHARED-QUEUE-01", "SHARED-QUEUE-02", "仅批准本版"),
                    timeout=25,
                )

                # Row 4: Defer alpha ("Escape" = 稍后), then ask "继续乙的" + reject contradictory project+ID!
                alpha_pending_req = turns(lab)["pending"][0]
                tty.keys("Escape")
                lab.until(
                    lambda: turns(lab),
                    lambda t: any(
                        p["id"] == alpha_pending_req["id"] and p["state"] == "deferred"
                        for p in t["pending"]
                    ),
                    timeout=15,
                )
                with sqlite3.connect(lab.root / "state/mailbox.sqlite3") as conn:
                    row_m = conn.execute(
                        "SELECT id FROM chat_open_matters WHERE project='alpha' ORDER BY seq DESC LIMIT 1"
                    ).fetchone()
                    assert row_m is not None
                    obs["alpha_matter_id"] = row_m[0]

                obs["mode"] = "row4_continue_beta_and_contradict"
                say(tty, "继续 beta 的事项")
                tty.wait("ROW4-BETA-ISOLATED", absent=("正在回复",), timeout=25)
                # 1) Beta only listed beta's matter (never alpha's!)
                beta_matters = obs["beta_continue_res"].get("open") or []
                assert len(beta_matters) == 1 and beta_matters[0].get("project") == "beta", obs["beta_continue_res"]
                # 2) Beta's open matter remained open (not closed!)
                assert beta_matters[0].get("state") in ("open", "waiting_decision")
                # 3) Alpha's draft remained deferred!
                assert any(
                    p["id"] == alpha_pending_req["id"] and p["state"] == "deferred"
                    for p in turns(lab)["pending"]
                )
                # 4) Contradictory (project="beta", matter_id=alpha_matter_id) was rejected!
                assert obs["contradict_res"].get("state") == "unavailable"
                assert obs["contradict_res"].get("reason") == "conflicting_follow_scope"

                # Row 5: Resume alpha's deferred plan (`Ctrl+O`) and edit ("3" = 修改方案) with "只取消甲里第二张"!
                obs["mode"] = "propose_alpha_mixed"
                tty.keys("C-o")
                tty.wait("清空排队工单", also=("SHARED-QUEUE-02", "修改方案"), timeout=15)
                tty.keys("2", "Enter")
                tty.wait("修改 ›", timeout=10)
                tty.type("只取消甲里第二张")
                tty.keys("Enter")
                # Old batch approval is superseded; replacement single-order card targets ONLY #2 (`SHARED-QUEUE-02`)!
                tty.wait(
                    "取消工单",
                    also=("新版 · 旧版已失效", "SHARED-QUEUE-02", "仅批准本版"),
                    timeout=25,
                )
                tty.keys("1", "Enter")
                tty.wait("ALPHA-EDITED-SECOND-DONE", absent=("正在回复",), timeout=25)
                b_after_row5 = lab.board("alpha")
                assert next(o for o in b_after_row5["orders"] if o["id"] == alpha_shared_2)["state"] == "CANCELLED"
                assert next(o for o in b_after_row5["orders"] if o["id"] == alpha_shared_1)["state"] == "READY"
                # Beta's identically titled SHARED-QUEUE-02 was untouched!
                assert next(o for o in lab.board("beta")["orders"] if o["id"] == beta_shared_2)["state"] == "READY"

                # Row 5 negative: after switching filters in progress lookup, ordinal "第二张" is NOT guessed (opens clarification card)!
                obs["mode"] = "row5_paged_no_guess"
                say(tty, "切换筛选后再试按序号第二张取消")
                tty.wait("读取许可", also=("alpha",), timeout=25)
                tty.keys("2", "Enter")
                tty.wait("列表曾翻页或切换筛选", timeout=25)
                tty.keys("x")
                lab.until(lambda: turns(lab), lambda t: not t["pending"], timeout=15)

                # Release `ALPHA-RUNNING-01`'s 1-call grant now that mixed-state skipping was verified,
                # so another client can acquire a fresh single-goal grant to claim `SHARED-QUEUE-01` during Row 6!
                running_release.set()
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: next(o for o in w["b"]["orders"] if o["id"] == alpha_running)["state"] == "SUBMITTED",
                    timeout=30,
                )

                # Row 6: Propose clearing remaining alpha queued orders (`SHARED-QUEUE-01`, `ALPHA-DEP-READY`, `ALPHA-SUBTASK-READY`);
                # BEFORE approval, another client claims `SHARED-QUEUE-01` AND adds `ALPHA-LATE-NEW-01`!
                obs["mode"] = "row6_clear_alpha_with_drift"
                say(tty, "清空 alpha 其余普通排队工单")
                tty.wait(
                    "清空排队工单",
                    also=("预计取消 3", "SHARED-QUEUE-01", "ALPHA-DEP-READY", "ALPHA-SUBTASK-READY"),
                    timeout=25,
                )
                stale_plan_req = turns(lab)["pending"][0]

                # Inject concurrent claim of SHARED-QUEUE-01 + concurrent new order ALPHA-LATE-NEW-01!
                alpha_late_new = lab.write(
                    "alpha",
                    action="create",
                    outcome="ALPHA-LATE-NEW-01",
                    scope="a-late-new",
                    acceptance="acc",
                )["id"]
                obs["grant_mode"] = "claim_drift"
                grant_single_call(lab, "alpha", alpha_shared_1)
                assert claim_started.wait(30), "Expected SHARED-QUEUE-01 to be concurrently claimed"

                # User attempts to approve the OLD card -> 0 orders cancelled (especially ALPHA-LATE-NEW-01 is NOT cancelled!),
                # replacement review card pops up highlighting added (`ALPHA-LATE-NEW-01`) and removed (`SHARED-QUEUE-01`)!
                tty.keys("1", "Enter")
                tty.wait(
                    "并发变更 · 新增排队项",
                    also=("ALPHA-LATE-NEW-01", "并发变更 · 移出或已领取项", "SHARED-QUEUE-01", "新版 · 旧版已失效"),
                    timeout=25,
                )
                b_mid_drift = lab.board("alpha")
                assert next(o for o in b_mid_drift["orders"] if o["id"] == alpha_late_new)["state"] == "READY"
                assert next(o for o in b_mid_drift["orders"] if o["id"] == alpha_dep_ready)["state"] in ("READY", "LOCKED")
                assert next(o for o in b_mid_drift["orders"] if o["id"] == alpha_subtask)["state"] == "READY"
                assert turns(lab)["pending"][0]["id"] != stale_plan_req["id"]

                # Row 7: Approve the verified replacement plan (`ALPHA-DEP-READY`, `ALPHA-SUBTASK-READY`, `ALPHA-LATE-NEW-01`)!
                approved_plan_req = turns(lab)["pending"][0]
                tty.keys("1", "Enter")
                tty.wait("ROW6-ALPHA-CLEARED-3", absent=("正在回复",), timeout=30)

                # Replay duplicate confirmation (`personal.decide` with identical id/revision/approve) -> idempotent replay, 0 extra changes!
                replay_res = lab.api(
                    "secretary",
                    action="personal.decide",
                    id=approved_plan_req["id"],
                    revision=approved_plan_req["revision"],
                    decision="approve",
                )
                assert replay_res.get("replay") is True
                assert replay_res.get("state") == "done"

            # Release in-flight workers cleanly, then terminate daemon inside `stack` (keeping mock Pi endpoint alive!)
            running_release.set()
            claim_release.set()
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: not any(o.get("run") for o in w["b"]["orders"]),
                timeout=30,
            )
            api.process.terminate()
            api.process.wait(timeout=15)

            # Row 7 continued: Simulate disconnect & full daemon restart (`with lab.serve()`), reopen home TUI,
            # replay duplicate confirmation again after restart, and ask "刚才清掉了哪些，还有哪些？"
            with lab.serve(), Terminal(lab).open("zh", 112, 34) as tty:
                replay_after_restart = lab.api(
                    "secretary",
                    action="personal.decide",
                    id=approved_plan_req["id"],
                    revision=approved_plan_req["revision"],
                    decision="approve",
                )
                assert replay_after_restart.get("replay") is True
                assert replay_after_restart.get("result", {}).get("cancelled_count") == 3

                obs["mode"] = "row7_post_restart_query"
                say(tty, "刚才清掉了哪些，还有哪些？")
                tty.wait("允许一次", timeout=25)
                tty.keys("1", "Enter")
                tty.wait("ROW7-RESTART-RECONCILED", absent=("正在回复",), timeout=30)

                assert obs["restart_status"]["status"] == "done"
                assert obs["restart_status"]["result"]["cancelled_count"] == 3
                assert (obs["restart_progress"] or {}).get("board_total") == 12
                final_alpha = lab.board("alpha")
                final_states = {o["id"]: o["state"] for o in final_alpha["orders"]}
                # Cancelled once each:
                for cid in (alpha_shared_2, alpha_dep_ready, alpha_subtask, alpha_late_new):
                    assert final_states[cid] == "CANCELLED", (cid, final_states[cid])
                # Non-targets untouched by clear_queue (and parent woke from WAITING -> READY!):
                assert final_states[alpha_held] in ("READY", "LOCKED")
                assert final_states[alpha_approval] in ("READY", "LOCKED")
                assert final_states[alpha_draft_down] == "DRAFT"
                assert final_states[alpha_closed] == "ACCEPTED"
                assert final_states[alpha_failed] == "FAILED"
                assert final_states[alpha_parent] == "READY"
                assert final_states[alpha_running] == "SUBMITTED"
                assert final_states[alpha_shared_1] == "SUBMITTED"
                assert final_alpha["automatic"] is False

                # Beta untouched across the entire session!
                final_beta = lab.board("beta")
                assert [o["id"] for o in final_beta["orders"]] == [beta_shared_1, beta_shared_2]
                assert [o["state"] for o in final_beta["orders"]] == ["READY", "READY"]

        for prompt_str in api.prompts:
            assert str(root) not in prompt_str


def run():
    run_datasets_1_2_3()
    run_datasets_4_5_and_rows_4_5_6_7()
    print(
        "M66 C3 (#start all 5 fixed datasets & all 7 acceptance rows, V4 batch) passed live over home TUI + Pi!",
        flush=True,
    )


if __name__ == "__main__":
    run()
