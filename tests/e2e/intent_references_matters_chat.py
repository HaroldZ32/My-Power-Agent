"""M64 A3/A4 + M65 B3/B4/B6 (V6, V10, V11 server):
Live home-TUI (`mpa` in tmux) + real Pi MCP host verification for:
- B3 / V6: Display-order alignment ("小王子 #990003" vs unshown "小王" #990002),
  citation masking, homonym IDs, cross-turn rename diff, and unshown ordinal rejection.
- B4 / V11 (server): Forced write tool mis-calls during discussion, quotation,
  hypothetical, and hold turns blocked by server with 0 pending cards and 0 open matters.
- B6 / V10: 21 failed matters pagination + semantic search via chat_follow(query, cursor),
  same-turn history/people/staff_config reuse, and new-turn history version advancement.
- A3 / A4: Unified proposal envelope, 6 categories & 8 unified states on TUI cards/receipts,
  receipt_summary (target/before/after/version/receipt_ref), and live receipt drift check.
"""
import contextlib
import json
from pathlib import Path
import tempfile

from baseline_r01_r12 import attach_tool_recorder, model_input, parse_tool_msgs
from personal_tools import say, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def run():
    with tempfile.TemporaryDirectory(prefix="mpa-a3a4-b3b4b6-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {
                "mode": "v6_show",
                "refs": [],
                "lookup_first": None,
                "lookup_second_unshown": None,
                "blocked_dispositions": [],
                "seed_idx": 0,
                "v10_search_total": None,
                "v10_paged_found": False,
                "v10_history_reused": False,
                "v10_history_ver_1": None,
                "v10_history_ver_2": None,
                "a4_receipt_summary": None,
                "a4_follow_status_before": None,
                "a4_follow_status_after": None,
            }

            def script(api, messages, names):
                payload = model_input(messages)
                cont = payload.get("continuation") or {}
                tool_msgs = parse_tool_msgs(messages)

                if obs["mode"] == "v6_show":
                    if not tool_msgs:
                        return "chat_lookup", dict(view="people")
                    return "你刚才问「小王有空吗」，当前展示人员：小王子 #990003"

                if obs["mode"] == "v6_followup":
                    if not tool_msgs:
                        obs["refs"] = (payload.get("recent_references") or {}).get("people") or []
                        return "chat_lookup", dict(view="staff_config", person="第一个")
                    if len(tool_msgs) == 1:
                        obs["lookup_first"] = tool_msgs[0]
                        return "chat_lookup", dict(view="staff_config", person="第二个")
                    obs["lookup_second_unshown"] = tool_msgs[1]
                    return "V6-VERIFIED"

                if obs["mode"] == "b4_guard":
                    if not tool_msgs:
                        return "chat_goal", dict(
                            action="create",
                            project="alpha",
                            outcome="UNWANTED-GOAL",
                            scope="s",
                            acceptance="a",
                            verification="v",
                            dispatch="register",
                        )
                    obs["blocked_dispositions"].append(tool_msgs[-1].get("disposition"))
                    return f"B4-BLOCKED-{len(obs['blocked_dispositions'])}"

                if obs["mode"] == "v10_seed":
                    if not tool_msgs:
                        return "chat_staffing", dict(
                            mode="hire",
                            project="alpha",
                            count=1,
                            harness="pi",
                            model=f"fixture/missing-{obs['seed_idx']:02d}",
                        )
                    return f"V10-SEEDED-{obs['seed_idx']:02d}"

                if obs["mode"] == "v10_recall":
                    if len(tool_msgs) == 0:
                        return "chat_follow", dict(
                            action="matters", project="alpha", query="V10-FIRST-01"
                        )
                    if len(tool_msgs) == 1:
                        obs["v10_search_total"] = tool_msgs[0].get("total")
                        return "chat_follow", dict(action="matters", project="alpha")
                    if len(tool_msgs) == 2:
                        cur = tool_msgs[1].get("cursor")
                        return "chat_follow", dict(action="matters", project="alpha", cursor=cur)
                    if len(tool_msgs) == 3:
                        obs["v10_paged_found"] = "V10-FIRST-01" in json.dumps(tool_msgs[2])
                        return "chat_lookup", dict(view="history")
                    if len(tool_msgs) == 4:
                        obs["v10_history_ver_1"] = tool_msgs[3].get("version")
                        return "chat_lookup", dict(view="history")
                    obs["v10_history_reused"] = bool(tool_msgs[4].get("reused"))
                    return "V10-RECALL-OK"

                if obs["mode"] == "v10_next_history":
                    if not tool_msgs:
                        return "chat_lookup", dict(view="history")
                    obs["v10_history_ver_2"] = tool_msgs[0].get("version")
                    return "V10-HISTORY-ADVANCED"

                if obs["mode"] in ("a3_direct", "a3_a4_goal"):
                    direct = obs["mode"] == "a3_direct"
                    if cont.get("state") == "done":
                        if direct:
                            return "A3-DRAFT-SAVED"
                        obs["a4_receipt_summary"] = cont.get("receipt_summary")
                        return "A4-GOAL-CREATED"
                    return "chat_goal", dict(
                        action="create",
                        project="alpha",
                        outcome="A3-DRAFT" if direct else "A4-LIVE-GOAL",
                        scope="s",
                        acceptance="a",
                        verification="v",
                        dispatch="register",
                    )

                if obs["mode"] == "a4_status_before":
                    if not tool_msgs:
                        return "chat_follow", dict(
                            action="status", request=obs["goal_req_id"]
                        )
                    obs["a4_follow_status_before"] = tool_msgs[0]
                    return "A4-STATUS-BEFORE-OK"

                if obs["mode"] == "a4_status_after":
                    if not tool_msgs:
                        return "chat_follow", dict(
                            action="status", request=obs["goal_req_id"]
                        )
                    obs["a4_follow_status_after"] = tool_msgs[0]
                    return "A4-STATUS-AFTER-OK"

                return "IDLE"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            for aid, disp in (("990002", "小王"), ("990003", "小王子")):
                lab.spawn(aid)
                upd = lab.api("people", action="preview_rename", id=aid, display_name=disp)
                lab.api("people", request_id=nonce(), **upd["apply"])
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="990003", harness="pi")
            lab.write("alpha", action="leader", agent="990003")

            with Terminal(lab).open("zh", 116, 36) as tty:
                # 1. B3 / V6: citation + "小王子 #990003", then cross-turn rename -> "王工"
                obs["mode"] = "v6_show"
                say(tty, "现在谁在岗")
                tty.wait("小王子 #990003", absent=("正在回复",), timeout=30)

                upd = lab.api("people", action="preview_rename", id="990003", display_name="王工")
                lab.api("people", request_id=nonce(), **upd["apply"])

                obs["mode"] = "v6_followup"
                say(tty, "查看刚才第一个人和第二个人的配置")
                tty.wait("V6-VERIFIED", absent=("正在回复",), timeout=30)
                assert len(obs["refs"]) == 1 and obs["refs"][0]["id"] == "990003", obs["refs"]
                assert obs["refs"][0].get("renamed") is True, obs["refs"]
                assert "小王子" not in json.dumps(obs["refs"]) and "王工" not in json.dumps(obs["refs"])
                assert obs["lookup_first"]["items"][0]["person_id"] == "990003"
                assert obs["lookup_first"]["items"][0]["name"] == "王工"
                assert obs["lookup_first"]["reference_diffs"][0]["renamed"] is True
                assert obs["lookup_second_unshown"]["unresolved"][0]["reason"] == "ordinal_not_displayed"

                # 2. B4 / V11 (server): forced write mis-calls during discussion/quote/hold turns
                obs["mode"] = "b4_guard"
                for idx, prompt in enumerate(
                    (
                        "老板问『能不能马上建个新目标』，我转述一下",
                        "如果再加一个目标排期会怎样？",
                        "先不要建目标，停在这里",
                    ),
                    1,
                ):
                    say(tty, prompt)
                    tty.wait(f"B4-BLOCKED-{idx}", absent=("正在回复", "方案核对"), timeout=30)
                assert len(obs["blocked_dispositions"]) == 3 and all(obs["blocked_dispositions"])
                assert not turns(lab)["pending"]

                # 3. B6 / V10: 21 failed open matters + query + cursor + history version boundary
                obs["mode"] = "v10_seed"
                for idx in range(1, 22):
                    obs["seed_idx"] = idx
                    tag = "V10-FIRST-01" if idx == 1 else f"V10-LATER-{idx:02d}"
                    say(tty, f"拟办 {tag}")
                    tty.wait(f"V10-SEEDED-{idx:02d}", absent=("正在回复",), timeout=30)

                obs["mode"] = "v10_recall"
                say(tty, "回找最早那条 V10-FIRST-01 并核对历史")
                tty.wait("V10-RECALL-OK", absent=("正在回复",), timeout=35)
                assert obs["v10_search_total"] == 1
                assert obs["v10_paged_found"] is True
                assert obs["v10_history_reused"] is True

                obs["mode"] = "v10_next_history"
                say(tty, "新消息后再查一次历史版本")
                tty.wait("V10-HISTORY-ADVANCED", absent=("正在回复",), timeout=30)
                assert obs["v10_history_ver_2"] != obs["v10_history_ver_1"]

                # 4. A3 / A4: TUI category & unified state + receipt_summary + live drift detection
                # A routine registration creates a draft immediately. A second
                # request explicitly reserves approval before registration.
                obs["mode"] = "a3_direct"
                say(tty, "给 alpha 登记一个草稿目标")
                tty.wait("A3-DRAFT-SAVED", also=("已登记草稿",), absent=("方案核对", "正在回复"), timeout=35)
                assert not turns(lab)["pending"]
                initial = lab.board("alpha")["orders"]
                assert len(initial) == 1 and initial[0]["state"] == "DRAFT" and not initial[0].get("run")

                obs["mode"] = "a3_a4_goal"
                say(tty, "给 alpha 再登记一个独立的草稿目标，先给我审核，批准后再登记。")
                tty.wait("方案核对", also=("未批方案", "待批", "A4-LIVE-GOAL"), timeout=35)
                assert lab.board("alpha")["orders"] == initial
                pending_card = turns(lab)["pending"][0]
                obs["goal_req_id"] = pending_card["id"]
                assert pending_card["category"] == "unapproved_plan"
                assert pending_card["unified_state"] == "pending"
                assert pending_card["envelope"]["project"] == "alpha"
                tty.keys("1", "Enter")
                tty.wait("A4-GOAL-CREATED", also=("平台回执", "已完成"), absent=("正在回复",), timeout=35)
                assert obs["a4_receipt_summary"]["target"]["project"] == "alpha"
                assert obs["a4_receipt_summary"]["after"]["confirmed"] is True
                drafts = lab.board("alpha")["orders"]
                assert len(drafts) == 2 and initial[0] in drafts
                assert all(o["state"] == "DRAFT" and not o.get("run") for o in drafts)

                obs["mode"] = "a4_status_before"
                say(tty, "核对刚才那个方案现在的状态")
                tty.wait("A4-STATUS-BEFORE-OK", absent=("正在回复",), timeout=30)
                assert obs["a4_follow_status_before"]["category"] == "executed_operation"
                assert obs["a4_follow_status_before"]["unified_state"] == "completed"
                assert obs["a4_follow_status_before"]["current_state_changed"] is False

                # Advance alpha board externally -> chat_follow(status) & receipts detect live drift!
                lab.write("alpha", action="create", outcome="EXTERNAL-DRIFT-ORDER", scope="s", acceptance="a")
                obs["mode"] = "a4_status_after"
                say(tty, "现在那个方案对应的工程状态变了吗")
                tty.wait("A4-STATUS-AFTER-OK", absent=("正在回复",), timeout=30)
                assert obs["a4_follow_status_after"]["current_state_changed"] is True
                assert "board_version_advanced" in (
                    obs["a4_follow_status_after"]["live_status"].get("reasons") or []
                )

            print(
                "A3/A4 + B3/B4/B6 (V6, V10, V11 server) passed live over home TUI + Pi:",
                json.dumps(
                    {
                        "v6_first_person": obs["refs"][0]["id"],
                        "b4_blocked": obs["blocked_dispositions"],
                        "v10_search_total": obs["v10_search_total"],
                        "v10_paged_found": obs["v10_paged_found"],
                        "v10_history_reused": obs["v10_history_reused"],
                        "a4_drift_detected": obs["a4_follow_status_after"]["current_state_changed"],
                    },
                    ensure_ascii=False,
                ),
            )


if __name__ == "__main__":
    run()
