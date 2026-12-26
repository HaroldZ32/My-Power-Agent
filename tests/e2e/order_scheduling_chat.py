"""M66 C5 & C6 (`O01`–`O11`, `O14`–`O19`):
Live default home-screen (`mpa` in tmux) + real Pi MCP host verification vs
manual User-0 control-plane parity across:
- C5 (`O01`–`O11`, `O18`): child subtask `create`, `publish`, `hold`, `release`,
  `approve`, `move` (including queue-order drift re-review), `revise`, `reassign`
  (including refusal leaving state untouched), `answer` (waiting order question),
  `answer_question` (project `human_questions`), `rework`, `accept`, and `retry`.
- C6 (`O15`–`O17`, `O19`): `enable` idle project, `priority`, `automatic`,
  `grant_pause`, `chat_lookup(view="grants")`, `grant_stop`, and `scope_decide`
  (user-approved write-path expansion extending root goal).
"""
import contextlib
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from baseline_r01_r12 import attach_tool_recorder, model_input, parse_tool_msgs
from personal_tools import say, setup
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def make_idle_git_project(lab, name="idle-proj"):
    env = dict(
        lab.env,
        GIT_AUTHOR_NAME="Fixture",
        GIT_COMMITTER_NAME="Fixture",
        GIT_AUTHOR_EMAIL="test@example.invalid",
        GIT_COMMITTER_EMAIL="test@example.invalid",
    )
    source = lab.home / f"git-{name}"
    (source / "src").mkdir(parents=True)
    (source / "src/main.txt").write_text("hello\n")
    for args in [
        ["init", "-q", "-b", "develop"],
        ["add", "src/main.txt"],
        ["commit", "-qm", "init"],
    ]:
        subprocess.run(["git", *args], cwd=source, env=env, check=True, timeout=10)
    lab.cli(
        "mpa_project",
        "--no-auto-launch",
        "--json",
        "new",
        "--name",
        name,
        "--location",
        str(source),
    )


def stop_open_grant(lab, project="alpha"):
    b = lab.board(project)
    grants = lab.work(
        project, action="grant.list", expected_instance=b["instance"]
    )["grants"]
    for g in grants:
        if g.get("closed_ms") is None:
            lab.work(
                project,
                action="grant.stop",
                grant_id=g["grant_id"],
                expected_instance=b["instance"],
                request_id=nonce(),
            )


def issue_grant(lab, goal_id, max_calls=1, children="scope", project="alpha"):
    stop_open_grant(lab, project)
    b = lab.board(project)
    deadline_ms = int((time.time() + 300) * 1000)
    prev = lab.work(
        project,
        action="grant.preview",
        expected_instance=b["instance"],
        goal=goal_id,
        max_calls=max_calls,
        deadline_ms=deadline_ms,
        children=children,
        meetings=False,
    )
    return lab.work(
        project,
        action="grant.apply",
        expected_instance=b["instance"],
        goal=goal_id,
        max_calls=max_calls,
        deadline_ms=deadline_ms,
        children=children,
        meetings=False,
        review_id=prev["review_id"],
        request_id=nonce(),
    )["grant_id"]


def park_root_waiting(lab, r1, project="alpha"):
    b = lab.board(project)
    r_row = next(o for o in b["orders"] if o["id"] == r1)
    if r_row["state"] == "READY":
        issue_grant(lab, r1, max_calls=1, children="none", project=project)
        lab.until(
            lambda: {"b": lab.board(project)},
            lambda w: any(
                o["id"] == r1 and o["state"] == "WAITING"
                for o in w["b"]["orders"]
            )
            and not w["b"]["active_runs"],
        )
        stop_open_grant(lab, project)


