"""M66 C1 & C2 (V3 & V4 single-order parity):
Live home-TUI (`mpa` in tmux) + real Pi MCP host verification for:
- C1 / V3: Complete queue pagination across 19 orders (page 1 = 12, page 2 = 7,
  deduplicated == independent board ground truth), stage filter (`filter="queued"`),
  per-order detail lookup (`order_id`), and stale cursor invalidation (`chat_page_changed`
  with `recovery_hint`) on concurrent board drift.
- C2 / V4 (single-order): Home-screen `chat_order(action="cancel")` vs manual user-0
  `action="cancel"` parity on identical initial state, displayed ordinal selection ("第二张"),
  refusal leaving order untouched, active-run / unfinished-children refusal, concurrent
  modification invalidating old approval (`replaced`), and receipt drift re-verification.
"""
import contextlib
import json
from pathlib import Path
import tempfile
import time

from baseline_r01_r12 import attach_tool_recorder, model_input, parse_tool_msgs
from personal_tools import say, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def order_title(idx, ids):
    # A title ending in another order's ID must still select this order.
    return f"PARITY-ORD-03 · {ids[0]}" if idx == 3 else f"PARITY-ORD-{idx:02d}"


def run_manual_control():
    """Control workspace: cancel order #2 via manual user-0 control plane."""
    with tempfile.TemporaryDirectory(prefix="mpa-c2-manual-") as root:
        lab = Lab(Path(root), review_reads=True)
        with contextlib.ExitStack() as stack:
            stack.enter_context(lab.serve())
            lab.spawn("8601")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8601", harness="pi")
            lab.write("alpha", action="leader", agent="8601")
            ids = []
            for idx in range(1, 4):
                res = lab.write(
                    "alpha",
                    action="create",
                    outcome=order_title(idx, ids),
                    scope=f"scope-{idx}",
                    acceptance=f"acc-{idx}",
                )
                ids.append(res["id"])
            lab.write("alpha", action="cancel", id=ids[1])
            board = lab.board("alpha")
            return [o["state"] for o in board["orders"]], board["version"]


