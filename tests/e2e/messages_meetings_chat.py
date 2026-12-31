"""M68 E4 (O08-O09, O35-O37): Live default home-screen TUI + real Pi host
verification for:
  1. Explicit-recipient outbound messages via `chat_message` (O35, O49):
     - strict separation from verified leader inquiry (`chat_inquiry`), formal
       WAITING work-order answers (`chat_order action=answer`, O08), project
       human-question answers (`chat_order action=answer_question`, O09), and
       requirement meeting decisions (`chat_meeting action=decide`, O36);
     - refusal (`n`), user edit (`e` / change) switching recipient without stale
       pinning, private direct message with verified work-order reference and
       per-message reply grant (`immediate=True`) waking real recipient Pi host
       while keeping 1-on-1 `/dm` reply text strictly out of secretary turns &
       prompts (O49);
     - shared resident project channel message (`audience="project"`).
     - `chat_follow(action="status")` separately reporting `delivery_state`,
       `recipients_read`, `reply_received`, and `business_resolved=False`.
  2. Formal WAITING order answers (O08) and project human-question answers (O09):
     - proving DM delivery/reply leaves WAITING orders & human_questions open;
     - invalidating stale WAITING answers when `question_id` changes;
     - answering WAITING order and `human_questions` once (rejecting replay).
  3. Requirement meeting lifecycle, recovery, takeover, and policy (O36-O37):
     - `policy` update + `chat_lookup(view="meetings")` verification (preserving
       absence of `display_names` and `invitation`);
     - `open` (frozen roster), `speak`, `retry` (auto-selecting sole failed run),
       `resume`, `reopen` after participant departure (`Cancelled` meeting ->
       replacement `RM-...` + `redirect`), stale `takeover` invalidated after
       concurrent `amend`, and approved `takeover` closing meeting with manual
       minutes and releasing held goal + receipt recheck via `chat_follow`.
"""
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time

from personal_chat import rename
from personal_tools import model_input, setup, turns
from plan_lab import pending
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

PRIVATE_DM_REPLY = "PRIVATE-DM-REPLY-DO-NOT-EXPOSE-TO-SECRETARY"


