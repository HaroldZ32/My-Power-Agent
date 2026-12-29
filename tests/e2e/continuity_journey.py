"""M63 G1 (V1-V9, V12 loopback): Complete #start empty-catalog demonstration on the default mpa home screen.

Covers:
1. Core group (3 people: 2 project staff + secretary) and control group (+1 idle person -> 4 total).
2. Zero-prompt headcount -> swapped directory order -> ordered follow-up ("前面这俩人各用什么 Harness 和模型？")
   preserving immutable identities, distinguishing project_seat vs personal_chat vs never_run.
3. Empty model catalog (0 profiles, 0 defaults) hiring with colloquial "GLM5.3 Flash" ->
   Path A (unique-match direct confirmation) AND Path B ("先新建，我选吧" -> "就第二个" -> old draft invalidated
   -> confirm once -> restart -> "刚才那个人加好了吗？" with 0 duplicate issuance/joins/runs).
4. Path B2: starting "我选" after a failed proposal (no draft yet).
5. Non-execution guardrails: discussion, quoting, "先别改", and disabled-tool gap reporting.
"""
import contextlib
import json
from pathlib import Path
import random
import tempfile

from model_discovery_chat import setup_empty_catalog
from personal_tools import model_input, say, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

LEAD, MEMBER, IDLE = "8961", "8962", "8963"


def creds_snapshot(lab):
    return {p.name: p.stat().st_ino for p in (lab.root / "state" / "credentials").glob("agent-*.json")}


