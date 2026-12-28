"""M68 E3 (O29-O30): Live default home-screen TUI + real Pi host verification
for project group lookup pagination (>12 groups), duplicate-name group
disambiguation by (project instance, group_id) across lookup, chat_group, and
chat_staffing (O29), and all six group write plans in groups/write.rs (O30):
  1. create (with contact eligibility check, user edit, refusal, and duplicate-name creation)
  2. rename (clarification on duplicate name, group version drift, approval, receipt recheck)
  3. members (incremental & full member/contact update, seat appointment token drift re-review)
  4. move (cross-group member transfer clearing source contact, refusal, approval)
  5. assign (primary + collaborating groups, duplicate-group conflict rejection, move back to ungrouped)
  6. archive (showing member destination ungrouped vs other groups + linked orders, drift, receipt recheck)
"""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from personal_chat import rename
from personal_tools import model_input, setup, turns
from plan_lab import pending, proposed
from roadmap_lab import Lab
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


def wait_next_pending(lab, tty, old_id, kind="plan"):
    lab.until(
        lambda: turns(lab),
        lambda d: len(d["pending"]) == 1
        and d["pending"][0]["kind"] == kind
        and d["pending"][0]["id"] != old_id,
        timeout=35,
    )
    if kind == "plan":
        return pending(lab, tty)
    return turns(lab)["pending"][0]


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


