"""M61 V5/V6/V7/V9: Empty-catalog hiring via live host discovery, explicit user choice list,
consolidated profile+person+seat review, refusal zero-write, crash recovery, and post-restart receipt."""
import contextlib
import json
from pathlib import Path
import sqlite3
import tempfile

from model_discovery_chat import setup_empty_catalog
from personal_tools import model_input, say, turns
from roadmap_lab import Lab
from terminal_lab import Terminal

LEAD = "8951"


def cred_files(lab):
    return {p.name: p.stat().st_ino for p in (lab.root / "state" / "credentials").glob("agent-*.json")}


def exercise_unique_and_choice(lab):
    state = {"chosen_ref": None, "list_version": None, "chosen_model": None}

    def script(api, messages, names):
        inp = model_input(messages)
        cont = inp.get("continuation") or {}
        tools = [m["content"] for m in messages if m["role"] == "tool"]
        if cont.get("state") == "done":
            return "HIRE-DONE-REPORTED"
        if cont.get("change") == "先新建，我选吧":
            return "chat_staffing", dict(
                mode="hire", project="alpha", count=1, harness="pi",
                model="GLM5.3 Flash", choose_model=True,
            )
        if cont.get("selected_option"):
            opt = cont["selected_option"]
            state["chosen_ref"] = opt["candidate_ref"]
            state["list_version"] = cont["list_version"]
            state["chosen_model"] = opt["selection"]
            return "chat_staffing", dict(
                mode="hire", project="alpha", count=1, harness="pi",
                candidate_ref=opt["candidate_ref"],
                choice_list_version=cont["list_version"],
            )
        if api.case == "standalone_deny":
            return "chat_staffing", dict(mode="hire", count=1, harness="pi", model="GLM5.3 Flash")
        if api.case == "project_hire_then_choose":
            return "chat_staffing", dict(
                mode="hire", project="alpha", count=1, harness="pi", model="GLM5.3 Flash"
            )
        if api.case == "after_restart":
            om = inp["open_matters"]
            assert len(om["recent_done"]) >= 1, om
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified" and data["status"] == "done", data
                assert data["result"]["created"] == 1 and data["result"]["joined"] == 1, data
                assert len(data["result"]["profiles_created"]) == 1, data
                return "POST-RESTART-CONFIRMED"
            return "chat_follow", dict(action="status")
        raise AssertionError((api.case, inp))

    with contextlib.ExitStack() as stack:
        api = setup_empty_catalog(lab, stack, script)
        lab.new_project("alpha")
        lab.spawn(LEAD)
        lab.write("alpha", action="join", agent=LEAD, harness="pi")
        lab.write("alpha", action="leader", agent=LEAD)
        before_creds = cred_files(lab)

        with Terminal(lab).open("zh", 120, 38) as tty:
            # 1. Standalone hiring from empty catalog -> review shows new profile -> deny leaves 0 writes!
            api.case = "standalone_deny"
            say(tty, "先单独新招一个用 Pi、GLM5.3 Flash 的人")
            tty.wait("方案核对", also=("新建模型实例", "fixture/glm-5.3-flash", "无项目"), timeout=45)
            assert lab.api("models", action="list")["profiles"] == []
            assert cred_files(lab) == before_creds
            tty.keys("n")
            tty.wait("已拒绝", timeout=15)
            assert lab.api("models", action="list")["profiles"] == []
            assert cred_files(lab) == before_creds

            # 2. Project hiring unique match -> user edits with "先新建，我选吧" -> versioned choice list -> pick #2 -> approve!
            api.case = "project_hire_then_choose"
            say(tty, "给 alpha 新招一个用 Pi、GLM5.3 Flash 的人")
            tty.wait("方案核对", also=("新建模型实例", "fixture/glm-5.3-flash", "保留负责人"), timeout=45)
            draft1 = turns(lab)["pending"][0]
            assert draft1["effect"]["create_profiles"][0]["model"] == "fixture/glm-5.3-flash"
            assert lab.api("models", action="list")["profiles"] == []

            # Edit -> "先新建，我选吧"
            tty.keys("2", "Enter")
            tty.paste("先新建，我选吧")
            tty.keys("Enter")
            tty.wait("请选择模型", also=("上次提及", "fixture/glm-5.3-flash"), timeout=45)
            assert lab.api("secretary", action="personal.request", id=draft1["id"])["state"] == "superseded"
            assert lab.api("models", action="list")["profiles"] == []
            assert cred_files(lab) == before_creds

            # Pick #2 -> consolidated review replaces old draft, still 0 writes!
            tty.keys("2", "Enter")
            tty.wait("旧版已失效", also=("新建模型实例", "本次补员没有可恢复执行的已派发目标"), timeout=45)
            draft2 = turns(lab)["pending"][0]
            assert draft2["effect"]["target"]["active_dispatch"] is None
            assert draft2["effect"]["create_profiles"][0]["model"] == state["chosen_model"]
            assert state["chosen_model"] != "fixture/glm-5.3-flash"
            assert lab.api("models", action="list")["profiles"] == []
            assert cred_files(lab) == before_creds

            # Approve ONCE -> 1 profile saved, 1 agent created, 1 seat joined!
            tty.keys("1", "Enter")
            tty.wait("HIRE-DONE-REPORTED", also=("平台回执", "已保存实例", "已入组"), absent=("正在回复",), timeout=45)
            profiles = lab.api("models", action="list")["profiles"]
            assert len(profiles) == 1 and profiles[0]["model"] == state["chosen_model"], profiles
            board = lab.board("alpha")
            assert len(board["seats"]) == 2 and board["leader"] == LEAD
            assert len(cred_files(lab)) == len(before_creds) + 1
            created_id = draft2["effect"]["people"][0]["id"]
            assert board["seats"][created_id]["profile_id"] == profiles[0]["profile_id"]

        # 3. Restart daemon and ask "刚才那个人加好了吗？" -> reports original receipt with 0 duplicates!
        api.process.terminate()
        api.process.wait(timeout=15)
        with lab.serve(), Terminal(lab).open("zh", 120, 38) as tty:
            api.case = "after_restart"
            say(tty, "刚才那个人加好了吗？")
            tty.wait("POST-RESTART-CONFIRMED", absent=("正在回复", "读取许可"), timeout=45)
            assert len(lab.api("models", action="list")["profiles"]) == 1
            assert len(lab.board("alpha")["seats"]) == 2
            assert len(cred_files(lab)) == len(before_creds) + 1
            print("M61 V5/V6/V7/V9 empty-catalog unique match, refusal, explicit choice list, approve & restart OK",
                  api.posts, "Pi chat posts")