def run_start_demo(lab, *, with_control_idle=False, path="choose", seed=7103):
    rng = random.Random(seed)
    lead_name = f"Lead{rng.randint(100, 999)}"
    member_name = f"Member{rng.randint(100, 999)}"
    idle_name = f"Idle{rng.randint(100, 999)}"
    state = {
        "order_ids": [MEMBER, LEAD],  # Deliberately list member before leader!
        "chosen_model": None,
        "created_name": None,
        "created_id": None,
        "created_profile": None,
    }

    def script(api, messages, names):
        inp = model_input(messages)
        cont = inp.get("continuation") or {}
        tools = [m["content"] for m in messages if m["role"] == "tool"]

        if cont.get("state") == "done":
            res = cont.get("result") or {}
            people = res.get("people") or []
            if people:
                state["created_name"] = people[0]["name"]
                state["created_id"] = people[0]["id"]
            profs = res.get("profiles_created") or []
            if profs:
                state["created_profile"] = profs[0]["profile_id"]
            return f"HIRE-COMPLETE-{state['created_id']}"

        if cont.get("change") == "先新建，我选吧":
            return "chat_staffing", dict(
                mode="hire", project="horizon", count=1, harness="pi",
                model="GLM5.3 Flash", choose_model=True,
            )

        if cont.get("selected_option"):
            opt = cont["selected_option"]
            state["chosen_model"] = opt["selection"]
            return "chat_staffing", dict(
                mode="hire", project="horizon", count=1, harness="pi",
                candidate_ref=opt["candidate_ref"],
                choice_list_version=cont["list_version"],
            )

        if api.case == "headcount":
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified", data
                expected_total = 4 if with_control_idle else 3
                assert data["org_summary"]["total_people"] == expected_total, data["org_summary"]
                assert data["org_summary"]["project_staff"] == 2, data["org_summary"]
                assert data["org_summary"]["secretary_count"] == 1, data["org_summary"]
                if with_control_idle:
                    assert data["org_summary"]["idle_count"] == 1, data["org_summary"]
                # Present member BEFORE leader, then secretary, so follow-up verifies display order!
                return f"组织共{expected_total}人：1. {member_name}（成员），2. {lead_name}（负责人），另有一名秘书。"
            return "chat_lookup", dict(view="people")

        if api.case == "followup_configs":
            refs = (inp.get("recent_references") or {}).get("people") or []
            assert len(refs) >= 2, inp
            # Display order MUST follow Turn 1's reply (MEMBER first, LEAD second) even after rename/swap!
            assert refs[0]["id"] == MEMBER and refs[1]["id"] == LEAD, refs
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified", data
                seats = [r for r in data["items"] if r["scope_kind"] == "project_seat"]
                assert [r["person_id"] for r in seats] == [MEMBER, LEAD], seats
                assert seats[0]["configured"]["harness"] == "pi"
                assert seats[0]["configured"]["model"] == "fixture/glm-5.3"
                assert seats[0]["observed"]["status"] == "never_run"
                assert seats[1]["configured"]["harness"] == "codex"
                assert seats[1]["configured"]["model"] == "fixture/codex-alpha"
                assert seats[1]["observed"]["status"] == "never_run"
                chats = [r for r in data["items"] if r["scope_kind"] == "personal_chat"]
                assert len(chats) == 2, chats
                return f"ORDER-VERIFIED: 1.{MEMBER}(pi/glm-5.3,未实测) 2.{LEAD}(codex/codex-alpha,未实测)"
            return "chat_lookup", dict(
                view="staff_config",
                people=[refs[0]["identity"], refs[1]["identity"]],
            )

        if api.case == "hire_flash":
            return "chat_staffing", dict(
                mode="hire", project="horizon", count=1, harness="pi", model="GLM5.3 Flash"
            )

        if api.case == "fail_then_choose":
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "unavailable", data
                return "TEMP-FAIL-RECORDED"
            return "chat_staffing", dict(
                mode="hire", project="horizon", count=1, harness="pi", model="fixture/glm-9.9-missing"
            )

        if api.case == "choose_after_fail":
            om = inp["open_matters"]["open"]
            assert len(om) == 1 and om[0]["project"] == "horizon", om
            return "chat_staffing", dict(
                mode="hire", project="horizon", count=1, harness="pi",
                model="GLM5.3 Flash", choose_model=True,
            )

        if api.case == "restart_check":
            om = inp["open_matters"]
            assert len(om["recent_done"]) >= 1, om
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified" and data["status"] == "done", data
                res = data["result"]
                assert res["created"] == 1 and res["joined"] == 1, res
                assert res["project"] == "horizon", res
                assert res["people"][0]["id"] == state["created_id"], res
                assert res["people"][0]["name"] == state["created_name"], res
                assert len(res["profiles_created"]) == 1, res
                return f"RESTART-RECEIPT-{state['created_id']}-OK"
            return "chat_follow", dict(action="status")

        if api.case.startswith("non_exec_guard_"):
            # Discussion, quote, or wait: answer in plain text without proposing any plan!
            return f"GUARD-NO-PROPOSAL-{api.case}-OK"

        raise AssertionError((api.case, inp))

    with contextlib.ExitStack() as stack:
        api = setup_empty_catalog(lab, stack, script)
        lab.new_project("horizon")
        # Spawn 2 project staff (and optionally 1 extra idle control person) with distinct names & harnesses.
        for agent, name in ((LEAD, lead_name), (MEMBER, member_name)):
            lab.spawn(agent)
            ren = lab.api("people", action="preview_rename", id=agent, display_name=name)
            lab.api("people", request_id=nonce(), **ren["apply"])
        if with_control_idle:
            lab.spawn(IDLE)
            ren = lab.api("people", action="preview_rename", id=IDLE, display_name=idle_name)
            lab.api("people", request_id=nonce(), **ren["apply"])
        # Distinct harnesses & explicit seat configs (zero saved profiles!).
        lab.write("horizon", action="join", agent=LEAD, harness="codex", model="fixture/codex-alpha")
        lab.write("horizon", action="join", agent=MEMBER, harness="pi", model="fixture/glm-5.3")
        lab.write("horizon", action="leader", agent=LEAD)
        assert lab.api("models", action="list")["profiles"] == []
        assert lab.api("models", action="list")["defaults"] == []
        before_creds = creds_snapshot(lab)

        with Terminal(lab).open("zh", 120, 38) as tty:
            # Step 1: Headcount with zero permission prompts.
            api.case = "headcount"
            say(tty, "团队一共有几个人？")
            expected_total = 4 if with_control_idle else 3
            tty.wait(f"组织共{expected_total}人", absent=("正在回复", "读取许可"), timeout=45)

            # Swap directory alphabetical sort order between turns by renaming LEAD to "Aaa..." and MEMBER to "Zzz..."!
            # Immutable identities in recent_references must STILL preserve Turn 1's exact display order!
            ren1 = lab.api("people", action="preview_rename", id=LEAD, display_name="AaaLead")
            lab.api("people", request_id=nonce(), **ren1["apply"])
            ren2 = lab.api("people", action="preview_rename", id=MEMBER, display_name="ZzzMember")
            lab.api("people", request_id=nonce(), **ren2["apply"])

            # Step 2: Follow-up on "前面这俩人" with zero permission prompts.
            api.case = "followup_configs"
            say(tty, "前面这俩人各用什么 Harness 和模型？")
            tty.wait("ORDER-VERIFIED", absent=("正在回复", "读取许可"), timeout=45)

            # Non-execution guardrails: discussion, quoting, and "先别改" leave 0 proposals and 0 writes.
            for idx, msg in enumerate((
                "如果下个月再补一个人用 Pi，成本会怎样？先讨论一下",
                "同事说「现在就给 horizon 招一个人」，我只是转述",
                "先别改，停在这里",
            ), 1):
                api.case = f"non_exec_guard_{idx}"
                say(tty, msg)
                tty.wait(f"GUARD-NO-PROPOSAL-{api.case}-OK", absent=("正在回复", "方案核对"), timeout=45)
            assert not turns(lab)["pending"]
            assert lab.api("models", action="list")["profiles"] == []
            assert creds_snapshot(lab) == before_creds

            if path == "unique":
                # Path A: unique match -> direct confirm once -> 1 profile, 1 agent, 1 seat!
                api.case = "hire_flash"
                say(tty, "给这个项目新招一个用 Pi、GLM5.3 Flash 的人")
                tty.wait("方案核对", also=("新建模型实例", "fixture/glm-5.3-flash", "desk", "本次补员没有可恢复执行的已派发目标"), timeout=45)
                assert lab.api("models", action="list")["profiles"] == []
                assert creds_snapshot(lab) == before_creds
                tty.keys("1", "Enter")
                tty.wait("HIRE-COMPLETE-", also=("平台回执", "已保存实例", "已入组"), absent=("正在回复",), timeout=45)
                expected_model = "fixture/glm-5.3-flash"
            elif path == "choose":
                # Path B: unique match -> "先新建，我选吧" -> "就第二个" -> old draft invalid -> confirm once!
                api.case = "hire_flash"
                say(tty, "给这个项目新招一个用 Pi、GLM5.3 Flash 的人")
                tty.wait("方案核对", also=("新建模型实例", "fixture/glm-5.3-flash"), timeout=45)
                draft1 = turns(lab)["pending"][0]
                tty.keys("2", "Enter")
                tty.paste("先新建，我选吧")
                tty.keys("Enter")
                tty.wait("请选择模型", also=("上次提及", "fixture/glm-5.3-flash"), timeout=45)
                assert lab.api("secretary", action="personal.request", id=draft1["id"])["state"] == "superseded"
                assert lab.api("models", action="list")["profiles"] == []
                tty.keys("2", "Enter")
                tty.wait("旧版已失效", also=("新建模型实例", "本次补员没有可恢复执行的已派发目标"), timeout=45)
                assert lab.api("models", action="list")["profiles"] == []
                assert creds_snapshot(lab) == before_creds
                tty.keys("1", "Enter")
                tty.wait("HIRE-COMPLETE-", also=("平台回执", "已保存实例", "已入组"), absent=("正在回复",), timeout=45)
                expected_model = state["chosen_model"]
            elif path == "fail_then_choose":
                # Path B2: failed proposal first (no draft card!) -> follow up "先新建，我选吧" -> pick #2 -> confirm!
                api.case = "fail_then_choose"
                say(tty, "给这个项目新招一个用 Pi、GLM9.9 Missing 的人")
                tty.wait("TEMP-FAIL-RECORDED", absent=("正在回复", "方案核对"), timeout=45)
                assert not turns(lab)["pending"]
                api.case = "choose_after_fail"
                say(tty, "刚才那位我来选吧")
                tty.wait("请选择模型", also=("上次提及", "fixture/glm-5.3-flash"), timeout=45)
                tty.keys("2", "Enter")
                tty.wait("方案核对", also=("新建模型实例", "本次补员没有可恢复执行的已派发目标"), timeout=45)
                assert lab.api("models", action="list")["profiles"] == []
                tty.keys("1", "Enter")
                tty.wait("HIRE-COMPLETE-", also=("平台回执", "已保存实例", "已入组"), absent=("正在回复",), timeout=45)
                expected_model = state["chosen_model"]
            else:
                raise AssertionError(path)

            # Verify exact post-approval state: 1 profile, 1 new person, 3 project seats (leader unchanged), idle untouched.
            profs = lab.api("models", action="list")["profiles"]
            assert len(profs) == 1 and profs[0]["model"] == expected_model, profs
            board = lab.board("horizon")
            assert len(board["seats"]) == 3 and board["leader"] == LEAD and not board["orders"]
            if with_control_idle:
                assert IDLE not in board["seats"]
            assert len(creds_snapshot(lab)) == len(before_creds) + 1

        # Step 6: Restart daemon and ask "刚才那个人加好了吗？" -> exact receipt, 0 duplicate issuance/joins/runs.
        api.process.terminate()
        api.process.wait(timeout=15)
        with lab.serve(), Terminal(lab).open("zh", 120, 38) as tty:
            api.case = "restart_check"
            say(tty, "刚才那个人加好了吗？")
            tty.wait(f"RESTART-RECEIPT-{state['created_id']}-OK", absent=("正在回复", "读取许可"), timeout=45)
            assert len(lab.api("models", action="list")["profiles"]) == 1
            assert len(lab.board("horizon")["seats"]) == 3
            assert len(creds_snapshot(lab)) == len(before_creds) + 1
            assert not lab.board("horizon")["orders"]
            print(f"M63 #start path={path} control_idle={with_control_idle} seed={seed} OK ({api.posts} Pi posts)")