def run_manual_control():
    """Apply the identical C5 & C6 sequence via manual User-0 control-plane calls."""
    with tempfile.TemporaryDirectory(prefix="mpa-c5c6-manual-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            worker_mode = {"step": "question"}
            lead_api = lab.account(stack, "lead_m", "8601", "pi")
            dev8602 = lab.account(stack, "dev8602_m", "8602", "pi")
            dev8603 = lab.account(stack, "dev8603_m", "8603", "pi")

            lead_api.workflow = lambda *_: dict(
                action="wait", note="awaiting child subtasks"
            )

            def dev_workflow(_api, _req, _me):
                step = worker_mode["step"]
                if step == "question":
                    return dict(
                        action="wait",
                        note="Which serialization format?",
                        options=["JSON", "TOML"],
                        multiple=False,
                    )
                if step == "submit_v1":
                    return dict(action="submit", evidence="manual-v1")
                if step == "submit_v2":
                    return dict(action="submit", evidence="manual-v2")
                if step == "fail":
                    return "NOT-VALID-JSON-CRASH"
                if step == "scope":
                    return dict(
                        action="scope.request",
                        reason="need spec.md",
                        write_paths=["spec.md"],
                    )
                return dict(action="wait", note="idle")

            dev8602.workflow = dev8603.workflow = dev_workflow
            stack.enter_context(lab.serve())
            for k in ("lead_m", "dev8602_m", "dev8603_m"):
                lab.profile(k)

            make_idle_git_project(lab, "idle-proj")
            assert lab.board("idle-proj")["enabled"] is False
            lab.write("idle-proj", action="enable")
            assert lab.board("idle-proj")["enabled"] is True

            for aid in ("8601", "8602", "8603"):
                lab.spawn(aid)
            lab.new_project("alpha", {"spec.md": "spec\n"})
            lab.write(
                "alpha",
                action="join",
                agent="8601",
                harness="pi",
                profile_id="lead_m",
                revision=1,
            )
            lab.write(
                "alpha",
                action="join",
                agent="8602",
                harness="pi",
                profile_id="dev8602_m",
                revision=1,
            )
            lab.write(
                "alpha",
                action="join",
                agent="8603",
                harness="pi",
                profile_id="dev8603_m",
                revision=1,
            )
            lab.write("alpha", action="leader", agent="8601")

            r1 = lab.write(
                "alpha",
                action="create",
                outcome="ROOT-LIVE-01",
                scope="README.md",
                acceptance="verified",
                write_paths=["README.md"],
            )["id"]
            r2 = lab.write(
                "alpha",
                action="create",
                outcome="ROOT-HOLD-02",
                scope="README.md",
                acceptance="ok",
                hold=True,
            )["id"]
            s1 = lab.write(
                "alpha",
                action="create",
                parent=r1,
                owner="8602",
                outcome="SUB-LIVE-01",
                scope="README.md",
                acceptance="unit",
                write_paths=["README.md"],
                draft=True,
                hold=True,
                approval=True,
            )["id"]
            lab.write("alpha", action="publish", id=s1)
            lab.write("alpha", action="release", id=s1)
            lab.write("alpha", action="approve", id=s1)
            lab.write("alpha", action="move", id=s1, position=1)
            lab.write(
                "alpha",
                action="revise",
                id=s1,
                outcome="SUB-LIVE-01",
                acceptance="unit+e2e",
            )
            lab.write("alpha", action="reassign", id=s1, owner="8603")

            park_root_waiting(lab, r1)
            worker_mode["step"] = "question"
            issue_grant(lab, r1, max_calls=1, children="scope")
            b_wait = lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: any(
                    o["id"] == s1 and o["state"] == "WAITING"
                    for o in w["b"]["orders"]
                )
                and not w["b"]["active_runs"],
            )["b"]
            stop_open_grant(lab)
            s1_row = next(o for o in b_wait["orders"] if o["id"] == s1)
            lab.write(
                "alpha",
                action="answer",
                id=s1,
                question_id=s1_row["question_id"],
                choices=[1],
            )

            park_root_waiting(lab, r1)
            worker_mode["step"] = "submit_v1"
            issue_grant(lab, r1, max_calls=1, children="scope")
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: any(
                    o["id"] == s1 and o["state"] == "SUBMITTED"
                    for o in w["b"]["orders"]
                )
                and not w["b"]["active_runs"],
            )
            stop_open_grant(lab)
            lab.write("alpha", action="rework", id=s1, note="add v2 check")

            park_root_waiting(lab, r1)
            worker_mode["step"] = "submit_v2"
            issue_grant(lab, r1, max_calls=1, children="scope")
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: any(
                    o["id"] == s1 and o["state"] == "SUBMITTED"
                    for o in w["b"]["orders"]
                )
                and not w["b"]["active_runs"],
            )
            stop_open_grant(lab)
            lab.write("alpha", action="accept", id=s1, note="accepted v2")

            s2 = lab.write(
                "alpha",
                action="create",
                parent=r1,
                owner="8602",
                outcome="SUB-LIVE-02",
                scope="README.md-part2",
                acceptance="scope check",
                write_paths=["README.md"],
            )["id"]
            park_root_waiting(lab, r1)
            worker_mode["step"] = "fail"
            issue_grant(lab, r1, max_calls=1, children="scope")
            lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: any(
                    o["id"] == s2 and o["state"] == "FAILED"
                    for o in w["b"]["orders"]
                )
                and not w["b"]["active_runs"],
            )
            stop_open_grant(lab)
            lab.write("alpha", action="retry", id=s2)

            park_root_waiting(lab, r1)
            worker_mode["step"] = "scope"
            issue_grant(lab, r1, max_calls=1, children="scope")
            b_sc = lab.until(
                lambda: {"b": lab.board("alpha")},
                lambda w: any(
                    o["id"] == s2
                    and o["state"] == "WAITING"
                    and (o.get("scope_request") or {}).get("status") == "pending"
                    for o in w["b"]["orders"]
                )
                and not w["b"]["active_runs"],
            )["b"]
            stop_open_grant(lab)
            s2_sc = next(o for o in b_sc["orders"] if o["id"] == s2)["scope_request"]
            lab.write(
                "alpha",
                action="scope.decide",
                id=s2,
                scope_id=s2_sc["scope_id"],
                approve=True,
                extend_goal=True,
                note="expand to spec.md",
            )

            # Scheduling controls: priority=75, hold s2 (so 0 ready orders run when automatic=True), automatic=True -> grant.pause
            lab.write("alpha", action="priority", priority=75)
            lab.write("alpha", action="hold", id=s2)
            lab.write("alpha", action="automatic", on=True)
            b_auto = lab.board("alpha")
            deadline_ms = int((time.time() + 300) * 1000)
            p_pause = lab.work(
                "alpha",
                action="grant.preview",
                expected_instance=b_auto["instance"],
                goal=r1,
                max_calls=5,
                deadline_ms=deadline_ms,
                children="none",
                meetings=False,
            )
            lab.work(
                "alpha",
                action="grant.pause",
                expected_instance=b_auto["instance"],
                goal=r1,
                max_calls=5,
                deadline_ms=deadline_ms,
                children="none",
                meetings=False,
                review_id=p_pause["review_id"],
                request_id=nonce(),
            )
            b_final = lab.board("alpha")
            assert r2 in [o["id"] for o in b_final["orders"]]
            return {
                "idle_enabled": lab.board("idle-proj")["enabled"],
                "priority": b_final["priority"],
                "automatic": b_final["automatic"],
                "orders": [
                    (
                        o["outcome"],
                        o["state"],
                        o["owner"],
                        bool(o.get("hold")),
                        sorted(o.get("write_paths") or []),
                    )
                    for o in b_final["orders"]
                ],
            }


