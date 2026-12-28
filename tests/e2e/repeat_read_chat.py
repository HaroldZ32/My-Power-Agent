"""M65 B5 / V1: Same-continuation repeat-read reuse, reference-only response,
scope/page/revoke/turn invalidation, cancel non-restart, and runaway loop stop.

Exercises the real default `mpa` home screen (tmux TUI) + real Pi MCP host.
"""
import contextlib
import json
from pathlib import Path
import sqlite3
import tempfile
import time

from baseline_r01_r12 import attach_tool_recorder, model_input, parse_tool_msgs
from personal_tools import say, setup, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def run():
    with tempfile.TemporaryDirectory(prefix="mpa-b5-v1-") as root:
        lab = Lab(Path(root), review_reads=True)
        with contextlib.ExitStack() as stack:
            state = {"mode": "five_x", "calls": 0, "reused_payloads": [], "cursor": None}

            def script(api, messages, names):
                payload = model_input(messages)
                cont = payload.get("continuation") or {}
                tool_msgs = parse_tool_msgs(messages)

                if state["mode"] == "five_x":
                    if tool_msgs:
                        state["reused_payloads"].append(tool_msgs[-1])
                    if state["calls"] < 5:
                        state["calls"] += 1
                        return "chat_lookup", dict(project="alpha", view="progress")
                    assert cont.get("state") == "verified"
                    assert "ALPHA-QUEUE-1" in json.dumps(cont)
                    return "V1-5X-DONE"

                if state["mode"] == "page_and_project":
                    if not cont and not tool_msgs:
                        return "chat_lookup", dict(project="alpha", view="decisions")
                    if cont and not tool_msgs:
                        if state["cursor"] is None:
                            state["cursor"] = cont.get("cursor")
                            return "chat_lookup", dict(
                                project="alpha", view="decisions", cursor=state["cursor"]
                            )
                        return "chat_lookup", dict(project="beta", view="progress")
                    return "V1-PAGE-PROJECT-DONE"

                if state["mode"] == "new_turn_and_cancel":
                    return "chat_lookup", dict(project="alpha", view="progress")

                if state["mode"] == "runaway":
                    # Infinite identical loop: the host gets a reminder, then a correction and a bounded stop.
                    return "chat_lookup", dict(project="alpha", view="progress")

                return "IDLE"

            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            for p, ag, title in (
                ("alpha", "8111", "ALPHA-QUEUE-1"),
                ("beta", "8112", "BETA-QUEUE-1"),
            ):
                lab.spawn(ag)
                lab.new_project(p)
                lab.write(p, action="join", agent=ag, harness="pi")
                lab.write(p, action="leader", agent=ag)
                lab.write(p, action="create", outcome=title, scope="s", acceptance="a")

            # Seed 15 human_questions on alpha so `decisions` spans 2 pages (limit 12).
            db_path = lab.root / "state/mailbox.sqlite3"
            with sqlite3.connect(db_path) as conn:
                for idx in range(15):
                    conn.execute(
                        "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms) "
                        "VALUES(?,'alpha','8111','decision',?,?)",
                        (f"v1-hq-{idx:02d}", f"Alpha decision {idx:02d}", idx + 1),
                    )
                conn.commit()

            metrics = {}
            with Terminal(lab).open("zh", 112, 34) as tty:
                # 1. Fixed same-args same-page progress lookup 5x under single-use "Allow once" ("1"):
                # At most 1 popup, 2 host starts, 5 tool calls, 6 model requests, zero restricted body replay!
                posts_before = api.posts
                state["mode"] = "five_x"
                state["calls"] = 0
                state["reused_payloads"] = []
                say(tty, "甲现在谁在排队？")
                tty.wait("读取许可", also=("alpha", "允许一次"), timeout=25)
                tty.keys("1", "Enter")
                tty.wait("V1-5X-DONE", absent=("正在回复", "读取许可"), timeout=35)
                t1 = turns(lab)["items"][-1]
                t1_unique_calls = {c["call_id"] for c in t1["calls"]}
                assert t1["status"] == "done", t1
                assert t1["starts"] == 2, t1
                assert len(t1_unique_calls) == 5, t1["calls"]
                assert len(state["reused_payloads"]) == 4, state["reused_payloads"]
                for idx, rp in enumerate(state["reused_payloads"], start=1):
                    assert rp.get("reused") is True, rp
                    assert rp.get("no_new_information") is True, rp
                    assert rp.get("repeat_count") == idx, rp
                    assert "lines" not in rp and "ALPHA-QUEUE-1" not in json.dumps(rp), rp
                metrics["five_x_once"] = dict(
                    model_requests=api.posts - posts_before,
                    host_starts=t1["starts"],
                    tool_calls=len(t1_unique_calls),
                    popups=1,
                )

                # 2. Change page (`cursor`) and change project (`beta`):
                # Under single-use "once", page 1 -> page 2 prompts again (no silent upgrade to session);
                # granting session ("2") on alpha decisions still prompts when switching to beta!
                posts_before = api.posts
                state["mode"] = "page_and_project"
                state["cursor"] = None
                prev_items = len(turns(lab)["items"])
                say(tty, "查一下甲的待决第一页、第二页以及乙的进度")
                # Popup 1: alpha decisions page 1 -> grant "once" ("1")
                tty.wait("读取许可", also=("alpha", "待决事项"), timeout=25)
                p1_id = turns(lab)["pending"][0]["id"]
                tty.keys("1", "Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda v: not any(r["id"] == p1_id for r in v["pending"]),
                    timeout=15,
                )
                # Popup 2: alpha decisions page 2 (changed page!) -> grant "session" ("2")
                lab.until(
                    lambda: turns(lab),
                    lambda v: bool(v["pending"]) and v["pending"][0]["id"] != p1_id,
                    timeout=25,
                )
                tty.wait("读取许可", also=("alpha", "待决事项"), timeout=15)
                p2_id = turns(lab)["pending"][0]["id"]
                tty.keys("2", "Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda v: not any(r["id"] == p2_id for r in v["pending"]),
                    timeout=15,
                )
                # Popup 3: beta progress (other project has no extra permission!) -> grant "once" ("1")
                lab.until(
                    lambda: turns(lab),
                    lambda v: bool(v["pending"]) and v["pending"][0]["id"] not in (p1_id, p2_id),
                    timeout=25,
                )
                tty.wait("读取许可", also=("beta", "项目进度"), timeout=15)
                tty.keys("1", "Enter")
                tty.wait("V1-PAGE-PROJECT-DONE", absent=("正在回复",), timeout=35)
                t2 = turns(lab)["items"][-1]
                assert len(turns(lab)["items"]) == prev_items + 1
                assert t2["status"] == "done", t2
                metrics["page_and_project"] = dict(
                    model_requests=api.posts - posts_before,
                    host_starts=t2["starts"],
                    tool_calls=len({c["call_id"] for c in t2["calls"]}),
                    popups=3,
                )

                # 3. Revoke (`/revoke`), new turn (`换轮`), and cancel (`取消后不重启循环`):
                say(tty, "/revoke")
                tty.wait("已撤权", timeout=15)
                posts_before = api.posts
                state["mode"] = "new_turn_and_cancel"
                say(tty, "撤权后另起一轮再问甲进度并取消")
                tty.wait("读取许可", also=("alpha",), timeout=25)
                tty.keys("x")
                tty.wait("已取消", absent=("正在回复",), timeout=15)
                time.sleep(0.4)
                t3 = turns(lab)["items"][-1]
                assert t3["status"] == "interrupted" and t3.get("reason") == "cancelled", t3
                assert t3["starts"] == 1, t3
                assert not turns(lab)["pending"]
                metrics["revoke_new_turn_cancel"] = dict(
                    model_requests=api.posts - posts_before,
                    host_starts=t3["starts"],
                    tool_calls=len({c["call_id"] for c in t3["calls"]}),
                    popups=1,
                )

                # 4. Runaway infinite identical lookup loop stops cleanly with gap explanation
                # without re-prompting or burning all 24 tool calls!
                posts_before = api.posts
                state["mode"] = "runaway"
                prev_items = len(turns(lab)["items"])
                say(tty, "测试无进展重复查询停止循环")
                tty.wait("读取许可", also=("alpha",), timeout=25)
                tty.keys("1", "Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda v: len(v["items"]) > prev_items
                    and v["items"][-1]["status"] in ("done", "interrupted"),
                    timeout=35,
                )
                tty.wait("已停止循环", timeout=15)
                t4 = turns(lab)["items"][-1]
                t4_unique_calls = {c["call_id"] for c in t4["calls"]}
                assert t4["status"] == "interrupted", t4
                assert t4.get("reason") == "secretary_no_progress_loop", t4
                assert t4["starts"] == 2, t4
                assert 6 <= len(t4_unique_calls) <= 9, t4["calls"]
                metrics["runaway_stop"] = dict(
                    model_requests=api.posts - posts_before,
                    host_starts=t4["starts"],
                    tool_calls=len(t4_unique_calls),
                    popups=1,
                )

            print("V1 repeat-read metrics:", json.dumps(metrics, ensure_ascii=False))


if __name__ == "__main__":
    run()