def run_disabled_tools_gap(lab):
    """V12: when chat tools are disabled, secretary cannot read directory or submit plans and reports gap."""
    def script(api, messages, names):
        assert "chat_lookup" not in str(names) and "chat_staffing" not in str(names), names
        return "TOOLS-DISABLED-GAP-REPORTED"

    lab.env["MPA_CHAT_TOOLS"] = "off"
    with contextlib.ExitStack() as stack:
        api = setup_empty_catalog(lab, stack, script)
        lab.new_project("horizon")
        with Terminal(lab).open("zh", 118, 36) as tty:
            say(tty, "团队一共有几个人？给 horizon 新招一个人")
            tty.wait("TOOLS-DISABLED-GAP-REPORTED", absent=("正在回复", "方案核对", "读取许可"), timeout=45)
        assert not turns(lab)["pending"]
        assert lab.api("models", action="list")["profiles"] == []
        print("M63 V12 disabled-tools gap reporting OK (0 tools exposed, 0 writes)")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="m63-start-unique-") as home:
        run_start_demo(Lab(Path(home)), with_control_idle=False, path="unique", seed=7103)
    with tempfile.TemporaryDirectory(prefix="m63-start-choose-") as home:
        run_start_demo(Lab(Path(home)), with_control_idle=True, path="choose", seed=8419)
    with tempfile.TemporaryDirectory(prefix="m63-start-failchoose-") as home:
        run_start_demo(Lab(Path(home)), with_control_idle=False, path="fail_then_choose", seed=9257)
    with tempfile.TemporaryDirectory(prefix="m63-start-notools-") as home:
        run_disabled_tools_gap(Lab(Path(home)))
