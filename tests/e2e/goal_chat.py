"""V9. A private chat decision scopes work to the displayed goal and result."""
from contextlib import ExitStack
from pathlib import Path
import tempfile
import threading

from assignment_chat import LEAD, seats
from first_project import PROJECT, login_workflow
from goal_grants import history
from model_meeting import CHECK, CHECKS, DEV, QA
from personal_tools import setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab
from terminal_lab import Terminal

REPORT = dict(action="create", outcome="Login failure report", scope="Public login form",
              acceptance="List failing inputs", verification="Repeat with empty user and wrong password")
LIMIT = dict(max_calls=1, minutes=10, children="none")


def investigation_scope(lab):
    """Hold the tool request fixed when changing only the user's wording."""
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        api = setup(lab, stack, proposed)
        api.tool = "chat_goal"
        lab.profile("engineering")
        seats(lab)
        lab.write(action="create", outcome="Other task", scope="Code", acceptance="Tests",
                  write_paths=["README.md"])
        original = lab.board()
        uid = original["instance"]
        inspect = dict(REPORT, project="a", dispatch="run")
        with Terminal(lab).open("zh", 130, 43) as tty:
            for text, args, limit in [
                ("先查哪种输入会失败，别改代码", inspect, 12),
                ("a 有人说登录有时候过不去。帮我排查一下是哪种输入会失败，先别改代码。", inspect, 12),
                ("请帮我排查登录问题，先别改代码，最多跑两次。", dict(inspect, max_calls=2), 2),
                ("帮我查查哪里的输入不对，代码先别动。", dict(inspect, **LIMIT), 1),
            ]:
                send(api, tty, text, **args)
                draft = pending(lab, tty)["effect"]
                assert draft["budget"]["max_calls"] == limit and not draft["budget"]["meetings"]
                assert not draft["order"]["write_paths"]
                tty.wait("只读", also=("合计上限 " + str(limit), "金额未知"))
                tty.keys("n")
                lab.until(lambda: turns(lab), lambda p: not p["pending"])
            for text, args in [
                ("给我创建一个登录排查工单，别改代码。", dict(inspect, write_paths=["README.md"])),
                ("帮我查一下登录失败的原因，只读。", dict(inspect, write_paths=["README.md"])),
                ("给我新建个登录调查目标，先不要动代码，最多一次。", dict(inspect, max_calls=3)),
                ("调查失败原因，别改代码。", dict(inspect, minutes=600)),
                ("启动 Other task，只读。", dict(project="a", action="run", goal="Other task", **LIMIT)),
                ("这事儿算了，给我撤了，别再弄了。", inspect),
                ("暂不调查这件事，只读。", inspect),
                ("回头再调查，先别改代码。", inspect),
                ("我就是想听听你会怎么排查，先别改代码。", inspect),
            ]:
                send(api, tty, text, **args)
                result = lab.until(lambda: turns(lab), lambda p: p["items"][-1]["text"] == text and
                                   (p["pending"] or p["items"][-1]["status"] == "done"), timeout=30)
                assert not result["pending"], text
                assert result["items"][-1]["calls"][-1]["state"] == "blocked_by_turn_intent", text
            assert lab.board() == original and not history(lab, uid) and engine.posts == 0
    print("Read-only goal previews, cost limits, existing writable goal and withdrawal verified")