def database(lab, mode="ro"):
    return closing(
        sqlite3.connect(
            (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=" + mode,
            uri=True,
        )
    )


def tag(api, prefix):
    seq = getattr(api, "_tag_seq", 0) + 1
    api._tag_seq = seq
    api.cur_tag = f"{prefix}#{seq}"
    return api.cur_tag


def say_tag(api, fallback):
    return getattr(api, "cur_tag", None) or fallback


def approve_plan(lab, api, tty, req, prefix):
    mk = tag(api, prefix)
    tty.keys("1", "Enter")
    saved = lab.until(
        lambda: lab.api("secretary", action="personal.request", id=req["id"]),
        lambda s: s["state"] == "done",
        timeout=45,
    )
    lab.until(
        lambda: turns(lab),
        lambda d: not d.get("running") and not d.get("pending"),
        timeout=35,
    )
    tty.wait(mk, absent=("正在回复",), timeout=45)
    return saved["receipt"]


def refuse_plan(lab, tty, req):
    tty.keys("n")
    lab.until(
        lambda: lab.api("secretary", action="personal.request", id=req["id"]),
        lambda s: s["state"] != "pending",
        timeout=35,
    )
    lab.until(
        lambda: turns(lab),
        lambda d: not d.get("running") and not d.get("pending"),
        timeout=35,
    )
    tty.wait("已拒绝", absent=("正在回复",), timeout=35)


def ask_done(lab, api, tty, prompt, prefix):
    mk = tag(api, prefix)
    tty.paste(prompt)
    tty.keys("Enter")
    tty.wait(mk, absent=("正在回复",), timeout=45)
    lab.until(
        lambda: turns(lab),
        lambda d: not d.get("running") and not d.get("pending"),
        timeout=35,
    )


def parse_tool_msgs(messages):
    out = []
    for m in messages:
        if m.get("role") != "tool":
            continue
        c = m.get("content")
        if isinstance(c, list):
            c = "".join(p.get("text", "") for p in c if isinstance(p, dict))
        if isinstance(c, str) and c.strip():
            try:
                out.append(json.loads(c))
            except json.JSONDecodeError:
                out.append({"raw_text": c})
        elif isinstance(c, dict):
            out.append(c)
    return out


def verify_messages_order_questions_and_meetings():
    with tempfile.TemporaryDirectory(prefix="m68-e4-msg-mtg-") as root:
        lab = Lab(Path(root))
        with ExitStack() as stack:
            obs = {}
            dm_replied = threading.Event()

            def chen_dm_reply(_server, request, who):
                assert "dialogue" in str(who), who
                assert "请核对验证器边界" in str(request), request
                dm_replied.set()
                return dict(action="reply", text=PRIVATE_DM_REPLY)

            def script(api, messages, names):
                wire = str(messages)
                assert PRIVATE_DM_REPLY not in wire, "private /dm reply leaked into secretary prompt"
                assert "chat_message" in str(names) and "chat_meeting" in str(names), names
                tmsgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}

                if api.step == "plan_call":
                    if cont.get("state") == "done":
                        return say_tag(api, "E4-PLAN-DONE")
                    if cont.get("change") and getattr(api, "edited_args", None):
                        return api.plan_tool, dict(**api.edited_args)
                    if not tmsgs:
                        return api.plan_tool, dict(**api.plan_args)
                    obs["last_tool_resp"] = tmsgs[-1]
                    return say_tag(api, "E4-PLAN-CHECKED")

                if api.step == "lookup_meetings":
                    if cont.get("topic") == "meetings" or (tmsgs and tmsgs[-1].get("topic") == "meetings"):
                        res = tmsgs[-1] if tmsgs else cont
                        assert "display_names" not in str(res) and "invitation" not in str(res)
                        obs["meetings_lookup"] = res
                        return say_tag(api, "E4-MEETINGS-LOOKED-UP")
                    return "chat_lookup", dict(view="meetings", project="alpha")

                if api.step == "follow_status":
                    if not tmsgs:
                        return "chat_follow", dict(action="status", request=api.follow_req_id)
                    obs["follow_status"] = tmsgs[-1]
                    return say_tag(api, "E4-FOLLOW-STATUS-OK")

                return say_tag(api, "E4-FALLBACK")

            lead_host = lab.account(stack, "engineering", "7701", "pi")
            zhou_host = lab.account(stack, "eng_zhou", "7702", "pi")
            chen_host = lab.account(stack, "eng_chen", "7703", "pi")
            chen_host.workflow = chen_dm_reply
            res_host = lab.account(stack, "eng_res", "7704", "pi")
            res_host.workflow = lambda *_: "RESIDENT-ACK"

            api = setup(lab, stack, script)
            for prof in ("engineering", "eng_zhou", "eng_chen", "eng_res"):
                lab.profile(prof)

            for aid, disp in (
                ("7701", "林队长"),
                ("7702", "周开发"),
                ("7703", "陈开发"),
                ("7704", "常驻队长"),
            ):
                lab.spawn(aid)
                rename(lab, aid, disp)

            # Set up on-demand work project `alpha` and resident project `res-chan`.
            lab.new_project("alpha")
            for aid, prof in (
                ("7701", "engineering"),
                ("7702", "eng_zhou"),
                ("7703", "eng_chen"),
            ):
                lab.write("alpha", action="join", agent=aid, harness="pi", profile_id=prof, revision=1)
            lab.write("alpha", action="leader", agent="7701")

            # The fixture assembles a manual question and its child before
            # any engineering execution. This project stop is independent of
            # private replies and must remain in force after the meeting.
            lab.write("alpha", action="automatic", on=False)
            assert lab.board("alpha")["stopped"]
            root_goal = lab.write(
                "alpha",
                action="create",
                dispatch_intent="execute",
                outcome="Auth Gateway",
                scope="src",
                acceptance="pass auth checks",
                write_paths=["src/auth.rs"],
            )["id"]
            sub_ord = lab.write(
                "alpha",
                action="create",
                parent=root_goal,
                owner="7703",
                outcome="Verifier Subtask",
                scope="src",
                acceptance="unit tests",
                write_paths=["src/auth.rs"],
            )["id"]
            alpha_uid = lab.board("alpha")["instance"]

            # Create resident project `res-chan` with resident leader `7704` (paused so sending queues without starting extra runs).
            res_src = Path(root) / "res-chan-repo"
            res_src.mkdir()
            (res_src / "README.md").write_text("# res-chan\n")
            git_env = dict(
                lab.env,
                GIT_AUTHOR_NAME="Fixture",
                GIT_COMMITTER_NAME="Fixture",
                GIT_AUTHOR_EMAIL="test@example.invalid",
                GIT_COMMITTER_EMAIL="test@example.invalid",
            )
            for g_args in (
                ["init", "-q", "-b", "main"],
                ["add", "README.md"],
                ["commit", "-qm", "init"],
            ):
                subprocess.run(["git", *g_args], cwd=res_src, env=git_env, check=True, timeout=10)
            lab.request("projects", dict(name="res-chan", location=str(res_src)), code=201)
            lab.request("projects/res-chan/pause", {})

            # Put `sub_ord` into `WAITING` (`OQ-INIT-1`) and seed pending project `human_questions` row `HQ-E4-01`.
            with database(lab, "rw") as db, db:
                raw_b, = db.execute("SELECT body FROM work_boards WHERE project='alpha'").fetchone()
                b = json.loads(raw_b)
                for o in b["orders"]:
                    if o["id"] == sub_ord:
                        o["state"] = "WAITING"
                        o["note"] = "Token TTL seconds?"
                        o["version"] += 1
                        o["question_id"] = "OQ-INIT-1"
                        o["questions"] = [
                            dict(
                                id="OQ-INIT-1",
                                version=o["version"],
                                asked_by="7703",
                                asked_ms=1000,
                                question="Token TTL seconds?",
                                options=dict(
                                    choices=["300", "900"],
                                    recommended=None,
                                    multiple=False,
                                ),
                                answer=None,
                                answered_by=None,
                                answered_ms=None,
                            )
                        ]
                b["version"] += 1
                db.execute("UPDATE work_boards SET body=? WHERE project='alpha'", (json.dumps(b),))
                db.execute(
                    "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms) "
                    "VALUES('HQ-E4-01','alpha','7701','decision','Approve schema freeze?',1000)"
                )

            with Terminal(lab).open("zh", 136, 45) as tty:
                # --- 1. `chat_message` (O35, O49): refusal, edit recipient, direct send + per-message reply ---
                api.step = "plan_call"
                api.plan_tool = "chat_message"
                api.plan_args = dict(
                    audience="direct",
                    project="alpha",
                    recipient="周开发",
                    order=sub_ord,
                    text="请核对验证器边界",
                    immediate=True,
                )
                tty.paste("给 alpha 的周开发发私信，引用 Verifier Subtask：请核对验证器边界，允许一次回复。")
                tty.keys("Enter")
                req_refuse = pending(lab, tty)
                tty.wait("代拟发送私信", also=("周开发 #7702", "引用工单", "允许回复这条消息", "不代替正式答复等待工单"))
                refuse_plan(lab, tty, req_refuse)
                with database(lab) as db:
                    assert db.execute("SELECT count(*) FROM direct_envelopes").fetchone()[0] == 0

                # Propose again to `周开发`, then edit (`e`) to switch recipient to `陈开发` (conditional pinning verification!)
                api.edited_args = dict(
                    audience="direct",
                    project="alpha",
                    recipient="陈开发",
                    order=sub_ord,
                    text="请核对验证器边界",
                    immediate=True,
                )
                tty.paste("给周开发发私信，引用 Verifier Subtask：请核对验证器边界，允许一次回复。")
                tty.keys("Enter")
                req_before_edit = pending(lab, tty)
                assert req_before_edit["effect"]["recipients"][0]["id"] == "7702"
                tty.keys("2", "Enter")
                tty.paste("收件人改成陈开发")
                tty.keys("Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda d: len(d["pending"]) == 1 and d["pending"][0]["id"] != req_before_edit["id"],
                    timeout=35,
                )
                req_dm = pending(lab, tty)
                assert req_dm["effect"]["recipients"][0]["id"] == "7703"
                tty.wait("陈开发 #7703", also=("新版 · 旧版已失效",))
                dm_rec = approve_plan(lab, api, tty, req_dm, "E4-DM-SENT")
                assert dm_rec["completed"][0]["recipient"] == "7703"
                api.edited_args = None

                # Wait for real Pi host `7703` to execute the single authorized reply run!
                assert dm_replied.wait(35), "expected 1-shot reply run on recipient 7703"
                lab.until(
                    lambda: chen_host.checked,
                    lambda c: c == 1,
                    timeout=35,
                )
                def inquiry_answered_ms():
                    with database(lab) as db:
                        row = db.execute(
                            "SELECT answered_ms FROM chat_inquiries WHERE request=?",
                            (req_dm["id"],),
                        ).fetchone()
                        return row[0] if row else None

                lab.until(inquiry_answered_ms, lambda v: v is not None, timeout=30)
                with database(lab) as db:
                    env_cnt = db.execute("SELECT count(*) FROM direct_envelopes").fetchone()[0]
                    pol_cnt = db.execute("SELECT count(*) FROM direct_reply_scopes").fetchone()[0]
                assert env_cnt == 2 and pol_cnt == 0
                assert PRIVATE_DM_REPLY not in json.dumps(turns(lab), ensure_ascii=False)
                # User 0's own `/dm` inbox has the private reply unread!
                dm_inbox = lab.api("direct", action="inbox")
                assert dm_inbox["pending"] == 1
                dm_list = lab.api("direct", action="list", unread=True)
                assert len(dm_list["items"]) == 1 and dm_list["items"][0]["text"] == PRIVATE_DM_REPLY
                assert dm_list["items"][0]["read_ms"] is None

                # Recheck receipt via `chat_follow(action="status")`: delivered + replied, business_resolved == False!
                api.step = "follow_status"
                api.follow_req_id = req_dm["id"]
                ask_done(lab, api, tty, "查看刚才发给陈开发那条私信的回执和状态。", "E4-DM-FOLLOW")
                ls = obs["follow_status"]["live_status"]
                assert ls["delivery_state"] == "delivered"
                assert ls["recipients_read"] == 1
                assert ls["reply_received"] is True
                assert ls["business_resolved"] is False
                assert PRIVATE_DM_REPLY not in json.dumps(obs["follow_status"], ensure_ascii=False)

                # Shared project channel message (`audience="project"`) on `res-chan` (hire `常驻队长` via `chat_person` first!):
                api.step = "plan_call"
                api.plan_tool = "chat_person"
                api.plan_args = dict(
                    action="resident_hire",
                    person="常驻队长",
                    project="res-chan",
                    profile="eng_res",
                    is_leader=True,
                )
                tty.paste("聘用常驻队长进入 res-chan 担任常驻负责人。")
                tty.keys("Enter")
                req_res_hire = pending(lab, tty)
                approve_plan(lab, api, tty, req_res_hire, "E4-RES-HIRED")

                api.plan_tool = "chat_message"
                api.plan_args = dict(
                    audience="project",
                    project="res-chan",
                    text="今晚十点冻结分支，请常驻负责人知悉。",
                )
                tty.paste("往 res-chan 工程共享频道发一条消息：今晚十点冻结分支，请常驻负责人知悉。")
                tty.keys("Enter")
                req_proj_msg = pending(lab, tty)
                tty.wait("发送到共享工程频道", also=("res-chan", "常驻队长 #7704"))
                proj_msg_rec = approve_plan(lab, api, tty, req_proj_msg, "E4-PROJ-MSG")
                assert proj_msg_rec["completed"][0]["audience"] == "project"

                # --- 2. Formal O08 WAITING order answer (with stale question drift!) & O09 human_question answer ---
                sub_now = next(o for o in lab.board("alpha")["orders"] if o["id"] == sub_ord)
                assert sub_now["state"] == "WAITING"
                assert lab.request("projects/alpha/questions")["questions"][0]["status"] == "pending"

                api.step = "plan_call"
                api.plan_tool = "chat_order"
                api.plan_args = dict(
                    action="answer",
                    project="alpha",
                    order=sub_ord,
                    choices=[1],
                )
                tty.paste("正式答复 Verifier Subtask 的等待问题，选第 1 项 300。")
                tty.keys("Enter")
                req_ord_ans = pending(lab, tty)
                tty.wait("答复等待工单")
                # Rotate `question_id` before approval so old answer cannot wake the new question (O08)!
                with database(lab, "rw") as db, db:
                    raw_b, = db.execute("SELECT body FROM work_boards WHERE project='alpha'").fetchone()
                    b = json.loads(raw_b)
                    for o in b["orders"]:
                        if o["id"] == sub_ord:
                            o["note"] = "Updated TTL seconds?"
                            o["version"] += 1
                            o["question_id"] = "OQ-NEW-2"
                            o["questions"] = [
                                dict(
                                    id="OQ-NEW-2",
                                    version=o["version"],
                                    asked_by="7703",
                                    asked_ms=2000,
                                    question="Updated TTL seconds?",
                                    options=dict(
                                        choices=["600", "1800"],
                                        recommended=None,
                                        multiple=False,
                                    ),
                                    answer=None,
                                    answered_by=None,
                                    answered_ms=None,
                                )
                            ]
                    b["version"] += 1
                    db.execute("UPDATE work_boards SET body=? WHERE project='alpha'", (json.dumps(b),))
                tty.keys("1", "Enter")
                tty.wait("前提已变", timeout=30)
                assert next(o for o in lab.board("alpha")["orders"] if o["id"] == sub_ord)["state"] == "WAITING"
                req_ord_ans_2 = pending(lab, tty)
                approve_plan(lab, api, tty, req_ord_ans_2, "E4-O08-ANSWERED")
                assert next(o for o in lab.board("alpha")["orders"] if o["id"] == sub_ord)["state"] == "READY"

                # O09 `answer_question` + duplicate replay check:
                api.plan_args = dict(
                    action="answer_question",
                    project="alpha",
                    question_id="HQ-E4-01",
                    answer="同意冻结合约",
                )
                tty.paste("正式答复 alpha 的项目问题 HQ-E4-01：同意冻结合约。")
                tty.keys("Enter")
                req_hq = pending(lab, tty)
                tty.wait("正式答复项目问题")
                approve_plan(lab, api, tty, req_hq, "E4-O09-ANSWERED")
                assert lab.request("projects/alpha/questions")["questions"][0]["status"] == "answered"
                obs["last_tool_resp"] = None
                ask_done(lab, api, tty, "再次答复 alpha 的项目问题 HQ-E4-01。", "E4-O09-DUP")
                assert obs["last_tool_resp"]["state"] == "unavailable"

                # --- 3. `chat_meeting` (O36 & O37): policy, open, speak, retry, resume, reopen, stale takeover, takeover ---
                api.step = "plan_call"
                api.plan_tool = "chat_meeting"
                for enabled, instruction in [(False,"暂停 alpha 新会议"),(True,"重新允许 alpha 新会议")]:
                    api.step = "plan_call"
                    api.plan_args = dict(action="policy",project="alpha",enabled=enabled,meeting_scope="all_new_and_reopened")
                    tty.paste(instruction)
                    tty.keys("Enter")
                    req_pol = pending(lab, tty)
                    tty.wait("调整会议策略", also=("可用状态", "后续责任人"))
                    approve_plan(lab, api, tty, req_pol, f"E4-MTG-POLICY-{int(enabled)}")

                api.plan_args = dict(
                    action="open",
                    project="alpha",
                    goal="Auth Gateway",
                    topic="Gateway Token Format",
                    question="JWT or PASETO?",
                    impact="Defines edge auth header verification",
                    options=["JWT", "PASETO"],
                    participants=["林队长", "周开发"],
                )
                tty.paste("为 alpha 的 Auth Gateway 发起需求会议，只请林队长和周开发参加。")
                tty.keys("Enter")
                req_open = pending(lab, tty)
                tty.wait("发起会议", also=("Gateway Token Format", "冻结名单", "林队长", "周开发", "后续责任人"))
                open_rec = approve_plan(lab, api, tty, req_open, "E4-MTG-OPEN")
                mtg_1 = open_rec["result"]["meeting"]

                # `chat_lookup(view="meetings")` verifies policy & active meeting without `display_names` or `invitation`:
                api.step = "lookup_meetings"
                tty.paste("查一下 alpha 当前的会议和策略。")
                tty.keys("Enter")
                tty.wait("在议会议问题和候选项", timeout=30)
                mk_look = tag(api, "E4-MTG-LOOK")
                tty.keys("1", "Enter")
                tty.wait(mk_look, absent=("正在回复",), timeout=35)
                assert obs["meetings_lookup"]["policy"] == {"enabled": True}
                assert obs["meetings_lookup"]["items"][0]["id"] == mtg_1

                # Inject a failed participant run on `7702` and test `retry` (auto-selecting sole failed run):
                with database(lab, "rw") as db, db:
                    raw_m, = db.execute(
                        "SELECT body FROM requirement_meetings WHERE uid=? AND id=?",
                        (alpha_uid, mtg_1),
                    ).fetchone()
                    m_obj = json.loads(raw_m)
                    for c in m_obj["cells"]:
                        if c["agent"] == "7702":
                            c["failed"] = "MR-E4-FAIL-7702"
                    db.execute(
                        "UPDATE requirement_meetings SET body=? WHERE uid=? AND id=?",
                        (json.dumps(m_obj), alpha_uid, mtg_1),
                    )

                api.step = "plan_call"
                api.plan_tool = "chat_meeting"
                api.plan_args = dict(
                    action="retry",
                    project="alpha",
                    meeting="Gateway Token Format",
                )
                tty.paste("重试 Gateway Token Format 会议里失败的参会单元。")
                tty.keys("Enter")
                req_retry = pending(lab, tty)
                tty.wait("重试会议运行", also=("可用状态", "MR-E4-FAIL-7702", "后续责任人"))
                approve_plan(lab, api, tty, req_retry, "E4-MTG-RETRY")

                # `resume` active meeting:
                api.plan_args = dict(
                    action="resume",
                    project="alpha",
                    meeting="Gateway Token Format",
                )
                tty.paste("恢复 Gateway Token Format 会议运行。")
                tty.keys("Enter")
                req_resume = pending(lab, tty)
                tty.wait("恢复会议", also=("可用状态", "后续责任人"))
                approve_plan(lab, api, tty, req_resume, "E4-MTG-RESUME")

                # Have `7702` leave `alpha` -> cancels `mtg_1` due to `appointment_changed`, then `reopen` with `陈开发`!
                lab.write("alpha", action="leave", agent="7702")
                m_after_leave = lab.work("alpha", action="meeting.get", meeting_id=mtg_1, expected_instance=alpha_uid)
                assert m_after_leave["phase"] == "CANCELLED"

                api.plan_args = dict(
                    action="reopen",
                    project="alpha",
                    meeting="Gateway Token Format",
                    participants=["林队长", "陈开发"],
                )
                tty.paste("重开 Gateway Token Format 会议，把冻结名单换成林队长和陈开发。")
                tty.keys("Enter")
                req_reopen = pending(lab, tty)
                tty.wait("重开会议", also=("可用状态", "新冻结名单", "陈开发", "后续责任人"))
                reopen_rec = approve_plan(lab, api, tty, req_reopen, "E4-MTG-REOPEN")
                mtg_2 = reopen_rec["result"]["meeting"]
                assert mtg_2 != mtg_1 and reopen_rec["result"]["previous_meeting"] == mtg_1
                assert lab.work("alpha", action="meeting.get", meeting_id=mtg_1, expected_instance=alpha_uid)["redirect"] == mtg_2

                # `speak` in `mtg_2`:
                api.plan_args = dict(
                    action="speak",
                    project="alpha",
                    meeting=mtg_2,
                    text="补充约束：边缘网关不依赖有状态会话存储。",
                    speak_kind="comment",
                )
                tty.paste("在重开的 Gateway Token Format 会议里补充一句：边缘网关不依赖有状态会话存储。")
                tty.keys("Enter")
                req_speak = pending(lab, tty)
                tty.wait("会议补充发言", also=("边缘网关不依赖有状态会话存储", "后续责任人"))
                approve_plan(lab, api, tty, req_speak, "E4-MTG-SPEAK")

                # Propose `takeover` on `mtg_2`, concurrently amend question so stale takeover cannot overwrite it (O37),
                # then approve the refreshed takeover!
                api.plan_args = dict(
                    action="takeover",
                    project="alpha",
                    meeting=mtg_2,
                    conclusion="采用 PASETO v4.public",
                    basis="避免 JWT alg 混淆并满足无状态验签",
                    conditions="统一使用 Ed25519 公钥轮换清单",
                )
                tty.paste("直接接管并裁定 Gateway Token Format 会议：采用 PASETO v4.public。")
                tty.keys("Enter")
                req_take_1 = pending(lab, tty)
                tty.wait("接管并裁定会议", also=("可用状态", "采用 PASETO v4.public", "后续责任人"))

                m2_cur = lab.work("alpha", action="meeting.get", meeting_id=mtg_2, expected_instance=alpha_uid)
                lab.work(
                    "alpha",
                    action="meeting.amend",
                    expected_instance=alpha_uid,
                    meeting_id=mtg_2,
                    question_id=m2_cur["question"]["question_id"],
                    revision=m2_cur["question"]["revision"],
                    question="PASETO v4.public or mTLS?",
                    impact="Edge gateway auth envelope",
                    options=["PASETO v4.public", "mTLS"],
                    request_id=nonce(),
                )
                tty.keys("1", "Enter")
                tty.wait("前提已变", timeout=30)
                assert lab.work("alpha", action="meeting.get", meeting_id=mtg_2, expected_instance=alpha_uid)["phase"] != "CLOSED"

                req_take_2 = pending(lab, tty)
                tty.wait("PASETO v4.public or mTLS?")
                take_rec = approve_plan(lab, api, tty, req_take_2, "E4-MTG-TAKEOVER")
                assert take_rec["result"]["phase"] == "CLOSED"

                root_final = next(o for o in lab.board("alpha")["orders"] if o["id"] == root_goal)
                assert not root_final.get("meeting_waits")
                assert root_final["decisions"][0]["conclusion"] == "采用 PASETO v4.public"

                # Recheck closed meeting receipt via `chat_follow(action="status")`:
                api.step = "follow_status"
                api.follow_req_id = req_take_2["id"]
                ask_done(lab, api, tty, "核对刚才接管会议方案的最终回执。", "E4-MTG-FOLLOW")
                assert obs["follow_status"]["live_status"]["current_meeting_phase"] == "CLOSED"
                assert obs["follow_status"]["current_state_changed"] is False

            assert lab.board("alpha")["stopped"]
            assert not lead_host.posts and not zhou_host.posts and chen_host.checked == 1
            print("M68 E4 messages_meetings_chat: ALL O08/O09/O35/O36/O37 CHECKS PASSED")


if __name__ == "__main__":
    verify_messages_order_questions_and_meetings()
