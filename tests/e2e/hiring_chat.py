"""V6/V7. Only initial setup and independent concurrent changes write via admin.
All user actions from the goal to its receipt use the normal interactive mpa.
The real Pi SDK talks only to a deterministic local model endpoint.
"""
import contextlib
import time
from concurrent.futures import ThreadPoolExecutor

from personal_chat import pick
from pathlib import Path
import tempfile

from personal_tools import setup, say, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

LEAD, AVAILABLE = "8911", "8912"
GOAL = "给 login 项目新招两个开发，都用 Codex，其他按默认来。"


def hiring(api, messages, names):
    wire = str(messages)
    assert "chat_staffing" in str(names)
    last = [m for m in messages if m["role"] == "tool"]
    if last:
        raise AssertionError(str(last[-1]["content"])[:260])
    if "created" in wire and "joined" in wire:
        return "RECEIPT-REPORTED"
    if "prior_input" in wire and "改为一人" in wire:
        return "chat_staffing", dict(api.plan, count=1)
    if "First addition leads" in wire:
        return "chat_staffing", dict(api.plan, leader="first")
    if "Which account and model profile?" in wire and "account-b" in wire:
        return "chat_staffing", dict(api.plan, profile="account-b")
    assert "Seat891" not in wire
    return "chat_staffing", api.plan


def account(lab, stack, key):
    lab.account(stack, key, "0", "codex")
    lab.profile(key)


def configure(lab, stack, default=True):
    api = setup(lab, stack, hiring)
    account(lab, stack, "engine")
    if default:
        lab.api("models", action="default.set", harness="codex", profile_id="engine", revision=1,
                version=lab.api("models", action="list")["version"], request_id=nonce())
    api.plan = dict(mode="hire", count=2, harness="codex", project="login", position="开发")
    return api


def project(lab):
    lab.new_project("login")
    for agent in (LEAD, AVAILABLE):
        lab.spawn(agent)
    lab.write("login", action="join", agent=LEAD, harness="pi")
    lab.write("login", action="leader", agent=LEAD)


def files(lab):
    return {p.name: p.stat().st_ino for p in (lab.root / "state" / "credentials").glob("agent-*.json")}


def plan(lab, tty, goal=GOAL):
    say(tty, goal)
    tty.wait("方案核对", also=("仅批准本版", "修改方案", "拒绝", "结果将告知秘书"), timeout=35)
    pending = turns(lab)["pending"]
    assert len(pending) == 1 and pending[0]["kind"] == "plan"
    return pending[0]


def approve(lab, tty, request, count):
    tty.keys("1", "Enter")
    tty.wait("平台回执", timeout=15)
    tty.wait("RECEIPT-REPORTED", absent=("正在回复",), timeout=35)
    receipt = lab.api("secretary", action="personal.request", id=request["id"])
    assert receipt["state"] == "done" and receipt["review_id"] == request["review_id"]
    assert receipt["receipt"]["result"]["created"] == count
    return receipt