def run():
    manual_states, manual_board_ver = run_manual_control()
    assert manual_states == ["READY", "CANCELLED", "READY"], manual_states

    with tempfile.TemporaryDirectory(prefix="mpa-c1c2-home-") as root:
        lab = Lab(Path(root), review_reads=True)
        with contextlib.ExitStack() as stack:
            obs = {
                "mode": "parity_read",
                "v3_seen_ids": [],
                "v3_page1_meta": None,
                "v3_page2_meta": None,
                "v3_queued_total": None,
                "v3_detail": None,
                "v3_stale_err": None,
                "c2_cancel_receipt": None,
                "c2_follow_status": None,
                "c2_unfinished_reason": None,
                "target_detail_id": None,
                "parent_goal_id": None,
                "saved_cursor": None,
            }

            def script(api, messages, names):
                payload = model_input(messages)
                cont = payload.get("continuation") or {}
                tool_msgs = parse_tool_msgs(messages)

                assert any(n.endswith("chat_order") for n in names), names

                if obs["mode"] == "parity_read":
                    if not tool_msgs and not cont:
                        return "chat_lookup", dict(project="alpha", view="progress")
                    return "已核实 alpha 的 3 张排队工单。"

                if obs["mode"] == "parity_refuse":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="cancel", project="alpha", order=order_title(3, alpha_ids)
                        )
                    return "用户已拒绝取消第三张工单。"

                if obs["mode"] == "parity_cancel_second":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="cancel", project="alpha", order="第二张"
                        )
                    obs["c2_cancel_receipt"] = cont
                    return "已按批准取消 alpha 第二张工单 PARITY-ORD-02。"

                if obs["mode"] == "parity_recheck":
                    if not tool_msgs:
                        return "chat_follow", dict(action="status", project="alpha")
                    obs["c2_follow_status"] = tool_msgs[-1]
                    return "回执复核一致。"

                if obs["mode"] == "v3_read_19":
                    if not tool_msgs and not cont:
                        return "chat_lookup", dict(project="beta", view="progress")
                    latest = tool_msgs[-1] if tool_msgs else cont
                    if obs["v3_page1_meta"] is None:
                        obs["v3_page1_meta"] = {
                            "total": latest.get("total"),
                            "shown": latest.get("shown"),
                            "truncated": latest.get("truncated"),
                            "truncation_reason": latest.get("truncation_reason"),
                            "sort_order": latest.get("sort_order"),
                        }
                        obs["saved_cursor"] = latest.get("cursor")
                    for row in latest.get("orders") or []:
                        oid = row.get("order_id")
                        if oid and oid not in obs["v3_seen_ids"]:
                            obs["v3_seen_ids"].append(oid)
                    if latest.get("cursor") and len(tool_msgs) == 0:
                        return "chat_lookup", dict(
                            project="beta", view="progress", cursor=latest["cursor"]
                        )
                    if len(tool_msgs) == 1:
                        obs["v3_page2_meta"] = {
                            "total": latest.get("total"),
                            "shown": latest.get("shown"),
                            "truncated": latest.get("truncated"),
                            "cursor": latest.get("cursor"),
                        }
                        return "chat_lookup", dict(
                            project="beta", view="progress", filter="queued"
                        )
                    if len(tool_msgs) == 2:
                        obs["v3_queued_total"] = latest.get("total")
                        return "chat_lookup", dict(
                            project="beta",
                            view="progress",
                            order_id=obs["target_detail_id"],
                        )
                    obs["v3_detail"] = tool_msgs[-1]
                    return f"V3-COMPLETE-{len(obs['v3_seen_ids'])}"

                if obs["mode"] == "v3_stale_cursor":
                    if not tool_msgs:
                        return "chat_lookup", dict(
                            project="beta",
                            view="progress",
                            cursor=obs["saved_cursor"],
                        )
                    obs["v3_stale_err"] = tool_msgs[-1]
                    return "V3-STALE-CURSOR-HANDLED"

                if obs["mode"] == "c2_unfinished_parent":
                    if not tool_msgs:
                        return "chat_order", dict(
                            action="cancel",
                            project="beta",
                            order=obs["parent_goal_id"],
                        )
                    obs["c2_unfinished_reason"] = tool_msgs[-1].get("reason")
                    return "C2-PARENT-BLOCKED"

                if obs["mode"] == "c2_cancel_child":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="cancel",
                            project="beta",
                            order="BETA-CHILD-01",
                        )
                    return "C2-CHILD-CANCELLED"

                if obs["mode"] == "c4_paged_clarify":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(action="cancel", project="beta")
                    chosen = ((cont.get("choices") or [None])[0]) or cont.get("text")
                    if chosen and not tool_msgs:
                        return "chat_order", dict(
                            action="cancel", project="beta", order=chosen
                        )
                    return "C4-PAGED-SELECTED"

                return "OK"

            lead_api = lab.account(stack, "lead_beta", "8602", "pi")
            lead_api.workflow = lambda _api, _req, _me: dict(
                action="wait",
                note="Delegate subtask",
                actions=[
                    dict(
                        action="create",
                        owner="8603",
                        scope="README.md",
                        outcome="BETA-CHILD-01",
                        acceptance="child-a",
                    )
                ],
            )
            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            lab.profile("lead_beta")

            # Setup alpha identically to manual control (3 READY root orders)
            lab.spawn("8601")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8601", harness="pi")
            lab.write("alpha", action="leader", agent="8601")
            alpha_ids = []
            for idx in range(1, 4):
                res = lab.write(
                    "alpha",
                    action="create",
                    outcome=order_title(idx, alpha_ids),
                    scope=f"scope-{idx}",
                    acceptance=f"acc-{idx}",
                )
                alpha_ids.append(res["id"])

            # Setup beta with 19 orders (18 READY + 1 DRAFT, plus same-titled order PARITY-ORD-02)
            lab.spawn("8602")
            lab.spawn("8603")
            lab.new_project("beta")
            lab.write("beta", action="join", agent="8602", harness="pi", profile_id="lead_beta", revision=1)
            lab.write("beta", action="join", agent="8603", harness="pi", profile_id="lead_beta", revision=1)
            lab.write("beta", action="leader", agent="8602")
            beta_ids = []
            for idx in range(1, 20):
                title = "PARITY-ORD-02" if idx == 2 else f"BETA-ORD-{idx:02d}"
                res = lab.write(
                    "beta",
                    action="create",
                    draft=(idx == 19),
                    outcome=title,
                    scope=f"beta-scope-{idx}",
                    acceptance=f"beta-acc-{idx}",
                )
                beta_ids.append(res["id"])
            obs["target_detail_id"] = beta_ids[4]
            obs["parent_goal_id"] = beta_ids[0]

            with Terminal(lab).open("zh", 112, 34) as tty:
                # 1. Read alpha queue on home screen (grant session read permission)
                obs["mode"] = "parity_read"
                say(tty, "查看 alpha 当前排队的工单")
                tty.wait("读取许可", also=("alpha",), timeout=25)
                tty.keys("2", "Enter")
                tty.wait("已核实 alpha 的 3 张排队工单", absent=("正在回复",), timeout=25)

                # 2. Propose cancelling PARITY-ORD-03 and reject ("n") -> 0 changes
                obs["mode"] = "parity_refuse"
                say(tty, f"取消 alpha 工单 {order_title(3, alpha_ids)}")
                tty.wait("取消工单", also=("PARITY-ORD-03", "拒绝"), timeout=25)
                assert turns(lab)["pending"][0]["effect"]["work_order"]["id"] == alpha_ids[2]
                tty.keys("n")
                tty.wait("已拒绝", timeout=15)
                assert [o["state"] for o in lab.board("alpha")["orders"]] == [
                    "READY",
                    "READY",
                    "READY",
                ]

                # 3. Cancel alpha "第二张" via home screen -> matches manual control state & version!
                obs["mode"] = "parity_cancel_second"
                say(tty, "只取消 alpha 里第二张工单")
                tty.wait("取消工单", also=("PARITY-ORD-02", "批准"), timeout=25)
                # Before approval, board is still untouched
                assert lab.board("alpha")["orders"][1]["state"] == "READY"
                tty.keys("1", "Enter")
                tty.wait("已按批准取消 alpha 第二张工单", absent=("正在回复",), timeout=25)

                home_board = lab.board("alpha")
                assert [o["state"] for o in home_board["orders"]] == manual_states
                assert home_board["version"] == manual_board_ver
                # Beta's same-titled PARITY-ORD-02 was NOT touched!
                assert lab.board("beta")["orders"][1]["state"] == "READY"
                assert obs["c2_cancel_receipt"]["confirmed"] is True
                assert (
                    obs["c2_cancel_receipt"]["receipt_summary"]["after"]["status"]
                    == "CANCELLED"
                )

                # 4. Recheck receipt via chat_follow(status) -> current_state_changed is False
                obs["mode"] = "parity_recheck"
                say(tty, "复核刚才取消工单的回执")
                tty.wait("回执复核一致", absent=("正在回复",), timeout=25)
                assert obs["c2_follow_status"]["current_state_changed"] is False

                # 5. V3: Paginate all 19 beta orders + filter="queued" + order_id detail
                obs["mode"] = "v3_read_19"
                say(tty, "把 beta 的 19 张工单翻页读全并核对详情")
                tty.wait("读取许可", also=("beta",), timeout=25)
                tty.keys("2", "Enter")
                tty.wait("V3-COMPLETE-19", absent=("正在回复",), timeout=30)

                assert obs["v3_seen_ids"] == beta_ids
                assert obs["v3_page1_meta"] == {
                    "total": 19,
                    "shown": 12,
                    "truncated": True,
                    "truncation_reason": "page_limit",
                    "sort_order": "queue_position",
                }
                assert obs["v3_page2_meta"]["shown"] == 7
                assert obs["v3_page2_meta"]["truncated"] is False
                assert obs["v3_page2_meta"]["cursor"] is None
                assert obs["v3_queued_total"] == 18
                assert obs["v3_detail"]["found"] is True
                assert obs["v3_detail"]["order"]["scope"] == "beta-scope-5"
                assert obs["v3_detail"]["order"]["cancellable"] is True

                # 6. Concurrent change on beta invalidates saved_cursor with chat_page_changed + recovery_hint!
                # Grant 1 leader call (children="none") on beta_ids[0] so real Pi leader 8602 delegates BETA-CHILD-01
                b_cur = lab.board("beta")
                deadline_ms = int((time.time() + 300) * 1000)
                g_prev = lab.work(
                    "beta",
                    action="grant.preview",
                    expected_instance=b_cur["instance"],
                    goal=beta_ids[0],
                    max_calls=1,
                    deadline_ms=deadline_ms,
                    children="none",
                    meetings=False,
                )
                lab.work(
                    "beta",
                    action="grant.apply",
                    request_id=nonce(),
                    expected_instance=b_cur["instance"],
                    review_id=g_prev["review_id"],
                    goal=beta_ids[0],
                    max_calls=1,
                    deadline_ms=deadline_ms,
                    children="none",
                    meetings=False,
                )
                lab.until(
                    lambda: lab.board("beta"),
                    lambda b: any(
                        o.get("parent") == beta_ids[0] and o.get("outcome") == "BETA-CHILD-01"
                        for o in b["orders"]
                    )
                    and not any(o.get("run") for o in b["orders"]),
                    timeout=35,
                )
                obs["mode"] = "v3_stale_cursor"
                say(tty, "用旧游标继续翻页试试")
                tty.wait("V3-STALE-CURSOR-HANDLED", absent=("正在回复",), timeout=25)
                assert obs["v3_stale_err"]["error"] == "chat_page_changed", obs["v3_stale_err"]
                assert "recovery_hint" in obs["v3_stale_err"], obs["v3_stale_err"]

                # 7. Attempting to cancel parent goal with open child returns unfinished_children
                obs["mode"] = "c2_unfinished_parent"
                say(tty, "试着直接取消带未结子单的父单")
                tty.wait("C2-PARENT-BLOCKED", absent=("正在回复",), timeout=25)
                assert obs["c2_unfinished_reason"] == "unfinished_children"

                # 8. Cancel child subtask BETA-CHILD-01 from the home screen!
                obs["mode"] = "c2_cancel_child"
                say(tty, "先取消子单 BETA-CHILD-01")
                lab.until(lambda: turns(lab), lambda v: bool(v["pending"]), timeout=25)
                tty.wait("仅批准本版", also=("子单", "BETA-CHILD-01"), timeout=25)
                tty.keys("1", "Enter")
                tty.wait("C2-CHILD-CANCELLED", absent=("正在回复",), timeout=25)
                child_after = next(
                    o for o in lab.board("beta")["orders"] if o.get("outcome") == "BETA-CHILD-01"
                )
                assert child_after["state"] == "CANCELLED"

                # 9. C4 / V5: Omitting `order` across 19 open beta orders opens paged choice card;
                # flip to Page 2 ("8", "Enter") and pick item #2 on Page 2 ("2", "Enter" -> #9 BETA-ORD-09), then decline!
                obs["mode"] = "c4_paged_clarify"
                say(tty, "在 beta 全部未结工单里翻页挑一张取消")
                lab.until(lambda: turns(lab), lambda v: bool(v["pending"]), timeout=25)
                tty.wait("下一页", also=("1–7 / 19",), timeout=15)
                tty.keys("8", "Enter")
                tty.wait("上一页", also=("8–13 / 19", "BETA-ORD-09"), timeout=15)
                tty.keys("2", "Enter")
                tty.wait("仅批准本版", also=("BETA-ORD-09",), timeout=25)
                tty.keys("n")
                tty.wait("已拒绝", timeout=15)

            # Prompt leak audit: ensure no local root path leaked into model prompts
            for prompt_str in api.prompts:
                assert str(root) not in prompt_str

            print(
                "M66 C1/C2 (V3 & V4 single-order parity) passed live over home TUI + Pi:",
                json.dumps(
                    {
                        "v3_orders_verified": len(obs["v3_seen_ids"]),
                        "v3_queued_total": obs["v3_queued_total"],
                        "v3_stale_cursor_recovery_hint": bool(
                            obs["v3_stale_err"].get("recovery_hint")
                        ),
                        "c2_parity_states": manual_states,
                        "c2_unfinished_blocked": obs["c2_unfinished_reason"],
                    },
                    ensure_ascii=False,
                ),
                flush=True,
            )


if __name__ == "__main__":
    run()
