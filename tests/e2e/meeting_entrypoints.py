"""V13/V15. Preserve meeting and decision limits from CLI, workbench and Home."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from personal_tools import setup, turns
from plan_lab import dispatched, proposed, send, wait_for_dispatch
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal
from workbench_upgrade import readonly


TOPICS = [
    ("先开会再决定是否切换存储方案，然后实现导出。", (True, False)),
    ("修复导出，先开会，是否切换存储方案由我决定。", (True, True)),
    ("修复导出，我来决定是否切换存储方案。", (True, True)),
    ("Fix export. Meet first to decide whether to change storage.", (True, False)),
    ("Fix export. Meet first. I will decide whether to change storage.", (True, True)),
    ("修复导出，是否切换存储方案不由我决定。", (False, False)),
    ("修复导出，不用先开会，是否切换存储方案不由我决定。", (False, False)),
    ("Fix export. Do not meet first.", (False, False)),
    ("修复导出，是否验收由我决定。", (False, False)),
    ("Fix export. I will decide whether to accept the final result.", (False, False)),
    ("修复导出，先开会，是否验收由我决定。", (True, False)),
    ("Fix export. Meet first. I will decide whether to accept the final result.", (True, False)),
    ("修复导出，文档示例是‘先开会，是否切换存储方案由我决定’。", (False, False)),
    ("Fix export. The phrase 'Meet first to decide whether to change storage' is an example.", (False, False)),
]

QUESTIONS = (
    "app 先开会再决定是否切换存储方案，然后实现导出了吗？",
    "app 先开个会，接着核对字段，再更新 CSV 导出了没",
    "app 先开会，然后试过新方案了吗？",
    "app 团队先核对缓存条目，再合并重复记录了没",
    "app 小组先核验字段，接着更新 CSV 导出了没有",
    "app 团队先开会讨论过方案，然后导出测试已经通过。",
    "app 是否应该先开会再决定存储方案？",
    "app 是否由我决定切换存储方案？",
    "app 是否先开会",
    "app 是否由我决定切换存储方案",
    "Should we meet first to decide whether to change storage in app?",
    "Do we need to meet first for project app?",
    "Can we meet first in app",
    "只讨论 app 是否应该先开会，不要下单。",
    "Only discuss whether to meet first in app.",
)

CASES = TOPICS + [
    ("修复导出，先开会，产品方向由我决定", (True, True)),
    ("Fix export. Meet first, I will decide the product direction.", (True, True)),
    ("修复导出，先开会，最后由我验收。", (True, False)),
    ("Fix export. Hold a meeting first. I will review the final result.", (True, False)),
    ("修复导出，产品方向由我决定。", (True, True)),
    ("Fix export. Leave the decision to me.", (True, True)),
    ("修复导出，不用先开会，产品方向不由我决定。", (False, False)),
    ("修复导出，记录里写着‘先开会，产品方向由我决定’。", (False, False)),
    ("Fix export. The phrase 'Meet first, I will decide.' is an example.", (False, False)),
    ("修复导出，完成后由我验收。", (False, False)),
    ("Fix export. I will accept the final result.", (False, False)),
    ("修复导出，先开会，最终验收由我决定。", (True, False)),
    ("Fix export. Meet first, I will decide whether to accept the final result.", (True, False)),
    ("修复导出，先开会，验收标准由我决定。", (True, True)),
    ("Fix export. Meet first, I will decide the acceptance criteria.", (True, True)),
    ("修复导出，产品方向和最终验收由我决定。", (True, True)),
    ("Fix export. I will decide both the product direction and final acceptance.", (True, True)),
]


def verify(lab, uid, root, source, expected, route):
    def limits(item):
        return item.get("meeting_first", False), item.get("meeting_decision", False)

    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        row, = db.execute("""
            SELECT s.original, i.evidence, i.constraints_json, o.constraints_json
            FROM dispatch_items i JOIN dispatch_sources s ON s.id=i.source
            JOIN order_dispatch o USING(uid,source,slot)
            WHERE i.uid=? AND o.order_id=? AND s.sealed=1
        """, (uid, root["id"])).fetchall()
        if route == "cli":
            request, = db.execute(
                "SELECT request FROM work_log WHERE project='app' AND actor='0' AND response->>'id'=?",
                (root["id"],)).fetchone()
            original = json.loads(request)
            assert original["outcome"] == source
            assert "meeting_first" not in original and "meeting_decision" not in original
            assert lab.work("app", **original)["id"] == root["id"]
    assert row[0] == row[1] == source
    assert row[2] == row[3]
    frozen = json.loads(row[2])
    assert limits(frozen.get("constraints", frozen)) == expected, source
    assert limits(root) == expected, source


def project(lab):
    lab.new_project("app")
    for actor in ("8971", "8972"):
        lab.spawn(actor)
        lab.write("app", action="join", agent=actor, harness="pi")
    lab.write("app", action="leader", agent="8971")
    # Keep every instruction on disk without a worker consuming its first meeting.
    lab.write("app", action="automatic", on=False)
    return lab.board("app")["instance"]


def scenarios(rows, case):
    # Keep the no-meeting controls in either subset. Without a selector
    # every original instruction runs once, including all questions below.
    return [(prompt, (meeting, decision)) for prompt, (meeting, decision) in rows
            if case is None or not meeting or decision == (case == "V15")]


def exercise(lab, case):
    uid = project(lab)
    lab.api("secretary", action="access", project="app", instance=uid, enabled=True, version=0)
    for route in ("cli", "workbench"):
        # An explicit task command still creates an order when its text
        # describes a question. It must not turn the question into a meeting.
        cases = scenarios(CASES, case) + ([(q, (False, False)) for q in QUESTIONS] if route == "cli" else [])
        for text, expected in cases:
            n = len(lab.board("app")["orders"])
            if route == "cli":
                source = text
                lab.invoke("mpa", "-p", "app", "task", text, "--write", "src")
            else:
                source = ("take over app and " if text.isascii() else "给 app 下单，") + text
                req = dict(project="app", action="send", text=source, request_id=nonce())
                receipt = lab.api("secretary", **req)
                assert receipt["status"] == "done", (source, receipt["status"])
                assert lab.api("secretary", **req)["order_id"] == receipt["order_id"]
            board = lab.board("app")
            assert len(board["orders"]) == n + 1 and not board["active_runs"]
            root = board["orders"][-1]
            if route == "workbench":
                assert root["id"] == receipt["order_id"]
            else:
                assert root["write_paths"] == ["src"]
            verify(lab, uid, root, source, expected, route)
        print(route, len(cases), "meeting constraints verified")
    for prompt in QUESTIONS:
        before = lab.board("app")
        reply = lab.api("secretary", project="app", action="send", text=prompt, request_id=nonce())
        assert reply["status"] == "clarify" and lab.board("app") == before, prompt
    print("workbench", len(QUESTIONS), "questions verified")


def home(lab, stack, case):
    api = setup(lab, stack, proposed)
    api.tool = "chat_goal"
    uid = project(lab)
    # The host proposes the same write even for questions. Only the
    # authenticated instruction may create work or reserve the decision.
    args = dict(project="app", action="create", outcome="Repair export",
                scope="Export", acceptance="Check export", verification="Run tests",
                work_kind="change", write_paths=["src"])
    with Terminal(lab).open("zh", 130, 43) as tty:
        topics = [(("Please give project app this task. " if text.isascii() else "请让 app ") + text, limits)
                  for text, limits in scenarios(TOPICS, case)]
        questions = list(QUESTIONS)
        if case != "V15":
            topics.extend([
                ("app 先开会再决定是否切换存储方案，然后实现导出。", (True, False)),
                ("app 先开会，再更新 CSV 导出。", (True, False)),
                ("麻烦 app 先开会再决定是否切换存储方案，然后实现导出？", (True, False)),
                ("请让 app 先开会，再更新 CSV 导出，可以吗？", (True, False)),
                ("请让 app 先开会并修复导出。再问一句：昨天的登录问题修好了吗？", (True, False)),
                ("app 团队先核对缓存条目，再合并重复记录。", (False, False)),
                ("app 小组先核验字段，接着更新 CSV 导出。", (False, False)),
            ])
        for source, expected in topics:
            count = len(lab.board("app")["orders"])
            send(api, tty, source, **args)
            receipt = dispatched(lab, source)
            orders = lab.board("app")["orders"]
            assert len(orders) == count + 1, source
            root = orders[-1]
            assert root["id"] == receipt["receipt"]["result"]["goal"]
            verify(lab, uid, root, source, expected, "home")
        for prompt in questions:
            before = lab.board("app")
            send(api, tty, prompt, **args)
            turn, pending = wait_for_dispatch(lab, lambda t: t.get("text") == prompt, 45)
            assert turn["status"] == "done" and not pending, prompt
            assert lab.board("app") == before, prompt
        assert not turns(lab)["pending"]
        print("home", len(topics), "meeting constraints and", len(questions), "questions verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=("V13", "V15"),
                        help="V13 team meetings, V15 user decisions. Run both by default.")
    selected = parser.parse_args().case
    with tempfile.TemporaryDirectory(prefix="meeting-entry-") as root:
        lab = Lab(Path(root))
        with lab.serve():
            exercise(lab, selected)
    with ExitStack() as stack:
        root = stack.enter_context(tempfile.TemporaryDirectory(prefix="meeting-home-"))
        home(Lab(Path(root)), stack, selected)