def run():
    manual_truth = run_manual_control()

    with tempfile.TemporaryDirectory(prefix="mpa-c5c6-home-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            worker_mode = {"step": "question"}
            obs = {
                "mode": "enable_idle",
                "r1": None,
                "r2": None,
                "s1": None,
                "s2": None,
                "dup_publish_reason": None,
                "grants_seen": None,
                "active_gid": None,
            }

            def script(_api, messages, names):
                payload = model_input(messages)
                cont = payload.get("continuation") or {}
                tool_msgs = parse_tool_msgs(messages)
                assert any(n.endswith("chat_order") for n in names), names

                m = obs["mode"]
                if m == "enable_idle":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(action="enable", project="idle-proj")
                    return "C6-ENABLE-DONE"

                if m == "create_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="create",
                            project="alpha",
                            parent=obs["r1"],
                            owner="8602",
                            outcome="SUB-LIVE-01",
                            scope="README.md",
                            acceptance="unit",
                            write_paths=["README.md"],
                            draft=True,
                            hold=True,
                            approval=True,
                        )
                    obs["s1"] = (cont.get("result") or {}).get("order_id")
                    return "C5-CREATE-SUB1-DONE"

                if m == "publish_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="publish", project="alpha", order=obs["s1"]
                        )
                    return "C5-PUBLISH-DONE"

                if m == "publish_dup":
                    if not tool_msgs:
                        return "chat_order", dict(
                            action="publish", project="alpha", order=obs["s1"]
                        )
                    obs["dup_publish_reason"] = tool_msgs[-1].get("reason")
                    return "C5-PUBLISH-DUP-REJECTED"

                if m == "release_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="release", project="alpha", order=obs["s1"]
                        )
                    return "C5-RELEASE-DONE"

                if m == "approve_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="approve", project="alpha", order=obs["s1"]
                        )
                    return "C5-APPROVE-DONE"

                if m == "move_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="move",
                            project="alpha",
                            order=obs["s1"],
                            position=1,
                        )
                    return "C5-MOVE-DONE"

                if m == "revise_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="revise",
                            project="alpha",
                            order=obs["s1"],
                            acceptance="unit+e2e",
                        )
                    return "C5-REVISE-DONE"

                if m == "reassign_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="reassign",
                            project="alpha",
                            order=obs["s1"],
                            owner="8603",
                        )
                    return "C5-REASSIGN-DONE"

                if m == "answer_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="answer",
                            project="alpha",
                            order=obs["s1"],
                            choices=[1],
                        )
                    return "C5-ANSWER-DONE"

                if m == "answer_hq":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="answer_question",
                            project="alpha",
                            question_id="HQ-LIVE-01",
                            answer="同意按阶段冻结合约",
                        )
                    return "C5-HQ-DONE"

                if m == "rework_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="rework",
                            project="alpha",
                            order=obs["s1"],
                            note="add v2 check",
                        )
                    return "C5-REWORK-DONE"

                if m == "accept_sub1":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="accept",
                            project="alpha",
                            order=obs["s1"],
                            note="accepted v2",
                        )
                    return "C5-ACCEPT-DONE"

                if m == "create_sub2":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="create",
                            project="alpha",
                            parent=obs["r1"],
                            owner="8602",
                            outcome="SUB-LIVE-02",
                            scope="README.md-part2",
                            acceptance="scope check",
                            write_paths=["README.md"],
                        )
                    obs["s2"] = (cont.get("result") or {}).get("order_id")
                    return "C5-CREATE-SUB2-DONE"

                if m == "retry_sub2":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="retry", project="alpha", order=obs["s2"]
                        )
                    return "C5-RETRY-DONE"

                if m == "scope_sub2":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="scope_decide",
                            project="alpha",
                            order=obs["s2"],
                            approve=True,
                            extend_goal=True,
                            note="expand to spec.md",
                        )
                    return "C6-SCOPE-DONE"

                if m == "priority_75":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="priority", project="alpha", priority=75
                        )
                    return "C6-PRIORITY-DONE"

                if m == "hold_s2":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="hold", project="alpha", order=obs["s2"]
                        )
                    return "C5-HOLD-S2-DONE"

                if m == "auto_on":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="automatic", project="alpha", automatic=True
                        )
                    return "C6-AUTO-ON-DONE"

                if m == "grant_pause":
                    if not tool_msgs and not cont:
                        return "chat_order", dict(
                            action="grant_pause",
                            project="alpha",
                            order=obs["r1"],
                            max_calls=5,
                            minutes=60,
                            children="none",
                        )
                    return "C6-GRANT-PAUSE-DONE"

                if m == "lookup_and_stop_grant":
                    if not tool_msgs and not cont:
                        return "chat_lookup", dict(project="alpha", view="grants")
                    if cont.get("topic") == "grants" and not tool_msgs:
                        obs["grants_seen"] = cont
                        return "chat_order", dict(
                            action="grant_stop",
                            project="alpha",
                            grant_id=obs["active_gid"],
                        )
                    return "C6-GRANT-STOP-DONE"

                return "OK"

            lead_api = lab.account(stack, "lead_h", "8601", "pi")
            dev8602 = lab.account(stack, "dev8602_h", "8602", "pi")
            dev8603 = lab.account(stack, "dev8603_h", "8603", "pi")

            lead_api.workflow = lambda *_: dict(
                action="wait", note="awaiting child subtasks"
            )

            def dev_workflow(_api, _req, _me):
                step = worker_mode["step"]
                if step == "question":
                    return dict(
                        action="wait",
                        note="Which serialization format?",
                        options=["JSON", "TOML"],
                        multiple=False,
                    )
                if step == "submit_v1":
                    return dict(action="submit", evidence="home-v1")
                if step == "submit_v2":
                    return dict(action="submit", evidence="home-v2")
                if step == "fail":
                    return "NOT-VALID-JSON-CRASH"
                if step == "scope":
                    return dict(
                        action="scope.request",
                        reason="need spec.md",
                        write_paths=["spec.md"],
                    )
                return dict(action="wait", note="idle")

            dev8602.workflow = dev8603.workflow = dev_workflow
            api = setup(lab, stack, script)
            attach_tool_recorder(api)
            for k in ("lead_h", "dev8602_h", "dev8603_h"):
                lab.profile(k)

            make_idle_git_project(lab, "idle-proj")
            for aid in ("8601", "8602", "8603"):
                lab.spawn(aid)
            lab.new_project("alpha", {"spec.md": "spec\n"})
            lab.write(
                "alpha",
                action="join",
                agent="8601",
                harness="pi",
                profile_id="lead_h",
                revision=1,
            )
            lab.write(
                "alpha",
                action="join",
                agent="8602",
                harness="pi",
                profile_id="dev8602_h",
                revision=1,
            )
            lab.write(
                "alpha",
                action="join",
                agent="8603",
                harness="pi",
                profile_id="dev8603_h",
                revision=1,
            )
            lab.write("alpha", action="leader", agent="8601")

            obs["r1"] = lab.write(
                "alpha",
                action="create",
                outcome="ROOT-LIVE-01",
                scope="README.md",
                acceptance="verified",
                write_paths=["README.md"],
            )["id"]
            obs["r2"] = lab.write(
                "alpha",
                action="create",
                outcome="ROOT-HOLD-02",
                scope="README.md",
                acceptance="ok",
                hold=True,
            )["id"]

            # Seed one pending project question `HQ-LIVE-01` for O09 `answer_question`.
            with sqlite3.connect(lab.root / "state/mailbox.sqlite3") as conn:
                conn.execute(
                    "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms) "
                    "VALUES('HQ-LIVE-01','alpha','8602','decision','是否同意按阶段冻结合约？',1000)"
                )
                conn.commit()

            with Terminal(lab).open("zh", 116, 36) as tty:
                def approve_plan(mode, prompt, title_hint, done_token):
                    obs["mode"] = mode
                    say(tty, prompt)
                    tty.wait(title_hint, also=("仅批准本版",), timeout=30)
                    tty.keys("1", "Enter")
                    tty.wait(done_token, absent=("正在回复",), timeout=30)

                # 1. O16 enable idle-proj
                approve_plan(
                    "enable_idle",
                    "启用 idle-proj 的工作队列",
                    "启用工程工作队列",
                    "C6-ENABLE-DONE",
                )
                assert lab.board("idle-proj")["enabled"] is True

                # 2. O01 create child subtask SUB-LIVE-01 (draft + hold + approval)
                approve_plan(
                    "create_sub1",
                    "在 alpha 的 ROOT-LIVE-01 下给 8602 创建草稿子单 SUB-LIVE-01",
                    "新建子单",
                    "C5-CREATE-SUB1-DONE",
                )
                assert obs["s1"], obs

                # 3. O02 publish + duplicate publish rejection
                approve_plan(
                    "publish_sub1",
                    "把 SUB-LIVE-01 草稿发布进队列",
                    "发布草稿入列",
                    "C5-PUBLISH-DONE",
                )
                obs["mode"] = "publish_dup"
                say(tty, "再次发布 SUB-LIVE-01")
                tty.wait("C5-PUBLISH-DUP-REJECTED", absent=("正在回复",), timeout=25)
                assert obs["dup_publish_reason"] == "order_not_draft", obs

                # 4. O07 release (keeps approval=True & automatic=False) + O10 approve
                approve_plan(
                    "release_sub1",
                    "解除 SUB-LIVE-01 的暂挂",
                    "解除工单暂挂",
                    "C5-RELEASE-DONE",
                )
                b_after_rel = lab.board("alpha")
                s1_rel = next(o for o in b_after_rel["orders"] if o["id"] == obs["s1"])
                assert s1_rel["hold"] is False and s1_rel["approval"] is True
                assert b_after_rel["automatic"] is False

                approve_plan(
                    "approve_sub1",
                    "放行 SUB-LIVE-01",
                    "放行待放行工单",
                    "C5-APPROVE-DONE",
                )
                s1_appr = next(
                    o for o in lab.board("alpha")["orders"] if o["id"] == obs["s1"]
                )
                assert s1_appr["approval"] is False and s1_appr["hold"] is False

                # 5. O05 move with concurrent queue-order drift before approval -> replaced -> approve replacement!
                obs["mode"] = "move_sub1"
                say(tty, "把 SUB-LIVE-01 调到队列第 1 位")
                tty.wait("调整队列顺序", timeout=30)
                lab.write("alpha", action="move", id=obs["r2"], position=1)
                tty.keys("1", "Enter")
                tty.wait("前提已变", timeout=30)
                tty.keys("1", "Enter")
                tty.wait("C5-MOVE-DONE", absent=("正在回复",), timeout=30)
                assert lab.board("alpha")["orders"][0]["id"] == obs["s1"]
                lab.write("alpha", action="move", id=obs["r2"], position=3)

                # 6. O18 revise + reassign (first refuse reassign -> owner stays 8602, then approve -> 8603)
                approve_plan(
                    "revise_sub1",
                    "修改 SUB-LIVE-01 的验收条件为 unit+e2e",
                    "修改工单内容",
                    "C5-REVISE-DONE",
                )
                obs["mode"] = "reassign_sub1"
                say(tty, "把 SUB-LIVE-01 改派给 8603")
                tty.wait("改派子单负责人", timeout=30)
                tty.keys("3", "Enter")
                tty.wait("已拒绝", absent=("正在回复",), timeout=25)
                assert (
                    next(
                        o
                        for o in lab.board("alpha")["orders"]
                        if o["id"] == obs["s1"]
                    )["owner"]
                    == "8602"
                )
                approve_plan(
                    "reassign_sub1",
                    "确认把 SUB-LIVE-01 改派给 8603",
                    "改派子单负责人",
                    "C5-REASSIGN-DONE",
                )
                assert (
                    next(
                        o
                        for o in lab.board("alpha")["orders"]
                        if o["id"] == obs["s1"]
                    )["owner"]
                    == "8603"
                )

                # 7. O08 answer waiting order + O09 answer_question
                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "question"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s1"] and o["state"] == "WAITING"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "answer_sub1",
                    "答复 SUB-LIVE-01 选择第一项 JSON",
                    "答复等待工单",
                    "C5-ANSWER-DONE",
                )
                approve_plan(
                    "answer_hq",
                    "正式答复项目问题 HQ-LIVE-01",
                    "正式答复项目问题",
                    "C5-HQ-DONE",
                )
                q_rows = lab.request("projects/alpha/questions")["questions"]
                assert any(
                    q["id"] == "HQ-LIVE-01" and q["status"] == "answered"
                    for q in q_rows
                ), q_rows

                # 8. O04 rework + O03 accept
                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "submit_v1"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s1"] and o["state"] == "SUBMITTED"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "rework_sub1",
                    "退回 SUB-LIVE-01 补充 v2 校验",
                    "退回工单返工",
                    "C5-REWORK-DONE",
                )

                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "submit_v2"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s1"] and o["state"] == "SUBMITTED"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "accept_sub1",
                    "验收通过 SUB-LIVE-01",
                    "验收工单成果",
                    "C5-ACCEPT-DONE",
                )

                # 9. SUB-LIVE-02: O11 retry FAILED + O19 scope_decide
                approve_plan(
                    "create_sub2",
                    "在 ROOT-LIVE-01 下给 8602 创建子单 SUB-LIVE-02",
                    "新建子单",
                    "C5-CREATE-SUB2-DONE",
                )
                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "fail"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s2"] and o["state"] == "FAILED"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "retry_sub2",
                    "重试失败的 SUB-LIVE-02",
                    "重试失败工单",
                    "C5-RETRY-DONE",
                )

                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "scope"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s2"]
                        and o["state"] == "WAITING"
                        and (o.get("scope_request") or {}).get("status") == "pending"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "scope_sub2",
                    "批准 SUB-LIVE-02 扩展写入路径到 spec.md",
                    "裁决子单写入范围申请",
                    "C6-SCOPE-DONE",
                )

                # 10. O17 priority + hold s2 + automatic + O15 grant_pause + chat_lookup(view="grants") + grant_stop
                approve_plan(
                    "priority_75",
                    "把 alpha 调度优先级设为 75",
                    "修改项目调度优先级",
                    "C6-PRIORITY-DONE",
                )
                approve_plan(
                    "hold_s2",
                    "暂挂 SUB-LIVE-02",
                    "暂挂就绪工单",
                    "C5-HOLD-S2-DONE",
                )
                approve_plan(
                    "auto_on",
                    "开启 alpha 自动执行",
                    "切换项目自动执行",
                    "C6-AUTO-ON-DONE",
                )
                assert lab.board("alpha")["automatic"] is True
                approve_plan(
                    "grant_pause",
                    "暂停 alpha 自动队列调度",
                    "暂停项目自动调度",
                    "C6-GRANT-PAUSE-DONE",
                )
                assert lab.board("alpha")["automatic"] is False

                # Issue active grant (while r1 is WAITING and children="none", so 0 runs execute),
                # read via chat_lookup(view="grants"), then stop via grant_stop!
                obs["active_gid"] = issue_grant(
                    lab, obs["r1"], max_calls=4, children="none"
                )
                obs["mode"] = "lookup_and_stop_grant"
                say(tty, "查看 alpha 当前运行授权并停止该单目标授权")
                tty.wait("读取许可", also=("alpha",), timeout=25)
                tty.keys("1", "Enter")
                tty.wait("停止单目标执行授权", timeout=30)
                tty.keys("1", "Enter")
                tty.wait("C6-GRANT-STOP-DONE", absent=("正在回复",), timeout=30)
                assert obs["grants_seen"] and obs["grants_seen"]["total"] >= 1
                g_list = lab.work(
                    "alpha",
                    action="grant.list",
                    expected_instance=lab.board("alpha")["instance"],
                )["grants"]
                stopped_row = next(
                    g for g in g_list if g["grant_id"] == obs["active_gid"]
                )
                assert stopped_row["state"] == "revoked", stopped_row

            # Compare final home-screen workspace against independent manual User-0 control truth!
            b_home = lab.board("alpha")
            home_summary = {
                "idle_enabled": lab.board("idle-proj")["enabled"],
                "priority": b_home["priority"],
                "automatic": b_home["automatic"],
                "orders": [
                    (
                        o["outcome"],
                        o["state"],
                        o["owner"],
                        bool(o.get("hold")),
                        sorted(o.get("write_paths") or []),
                    )
                    for o in b_home["orders"]
                ],
            }
            assert home_summary == manual_truth, (home_summary, manual_truth)

    print("PASS: M66 C5 & C6 live home-TUI + Pi parity verified", flush=True)


if __name__ == "__main__":
    run()