def chat(lab, combined):
    working, release = threading.Event(), threading.Event()

    def agent(api, request, identity):
        assert "Login failure report" in str(request["messages"])
        assert "Repeat with empty user" in str(request["messages"])
        working.set()
        assert release.wait(90)
        return dict(action="submit", evidence="EMPTY-USER-REPORT-" + str(api.checked))

    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        engine.workflow = agent
        api = setup(lab, stack, proposed)
        stack.callback(release.set)
        api.tool = "chat_goal"
        lab.profile("engineering")
        seats(lab)
        lab.write(action="create", outcome="Leave queued", scope="Other", acceptance="Later")
        initial = lab.board()
        uid = initial["instance"]
        with Terminal(lab).open("zh", 130, 43) as tty:
            if combined:
                send(api, tty, "先查 a 登录失败的输入，只读，最多跑一次，十分钟以内。", project="a",
                     dispatch="run", **LIMIT, **REPORT)
                draft = pending(lab, tty)
                assert not history(lab, uid) and lab.board() == initial
                tty.wait("单目标", also=("合计上限 1", "只读", "Repeat with empty user", "金额未知"))
                tty.keys("n")
                tty.wait("已拒绝")
                assert lab.board() == initial and not history(lab, uid) and engine.posts == 0
                send(api, tty, "a，就按前面的只读调查开工，上限一次，十分钟。", project="a",
                     dispatch="run", **LIMIT, **REPORT)
            else:
                send(api, tty, "a 登记登录排查目标，先别开工。", project="a", dispatch="register", **REPORT)
                draft = pending(lab, tty)
                tty.wait("已登记草稿", also=("只读", "Public login form", "List failing inputs"))
                result = approve(lab, api, tty, draft)["result"]
                assert result["state"] == "DRAFT" and not result["claimed"] and engine.posts == 0
                assert not history(lab, uid)
                send(api, tty, "启动刚才登记的登录排查，十分钟最多一次。", action="run",
                     goal="Login failure", **LIMIT)
            draft = pending(lab, tty)
            tty.wait("单目标", also=("合计上限 1", "不含会议", "只读"))
            result = approve(lab, api, tty, draft)["result"]
            assert result["state"] == "READY" and not result["claimed"]
            assert working.wait(30)
            first, order = lab.board()["orders"]
            assert order["owner"] == LEAD and order["id"] == result["goal"] and order["run"]
            assert first["id"] == initial["orders"][0]["id"] and first["state"] == "READY"
            assert not order.get("write_paths") and order["state"] == "RUNNING" and not lab.board()["automatic"]
            assert history(lab, uid)[0]["remaining"] == 0
            release.set()
            submitted = lab.until(lab.board, lambda b: b["orders"][1]["state"] == "SUBMITTED")["orders"][1]
            assert submitted["result"] == "EMPTY-USER-REPORT-1"
            if not combined:
                send(api, tty, "退回这份登录报告，请补对照。", action="rework", note="Compare with successful login")
                review = pending(lab, tty)
                tty.wait("要求返工", also=("EMPTY-USER-REPORT-1", "Compare with successful login"))
                result = approve(lab, api, tty, review)["result"]
                assert result["state"] == "READY" and engine.checked == 1
                assert lab.board()["orders"][1]["feedback"][-1]["version"] == submitted["version"]
                send(api, tty, "a 登录调查再跑一次。", action="run", project="a", goal="Login failure", **LIMIT)
                approve(lab, api, tty, pending(lab, tty))
                submitted = lab.until(lab.board, lambda b: b["orders"][1]["state"] == "SUBMITTED")["orders"][1]
                assert submitted["result"] == "EMPTY-USER-REPORT-2"
            send(api, tty, "验收 a 的登录调查。", action="accept", project="a", note="Login evidence reviewed")
            review = pending(lab, tty)
            tty.wait("验收成果", also=(submitted["result"], "Login evidence reviewed"))
            assert review["effect"]["order"]["version"] == submitted["version"]
            assert review["effect"]["order"]["delivery_run"] == submitted["delivery_run"]
            assert approve(lab, api, tty, review)["result"]["state"] == "ACCEPTED"
            assert lab.board()["orders"][1]["state"] == "ACCEPTED" and not lab.board()["automatic"]
            assert not turns(lab)["pending"] and engine.checked == (1 if combined else 2)
            print("V9", "combined" if combined else "register, run, rework", api.posts, "Pi chat posts",
                  engine.checked, "individually capped runs, other goal untouched")


def integrated(lab, after_accept=None, *, home_review=None):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        api = setup(lab, stack, proposed)
        api.tool = "chat_goal"
        lab.profile("engineering")
        lab.new_project(PROJECT, {"verify_login.py": CHECK, "login.py": "# stub"})
        for agent in (LEAD, DEV, QA):
            lab.spawn(agent)
            lab.write(PROJECT, action="join", agent=agent, harness="pi", profile_id="engineering", revision=1)
        lab.write(PROJECT, action="leader", agent=LEAD)
        with Terminal(lab).open("zh", 145, 52) as tty:
            send(api, tty, "给 my-app 排个登录锁定的任务，只改 login.py，独立验证。", project=PROJECT,
                 action="create", outcome="Implement lockout", scope="Login only", write_paths=["login.py"],
                 acceptance="Lock for ten minutes after five failures", verification=CHECKS,
                 require_independent=True)
            req = pending(lab, tty)
            tty.wait("要求独立验证", also=("login.py", "Lock for ten minutes", "exact unlock"))
            goal = approve(lab, api, tty, req)["result"]["goal"]
            assert engine.posts == 0
            stages, evidence = login_workflow(lab, engine, goal, LEAD, DEV, QA)
            send(api, tty, "把刚才的任务开起来，最多五次。", action="run", project=PROJECT, max_calls=5)
            req = pending(lab, tty)
            tty.wait("合计上限 5", also=("包含范围内新增子任务",))
            approve(lab, api, tty, req)
            if home_review:
                home_review(lab, api, tty)
                assert len(stages) == 5 and engine.checked == 7
                return
            order = lab.until(lambda: lab.board(PROJECT)["orders"][0], lambda o: o["state"] == "SUBMITTED",
                              timeout=90)
            assert order["result"] == evidence and len(stages) == 5 and engine.checked == 7
            send(api, tty, "验收 my-app 登录锁定这版。", project=PROJECT, action="accept", note="Meets contract")
            req = pending(lab, tty)
            tty.wait("验证人", also=("项目基线", "Meets contract", "Verified login module"))
            assert req["effect"]["input"]["action"] == "version.promote"
            receipt = approve(lab, api, tty, req)
            assert receipt["result"]["approved_revision"] == 2
            assert lab.board(PROJECT)["orders"][0]["integration"]["promoted_revision"] == 2
            lab.api("secretary", action="personal.decide", id=req["id"], revision=req["revision"], decision="approve")
            assert lab.work(PROJECT, action="version.get", revision=2)["approved_revision"] == 2
            assert (lab.home / ("input-" + PROJECT) / "login.py").read_text() == "# stub"
            print("V9 integrated snapshot · five runs, independent verification, revision 2 once", api.posts, "Pi posts")
            if after_accept:
                after_accept(lab, api, tty)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-investigate-") as root:
        investigation_scope(Lab(Path(root)))
    for start in (True, False):
        with tempfile.TemporaryDirectory(prefix="mpa-goal-") as root:
            chat(Lab(Path(root)), start)
    with tempfile.TemporaryDirectory(prefix="mpa-goal-work-") as root:
        integrated(Lab(Path(root)))