def exercise(lab, case):
    with contextlib.ExitStack() as stack:
        api = configure(lab, stack)
        project(lab)
        pinned = dict(profile_id="engine", revision=1)
        if case == "pinned-org":
            lab.api("secretary", action="personal.bind", scope="default",
                    binding=pinned, version=0, request_id=nonce())
        if case.startswith("pinned-"):
            lab.profile("engine", revision=1)
        before = files(lab)
        with Terminal(lab).open("zh", 116, 36) as tty:
            draft = plan(lab, tty)
            tty.wait("新建 2", also=("保留负责人", "engine", "全局默认", "本次补员没有可恢复执行的已派发目标"))
            assert draft["effect"]["target"]["active_dispatch"] is None
            assert files(lab) == before and set(lab.board("login")["seats"]) == {LEAD}
            people = draft["effect"]["people"]
            assert len({p["name"] for p in people}) == len({p["reference"] for p in people}) == 2
            assert all(p["create"] and p["runtime"]["harness"] == "codex" for p in people)
            assert not any(p["name"] in str(api.prompts) for p in people)
            if case == "reject":
                tty.paste("1\n")
                tty.keys("Enter")
                assert turns(lab)["pending"][0]["state"] == "pending"
                tty.keys("n")
                tty.wait("已拒绝")
                assert files(lab) == before and set(lab.board("login")["seats"]) == {LEAD}
                assert not turns(lab)["pending"] and api.posts == 1
                print("V6 refused two hires, preview and refusal left identities, credentials and seats unchanged")
                return
            if case == "edit":
                tty.keys("2", "Enter")
                tty.paste("改为一人，其余保留")
                tty.keys("Enter")
                tty.wait("旧版已失效", also=("新建 1",), timeout=35)
                assert lab.api("secretary", action="personal.request", id=draft["id"])["state"] == "superseded"
                draft = turns(lab)["pending"][0]
                assert draft["revision"] == 2 and draft["effect"]["people"][0] == people[0]
                people = draft["effect"]["people"]
            if case == "change":
                # Independent administrator concurrently changes the default.
                account(lab, stack, "alternate")
                lab.api("models", action="default.set", harness="codex", profile_id="alternate", revision=1,
                        version=lab.api("models", action="list")["version"], request_id=nonce())
                tty.keys("1", "Enter")
                tty.wait("旧版已失效", also=("alternate",), timeout=15)
                assert lab.api("secretary", action="personal.request", id=draft["id"])["state"] == "replaced"
                assert files(lab) == before and set(lab.board("login")["seats"]) == {LEAD}
                draft = turns(lab)["pending"][0]
                assert draft["revision"] == 2 and draft["effect"]["people"][0]["id"] == people[0]["id"]
                people = draft["effect"]["people"]
            if case.startswith("pinned-"):
                assert all(p["runtime"]["binding"] == p["chat"]["binding"] == pinned for p in people)
            receipt = approve(lab, tty, draft, len(people))
            board = lab.board("login")
            assert set(board["seats"]) == {LEAD, *(p["id"] for p in people)}
            assert board["leader"] == LEAD and not board["orders"] and not board["automatic"]
            assert len(files(lab)) - len(before) == len(people)
            for p in people:
                person = next(x for x in receipt["receipt"]["completed"] if x.get("id") == p["id"])
                assert person["name"] == p["name"] and person["identity"] == p["reference"]
                seat = board["seats"][p["id"]]
                assert seat["harness"] == "codex" and p["runtime"]["binding"]["profile_id"] in str(seat)
                private = lab.api("secretary", action="personal.list",
                                  to=dict(id=p["id"], identity=p["reference"], role="person"))
                expected = "default" if case == "pinned-org" else "person"
                assert private["model"]["origin"] == expected and not private["items"]
                if case.startswith("pinned-"):
                    assert private["model"]["binding"] == pinned and seat["revision"] == 1
            assert not turns(lab)["pending"] and not lab.apis["engine"].posts
            print("V6/V7", case, len(people), "created and joined, idle colleague retained, roles unchanged,",
                  api.posts, "scripted Pi posts")


def variations(lab, case):
    with contextlib.ExitStack() as stack:
        api = configure(lab, stack, False)
        if case in ("transfer", "group"):
            project(lab)
        if case in ("leader", "mixed"):
            lab.new_project("login")
        if case == "mixed":
            for agent in (LEAD, AVAILABLE, "8913"):
                lab.spawn(agent)
        if case == "sources":
            account(lab, stack, "account-b")
        api.plan = {
            "person": dict(mode="hire", names=["New Colleague"], harness="codex"),
            "transfer": dict(mode="transfer", project="login", harness="codex"),
            "leader": dict(mode="hire", project="login", harness="codex"),
            "mixed": dict(mode="mixed", project="login", people=[AVAILABLE], count=3, leader="first_hire",
                          positions=["测试", "负责人", "开发"], harness="codex"),
            "group": dict(mode="fill", project="login", count=2, group="Bridge", harness="codex"),
            "sources": dict(mode="hire", harness="codex"),
        }[case]
        before = files(lab)
        with Terminal(lab).open("zh", 118, 38) as tty:
            goal = {"person": "给我加个新 agent，命名为 New Colleague，用 Codex",
                    "transfer": "把现有空闲同事调一个过来，用 Codex，放到 login",
                    "leader": "给 login 新建一个 Agent，用 Codex",
                    "mixed": "让 8912 来做测试，再新招一位带队和一位开发，都用 Codex，加入 login",
                    "group": "login 补两个人，用 Codex，组建 Bridge 小组",
                    "sources": "招个新员工，用 Codex"}[case]
            if case in ("leader", "sources"):
                say(tty, goal)
                tty.wait("项目尚无负责人" if case == "leader" else "请选用哪个账号",
                         timeout=30)
                assert files(lab) == before
                tty.keys("1", "Enter")
                tty.wait("方案核对", timeout=30)
                draft = turns(lab)["pending"][0]
            else:
                draft = plan(lab, tty, goal)
            new = {"transfer": 0, "mixed": 2}.get(case, 1)
            if case == "mixed":
                people = draft["effect"]["people"]
                assert [p["position"] for p in people] == ["测试", "负责人", "开发"]
                assert [p["create"] for p in people] == [False, True, True]
                assert people[0]["id"] == AVAILABLE and not lab.board("login")["seats"]
                assert draft["effect"]["target"]["leader"] == people[1]["id"]
                tty.wait("新建 2", also=("测试", "负责人", "开发"))
            assert draft["effect"]["create"] == new
            if case == "sources":
                tty.wait("account-b")
            if case == "person":
                tty.wait("New Colleague", also=("无项目",))
            receipt = approve(lab, tty, draft, new)["receipt"]["result"]
            assert len(files(lab)) == len(before) + new
            if case == "mixed":
                assert [p["position"] for p in receipt["people"]] == ["测试", "负责人", "开发"]
                b = lab.board("login")
                assert set(b["seats"]) == {p["id"] for p in people} and b["leader"] == people[1]["id"]
                assert api.posts == 2 and not turns(lab)["pending"]
            if case == "leader":
                assert lab.board("login")["leader"] == draft["effect"]["people"][0]["id"]
            if case in ("transfer", "group"):
                b = lab.board("login")
                assert AVAILABLE in b["seats"] and b["leader"] == LEAD
                if case == "group":
                    groups = lab.api("secretary", action="groups.list", project="login", instance=b["instance"])
                    assert len(groups["groups"]) == 1 and groups["groups"][0]["members"] == 2
            if case == "person":
                p = draft["effect"]["people"][0]
                host = lab.apis["engine"]
                host.owner, host.reply = p["id"], "NEW-CONTACT-OK"
                pick(tty, p["id"], "本人 · New Colleague")
                say(tty, "你好")
                tty.wait("NEW-CONTACT-OK", timeout=60)
                assert host.checked == 1
            print("V6", case, api.posts, "scripted Pi posts, Codex chats", lab.apis["engine"].checked)


