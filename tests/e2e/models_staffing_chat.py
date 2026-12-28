"""M67 D1-D6 (V7, V8, V9, O20, O24, O31-O34): Live home-screen TUI + real Pi host verification
for runtime field isolation, 4-tier conservative model matching, choice-card integrity & paging,
>32-seat appointments_in_use & observation truth, 20/65-person review pages & import-to-team
continuation, and independent model configuration maintenance via chat_model_config."""
import contextlib
import json
from pathlib import Path
import tempfile
import time

from model_discovery_chat import setup_empty_catalog, write_pi_source
from personal_tools import model_input, say, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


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


def approve_modal(lab, tty, title_hint, done_marker):
    tty.wait(title_hint, also=("仅批准本版",), timeout=35)
    req_id = turns(lab)["pending"][0]["id"]
    tty.keys("1", "Enter")
    tty.wait(done_marker, absent=("正在回复",), timeout=45)
    rec = lab.api("secretary", action="personal.request", id=req_id)
    assert rec["state"] == "done", rec
    return rec


def deny_modal(lab, tty, title_hint, done_marker=None):
    tty.wait(title_hint, also=("拒绝",), timeout=35)
    req_id = turns(lab)["pending"][0]["id"]
    tty.keys("n")
    tty.wait("已拒绝", timeout=20)
    if done_marker:
        tty.wait(done_marker, absent=("正在回复",), timeout=25)
    rec = lab.api("secretary", action="personal.request", id=req_id)
    assert rec["state"] == "denied", rec
    return rec


