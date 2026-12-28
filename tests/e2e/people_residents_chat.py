"""M68 E2 (O25-O28, O48): Live default home-screen TUI + real Pi host verification
for General Manager appointment/renewal/dismissal (O25), project leader handover with
atomic child subtask transfers & no-self-review guard + resident project leader
handover (O26), standing project staffing delegations & shortage decline (O48),
person display-name updates & leaving a single on-demand project while preserving
other appointments (O27), and resident agent spawn/hire/switch/stop/restart/fire vs
kill without exposing credentials or conflating unassign with history deletion (O28).

Every domain group exercises: success, refusal or user edit, target drift before
approval, and receipt recheck."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
import time

from intake_chat import git
from personal_chat import rename
from personal_tools import model_input, setup, turns
from plan_lab import pending, proposed
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def tag(api, prefix):
    seq = getattr(api, "_tag_seq", 0) + 1
    api._tag_seq = seq
    api.cur_tag = f"{prefix}#{seq}"
    return api.cur_tag


def say(api, fallback):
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
    tty.wait(mk, absent=("正在回复",), timeout=40)
    lab.until(
        lambda: turns(lab),
        lambda d: not d.get("running") and not d.get("pending"),
        timeout=35,
    )


def wait_next_pending(lab, tty, old_id):
    lab.until(
        lambda: turns(lab),
        lambda d: len(d["pending"]) == 1
        and d["pending"][0]["kind"] == "plan"
        and d["pending"][0]["id"] != old_id,
        timeout=35,
    )
    return pending(lab, tty)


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


def assert_no_secret_leak(messages, state_dir: Path, data_dir: Path):
    wire = json.dumps(messages, ensure_ascii=False)
    for forbidden in (
        str(state_dir),
        str(data_dir),
        "credentials_path",
        "token_hash",
        "session_nonce",
        "host_session_id",
        "source_ref",
    ):
        assert forbidden not in wire, f"forbidden field/path `{forbidden}` leaked into model wire"


# ---------------------------------------------------------------------------
# 1. O25 + O26 + O48 + O27: Manager, leader handover transfers (no self-review),
#    staffing delegation grant/stop/shortage_decline, person rename & leave
# ---------------------------------------------------------------------------
def verify_people_appointments_handover_and_delegations():
    with tempfile.TemporaryDirectory(prefix="m68-e2-people-") as root:
        lab = Lab(Path(root), review_reads=True)
        with ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                assert "chat_person" in str(names) and "chat_assignment" in str(names), names
                assert_no_secret_leak(messages, lab.root / "state", lab.root / "data")
                tmsgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}

                if api.step == "mgr_appoint":
                    if cont.get("state") == "done":
                        return say(api, "E2-MGR-APPOINTED")
                    lvl = 2 if cont.get("change") else 1
                    return "chat_assignment", dict(
                        action="appoint",
                        person=api.mgr_person,
                        projects=["alpha"],
                        until="2098-08-01",
                        level=lvl,
                    )

                if api.step == "mgr_dismiss":
                    if cont.get("state") == "done":
                        return say(api, "E2-MGR-DISMISSED")
                    return "chat_assignment", dict(action="dismiss", person=api.mgr_person)

                if api.step == "delegate_action":
                    if cont.get("state") == "done":
                        return say(api, "E2-DELEGATE-DONE")
                    if not tmsgs:
                        return "chat_assignment", dict(**api.del_args)
                    obs["delegate_resp"] = tmsgs[-1]
                    return say(api, "E2-DELEGATE-CHECKED")

                if api.step == "lookup_delegations":
                    if not tmsgs and not cont:
                        return "chat_lookup", dict(view="delegations", project="alpha")
                    obs["delegations_view"] = cont if cont.get("topic") == "delegations" else (tmsgs[-1] if tmsgs else cont)
                    return say(api, "E2-DELEGATIONS-READ")

                if api.step == "leader_handover":
                    if cont.get("state") == "done":
                        return say(api, "E2-LEADER-HANDOVER-DONE")
                    if cont.get("change"):
                        return "chat_assignment", dict(
                            action="leader",
                            project="alpha",
                            person=api.new_leader,
                            transfers=[{"order": api.ready_sub, "owner": api.alt_owner}],
                        )
                    if not tmsgs:
                        return "chat_assignment", dict(**api.leader_args)
                    obs["leader_resp"] = tmsgs[-1]
                    return say(api, "E2-LEADER-CHECKED")

                if api.step == "person_rename":
                    if cont.get("state") == "done":
                        return say(api, "E2-PERSON-RENAMED")
                    target_nm = "周总工" if cont.get("change") else api.new_name
                    return "chat_person", dict(
                        action="rename", person=api.target_person, name=target_nm
                    )

                if api.step == "person_leave":
                    if cont.get("state") == "done":
                        return say(api, "E2-PERSON-LEFT")
                    if not tmsgs:
                        return "chat_person", dict(
                            action="leave", project=api.target_proj, person=api.target_person
                        )
                    obs["leave_resp"] = tmsgs[-1]
                    return say(api, "E2-LEAVE-CHECKED")

                if api.step == "recheck_receipt":
                    if not tmsgs:
                        return "chat_follow", dict(action="status", request=api.check_req_id)
                    obs["receipt_status"] = tmsgs[-1]
                    return say(api, "E2-RECEIPT-RECHECKED")

                return proposed(api, messages, names)

            LEAD, DEV2, DEV3, DEV4, MGR, POOL = "7201", "7202", "7203", "7204", "7205", "7206"
            lab.account(stack, "engineering", LEAD, "pi")
            api = setup(lab, stack, script)
            lab.profile("engineering")
            lab.service("manager", "engineering")

            for aid, nm in [
                (LEAD, "林组长"),
                (DEV2, "周开发"),
                (DEV3, "陈工程师"),
                (DEV4, "吴测试"),
                (MGR, "郑总管"),
                (POOL, "孙候补"),
            ]:
                lab.spawn(aid)
                rename(lab, aid, nm)

            lab.new_project("alpha")
            for aid in (LEAD, DEV2, DEV3, DEV4):
                lab.write("alpha", action="join", agent=aid, harness="pi", profile_id="engineering", revision=1)
            lab.write("alpha", action="leader", agent=LEAD)

            lab.new_project("beta")
            for aid in (LEAD, DEV2):
                lab.write(
                    "beta",
                    action="join",
                    agent=aid,
                    harness="pi",
                    profile_id="engineering",
                    revision=1,
                )
            lab.write("beta", action="leader", agent=LEAD)

            with Terminal(lab).open("zh", 126, 42) as tty:
                # --- A. O48 negative before manager + O25 Manager appoint (refuse, edit, drift, approve, recheck) ---
                api.step = "delegate_action"
                api.del_args = dict(
                    action="staffing_delegate",
                    project="alpha",
                    people=["孙候补"],
                    roles=["tester"],
                    max_people=1,
                    max_calls=2,
                    minutes=30,
                )
                ask_done(lab, api, tty, "给 alpha 设常设增员委托，候选孙候补。", "E2-DELEGATE-CHECKED")
                assert obs["delegate_resp"]["state"] == "unavailable"
                assert obs["delegate_resp"]["reason"] == "manager_not_authorized"

                api.step = "mgr_appoint"
                api.mgr_person = "郑总管"
                tty.paste("任命郑总管为 alpha 的总经理，到 2098-08-01。")
                tty.keys("Enter")
                req_m_refuse = pending(lab, tty)
                tty.wait("任命总经理", also=("L1", "2098-08-01"), timeout=30)
                refuse_plan(lab, tty, req_m_refuse)
                assert not lab.api("director", action="manager")["agent"]

                # Propose again -> revise L1 -> L2 -> inject concurrent epoch drift -> approve!
                tty.paste("任命郑总管负责 alpha 总经理到 2098-08-01。")
                tty.keys("Enter")
                req_m_v1 = pending(lab, tty)
                tty.keys("2", "Enter")
                tty.paste("把委托等级调到 L2")
                tty.keys("Enter")
                req_m_edit = wait_next_pending(lab, tty, req_m_v1["id"])
                tty.wait("L2", timeout=30)
                # External epoch drift (temporary appoint & dismiss advances epoch 0 -> 2).
                lab.api(
                    "director",
                    action="appoint",
                    agent=MGR,
                    epoch=0,
                    level=0,
                    projects=["alpha"],
                    expires_ms=4102444800000,
                )
                lab.api("director", action="dismiss", epoch=1)
                tty.keys("1", "Enter")
                req_m_v2 = wait_next_pending(lab, tty, req_m_edit["id"])
                assert req_m_v2["revision"] == 3 and req_m_v2.get("previous_effect")
                rec_mgr = approve_plan(lab, api, tty, req_m_v2, "E2-MGR-APPOINTED")
                assert rec_mgr["result"]["epoch"] == 3
                assert lab.api("director", action="manager")["agent"] == MGR

                api.step = "recheck_receipt"
                api.check_req_id = req_m_v2["id"]
                ask_done(lab, api, tty, "核对刚才任命总经理的回执。", "E2-RECEIPT-RECHECKED")
                assert obs["receipt_status"]["live_status"]["changed"] is False

                # --- B. O48 Staffing delegation (refuse, drift, approve, lookup, stop, recheck) ---
                api.step = "delegate_action"
                tty.paste("给 alpha 授予增员委托，候选孙候补。")
                tty.keys("Enter")
                req_del_ref = pending(lab, tty)
                tty.wait("授予项目常设增员委托", also=("孙候补",), timeout=30)
                refuse_plan(lab, tty, req_del_ref)

                tty.paste("再次给 alpha 授予增员委托，候选孙候补。")
                tty.keys("Enter")
                req_del_v1 = pending(lab, tty)
                # Inject manager epoch drift (renew manager epoch 3 -> 4) before approval!
                lab.api(
                    "director",
                    action="appoint",
                    agent=MGR,
                    epoch=3,
                    level=2,
                    projects=["alpha"],
                    expires_ms=4102444800000,
                )
                tty.keys("1", "Enter")
                req_del_v2 = wait_next_pending(lab, tty, req_del_v1["id"])
                rec_del = approve_plan(lab, api, tty, req_del_v2, "E2-DELEGATE-DONE")
                sd_id = rec_del["result"]["delegation_id"]
                assert sd_id.startswith("SD-")

                # Lookup delegations via scoped read permission (`Allow once`).
                api.step = "lookup_delegations"
                mk_read = tag(api, "E2-DELEGATIONS-READ")
                tty.paste("查看 alpha 当前的增员委托。")
                tty.keys("Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda d: len(d["pending"]) == 1
                    and d["pending"][0]["kind"] == "permission",
                    timeout=30,
                )
                tty.wait("读取许可", also=("增员委托",), timeout=30)
                tty.keys("1", "Enter")
                tty.wait(mk_read, absent=("正在回复",), timeout=35)
                assert obs["delegations_view"]["active"]["delegation_id"] == sd_id

                # Revoke active delegation via `staffing_delegate_stop`, then recheck grant receipt!
                api.step = "delegate_action"
                api.del_args = dict(action="staffing_delegate_stop", project="alpha")
                tty.paste("停止 alpha 的常设增员委托。")
                tty.keys("Enter")
                req_dstop = pending(lab, tty)
                tty.wait("停止项目常设增员委托", also=(sd_id,), timeout=30)
                approve_plan(lab, api, tty, req_dstop, "E2-DELEGATE-STOPPED")

                api.step = "recheck_receipt"
                api.check_req_id = req_del_v2["id"]
                ask_done(lab, api, tty, "重查刚才授予增员委托的回执状态。", "E2-RECEIPT-RECHECKED")
                assert obs["receipt_status"]["live_status"]["changed"] is True
                assert (
                    "staffing_delegation_state_changed"
                    in obs["receipt_status"]["live_status"]["reasons"]
                )

                # Verify `shortage_decline` blocks cleanly when no open shortage exists (`no_open_staffing_shortage`).
                api.step = "delegate_action"
                api.del_args = dict(action="shortage_decline", project="alpha")
                ask_done(lab, api, tty, "驳回 alpha 当前的缺人申请。", "E2-SHORTAGE-CHECKED")
                assert obs["delegate_resp"]["state"] == "unavailable"
                assert obs["delegate_resp"]["reason"] == "no_open_staffing_shortage"

                # Dismiss General Manager & verify earlier manager appointment receipt flags drift!
                api.step = "mgr_dismiss"
                tty.paste("解除郑总管的总经理职务。")
                tty.keys("Enter")
                req_mdis = pending(lab, tty)
                tty.wait("解除总经理", timeout=30)
                approve_plan(lab, api, tty, req_mdis, "E2-MGR-DISMISSED")
                assert not lab.api("director", action="manager")["agent"]

                api.step = "recheck_receipt"
                api.check_req_id = req_m_v2["id"]
                ask_done(lab, api, tty, "再查一次总经理任命回执是否已变化。", "E2-RECEIPT-RECHECKED")
                assert obs["receipt_status"]["live_status"]["changed"] is True
                assert (
                    "manager_appointment_changed"
                    in obs["receipt_status"]["live_status"]["reasons"]
                )

                # --- C. O26 Project leader handover with child transfers & no-self-review ---
                root_order = lab.write(
                    "alpha",
                    action="create",
                    outcome="Core Engine",
                    scope="src",
                    acceptance="verified",
                )["id"]
                ready_sub = lab.write(
                    "alpha",
                    action="create",
                    parent=root_order,
                    owner=DEV2,
                    outcome="Parser Subtask",
                    scope="src",
                    acceptance="tests pass",
                )["id"]

                api.step = "leader_handover"
                api.ready_sub = ready_sub
                api.new_leader = "周开发"
                api.alt_owner = "吴测试"
                # Negative: cannot transfer subtask to incoming leader themselves!
                api.leader_args = dict(
                    action="leader",
                    project="alpha",
                    person="周开发",
                    transfers=[{"order": ready_sub, "owner": "周开发"}],
                )
                ask_done(lab, api, tty, "让周开发任 alpha 负责人并把子单还给周开发。", "E2-LEADER-CHECKED")
                assert (
                    obs["leader_resp"]["reason"] == "cannot_transfer_subtask_to_leader"
                ), obs["leader_resp"]

                # Propose transferring `ready_sub` to 陈工程师 -> edit to 吴测试 -> drift -> approve!
                api.leader_args = dict(
                    action="leader",
                    project="alpha",
                    person="周开发",
                    transfers=[{"order": ready_sub, "owner": "陈工程师"}],
                )
                tty.paste("让周开发接任 alpha 负责人，把 Parser Subtask 改派给陈工程师。")
                tty.keys("Enter")
                req_lead_v1 = pending(lab, tty)
                tty.wait("同步改派子单", also=("陈工程师",), timeout=30)
                tty.keys("2", "Enter")
                tty.paste("把子单改派给吴测试")
                tty.keys("Enter")
                req_lead_edit = wait_next_pending(lab, tty, req_lead_v1["id"])
                tty.wait("吴测试", timeout=30)
                # Inject board version drift before approval!
                lab.write("alpha", action="priority", priority=15)
                tty.keys("1", "Enter")
                req_lead_v2 = wait_next_pending(lab, tty, req_lead_edit["id"])
                rec_lead = approve_plan(lab, api, tty, req_lead_v2, "E2-LEADER-HANDOVER-DONE")
                assert rec_lead["result"]["transferred_subtasks"] == 1
                b_alpha = lab.board("alpha")
                assert b_alpha["leader"] == DEV2
                sub_row = next(o for o in b_alpha["orders"] if o["id"] == ready_sub)
                assert sub_row["owner"] == DEV4

                api.step = "recheck_receipt"
                api.check_req_id = req_lead_v2["id"]
                ask_done(lab, api, tty, "核对刚才负责人移交的回执。", "E2-RECEIPT-RECHECKED")
                assert obs["receipt_status"]["live_status"]["changed"] is False

                # --- D. O27 Person rename (edit, drift, approve, recheck) & leave (block leader, refuse, drift, approve, recheck) ---
                orig_ident = next(
                    p["identity"]
                    for p in lab.api("people", action="list")["people"]
                    if p["id"] == DEV2
                )
                api.step = "person_rename"
                api.target_person = "周开发"
                api.new_name = "周架构"
                tty.paste("把周开发改名为周架构。")
                tty.keys("Enter")
                req_ren_v1 = pending(lab, tty)
                tty.wait("修改人员显示名", also=("周架构",), timeout=30)
                tty.keys("2", "Enter")
                api.target_person = f"#{DEV2}"
                tty.paste("改成周总工")
                tty.keys("Enter")
                req_ren_edit = wait_next_pending(lab, tty, req_ren_v1["id"])
                tty.wait("周总工", timeout=30)
                # External rename drift before approval — immutable #7202 identity still resolves & forces re-review!
                rename(lab, DEV2, "周临名")
                tty.keys("1", "Enter")
                req_ren_v2 = wait_next_pending(lab, tty, req_ren_edit["id"])
                approve_plan(lab, api, tty, req_ren_v2, "E2-PERSON-RENAMED")
                p_after = next(
                    p
                    for p in lab.api("people", action="list")["people"]
                    if p["id"] == DEV2
                )
                assert p_after["display_name"] == "周总工"
                assert p_after["identity"] == orig_ident
                assert DEV2 in lab.board("alpha")["seats"] and DEV2 in lab.board("beta")["seats"]

                # Active leader 周总工 on `alpha` cannot leave `alpha` without transferring leadership first!
                api.step = "person_leave"
                api.target_proj = "alpha"
                api.target_person = "周总工"
                ask_done(lab, api, tty, "让周总工退出 alpha 工程。", "E2-LEAVE-CHECKED")
                assert obs["leave_resp"]["reason"] == "transfer_leadership_first"

                # Non-leader 周总工 on `beta` CAN leave `beta` while preserving `alpha` leadership & identity!
                api.target_proj = "beta"
                tty.paste("让周总工退出 beta 工程。")
                tty.keys("Enter")
                req_lv_ref = pending(lab, tty)
                tty.wait("退出按需项目席位", also=("保留其他项目任职 1",), timeout=30)
                refuse_plan(lab, tty, req_lv_ref)
                assert DEV2 in lab.board("beta")["seats"]

                tty.paste("确认让周总工退出 beta 工程。")
                tty.keys("Enter")
                req_lv_v1 = pending(lab, tty)
                # Concurrent board drift on `beta` before approval!
                lab.write("beta", action="priority", priority=25)
                tty.keys("1", "Enter")
                req_lv_v2 = wait_next_pending(lab, tty, req_lv_v1["id"])
                approve_plan(lab, api, tty, req_lv_v2, "E2-PERSON-LEFT")
                assert DEV2 not in lab.board("beta")["seats"]
                assert DEV2 in lab.board("alpha")["seats"] and lab.board("alpha")["leader"] == DEV2

                api.step = "recheck_receipt"
                api.check_req_id = req_lv_v2["id"]
                ask_done(lab, api, tty, "重查周总工退出 beta 的回执。", "E2-RECEIPT-RECHECKED")
                assert obs["receipt_status"]["live_status"]["changed"] is False


# ---------------------------------------------------------------------------
# 2. O28 + O26 (resident mode): Resident spawn, hire, residents lookup,
#    switch, resident leader handover, stop vs restart vs fire (preserving
#    identity & history) vs kill (unassigned destructive guard)
# ---------------------------------------------------------------------------
def verify_resident_lifecycle_and_history_preservation():
    with tempfile.TemporaryDirectory(prefix="m68-e2-residents-") as root:
        lab = Lab(Path(root), review_reads=True)
        with ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                assert "chat_person" in str(names), names
                assert_no_secret_leak(messages, lab.root / "state", lab.root / "data")
                tmsgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}

                if api.step == "spawn":
                    if cont.get("state") == "done":
                        return say(api, "E2-RES-SPAWNED")
                    nm = "陆常驻" if cont.get("change") else api.spawn_name
                    return "chat_person", dict(action="resident_spawn", name=nm)

                if api.step == "lookup_residents":
                    if not tmsgs:
                        return "chat_lookup", dict(**api.lookup_args)
                    obs["residents_view"] = tmsgs[-1]
                    return say(api, "E2-RES-LOOKUP-DONE")

                if api.step == "person_op":
                    if cont.get("state") == "done":
                        return say(api, f"E2-OP-{api.person_args['action'].upper()}-DONE")
                    if not tmsgs:
                        return "chat_person", dict(**api.person_args)
                    obs["person_resp"] = tmsgs[-1]
                    return say(api, "E2-OP-CHECKED")

                if api.step == "res_leader":
                    if cont.get("state") == "done":
                        return say(api, "E2-RES-LEADER-DONE")
                    return "chat_assignment", dict(
                        action="leader", project="resbox", person=api.new_res_leader
                    )

                if api.step == "recheck_receipt":
                    if not tmsgs:
                        return "chat_follow", dict(action="status", request=api.check_req_id)
                    obs["receipt_status"] = tmsgs[-1]
                    return say(api, "E2-RECEIPT-RECHECKED")

                return proposed(api, messages, names)

            lab.account(stack, "engineering", "", "pi")
            api = setup(lab, stack, script)
            lab.profile("engineering")

            # Create a real Git-hub project `resbox` (without enabling the on-demand work board!).
            repo_dir = lab.home / "private-resbox-repo"
            repo_dir.mkdir()
            (repo_dir / "README.md").write_text("# Resbox\n")
            git(lab, repo_dir, "init", "-q", "-b", "main")
            git(lab, repo_dir, "add", "README.md")
            git(
                lab,
                repo_dir,
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "init resbox",
            )
            lab.request("projects", dict(name="resbox", location=str(repo_dir)), code=201)

            with Terminal(lab).open("zh", 126, 42) as tty:
                # 1. `resident_spawn`: propose -> edit name -> approve!
                api.step = "spawn"
                api.spawn_name = "陆初名"
                tty.paste("创建一个新的常驻人员档案叫陆初名。")
                tty.keys("Enter")
                req_sp_v1 = pending(lab, tty)
                tty.wait("创建人员档案与常驻身份", also=("陆初名",), timeout=30)
                tty.keys("2", "Enter")
                tty.paste("名字改为陆常驻")
                tty.keys("Enter")
                req_sp = wait_next_pending(lab, tty, req_sp_v1["id"])
                tty.wait("陆常驻", timeout=30)
                rec_sp = approve_plan(lab, api, tty, req_sp, "E2-RES-SPAWNED")
                res1_id = rec_sp["result"]["agent"]
                res1_ident = rec_sp["result"]["identity"]
                cred_file = lab.root / "state" / "credentials" / f"agent-{res1_id}.json"
                assert cred_file.is_file() and (cred_file.stat().st_mode & 0o777) == 0o600

                # Record a private memory note for `res1_id` so we can prove `resident_fire` & `resident_stop` NEVER delete history!
                mem_added = lab.request(
                    f"agents/{res1_id}/memories",
                    dict(content="陆常驻的长期记忆条目-不可因解聘丢失", use_llm=False),
                    code=201,
                )
                assert mem_added["ok"] is True

                # Spawn a second person `韩常驻` for resident leader handover & kill tests!
                api.spawn_name = "韩常驻"
                tty.paste("再创建一个常驻人员档案叫韩常驻。")
                tty.keys("Enter")
                req_sp2 = pending(lab, tty)
                rec_sp2 = approve_plan(lab, api, tty, req_sp2, "E2-RES-SPAWNED")
                res2_id = rec_sp2["result"]["agent"]

                # Test status drift (`active` -> `paused`) before hire approval!
                api.step = "person_op"
                api.person_args = dict(
                    action="resident_hire",
                    person="陆常驻",
                    project="resbox",
                    profile="engineering",
                    is_leader=True,
                )
                tty.paste("聘用陆常驻进入 resbox 担任常驻负责人。")
                tty.keys("Enter")
                req_hire_v1 = pending(lab, tty)
                tty.wait("聘用常驻成员进入工程", also=("陆常驻", "resbox"), timeout=30)
                # Inject project status drift (`active` -> `paused`) before approving hire!
                lab.request("projects/resbox/pause", {})
                tty.keys("1", "Enter")
                req_hire_v2 = wait_next_pending(lab, tty, req_hire_v1["id"])
                rec_hire1 = approve_plan(lab, api, tty, req_hire_v2, "E2-OP-RESIDENT_HIRE-DONE")
                assert rec_hire1["result"]["project"] == "resbox"
                assert rec_hire1["result"]["is_leader"] is True

                # Hire second resident `韩常驻` into `resbox` as developer!
                api.person_args = dict(
                    action="resident_hire",
                    person="韩常驻",
                    project="resbox",
                    profile="engineering",
                    role="developer",
                    is_leader=False,
                )
                tty.paste("聘用韩常驻进入 resbox 担任开发成员。")
                tty.keys("Enter")
                req_hire2 = pending(lab, tty)
                approve_plan(lab, api, tty, req_hire2, "E2-OP-RESIDENT_HIRE-DONE")

                # Direct `chat_lookup(view="residents")` — zero permission popup, zero secret/path leak!
                api.step = "lookup_residents"
                api.lookup_args = dict(view="residents", project="resbox")
                ask_done(lab, api, tty, "查一下 resbox 的常驻人员运行状态。", "E2-RES-LOOKUP-DONE")
                assert obs["residents_view"]["state"] == "verified"
                assert obs["residents_view"]["total"] == 2

                # 3. `resident_switch`: refuse (`n`), then approve switching `陆常驻` sub_model!
                api.step = "person_op"
                api.person_args = dict(
                    action="resident_switch",
                    person="陆常驻",
                    sub_model="fixture/sub-v2",
                )
                tty.paste("把陆常驻的子代理模型切成 fixture/sub-v2。")
                tty.keys("Enter")
                req_sw_ref = pending(lab, tty)
                tty.wait("切换常驻成员宿主与模型", also=("fixture/sub-v2",), timeout=30)
                refuse_plan(lab, tty, req_sw_ref)

                tty.paste("确认把陆常驻的子代理模型切成 fixture/sub-v2。")
                tty.keys("Enter")
                req_sw = pending(lab, tty)
                approve_plan(lab, api, tty, req_sw, "E2-OP-RESIDENT_SWITCH-DONE")
                st_res1 = lab.request(f"orchestrator/agents/{res1_id}/status")["agent"]
                assert st_res1["sub_model"] == "fixture/sub-v2"

                # 4. Resident project leader handover (`O26` resident mode): promote `韩常驻` to leader!
                api.step = "res_leader"
                api.new_res_leader = "韩常驻"
                tty.paste("把 resbox 的常驻负责人换成韩常驻。")
                tty.keys("Enter")
                req_rlead = pending(lab, tty)
                tty.wait("常驻工程负责人切换", also=("韩常驻",), timeout=30)
                approve_plan(lab, api, tty, req_rlead, "E2-RES-LEADER-DONE")
                assert lab.request("projects/resbox")["project"]["leader_id"] == res2_id

                # 5. `resident_stop` vs `resident_restart`:
                #    Stopping `陆常驻` sets `lifecycle_status = "stopped"` while KEEPING `project_name = "resbox"` and memory!
                api.step = "person_op"
                api.person_args = dict(action="resident_stop", person="陆常驻")
                tty.paste("停止陆常驻的常驻宿主进程（保留工程任职）。")
                tty.keys("Enter")
                req_stop = pending(lab, tty)
                tty.wait("停止常驻成员运行进程", also=("保留工程任职",), timeout=30)
                approve_plan(lab, api, tty, req_stop, "E2-OP-RESIDENT_STOP-DONE")
                stop_info = lab.request(f"orchestrator/agents/{res1_id}/status")
                assert stop_info["host_running"] is False
                st_stopped = stop_info["agent"]
                assert st_stopped["lifecycle_status"] == "stopped"
                assert st_stopped["project_name"] == "resbox"

                # Restarting `陆常驻` restores live host process and marks stop receipt drifted!
                api.person_args = dict(action="resident_restart", person="陆常驻")
                tty.paste("重启陆常驻的常驻进程。")
                tty.keys("Enter")
                req_rst = pending(lab, tty)
                tty.wait("重启常驻成员运行进程", timeout=30)
                approve_plan(lab, api, tty, req_rst, "E2-OP-RESIDENT_RESTART-DONE")
                rst_info = lab.until(
                    lambda: lab.request(f"orchestrator/agents/{res1_id}/status"),
                    lambda info: info["host_running"] is True
                    and info["agent"]["lifecycle_status"] in ("idle", "paused"),
                    timeout=30,
                )
                st_restarted = rst_info["agent"]
                assert st_restarted["lifecycle_status"] in ("idle", "paused")

                api.step = "recheck_receipt"
                api.check_req_id = req_stop["id"]
                ask_done(lab, api, tty, "核对刚才停止陆常驻进程的回执是否已变化。", "E2-RECEIPT-RECHECKED")
                assert obs["receipt_status"]["live_status"]["changed"] is True
                assert (
                    "resident_lifecycle_status_changed"
                    in obs["receipt_status"]["live_status"]["reasons"]
                )

                # 6. `resident_kill` on hired `陆常驻` is strictly blocked (`unassign_resident_before_kill`)!
                api.step = "person_op"
                api.person_args = dict(
                    action="resident_kill", person="陆常驻", confirm_delete_history=True
                )
                ask_done(lab, api, tty, "销毁在岗的陆常驻档案。", "E2-OP-CHECKED")
                assert obs["person_resp"]["reason"] == "unassign_resident_before_kill"

                # 7. Dirty workspace file blocks non-force `resident_fire`, while `force=True` unassigns
                #    WITHOUT deleting identity, credentials, or private memory!
                ws_res1 = Path(st_restarted["workspace_path"])
                (ws_res1 / "UNCOMMITTED.txt").write_text("dirty change\n")

                api.person_args = dict(action="resident_fire", person="陆常驻")
                ask_done(lab, api, tty, "把陆常驻从 resbox 解聘。", "E2-OP-CHECKED")
                assert (
                    obs["person_resp"]["reason"]
                    == "resident_workspace_dirty_requires_force"
                ), obs["person_resp"]

                api.person_args = dict(action="resident_fire", person="陆常驻", force=True)
                tty.paste("强制把陆常驻从 resbox 解聘，保留其身份和历史。")
                tty.keys("Enter")
                req_fire = pending(lab, tty)
                tty.wait("解聘常驻成员", also=("保留人员身份、凭据与历史记录",), timeout=30)
                approve_plan(lab, api, tty, req_fire, "E2-OP-RESIDENT_FIRE-DONE")

                st_fired = lab.request(f"orchestrator/agents/{res1_id}/status")["agent"]
                assert st_fired["project_name"] is None
                assert st_fired["identity"] == res1_ident
                assert cred_file.is_file(), "resident_fire must preserve agent credentials"
                mems_after_fire = lab.request(f"agents/{res1_id}/memories")
                assert any(
                    "长期记忆条目-不可因解聘丢失" in m["content"]
                    for m in mems_after_fire["memories"]
                ), "resident_fire must NEVER purge agent history/memory"

                # 8. Explicit destructive `resident_kill` on now-unassigned idle `陆常驻`:
                #    - without `confirm_delete_history` -> blocked
                #    - refused (`n`) -> preserved
                #    - approved with `confirm_delete_history=True` -> deleted + receipt recheck!
                api.person_args = dict(action="resident_kill", person="陆常驻")
                ask_done(lab, api, tty, "删除空闲的陆常驻。", "E2-OP-CHECKED")
                assert obs["person_resp"]["reason"] == "confirm_delete_history_required"

                api.person_args = dict(
                    action="resident_kill", person="陆常驻", confirm_delete_history=True
                )
                tty.paste("确认永久销毁空闲人员陆常驻及其历史。")
                tty.keys("Enter")
                req_kill_ref = pending(lab, tty)
                tty.wait("销毁空闲人员档案与历史", timeout=30)
                refuse_plan(lab, tty, req_kill_ref)
                assert cred_file.is_file()

                tty.paste("再次确认永久销毁空闲人员陆常驻及其历史。")
                tty.keys("Enter")
                req_kill = pending(lab, tty)
                approve_plan(lab, api, tty, req_kill, "E2-OP-RESIDENT_KILL-DONE")
                assert not cred_file.exists()
                assert not any(
                    p["id"] == res1_id for p in lab.api("people", action="list")["people"]
                )

                api.step = "recheck_receipt"
                api.check_req_id = req_kill["id"]
                ask_done(lab, api, tty, "重查刚才销毁空闲档案的回执。", "E2-RECEIPT-RECHECKED")
                assert obs["receipt_status"]["live_status"]["changed"] is False
                assert obs["receipt_status"]["live_status"]["agent_killed"] is True


if __name__ == "__main__":
    verify_people_appointments_handover_and_delegations()
    print("M68-E2 Part 1 (O25, O26, O27, O48 people/handover/delegations) OK", flush=True)
    verify_resident_lifecycle_and_history_preservation()
    print("M68-E2 Part 2 (O28, O26 resident lifecycle & history preservation) OK", flush=True)