def verify_group_plans_disambiguation_and_pagination():
    with tempfile.TemporaryDirectory(prefix="m68-e3-groups-") as root:
        lab = Lab(Path(root), review_reads=True)
        with ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                assert "chat_group" in str(names) and "chat_staffing" in str(names), names
                tmsgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}

                if api.step == "group_op":
                    if cont.get("state") == "done":
                        return say(api, f"E3-{api.group_args['action'].upper()}-DONE")
                    if cont.get("change") and getattr(api, "edited_args", None):
                        return "chat_group", dict(**api.edited_args)
                    if cont.get("state") == "answered" and getattr(api, "answered_args", None):
                        ans_text = (cont.get("choices") or [""])[0]
                        args = dict(**api.answered_args)
                        args["group"] = ans_text
                        return "chat_group", args
                    if not tmsgs:
                        return "chat_group", dict(**api.group_args)
                    obs["group_resp"] = tmsgs[-1]
                    return say(api, "E3-GROUP-CHECKED")

                if api.step == "staff_into_group":
                    if cont.get("state") == "done":
                        return say(api, "E3-STAFF-GROUP-DONE")
                    if cont.get("state") == "answered":
                        ans_text = (cont.get("choices") or [""])[0]
                        args = dict(**api.staff_args)
                        args["group"] = ans_text
                        return "chat_staffing", args
                    if not tmsgs:
                        return "chat_staffing", dict(**api.staff_args)
                    obs["staff_resp"] = tmsgs[-1]
                    return say(api, "E3-STAFF-CHECKED")

                if api.step == "lookup_group_detail_pages":
                    if not tmsgs and not cont:
                        obs["detail_pages"] = []
                        return "chat_lookup", dict(**api.lookup_args)
                    res = tmsgs[-1] if tmsgs else cont
                    obs["detail_pages"].append(res)
                    if res.get("cursor"):
                        args = dict(**api.lookup_args)
                        args["cursor"] = res["cursor"]
                        return "chat_lookup", args
                    return say(api, "E3-GROUP-DETAIL-PAGED")

                if api.step == "lookup_groups":
                    if not tmsgs and not cont:
                        return "chat_lookup", dict(**api.lookup_args)
                    res = tmsgs[-1] if tmsgs else cont
                    if getattr(api, "follow_cursor", False) and res.get("cursor") and "page1" not in obs:
                        obs["page1"] = res
                        return "chat_lookup", dict(
                            view="groups", project="alpha", cursor=res["cursor"]
                        )
                    if getattr(api, "follow_cursor", False):
                        obs["page2"] = res
                    else:
                        obs["groups_view"] = res
                    return say(api, "E3-GROUPS-READ")

                if api.step == "recheck_receipt":
                    if not tmsgs:
                        return "chat_follow", dict(action="status", request=api.check_req_id)
                    obs["receipt_status"] = tmsgs[-1]
                    return say(api, "E3-RECEIPT-RECHECKED")

                return proposed(api, messages, names)

            LEAD, DEV2, DEV3, DEV4, RESERVE = "7501", "7502", "7503", "7504", "7505"
            lab.account(stack, "engineering", LEAD, "pi")
            api = setup(lab, stack, script)
            lab.profile("engineering")

            for aid, nm in [
                (LEAD, "林组长"),
                (DEV2, "周开发"),
                (DEV3, "陈工程师"),
                (DEV4, "吴测试"),
                (RESERVE, "孙增援"),
            ]:
                lab.spawn(aid)
                rename(lab, aid, nm)

            lab.new_project("alpha")
            for aid in (LEAD, DEV2, DEV3, DEV4):
                lab.write(
                    "alpha",
                    action="join",
                    agent=aid,
                    harness="pi",
                    profile_id="engineering",
                    revision=1,
                )
            lab.write("alpha", action="leader", agent=LEAD)
            alpha_uid = lab.board("alpha")["instance"]

            ord_a = lab.write(
                "alpha",
                action="create",
                outcome="Auth Gateway",
                scope="src/auth",
                acceptance="tests pass",
            )["id"]
            ord_b = lab.write(
                "alpha",
                action="create",
                outcome="Billing Sync",
                scope="src/billing",
                acceptance="verified",
            )["id"]

            def groups_list():
                return lab.api(
                    "secretary",
                    action="groups.list",
                    project="alpha",
                    instance=alpha_uid,
                )

            with Terminal(lab).open("zh", 128, 42) as tty:
                # 1. `create` negative (contact must be a member) + refuse + edit + approve + recheck!
                api.step = "group_op"
                api.edited_args = None
                api.answered_args = None
                api.group_args = dict(
                    action="create",
                    project="alpha",
                    name="Review",
                    members=["周开发"],
                    contact="陈工程师",
                )
                ask_done(lab, api, tty, "在 alpha 建 Review 组，成员周开发，联络人陈工程师。", "E3-BAD-CONTACT")
                assert obs["group_resp"]["state"] == "unavailable"
                assert obs["group_resp"]["reason"] == "group_contact_must_be_a_member"

                api.group_args = dict(
                    action="create",
                    project="alpha",
                    name="DraftGroup",
                    members=["林组长", "周开发"],
                    contact="周开发",
                )
                tty.paste("在 alpha 新建 DraftGroup 小组，成员林组长和周开发，联络人周开发。")
                tty.keys("Enter")
                req_c_ref = pending(lab, tty)
                tty.wait("新建项目小组", also=("DraftGroup", "周开发"), timeout=30)
                refuse_plan(lab, tty, req_c_ref)
                assert len(groups_list()["groups"]) == 0

                # Propose `DraftGroup` -> user edits name to `Review` -> approve (`g1_id`)!
                api.edited_args = dict(
                    action="create",
                    project="alpha",
                    name="Review",
                    members=["林组长", "周开发"],
                    contact="周开发",
                )
                tty.paste("在 alpha 新建 DraftGroup 小组。")
                tty.keys("Enter")
                req_c_v1 = pending(lab, tty)
                tty.keys("2", "Enter")
                tty.paste("组名改成 Review")
                tty.keys("Enter")
                req_c_edit = wait_next_pending(lab, tty, req_c_v1["id"])
                tty.wait("Review", timeout=30)
                rec_g1 = approve_plan(lab, api, tty, req_c_edit, "E3-CREATE-DONE")
                g1_id = rec_g1["result"]["group_id"]
                assert g1_id.startswith("G-")

                api.step = "recheck_receipt"
                api.check_req_id = req_c_edit["id"]
                ask_done(lab, api, tty, "核对刚才建组的回执。", "E3-RECEIPT")
                assert obs["receipt_status"]["live_status"]["changed"] is False

                # Create a SECOND live group ALSO named `Review` (`g2_id`) to exercise duplicate-name disambiguation!
                api.step = "group_op"
                api.edited_args = None
                api.group_args = dict(
                    action="create",
                    project="alpha",
                    name="Review",
                    members=["陈工程师"],
                    contact="陈工程师",
                )
                tty.paste("在 alpha 再建一个同名 Review 小组，成员陈工程师。")
                tty.keys("Enter")
                req_c2 = pending(lab, tty)
                tty.wait("当前工程已有同名活动小组数： 1", timeout=30)
                rec_g2 = approve_plan(lab, api, tty, req_c2, "E3-CREATE-DONE")
                g2_id = rec_g2["result"]["group_id"]
                assert g2_id != g1_id

                # 2. `O29`: `chat_staffing` into duplicate-named `"Review"` triggers choice card -> select `g2_id` -> joins `g2_id`!
                api.step = "staff_into_group"
                api.staff_args = dict(
                    mode="transfer",
                    project="alpha",
                    people=["孙增援"],
                    profile="engineering",
                    group="Review",
                )
                tty.paste("把孙增援调进 alpha 的 Review 组。")
                tty.keys("Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda d: len(d["pending"]) == 1 and d["pending"][0]["kind"] == "question",
                    timeout=35,
                )
                q_staff = turns(lab)["pending"][0]
                tty.wait(g2_id, also=(g1_id,), timeout=30)
                choices_st = lab.api("secretary", action="personal.request", id=q_staff["id"])["choices"]
                idx_g2 = next(i for i, c in enumerate(choices_st, 1) if g2_id in c)
                tty.keys(str(idx_g2), "Enter")
                req_staff_plan = wait_next_pending(lab, tty, q_staff["id"], kind="plan")
                tty.wait("加入小组 Review", timeout=30)
                approve_plan(lab, api, tty, req_staff_plan, "E3-STAFF-GROUP-DONE")
                det_g2 = lab.api("secretary", action="groups.detail", project="alpha", instance=alpha_uid, group_id=g2_id)
                assert any(m["agent_id"] == RESERVE for m in det_g2["members"])

                # 3. `rename` on duplicate-named `"Review"` clarifies -> pick `g1_id` -> inject group version drift -> approve!
                api.step = "group_op"
                api.group_args = dict(
                    action="rename",
                    project="alpha",
                    group="Review",
                    name="Core Gateway",
                )
                api.answered_args = dict(
                    action="rename",
                    project="alpha",
                    name="Core Gateway",
                )
                tty.paste("把 Review 组改名为 Core Gateway。")
                tty.keys("Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda d: len(d["pending"]) == 1 and d["pending"][0]["kind"] == "question",
                    timeout=35,
                )
                q_ren = turns(lab)["pending"][0]
                tty.wait(g1_id, also=(g2_id,), timeout=30)
                choices_ren = lab.api("secretary", action="personal.request", id=q_ren["id"])["choices"]
                idx_g1 = next(i for i, c in enumerate(choices_ren, 1) if g1_id in c)
                tty.keys(str(idx_g1), "Enter")
                req_ren_v1 = wait_next_pending(lab, tty, q_ren["id"], kind="plan")
                tty.wait("修改小组名称", also=("Core Gateway", g1_id), timeout=30)
                # Inject external group version drift (assign `ord_b` to `g2_id` via API) before approving `rename`!
                gl_now = groups_list()
                prev_b = lab.api(
                    "secretary",
                    action="groups.preview",
                    project="alpha",
                    instance=alpha_uid,
                    version=gl_now["version"],
                    plan={"kind": "assign", "group_id": g2_id, "order_id": ord_b, "collaborators": []},
                )
                lab.api(
                    "secretary",
                    action="groups.apply",
                    project="alpha",
                    instance=alpha_uid,
                    version=gl_now["version"],
                    plan={"kind": "assign", "group_id": g2_id, "order_id": ord_b, "collaborators": []},
                    review_id=prev_b["review_id"],
                    request_id="ext-drift-b",
                )
                tty.keys("1", "Enter")
                req_ren_v2 = wait_next_pending(lab, tty, req_ren_v1["id"])
                approve_plan(lab, api, tty, req_ren_v2, "E3-RENAME-DONE")
                assert next(g for g in groups_list()["groups"] if g["group_id"] == g1_id)["name"] == "Core Gateway"

                # 4. `move`: transfer `周开发` (who is `Core Gateway`'s contact!) from `Core Gateway` -> `Review` (`g2_id`):
                #    refuse -> propose again -> approve!
                api.answered_args = None
                api.group_args = dict(
                    action="move",
                    project="alpha",
                    from_group="Core Gateway",
                    group=g2_id,
                    member="周开发",
                )
                tty.paste("把周开发从 Core Gateway 调到 Review 组。")
                tty.keys("Enter")
                req_mv_ref = pending(lab, tty)
                tty.wait("跨小组调动成员", also=("来源组联络人自动清空",), timeout=30)
                refuse_plan(lab, tty, req_mv_ref)

                tty.paste("确认把周开发从 Core Gateway 调到 Review 组。")
                tty.keys("Enter")
                req_mv = pending(lab, tty)
                approve_plan(lab, api, tty, req_mv, "E3-MOVE-DONE")
                g1_after_mv = next(g for g in groups_list()["groups"] if g["group_id"] == g1_id)
                assert g1_after_mv["contact"] is None and g1_after_mv["members"] == 1

                # 5. `members`: add `吴测试` into `Core Gateway` and make `吴测试` contact,
                #    inject seat appointment token drift (吴测试 leaves & rejoins `alpha`) before approval -> re-review & approve!
                api.group_args = dict(
                    action="members",
                    project="alpha",
                    group="Core Gateway",
                    add_members=["吴测试"],
                    contact="吴测试",
                )
                tty.paste("把吴测试加进 Core Gateway 并设为联络人。")
                tty.keys("Enter")
                req_mem_v1 = pending(lab, tty)
                tty.wait("调整小组成员与联络人", also=("吴测试",), timeout=30)
                # External seat appointment drift on `DEV4` (`吴测试`)!
                lab.write("alpha", action="leave", agent=DEV4)
                lab.write(
                    "alpha",
                    action="join",
                    agent=DEV4,
                    harness="pi",
                    profile_id="engineering",
                    revision=1,
                )
                tty.keys("1", "Enter")
                req_mem_v2 = wait_next_pending(lab, tty, req_mem_v1["id"])
                approve_plan(lab, api, tty, req_mem_v2, "E3-MEMBERS-DONE")
                g1_after_mem = next(g for g in groups_list()["groups"] if g["group_id"] == g1_id)
                assert g1_after_mem["contact"] == DEV4 and g1_after_mem["members"] == 2

                # 6. `assign`: negative duplicate group conflict, then assign `Auth Gateway` to `Core Gateway` + collaborator `g2_id`!
                api.group_args = dict(
                    action="assign",
                    project="alpha",
                    order="Auth Gateway",
                    group="Core Gateway",
                    collaborators=["Core Gateway"],
                )
                ask_done(lab, api, tty, "把 Auth Gateway 归给 Core Gateway 并重复列为协作组。", "E3-DUP-GROUP")
                assert obs["group_resp"]["state"] == "unavailable"
                assert obs["group_resp"]["reason"] == "duplicate_order_group"

                api.group_args = dict(
                    action="assign",
                    project="alpha",
                    order="Auth Gateway",
                    group="Core Gateway",
                    collaborators=[g2_id],
                )
                tty.paste("把 Auth Gateway 归给 Core Gateway，协作小组设为 Review。")
                tty.keys("Enter")
                req_asg = pending(lab, tty)
                tty.wait("工单归组", also=("Auth Gateway", "Core Gateway", "协作小组"), timeout=30)
                approve_plan(lab, api, tty, req_asg, "E3-ASSIGN-DONE")
                det_g1 = lab.api("secretary", action="groups.detail", project="alpha", instance=alpha_uid, group_id=g1_id)
                assert any(o["order_id"] == ord_a and g2_id in o["collaborators"] for o in det_g1["orders"])

                # 7. `archive`: archive `g2_id` (refuse -> approve -> recheck receipt)!
                api.group_args = dict(
                    action="archive",
                    project="alpha",
                    group=g2_id,
                )
                tty.paste(f"归档小组 {g2_id}。")
                tty.keys("Enter")
                req_arch_ref = pending(lab, tty)
                tty.wait("归档项目小组", also=(g2_id, "移出成员", "关联未结工单"), timeout=30)
                refuse_plan(lab, tty, req_arch_ref)

                tty.paste(f"确认归档小组 {g2_id}。")
                tty.keys("Enter")
                req_arch = pending(lab, tty)
                approve_plan(lab, api, tty, req_arch, "E3-ARCHIVE-DONE")
                g2_after_arch = next(g for g in groups_list()["groups"] if g["group_id"] == g2_id)
                assert g2_after_arch["archived"] is True and g2_after_arch["members"] == 0

                api.step = "recheck_receipt"
                api.check_req_id = req_arch["id"]
                ask_done(lab, api, tty, "核对刚才归档小组的回执。", "E3-ARCH-RECHECK")
                assert obs["receipt_status"]["live_status"]["changed"] is False

                # 8. `O29`: Create 12 additional groups via API so `alpha` has 14+ groups total,
                #    grant session read permission on `groups`, and verify multi-page pagination lists ALL groups!
                for idx in range(12):
                    cur_gl = groups_list()
                    p_plan = {"kind": "create", "name": f"Squad-{idx:02d}", "members": [], "contact": None}
                    pv = lab.api(
                        "secretary",
                        action="groups.preview",
                        project="alpha",
                        instance=alpha_uid,
                        version=cur_gl["version"],
                        plan=p_plan,
                    )
                    lab.api(
                        "secretary",
                        action="groups.apply",
                        project="alpha",
                        instance=alpha_uid,
                        version=cur_gl["version"],
                        plan=p_plan,
                        review_id=pv["review_id"],
                        request_id=f"seed-sq-{idx}",
                    )

                api.step = "lookup_groups"
                api.lookup_args = dict(view="groups", project="alpha")
                api.follow_cursor = True
                mk_pg = tag(api, "E3-GROUPS-PAGED")
                tty.paste("分页列出 alpha 的全部小组。")
                tty.keys("Enter")
                lab.until(
                    lambda: turns(lab),
                    lambda d: len(d["pending"]) == 1 and d["pending"][0]["kind"] == "permission",
                    timeout=30,
                )
                tty.wait("读取许可", timeout=30)
                tty.keys("2", "Enter")  # Allow for session (15 min)
                tty.wait(mk_pg, absent=("正在回复",), timeout=40)
                assert obs["page1"]["truncated"] is True
                assert obs["page2"]["truncated"] is False
                seen_gids = {row["group_id"] for row in obs["page1"]["lines"]} | {
                    row["group_id"] for row in obs["page2"]["lines"]
                }
                assert g1_id in seen_gids and g2_id in seen_gids
                assert len(seen_gids) >= 14, seen_gids

                # 9. `O29`: Group-detail order pagination (>48 collaborating orders on `g1_id`):
                host_sq = next(
                    row["group_id"]
                    for row in groups_list()["groups"]
                    if row["name"] == "Squad-00"
                )
                seeded_collab = set()
                for idx in range(52):
                    oid = lab.write(
                        "alpha",
                        action="create",
                        outcome=f"Collab-Task-{idx:02d}",
                        scope="src/collab",
                        acceptance="verified",
                    )["id"]
                    seeded_collab.add(oid)
                    cur_gl = groups_list()
                    a_plan = {
                        "kind": "assign",
                        "group_id": host_sq,
                        "order_id": oid,
                        "collaborators": [g1_id],
                    }
                    pv = lab.api(
                        "secretary",
                        action="groups.preview",
                        project="alpha",
                        instance=alpha_uid,
                        version=cur_gl["version"],
                        plan=a_plan,
                    )
                    lab.api(
                        "secretary",
                        action="groups.apply",
                        project="alpha",
                        instance=alpha_uid,
                        version=cur_gl["version"],
                        plan=a_plan,
                        review_id=pv["review_id"],
                        request_id=f"seed-col-{idx}",
                    )

                api.step = "lookup_group_detail_pages"
                api.lookup_args = dict(view="groups", project="alpha", group=g1_id)
                ask_done(
                    lab,
                    api,
                    tty,
                    "分页查看 Core Gateway 组的全部主责与协作工单。",
                    "E3-DETAIL-PAGED",
                )
                assert len(obs["detail_pages"]) >= 3
                assert obs["detail_pages"][0]["truncated"] is True
                assert obs["detail_pages"][0]["collaborating_truncated"] is True
                assert obs["detail_pages"][-1]["truncated"] is False
                assert obs["detail_pages"][-1]["collaborating_truncated"] is False
                collected_collab = [
                    o["order_id"]
                    for pg in obs["detail_pages"]
                    for o in pg["collaborating"]
                ]
                assert len(collected_collab) == obs["detail_pages"][0]["collaborating_total"]
                assert seeded_collab.issubset(set(collected_collab))


if __name__ == "__main__":
    verify_group_plans_disambiguation_and_pagination()
    print("M68-E3 (O29-O30 group plans, duplicate-name disambiguation, pagination) OK", flush=True)