def two_clients(lab):
    with contextlib.ExitStack() as stack:
        api = configure(lab, stack)
        project(lab)
        first = stack.enter_context(Terminal(lab).open("zh", 116, 36))
        second = Terminal(lab)
        second.args[2] = str(lab.home / "other.sock")
        stack.enter_context(second.open("zh", 116, 36))
        draft = plan(lab, first)
        second.wait("方案核对", also=("新建 2",), timeout=20)
        with ThreadPoolExecutor(2) as pool:
            replies = [pool.submit(tty.keys, "1", "Enter") for tty in (first, second)]
            for reply in replies:
                reply.result()
        for tty in (first, second):
            tty.wait("RECEIPT-REPORTED", also=("平台回执",), absent=("正在回复", "方案核对"), timeout=40)
        receipt = lab.api("secretary", action="personal.request", id=draft["id"])["receipt"]
        assert len(receipt["completed"]) == 3 and api.posts == 2
        assert len(lab.board("login")["seats"]) == 3
        print("V7 two terminals, one approval effect, one reporting turn")


def interrupted(lab):
    with contextlib.ExitStack() as stack:
        api = configure(lab, stack)
        project(lab)
        before = files(lab)
        with Terminal(lab).open("zh", 118, 38) as tty:
            draft = plan(lab, tty)
            first = draft["effect"]["people"][0]["id"]
            path = lab.root / "state" / "credentials" / f"agent-{first}.json"

            def power_loss():
                # Watch only our own disposable directory. Stop the daemon as
                # soon as the first identity is published, before team commit.
                end = time.monotonic()+15
                while time.monotonic()<end:
                    if path.exists():
                        api.process.kill()
                        return path.stat().st_ino
                raise AssertionError("no credential published")

            with ThreadPoolExecutor(1) as pool:
                crash = pool.submit(power_loss)
                tty.keys("1", "Enter")
                inode = crash.result()
                api.process.wait(8)
        with lab.serve():
            row, = turns(lab)["pending"]
            assert row["id"] == draft["id"] and row["revision"] == 1 and row["state"] == "executing"
            assert set(lab.board("login")["seats"]) == {LEAD} and row["receipt"]["completed"]
            with Terminal(lab).open("zh", 118, 38) as tty:
                tty.keys("C-o")
                tty.wait("续办未完成部分", also=("已创建",))
                tty.keys("1", "Enter")
                # Drop the client after commit, before reading the answer.
                lab.until(lambda: lab.board("login"), lambda b: len(b["seats"]) == 3, timeout=20)
            lab.until(lambda: turns(lab), lambda p: p["items"][-1]["status"] == "done", timeout=35)
            assert path.stat().st_ino == inode
            final = files(lab)
            assert len(final) == len(before)+2 and api.posts == 2
        with lab.serve(), Terminal(lab).open("zh", 118, 38) as tty:
            tty.wait("平台回执", also=("RECEIPT-REPORTED", "已入组"))
            assert final == files(lab) and not turns(lab)["pending"] and api.posts == 2
            assert len(lab.board("login")["seats"]) == 3
        print("V7 daemon killed after credential, same approval resumed on restart, reply dropped, inode stable")


if __name__ == "__main__":
    for scenario in ("reject", "edit", "approve", "change", "pinned-org", "pinned-person"):
        with tempfile.TemporaryDirectory(prefix="mpa-hire-") as root:
            exercise(Lab(Path(root)), scenario)
    for scenario in ("person", "transfer", "leader", "group", "sources", "mixed"):
        with tempfile.TemporaryDirectory(prefix="mpa-hire-") as root:
            variations(Lab(Path(root)), scenario)
    with tempfile.TemporaryDirectory(prefix="mpa-hire-") as root:
        interrupted(Lab(Path(root)))
    with tempfile.TemporaryDirectory(prefix="mpa-double-") as root:
        two_clients(Lab(Path(root)))
