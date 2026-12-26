"""V7/V9. Manager and seat settings as single, rechecked decisions."""
from contextlib import ExitStack
from pathlib import Path
import tempfile
import threading

from personal_chat import rename
from personal_tools import setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab
from terminal_lab import Terminal

LEAD, DEV, TWIN, OTHER = "8951", "8952", "8953", "8954"


def seats(lab):
    lab.new_project("a")
    for agent in [LEAD, DEV]:
        lab.spawn(agent)
        lab.write(action="join", agent=agent, harness="pi", profile_id="engineering", revision=1)
    lab.write(action="leader", agent=LEAD)


def appointments(lab):
    with ExitStack() as stack:
        lab.account(stack, "engineering", LEAD, "pi")
        api = setup(lab, stack, proposed)
        api.tool = "chat_assignment"
        lab.profile("engineering")
        seats(lab)
        for agent in [TWIN, OTHER]:
            lab.spawn(agent)
            rename(lab, agent, "Alex")
        with Terminal(lab).open("zh", 120, 38) as tty:
            api.clarified = dict(action="appoint", person=OTHER, projects=["a"], until="2098-07-01", level=1)
            send(api, tty, "Alex 管 a 到 2098 年 7 月 1 日，只给建议。", **dict(api.clarified, person="Alex"))
            tty.wait("请选择同名人员", also=(TWIN, OTHER), timeout=30)
            assert not lab.api("director", action="manager")["agent"]
            tty.keys("2", "Enter")
            req = pending(lab, tty)
            tty.wait("任命总经理", also=("L1 建议", "2098-07-01", OTHER))
            assert req["effect"]["person"]["id"] == OTHER
            assert approve(lab, api, tty, req)["result"]["epoch"] == 1
            old = lab.api("director", action="manager")
            assert old["agent"] == OTHER and set(old["policy"]["projects"]) == {"a"}
            send(api, tty, "把现任总经理的权限调到可排队，其他保留。", action="appoint", person=OTHER, level=2)
            req = pending(lab, tty)
            tty.wait("L2", also=("2098-07-01", "L1"))
            approve(lab, api, tty, req)
            new = lab.api("director", action="manager")
            assert new["policy"] == dict(old["policy"], level=2)
            send(api, tty, "解除总经理。", action="dismiss")
            req = pending(lab, tty)
            tty.wait("解除总经理", also=("L2", OTHER))
            approved = approve(lab, api, tty, req)
            assert approved["result"]["epoch"] == 3 and not lab.api("director", action="manager")["agent"]
            send(api, tty, "让 Seat8952 当 a 的负责人。", action="leader", project="a", person="Seat8952")
            req = pending(lab, tty)
            tty.wait("项目负责人", also=(LEAD, DEV, "需交接"))
            assert lab.board()["leader"] == LEAD
            approve(lab, api, tty, req)
            assert lab.board()["leader"] == DEV
            print("V9 homonym, term, level-only renewal, dismissal, project leader", api.posts, "Pi posts")


def runtime(lab, active):
    working, release = threading.Event(), threading.Event()

    def hold(api, req, identity):
        working.set()
        assert release.wait(95)
        return dict(action="submit", evidence="Completed under previous model")

    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        engine.workflow = hold
        models_file = lab.home / "private-engineering" / "models.json"
        models_file.write_text(models_file.read_text().replace('"reasoning": false', '"reasoning": true'))
        lab.refs["engineering"] = lab.import_login("engineering")
        api = setup(lab, stack, proposed)
        stack.callback(release.set)
        api.tool = "chat_assignment"
        lab.profile("engineering")
        seats(lab)
        if active:
            lab.write(action="create", scope="report", outcome="Confirm", acceptance="checked")
            lab.write(action="automatic", on=True)
            assert working.wait(30)
        before = lab.board()
        catalog = lab.api("models", action="list")
        with Terminal(lab).open("zh", 126, 40) as tty:
            send(api, tty, "a 除 Seat8952 都换成 high，存为 careful。", action="runtime", project="a",
                 role="all", exclude=["Seat8952"], effort="high", new_profile="careful")
            req = pending(lab, tty)
            tty.wait("新建模型实例", also=("careful", "high", "共享实例", "engineering"))
            assert lab.api("models", action="list") == catalog
            assert lab.board()["seats"] == before["seats"]
            if active:
                tty.wait("当前运行结束后切换", also=("付费运行",))
                result = approve(lab, api, tty, req)["result"]
                assert result["after_run"] == 1 and result["created_profiles"] == 1
                during = lab.board()
                assert during["pending_after"][LEAD] == req["effect"]["seats"][0]["after_run"]
                assert during["seats"] == before["seats"]
                assert during["pending_runtimes"][LEAD]["effort"] == "high"
                release.set()
                final = lab.until(lab.board, lambda b: not b.get("pending_after"), timeout=35)
                assert engine.checked == 1 and final["orders"][0]["state"] == "SUBMITTED"
                print("V9 one live run on old profile, queued one seat switch", api.posts, "Pi chat posts")
            else:
                lab.write(action="priority", priority=5)
                tty.keys("1", "Enter")
                tty.wait("旧版已失效")
                assert lab.api("models", action="list") == catalog
                assert lab.board()["seats"] == before["seats"]
                assert turns(lab)["pending"][0]["revision"] == 2
                tty.keys("n")
                tty.wait("已拒绝")
                assert lab.api("models", action="list") == catalog
                send(api, tty, "a 的负责人换成 high，不动其他人。", action="runtime", project="a",
                     role="leader", effort="high")
                result = approve(lab, api, tty, pending(lab, tty))["result"]
                assert result["count"] == 1 and result["created_profiles"] == 1
                final = lab.board()
                print("V7 drift, rejected revision, then save and switch as one decision", api.posts, "Pi posts")
            assert final["seats"][DEV] == before["seats"][DEV]
            old, new = before["seats"][LEAD], final["seats"][LEAD]
            assert new["profile_id"] != old["profile_id"] and new["effort"] == "high"
            assert all(new[k] == old[k] for k in ["harness", "model", "source_ref"])


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-mgr-") as root:
        appointments(Lab(Path(root)))
    for live in (False, True):
        with tempfile.TemporaryDirectory(prefix="mpa-assign-") as root:
            runtime(Lab(Path(root)), live)