def exercise_crash_after_profile_and_credential(lab):
    def script(api, messages, names):
        inp = model_input(messages)
        if (inp.get("continuation") or {}).get("state") == "done":
            return "CRASH-RECOVERED-OK"
        return "chat_staffing", dict(
            mode="hire", project="alpha", count=1, harness="pi", model="GLM5.3 Flash"
        )

    with contextlib.ExitStack() as stack:
        api = setup_empty_catalog(lab, stack, script)
        lab.new_project("alpha")
        lab.spawn(LEAD)
        lab.write("alpha", action="join", agent=LEAD, harness="pi")
        lab.write("alpha", action="leader", agent=LEAD)
        before_creds = cred_files(lab)

        with Terminal(lab).open("zh", 120, 38) as tty:
            say(tty, "给 alpha 新招一个用 Pi、GLM5.3 Flash 的人")
            tty.wait("方案核对", also=("新建模型实例", "fixture/glm-5.3-flash"), timeout=45)
            draft = turns(lab)["pending"][0]
            new_id = draft["effect"]["people"][0]["id"]
            cred_path = lab.root / "state" / "credentials" / f"agent-{new_id}.json"

            # Seeing the hard link does not stop the next transaction. On a
            # busy machine the daemon can commit the join and return "done"
            # before a credential observer gets scheduled to send SIGKILL.
            # Fail only the team step on this disposable database, so rollback
            # holds the exact partial state regardless of scheduler latency.
            db_path = lab.root / "state" / "mailbox.sqlite3"
            with contextlib.closing(sqlite3.connect(db_path, isolation_level=None)) as db:
                db.execute("""
                    CREATE TRIGGER m61_interrupt_join BEFORE INSERT ON chat_plan_steps
                    WHEN NEW.step = 'team'
                    BEGIN SELECT RAISE(ABORT, 'm61_interrupt_join'); END
                """)
                try:
                    tty.keys("1", "Enter")
                    partial = lab.until(
                        lambda: lab.api("secretary", action="personal.request", id=draft["id"]),
                        lambda r: r["state"] == "done" or (r.get("receipt") or {}).get("reason"),
                        timeout=20,
                    )
                    assert partial["state"] == "executing", partial["state"]
                    receipt = partial["receipt"]
                    assert receipt["unified_state"] == "partially_completed"
                    assert receipt["reason"] == "internal_error", receipt["reason"]
                    assert [s["kind"] for s in receipt["completed"]] == ["profile", "created"]
                    assert receipt["completed"][1]["id"] == new_id
                    inode = cred_path.stat().st_ino
                    api.process.kill()
                    api.process.wait(timeout=10)
                finally:
                    db.execute("DROP TRIGGER m61_interrupt_join")

        # Resume the original partial request with Ctrl+O after restart.
        with lab.serve():
            pending = [(r["id"], r["state"]) for r in turns(lab)["pending"]]
            assert pending == [(draft["id"], "executing")], pending
            assert cred_path.stat().st_ino == inode
            assert len(lab.api("models", action="list")["profiles"]) == 1
            assert set(lab.board("alpha")["seats"]) == {LEAD}
            with Terminal(lab).open("zh", 120, 38) as tty:
                tty.keys("C-o")
                tty.wait("续办未完成部分", also=("已保存实例", "已创建"), timeout=20)
                tty.keys("1", "Enter")
                tty.wait("CRASH-RECOVERED-OK", also=("平台回执", "已入组"), absent=("正在回复",), timeout=45)
            assert cred_path.stat().st_ino == inode
            assert len(lab.api("models", action="list")["profiles"]) == 1
            assert set(lab.board("alpha")["seats"]) == {LEAD, new_id}
            assert not turns(lab)["pending"]
            final = lab.api("secretary", action="personal.request", id=draft["id"])
            assert final["state"] == "done"
            assert [s["kind"] for s in final["receipt"]["completed"]] == ["profile", "created", "joined"]
            assert len(cred_files(lab)) == len(before_creds) + 1
            print("M61 V9 crash recovery after profile+credential creation OK (1 profile, 1 agent, 1 seat)")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="m61-choice-") as home:
        exercise_unique_and_choice(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="m61-crash-") as home:
        exercise_crash_after_profile_and_credential(Lab(Path(home)))