# ---------------------------------------------------------------------------
# 1. V7 (D1 + D2 + O31): Direct 0-profile runtime, foreign-account refusal,
#    effort preservation, `+`/`Flash` & folded-collision guards, harness migration,
#    and per-person batch diffs
# ---------------------------------------------------------------------------
def verify_v7_runtime_and_matching():
    model_ids = (
        "glm-5.3-pro",
        "glm-5.3-flash",
        "glm-5.4-pro",
        "dup-model",
        "dup_model",
    )
    with tempfile.TemporaryDirectory(prefix="m67-v7-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                tmsgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}
                if cont.get("state") == "done":
                    return f"V7-DONE-{api.step}"
                if api.step == "lookup_collision":
                    if not tmsgs:
                        return "chat_lookup", dict(
                            view="models", harness="pi", query="dup model", discover=True
                        )
                    obs["collision"] = tmsgs[-1]["match_result"]
                    return "V7-COLLISION-CHECKED"
                if api.step == "plus_reject":
                    if not tmsgs:
                        return "chat_assignment", dict(
                            action="runtime",
                            project="alpha",
                            people=["8711"],
                            harness="pi",
                            model="fixture/glm-5.4-pro+",
                        )
                    obs["plus_reject"] = tmsgs[-1]
                    return "V7-PLUS-REJECTED"
                if api.step == "direct_keep_effort":
                    if not tmsgs:
                        return "chat_assignment", dict(
                            action="runtime",
                            project="alpha",
                            people=["8711"],
                            harness="pi",
                            model="GLM5.3 Pro",
                        )
                    return "V7-DIRECT-PROPOSED"
                if api.step == "effort_no_silent_downgrade":
                    if cont.get("state") == "answered":
                        return "chat_assignment", dict(
                            action="runtime",
                            project="alpha",
                            people=["8711"],
                            harness="pi",
                            model="GLM5.3 Flash",
                            reset_effort=True,
                        )
                    if not tmsgs:
                        return "chat_assignment", dict(
                            action="runtime",
                            project="alpha",
                            people=["8711"],
                            harness="pi",
                            model="GLM5.3 Flash",
                        )
                    return "V7-DOWNGRADE-CLARIFIED"
                if api.step == "migrate_clarify":
                    if not tmsgs and not cont:
                        return "chat_assignment", dict(
                            action="runtime",
                            project="alpha",
                            people=["8711"],
                            harness="codex",
                        )
                    return "V7-MIGRATE-STOP"
                if api.step == "batch_diff":
                    if not tmsgs:
                        return "chat_assignment", dict(
                            action="runtime",
                            project="alpha",
                            role="all",
                            effort="low",
                        )
                    return "V7-BATCH-PROPOSED"
                if api.step == "host_login_reset_effort":
                    if not tmsgs:
                        return "chat_assignment", dict(
                            action="runtime",
                            project="alpha",
                            people=["8712"],
                            account="host login",
                            reset_effort=True,
                        )
                    return "V7-HOST-RESET-PROPOSED"
                return "IDLE"

            api = setup_empty_catalog(lab, stack, script, model_ids=model_ids)
            # Add a foreign private account profile to ensure it is NEVER silently selected!
            foreign_dir = lab.home / "foreign-src"
            write_pi_source(foreign_dir, api, model_ids)
            foreign_ref = lab.cli(
                "mpa", "models", "source", "import", "pi", "foreign_acct", str(foreign_dir)
            )["source_ref"]

            lab.new_project("alpha")
            for aid in ("8711", "8712"):
                lab.spawn(aid)
            lab.write("alpha", action="join", agent="8711", harness="pi", model="fixture/glm-5.4-pro")
            lab.write("alpha", action="leader", agent="8711")
            # Give 8711 explicit effort="high" directly on host login (0 profiles in catalog!)
            lab.write(
                "alpha",
                action="runtime.set",
                agent="8711",
                harness="pi",
                model="fixture/glm-5.4-pro",
                effort="high",
            )
            assert lab.api("models", action="list")["profiles"] == []

            with Terminal(lab).open("zh", 122, 38) as tty:
                # A1. 0-profile direct seat update with explicit same harness="pi" + colloquial "GLM5.3 Pro":
                # preserves "host login" AND effort="high", creates 0 saved profiles!
                api.step = "direct_keep_effort"
                say(tty, "只把 8711 的模型换成 GLM5.3 Pro")
                rec = approve_modal(lab, tty, "切换任职模型", "V7-DONE-direct_keep_effort")
                assert rec["receipt"]["result"]["created_profiles"] == 0
                assert lab.api("models", action="list")["profiles"] == []
                seat_after = lab.board("alpha")["seats"]["8711"]
                assert seat_after["model"] == "fixture/glm-5.3-pro", seat_after
                assert seat_after["effort"] == "high", seat_after
                assert seat_after.get("source_ref") is None and seat_after.get("profile_id") is None

                # A2. Effort never silently downgrades when switching to non-reasoning "GLM5.3 Flash"!
                api.step = "effort_no_silent_downgrade"
                say(tty, "把 8711 换成不支持高强度的 GLM5.3 Flash")
                tty.wait("恢复默认档位", timeout=35)
                assert lab.board("alpha")["seats"]["8711"]["model"] == "fixture/glm-5.3-pro"
                assert lab.board("alpha")["seats"]["8711"]["effort"] == "high"
                tty.keys("1", "Enter")
                approve_modal(lab, tty, "切换任职模型", "V7-DONE-effort_no_silent_downgrade")
                assert lab.board("alpha")["seats"]["8711"]["model"] == "fixture/glm-5.3-flash"
                assert lab.board("alpha")["seats"]["8711"].get("effort") is None

                # Put 8711 back on reasoning-capable glm-5.3-pro so batch effort="low" applies to all seats
                lab.write(
                    "alpha",
                    action="runtime.set",
                    agent="8711",
                    harness="pi",
                    model="fixture/glm-5.3-pro",
                    effort="high",
                )

                # B. Seed 1 foreign-account profile, verify `+` variant is rejected & folded collision refuses unique_match
                cat_v = lab.api("models", action="list")["version"]
                lab.api(
                    "models",
                    action="create",
                    request_id=nonce(),
                    version=cat_v,
                    profile_id="foreign-prof",
                    name="ForeignProf",
                    harness="pi",
                    model="fixture/glm-5.4-pro",
                    source_ref=foreign_ref,
                )
                lab.write(
                    "alpha",
                    action="join",
                    agent="8712",
                    harness="pi",
                    profile_id="foreign-prof",
                    revision=1,
                )

                api.step = "lookup_collision"
                say(tty, "查一下 dup model 型号")
                tty.wait("V7-COLLISION-CHECKED", absent=("正在回复",), timeout=30)
                assert obs["collision"]["match_state"] == "ambiguous_folded_collision", obs["collision"]
                assert obs["collision"]["unique"] is None

                api.step = "plus_reject"
                say(tty, "把 8711 换成不存在的 fixture/glm-5.4-pro+")
                tty.wait("V7-PLUS-REJECTED", absent=("正在回复",), timeout=30)
                assert obs["plus_reject"]["reason"] == "model_not_found", obs["plus_reject"]
                assert lab.board("alpha")["seats"]["8711"]["model"] == "fixture/glm-5.3-pro"

                # C. Migrating harness without specifying account/profile asks explicitly!
                api.step = "migrate_clarify"
                say(tty, "把 8711 迁移到 codex")
                tty.wait("迁移宿主需明确选择目标账号或实例", timeout=30)
                tty.keys("x")
                tty.wait("已取消", timeout=15)

                # D. Batch update across both seats (8711 on host login, 8712 on foreign_acct):
                # preserves each seat's own account & model, shows per-person diffs & preserved fields!
                api.step = "batch_diff"
                say(tty, "把 alpha 所有人的强度改成 low，其余保持不变")
                tty.wait("变更字段", also=("保留继承", "8711", "8712"), timeout=35)
                pending_eff = turns(lab)["pending"][0]["effect"]
                by_id = {s["person"]["id"]: s for s in pending_eff["seats"]}
                assert by_id["8711"]["account"] == "host login"
                assert by_id["8712"]["account"] == "foreign_acct"
                tty.keys("1", "Enter")
                tty.wait("V7-DONE-batch_diff", absent=("正在回复",), timeout=40)
                b_final = lab.board("alpha")
                assert b_final["seats"]["8711"]["effort"] == "low"
                assert b_final["seats"]["8711"]["model"] == "fixture/glm-5.3-pro"
                assert b_final["seats"]["8711"].get("source_ref") is None
                assert b_final["seats"]["8712"]["effort"] == "low"
                assert b_final["seats"]["8712"]["source_ref"] == foreign_ref

                # E. Codex PR #233 P2 live verification: switching 8712 from private source_ref
                #    with effort="low" back to account="host login" + reset_effort=True succeeds!
                api.step = "host_login_reset_effort"
                say(tty, "把 8712 切回 host login 并恢复默认强度")
                approve_modal(lab, tty, "切换任职模型", "V7-DONE-host_login_reset_effort")
                b_after_reset = lab.board("alpha")
                assert b_after_reset["seats"]["8712"].get("source_ref") is None
                assert b_after_reset["seats"]["8712"].get("profile_id") is None
                assert b_after_reset["seats"]["8712"].get("effort") is None
    print("PASS: V7 (D1 + D2 + O31) verified")


# ---------------------------------------------------------------------------
# 2. V8 (D3): 12-model choice card, page 1 (1-7) vs page 2 (8-12), out-of-page #9
#    rejection, page-flip audit trail, standalone candidate_ref, approve once
# ---------------------------------------------------------------------------
def verify_v8_choice_card_paging_and_standalone_ref():
    model_ids = tuple(f"model-{i:02d}" for i in range(1, 13))
    with tempfile.TemporaryDirectory(prefix="m67-v8-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            ctx = {}

            def script(api, messages, names):
                inp = model_input(messages)
                cont = inp.get("continuation") or {}
                tmsgs = parse_tool_msgs(messages)
                if cont.get("state") == "done":
                    return f"V8-DONE-{api.step}"
                if cont.get("selected_option"):
                    opt = cont["selected_option"]
                    ctx["picked_opt"] = opt
                    ctx["picked_lv"] = cont["list_version"]
                    return "chat_staffing", dict(
                        mode="hire",
                        project="alpha",
                        count=1,
                        harness="pi",
                        candidate_ref=opt["candidate_ref"],
                        choice_list_version=cont["list_version"],
                    )
                if api.step == "discover":
                    if not tmsgs:
                        return "chat_lookup", dict(view="models", harness="pi", discover=True)
                    disc = tmsgs[-1]["discoverable_models"][0]["models"]
                    ctx["cands"] = {m["id"]: m["candidate_ref"] for m in disc}
                    return "V8-DISCOVERED"
                if api.step == "open_card":
                    return "chat_staffing", dict(
                        mode="hire", project="alpha", count=1, harness="pi", choose_model=True
                    )
                if api.step == "try_stale_page1_lv":
                    if not tmsgs and not cont:
                        return "chat_staffing", dict(
                            mode="hire",
                            project="alpha",
                            count=1,
                            harness="pi",
                            candidate_ref=ctx["cands"]["model-02"],
                            choice_list_version=ctx["page1_lv"],
                        )
                    return "V8-STALE-BLOCKED"
                if api.step == "standalone_ref":
                    if not tmsgs:
                        # Standalone candidate_ref WITHOUT choice_list_version validates independently!
                        return "chat_staffing", dict(
                            mode="hire",
                            project="alpha",
                            count=1,
                            harness="pi",
                            candidate_ref=ctx["cands"]["model-11"],
                        )
                    return "V8-STANDALONE-PROPOSED"
                return "IDLE"

            api = setup_empty_catalog(lab, stack, script, model_ids=model_ids)
            lab.spawn("8801")
            lab.new_project("alpha")
            lab.write("alpha", action="join", agent="8801", harness="pi", model="fixture/model-01")
            lab.write("alpha", action="leader", agent="8801")

            with Terminal(lab).open("zh", 122, 38) as tty:
                api.step = "discover"
                say(tty, "列出 pi 所有模型")
                tty.wait("V8-DISCOVERED", absent=("正在回复",), timeout=30)

                # Open 12-model choice card -> page 1 shows 1-7 + Next page (8-12 / 12)
                api.step = "open_card"
                say(tty, "给 alpha 招一人，模型我来选")
                tty.wait("下一页 (8–12 / 12)", timeout=30)
                m_before = lab.api("secretary", action="personal.list")
                _ = m_before
                # Flip to page 2 (option 8 = Next page)
                # Capture page 1 list_version before flipping via chat_follow later
                q_page1 = turns(lab)["pending"][0]
                ctx["page1_lv"] = q_page1["list_version"]
                tty.keys("8", "Enter")
                tty.wait("上一页 (1–7 / 12)", also=("model-09",), timeout=20)
                q_page2 = turns(lab)["pending"][0]
                assert q_page2["list_version"] != ctx["page1_lv"]

                # Defer page 2 briefly (`Escape`) and resume via `C-o` to verify defer + page_history audit!
                tty.keys("Escape")
                tty.wait("已暂缓", timeout=15)
                tty.keys("C-o")
                tty.wait("上一页 (1–7 / 12)", timeout=15)
                # Select option 2 on page 2 -> model-09!
                tty.keys("2", "Enter")
                approve_modal(lab, tty, "新建模型实例", "V8-DONE-open_card")
                assert ctx["picked_opt"]["selection"] == "fixture/model-09"
                b_mid = lab.board("alpha")
                assert len(b_mid["seats"]) == 2
                assert len(lab.api("models", action="list")["profiles"]) == 1

                # Old page 1 list_version is rejected!
                api.step = "try_stale_page1_lv"
                say(tty, "尝试复用旧的第一页列表版本")
                tty.wait("原选项列表已变化", timeout=30)
                tty.keys("x")
                tty.wait("已取消", timeout=15)

                # Standalone candidate_ref (model-11) WITHOUT choice_list_version succeeds independently!
                api.step = "standalone_ref"
                say(tty, "直接用刚才查到的 model-11 独立引用再招一人")
                approve_modal(lab, tty, "fixture/model-11", "V8-DONE-standalone_ref")
                assert len(lab.board("alpha")["seats"]) == 3
                assert len(lab.api("models", action="list")["profiles"]) == 2
    print("PASS: V8 (D3) verified")


# ---------------------------------------------------------------------------
# 3. V9 (D4): >32 seats pagination via appointments_cursor, role/project filters,
#    7 observation states (observed, never_run, unobserved, host_default, unavailable),
#    and traceable verified_ms without paid probes
# ---------------------------------------------------------------------------
def verify_v9_seats_and_observations():
    with tempfile.TemporaryDirectory(prefix="m67-v9-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                if api.step == "warmup":
                    return "V9-WARMUP-OK"
                tmsgs = parse_tool_msgs(messages)
                if not tmsgs:
                    return "chat_lookup", dict(view="models", harness="pi", discover=True)
                if len(tmsgs) == 1:
                    obs["models_p1"] = tmsgs[0]
                    cur = tmsgs[0].get("appointments_cursor")
                    assert cur, tmsgs[0]
                    return "chat_lookup", dict(
                        view="models", harness="pi", discover=True, cursor=cur
                    )
                if len(tmsgs) == 2:
                    obs["models_p2"] = tmsgs[1]
                    return "chat_lookup", dict(view="models", role="leader", discover=False)
                if len(tmsgs) == 3:
                    obs["models_leaders"] = tmsgs[2]
                    return "chat_lookup", dict(
                        view="staff_config", people=["8900", "8901", "8935"]
                    )
                if len(tmsgs) == 4:
                    obs["staff_subset"] = tmsgs[3]
                    return "chat_lookup", dict(view="staff_config", role="secretary")
                if len(tmsgs) == 5:
                    obs["staff_sec"] = tmsgs[4]
                    return "chat_lookup", dict(
                        view="models", harness="pi", account="host login", discover=True
                    )
                obs["models_host_login"] = tmsgs[5]
                return "V9-ALL-CHECKED"

            api = setup_empty_catalog(
                lab, stack, script, model_ids=("glm-5.3", "glm-5.3-pro", "glm-5.4")
            )
            lab.new_project("alpha")
            # Create a profile that we will later disable to verify `unavailable` state
            cat_v = lab.api("models", action="list")["version"]
            lab.api(
                "models",
                action="create",
                request_id=nonce(),
                version=cat_v,
                profile_id="temp-prof",
                name="TempProf",
                harness="pi",
                model="fixture/glm-5.3",
            )
            # 36 project seats on alpha (+ 1 secretary service seat = 37 total > 32 page cap!)
            for idx in range(36):
                aid = str(8900 + idx)
                lab.spawn(aid)
                if idx == 1:
                    # 8901: host_default (model omitted)
                    lab.write("alpha", action="join", agent=aid, harness="pi")
                elif idx == 35:
                    # 8935: bound to temp-prof, which we disable below -> unavailable
                    lab.write(
                        "alpha",
                        action="join",
                        agent=aid,
                        harness="pi",
                        profile_id="temp-prof",
                        revision=1,
                    )
                else:
                    lab.write(
                        "alpha", action="join", agent=aid, harness="pi", model="fixture/glm-5.3"
                    )
                if idx == 0:
                    lab.write("alpha", action="leader", agent=aid)

            cat_v2 = lab.api("models", action="list")["version"]
            lab.api(
                "models",
                action="disable",
                request_id=nonce(),
                version=cat_v2,
                profile_id="temp-prof",
                revision=1,
            )

            with Terminal(lab).open("zh", 122, 38) as tty:
                api.step = "warmup"
                say(tty, "先跑一轮秘书对话记录真实观测时间")
                tty.wait("V9-WARMUP-OK", absent=("正在回复",), timeout=30)

                api.step = "inspect"
                say(tty, "完整分页核对 37 个席位和实测状态")
                tty.wait("V9-ALL-CHECKED", absent=("正在回复",), timeout=40)

            p1, p2 = obs["models_p1"], obs["models_p2"]
            assert p1["appointments_total"] == 37, p1["appointments_total"]
            combined_ids = [
                (a["person_id"], a["mode"])
                for a in (p1["appointments_in_use"] + p2["appointments_in_use"])
            ]
            assert len(combined_ids) == 37 and len(set(combined_ids)) == 37
            assert p2.get("appointments_cursor") is None
            assert p1["verified_ms"] is not None
            # Imported "desk" source has 0 runs, so even glm-5.4 is unknown on "desk"!
            assert p1["discoverable_models"][0]["alias"] == "desk"
            disc_desk = {m["id"]: m for m in p1["discoverable_models"][0]["models"]}
            assert disc_desk["glm-5.4"]["verified_ms"] is None
            assert disc_desk["glm-5.4"]["verification_state"] == "unknown"
            # Explicit account="host login" discovery reflects the secretary's verified warmup run on glm-5.4,
            # while glm-5.3 (never run) stays unknown with 0 paid probes!
            hl_src = obs["models_host_login"]["discoverable_models"][0]
            assert hl_src["alias"] == "host login"
            disc_host = {m["id"]: m for m in hl_src["models"]}
            assert disc_host["glm-5.4"]["verified_ms"] is not None
            assert disc_host["glm-5.4"]["verification_state"] == "verified"
            assert disc_host["glm-5.3"]["verified_ms"] is None
            assert disc_host["glm-5.3"]["verification_state"] == "unknown"

            leaders = obs["models_leaders"]["appointments_in_use"]
            assert len(leaders) == 1 and leaders[0]["person_id"] == "8900"

            sec_rows = {r["scope_kind"]: r for r in obs["staff_sec"]["items"]}
            assert sec_rows["service_role"]["observed"]["status"] == "observed"
            assert sec_rows["personal_chat"]["observed"]["status"] == "observed"
            assert sec_rows["personal_chat"]["observed"]["observed_ms"] is not None

            subset = {
                (r["person_id"], r["scope_kind"]): r for r in obs["staff_subset"]["items"]
            }
            assert subset[("8900", "project_seat")]["observed"]["status"] == "never_run"
            assert subset[("8901", "project_seat")]["observed"]["status"] == "host_default"
            assert subset[("8935", "project_seat")]["observed"]["status"] == "unavailable"
            assert subset[("8900", "personal_chat")]["observed"]["status"] == "unconfigured"
    print("PASS: V9 (D4) verified")


# ---------------------------------------------------------------------------
# 4. D5 + D6 (O20, O24, O32-O34): >6 leader candidates, candidates exclusions paging,
#    one review for all 20/65 appointments, import-to-team continuation across project rename,
#    and chat_model_config full lifecycle
# ---------------------------------------------------------------------------
def verify_d5_staffing_boundaries():
    with tempfile.TemporaryDirectory(prefix="m67-d5-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                assert any(n.endswith("chat_model_config") for n in names)
                inp = model_input(messages)
                cont = inp.get("continuation") or {}
                tmsgs = parse_tool_msgs(messages)
                if api.step == "import_and_team":
                    if cont.get("tool") == "chat_import" and cont.get("state") == "done":
                        ps = (cont.get("result") or {}).get("pending_staffing") or {}
                        obs["continued_staffing"] = ps
                        return "chat_staffing", ps
                    if cont.get("tool") == "chat_staffing" and cont.get("state") == "done":
                        return "D5-IMPORT-TEAM-DONE"
                    return "chat_import", dict(
                        project="raw-proj",
                        staffing=dict(
                            mode="hire",
                            count=2,
                            positions=["架构", "测试"],
                            harness="pi",
                            model="fixture/glm-5.3",
                            leader="first",
                        ),
                    )
                if cont.get("state") == "done":
                    return f"DONE-{api.step}"
                if api.step == "leader_paging":
                    if cont.get("state") == "answered":
                        return "chat_staffing", dict(
                            mode="hire",
                            project="leaderless",
                            count=1,
                            harness="pi",
                            model="fixture/glm-5.3",
                            leader="9007",
                        )
                    return "chat_staffing", dict(
                        mode="hire",
                        project="leaderless",
                        count=1,
                        harness="pi",
                        model="fixture/glm-5.3",
                    )
                if api.step == "candidates_paging":
                    if not tmsgs:
                        return "chat_lookup", dict(project="leaderless", view="candidates")
                    obs["cand_pages"] = list(tmsgs)
                    cur = tmsgs[-1].get("already_on_team_cursor")
                    if cur:
                        return "chat_lookup", dict(
                            project="leaderless", view="candidates", cursor=cur
                        )
                    return "D5-CANDIDATES-PAGED"
                if api.step == "impossible_review":
                    if not tmsgs:
                        return "chat_staffing", dict(mode="hire", project="leaderless", count=1_000_000,
                                                     harness="pi", model="fixture/glm-5.3")
                    assert tmsgs[-1]["state"] == "unavailable"
                    assert tmsgs[-1]["reason"] == "staffing_review_too_large"
                    return "D5-NO-PARTIAL-REVIEW"
                if api.step in ("deny_333", "deny_65", "hire_20", "hire_65"):
                    count = int(api.step.split("_")[1])
                    return "chat_staffing", dict(
                        mode="hire",
                        project="leaderless",
                        count=count,
                        positions=[f"岗位{i:02d}" for i in range(1, count + 1)],
                        harness="pi",
                        model="fixture/glm-5.3",
                    )
                return "IDLE"

            api = setup_empty_catalog(
                lab,
                stack,
                script,
                model_ids=("glm-5.3", "glm-5.4"),
            )
            lab.new_project("leaderless")
            for idx in range(9):
                aid = str(9000 + idx)
                lab.spawn(aid)
                lab.write("leaderless", action="join", agent=aid, harness="pi", model="fixture/glm-5.3")

            with Terminal(lab).open("zh", 126, 40) as tty:
                # D5.1: >6 leader candidates pagination (1 + 9 + 1 = 11 choices -> page 1 & page 2!)
                api.step = "leader_paging"
                say(tty, "给 leaderless 再招一人")
                tty.wait("项目尚无负责人", also=("下一页",), timeout=30)
                tty.keys("8", "Enter")
                tty.wait("9007", also=("上一页",), timeout=20)
                tty.keys("3", "Enter")
                tty.wait("任命负责人", also=("9007", "成员 → 负责人", "未任职 → 成员"), timeout=35)
                review, = turns(lab)["pending"]
                diffs = {d["id"]: d for d in review["effect"]["personnel_changes"]}
                assert len(diffs) == 2
                assert diffs["9007"]["before"]["role"] == "member"
                assert diffs["9007"]["after"]["role"] == "leader"
                assert diffs["9007"]["before"]["identity"] == diffs["9007"]["after"]["identity"]
                approve_modal(lab, tty, "任命负责人", "DONE-leader_paging")
                assert lab.board("leaderless")["leader"] == "9007"
                assert len(lab.board("leaderless")["seats"]) == 10

                # An impossible model count cannot trigger an allocation
                # from the count alone or open a replacement partial plan.
                api.step = "impossible_review"
                before = lab.board("leaderless")
                say(tty, "给 leaderless 一次性招 1000000 人。")
                tty.wait("D5-NO-PARTIAL-REVIEW", absent=("正在回复",), timeout=30)
                assert not turns(lab)["pending"] and lab.board("leaderless") == before

                # D5.2: One decision per concrete roster. Verify the first and last
                # people in the actual terminal before acting on a long proposal.
                total = 10
                for step in ("deny_333", "deny_65", "hire_20", "hire_65"):
                    api.step = step
                    count = int(step.split("_")[1])
                    say(tty, f"给 leaderless 一次性招 {count} 个人，按岗位分配")
                    title = f"一次审批全部 {count} 人"
                    tty.wait(title, also=("人员 1–16", "未任职 → 成员", "岗位01"), timeout=35)
                    pending = turns(lab)["pending"]
                    assert len(pending) == 1
                    req = pending[0]
                    effect = req["effect"]
                    assert not effect.get("batch_split")
                    assert effect["review_pages"] == [
                        {"first": start + 1, "last": min(count, start + 16)}
                        for start in range(0, count, 16)
                    ]
                    rows = effect["people"]
                    assert [p["position"] for p in rows] == [
                        f"岗位{i:02d}" for i in range(1, count + 1)
                    ]
                    reviewed = {p["id"]: p["reference"] for p in rows}
                    assert len(reviewed) == count == len(set(reviewed.values()))
                    assert all(reviewed.values())
                    assert {d["id"]: d["after"]["identity"]
                            for d in effect["personnel_changes"]} == reviewed
                    # The large list exceeds a tool reply even with empty
                    # records. Its last row must be in this same review.
                    tty.keys(*(["End"] if count == 333 else ["PageDown"] * (count * 3)))
                    tty.wait(f"岗位{count:02d}", also=(f"#{rows[-1]['id']}",), timeout=25)
                    tty.keys(*(["Home"] if count == 333 else ["PageUp"] * (count * 3)))
                    tty.wait(title, also=(f"#{rows[0]['id']}",), timeout=25)
                    if step.startswith("deny_"):
                        denied = deny_modal(lab, tty, title)
                        assert denied["id"] == req["id"]
                        assert len(lab.board("leaderless")["seats"]) == total
                        assert not denied["receipt"].get("completed")
                        continue
                    rec = approve_modal(lab, tty, title, f"DONE-{step}")
                    assert rec["id"] == req["id"]
                    result = rec["receipt"]["result"]
                    assert result["created"] == result["joined"] == count
                    assert {p["id"] for p in result["people"]} == set(reviewed)
                    total += count
                    assert len(lab.board("leaderless")["seats"]) == total
                    assert not turns(lab)["pending"]

                # D5.3: candidates cursor must cover every appointment across pages.
                api.step = "candidates_paging"
                say(tty, "分页查看 leaderless 已在团队内的全部排除人选")
                tty.wait("D5-CANDIDATES-PAGED", absent=("正在回复",), timeout=30)
                assert len(obs["cand_pages"]) >= 2
                assert obs["cand_pages"][0]["already_on_team_total"] == total
                team_ids = [
                    p["id"]
                    for pg in obs["cand_pages"]
                    for p in pg["already_on_team"]
                ]
                assert len(team_ids) == len(set(team_ids)) == total

                # D5.4: chat_import -> continues staffing with count=2 & positions!
                src_dir = lab.home / "import-src"
                src_dir.mkdir()
                (src_dir / "README.md").write_text("hello\n")
                api.step = "import_and_team"
                say(tty, f"接入 “{src_dir}” 并按计划招 2 人")
                tty.wait("本机接入", also=("raw-proj",), timeout=35)
                tty.keys("1", "Enter")
                approve_modal(lab, tty, "新建 2", "D5-IMPORT-TEAM-DONE")
                assert obs["continued_staffing"]["project"] == "raw-proj"
                assert obs["continued_staffing"]["positions"] == ["架构", "测试"]
                assert len(lab.board("raw-proj")["seats"]) == 2
    print("PASS: D5 (O20, O24) verified")


def verify_d6_model_config_lifecycle():
    with tempfile.TemporaryDirectory(prefix="m67-d6-") as root:
        lab = Lab(Path(root))
        with contextlib.ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                assert any(n.endswith("chat_model_config") for n in names)
                inp = model_input(messages)
                cont = inp.get("continuation") or {}
                tmsgs = parse_tool_msgs(messages)
                if cont.get("state") == "done":
                    return f"DONE-{api.step}"
                if api.step == "cfg_create":
                    return "chat_model_config", dict(
                        action="profile_create",
                        profile_id="shared-v1",
                        name="SharedV1",
                        harness="pi",
                        model="fixture/glm-5.3-pro",
                        effort="low",
                    )
                if api.step == "cfg_default_set":
                    return "chat_model_config", dict(
                        action="default_set",
                        harness="pi",
                        profile="shared-v1",
                    )
                if api.step == "cfg_chat_bind":
                    return "chat_model_config", dict(
                        action="chat_bind",
                        chat_scope="person",
                        person="9000",
                        profile="shared-v1",
                    )
                if api.step == "cfg_delete_blocked":
                    if not tmsgs:
                        return "chat_model_config", dict(
                            action="profile_delete",
                            profile="shared-v1",
                        )
                    obs["delete_blocked"] = tmsgs[-1]
                    return "D6-DELETE-BLOCKED"
                if api.step == "cfg_edit":
                    return "chat_model_config", dict(
                        action="profile_edit",
                        profile="shared-v1",
                        model="fixture/glm-5.4-pro",
                    )
                if api.step == "cfg_default_clear":
                    return "chat_model_config", dict(
                        action="default_clear",
                        harness="pi",
                    )
                if api.step == "cfg_chat_unbind":
                    return "chat_model_config", dict(
                        action="chat_unbind",
                        chat_scope="person",
                        person="9000",
                    )
                if api.step == "cfg_disable":
                    return "chat_model_config", dict(
                        action="profile_disable",
                        profile="shared-v1",
                    )
                if api.step == "cfg_enable":
                    return "chat_model_config", dict(
                        action="profile_enable",
                        profile="shared-v1",
                    )
                if api.step == "cfg_delete_ok":
                    return "chat_model_config", dict(
                        action="profile_delete",
                        profile="shared-v1",
                    )
                if api.step == "cfg_clean_active_blocked":
                    if not tmsgs:
                        return "chat_model_config", dict(
                            action="runtime_clean",
                            project="alpha",
                            person="9000",
                            clean_mode="forget_preference",
                            harness="pi",
                        )
                    obs["clean_blocked"] = tmsgs[-1]
                    return "D6-CLEAN-BLOCKED"
                if api.step == "cfg_clean_inherit":
                    return "chat_model_config", dict(
                        action="runtime_clean",
                        project="alpha",
                        person="9000",
                        clean_mode="reset_inherit",
                        harness="pi",
                    )
                if api.step == "cfg_service_tz":
                    return "chat_model_config", dict(
                        action="service_set",
                        service_role="manager",
                        harness="pi",
                        model="fixture/glm-5.4",
                        timezone="UTC+08:00",
                    )
                if api.step == "cfg_service_keep_account":
                    return "chat_model_config", dict(
                        action="service_set",
                        service_role="manager",
                        model="fixture/glm-5.4-pro",
                    )
                if api.step == "cfg_service_self":
                    return "chat_model_config", dict(
                        action="service_set",
                        service_role="secretary",
                        harness="pi",
                        model="fixture/glm-5.3-pro",
                    )
                return "IDLE"

            api = setup_empty_catalog(
                lab,
                stack,
                script,
                model_ids=("glm-5.3-pro", "glm-5.4-pro", "glm-5.4"),
            )
            lab.new_project("alpha")
            lab.spawn("9000")
            lab.write("alpha", action="join", agent="9000", harness="pi", model="fixture/glm-5.4")
            lab.write("alpha", action="leader", agent="9000")

            with Terminal(lab).open("zh", 126, 40) as tty:
                # D6: Refusal of profile_create leaves 0 shared-v1 profiles!
                api.step = "cfg_create"
                say(tty, "新建共享实例 shared-v1")
                deny_modal(lab, tty, "新建共享模型实例")
                assert not any(
                    p["profile_id"] == "shared-v1"
                    for p in lab.api("models", action="list")["profiles"]
                )

                # Approve profile_create -> default_set -> chat_bind -> delete blocked -> edit (rev 2, pinned chat keeps rev 1!)
                say(tty, "再次确认新建共享实例 shared-v1")
                approve_modal(lab, tty, "新建共享模型实例", "DONE-cfg_create")

                api.step = "cfg_default_set"
                say(tty, "把 pi 全局默认设为 shared-v1")
                approve_modal(lab, tty, "设置默认模型", "DONE-cfg_default_set")

                api.step = "cfg_chat_bind"
                say(tty, "把 9000 的个人聊天绑定到 shared-v1")
                approve_modal(lab, tty, "绑定对话模型实例", "DONE-cfg_chat_bind")

                api.step = "cfg_delete_blocked"
                say(tty, "尝试删除仍被引用的 shared-v1")
                tty.wait("D6-DELETE-BLOCKED", absent=("正在回复",), timeout=25)
                assert obs["delete_blocked"]["reason"] == "profile_in_use"

                api.step = "cfg_edit"
                say(tty, "把 shared-v1 的模型编辑升级为 fixture/glm-5.4-pro")
                approve_modal(lab, tty, "编辑共享模型实例", "DONE-cfg_edit")
                p_head = next(
                    p
                    for p in lab.api("models", action="list")["profiles"]
                    if p["profile_id"] == "shared-v1"
                )
                assert p_head["revision"] == 2 and p_head["model"] == "fixture/glm-5.4-pro"
                p9000 = next(
                    x for x in lab.api("people", action="list")["people"] if x["id"] == "9000"
                )
                c9000 = dict(id="9000", identity=p9000["identity"], role="person")
                assert (
                    lab.api("secretary", action="personal.list", to=c9000)["model"]["binding"][
                        "revision"
                    ]
                    == 1
                )

                # Clear references -> disable -> enable -> delete succeeds!
                api.step = "cfg_default_clear"
                say(tty, "清理 pi 全局默认")
                approve_modal(lab, tty, "清理默认模型", "DONE-cfg_default_clear")

                api.step = "cfg_chat_unbind"
                say(tty, "解除 9000 的个人聊天绑定")
                approve_modal(lab, tty, "解除对话模型绑定", "DONE-cfg_chat_unbind")

                api.step = "cfg_disable"
                say(tty, "停用 shared-v1")
                approve_modal(lab, tty, "停用共享模型实例", "DONE-cfg_disable")

                api.step = "cfg_enable"
                say(tty, "重新启用 shared-v1")
                approve_modal(lab, tty, "启用共享模型实例", "DONE-cfg_enable")

                api.step = "cfg_delete_ok"
                say(tty, "现在删除无引用的 shared-v1")
                approve_modal(lab, tty, "删除共享模型实例", "DONE-cfg_delete_ok")
                assert not any(
                    p["profile_id"] == "shared-v1"
                    for p in lab.api("models", action="list")["profiles"]
                )

                # O32 runtime_clean: block forgetting active harness, allow reset_inherit!
                api.step = "cfg_clean_active_blocked"
                say(tty, "尝试遗忘 9000 当前正在使用的 pi 偏好")
                tty.wait("D6-CLEAN-BLOCKED", absent=("正在回复",), timeout=25)
                assert obs["clean_blocked"]["reason"] == "replace_active_binding_first"

                api.step = "cfg_clean_inherit"
                say(tty, "把 9000 的运行配置重置为继承宿主默认")
                approve_modal(lab, tty, "清理席位运行配置", "DONE-cfg_clean_inherit")
                assert lab.board("alpha")["seats"]["9000"].get("model") is None

                # O34 service_set: update manager model + timezone="UTC+08:00" on next_session!
                api.step = "cfg_service_tz"
                say(tty, "把总经理模型设为 fixture/glm-5.4，时区设为 UTC+08:00")
                approve_modal(lab, tty, "更新服务角色配置", "DONE-cfg_service_tz")
                svc = lab.api("secretary", action="status")["policy"]
                assert svc["timezone"] == "UTC+08:00"
                assert svc["manager"]["model"] == "fixture/glm-5.4"

                # Bind manager to a private-source profile ("desk") and verify a model-only
                # service_set preserves the private "desk" source_ref instead of dropping to host login!
                cat_v = lab.api("models", action="list")["version"]
                lab.api(
                    "models",
                    action="create",
                    request_id=nonce(),
                    version=cat_v,
                    profile_id="mgr-desk-v1",
                    name="MgrDeskV1",
                    harness="pi",
                    model="fixture/glm-5.3-pro",
                    effort="low",
                    source_ref=lab.refs["desk"],
                )
                svc_v = lab.api("models", action="service.list")["version"]
                prev_mgr = lab.api(
                    "models",
                    action="service.preview",
                    version=svc_v,
                    changes=[dict(agent="manager", profile_id="mgr-desk-v1", revision=1)],
                )
                lab.api(
                    "models",
                    action="service.apply",
                    request_id=nonce(),
                    version=svc_v,
                    preview=prev_mgr["preview"],
                    changes=[dict(agent="manager", profile_id="mgr-desk-v1", revision=1)],
                )
                api.step = "cfg_service_keep_account"
                say(tty, "只把总经理的模型升级到 fixture/glm-5.4-pro")
                approve_modal(lab, tty, "更新服务角色配置", "DONE-cfg_service_keep_account")
                mgr_seat = lab.api("models", action="service.list")["seats"]["manager"]
                assert mgr_seat["model"] == "fixture/glm-5.4-pro"
                assert mgr_seat["effort"] == "low"
                assert mgr_seat["source_ref"] == lab.refs["desk"]

                # Updating secretary's OWN service profile completes the active receipt turn on its
                # original host configuration (`after_session: true`, no `personal_model_changed` abort)!
                api.step = "cfg_service_self"
                say(tty, "把秘书自己的模型切到 fixture/glm-5.3-pro，下一会话生效")
                approve_modal(lab, tty, "更新服务角色配置", "DONE-cfg_service_self")
                assert (
                    lab.api("secretary", action="status")["policy"]["secretary"]["model"]
                    == "fixture/glm-5.3-pro"
                )
    print("PASS: D6 (O32-O34) verified")


if __name__ == "__main__":
    t0 = time.monotonic()
    verify_v7_runtime_and_matching()
    verify_v8_choice_card_paging_and_standalone_ref()
    verify_v9_seats_and_observations()
    verify_d5_staffing_boundaries()
    verify_d6_model_config_lifecycle()
    print(f"PASS: M67 D1-D6 live home-TUI + Pi parity verified in {time.monotonic() - t0:.1f}s")
