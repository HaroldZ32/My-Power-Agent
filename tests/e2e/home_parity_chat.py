"""M69 F1. Default home, no legacy mode, scripted Pi, disposable account."""
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory

from personal_tools import model_input, say, setup, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def respond(api, messages, names):
    if api.stage == "clarify":
        answer = model_input(messages).get("continuation") or {}
        if answer.get("state") == "answered":
            assert "测试工单" in str(answer)
            return "TASK-CHOSEN"
        return "chat_question", dict(question="想增加什么？", choices=["测试成员", "测试工单"])
    if api.stage.upper() + "-TASK" in str(messages):
        return "OBSERVED-" + api.stage
    return "chat_lookup", dict(view="progress", project=api.stage)


def run(lab):
    with ExitStack() as stack:
        api = setup(lab, stack, respond)
        api.stage = "clarify"
        tty = stack.enter_context(Terminal(lab).open("zh", 126, 38))
        say(tty, "加一个测试")
        tty.wait("想增加什么", also=("测试成员", "测试工单"), timeout=35)
        assert [r["tool"] for r in turns(lab)["pending"]] == ["chat_question"]
        tty.keys("2", "Enter")
        tty.wait("TASK-CHOSEN", absent=("正在回复",), timeout=35)
        assert not turns(lab)["pending"]
        before = {}
        for project, agent in (("west", "8791"), ("east", "8792")):
            lab.spawn(agent)
            lab.new_project(project)
            lab.write(project, action="join", agent=agent, harness="pi")
            lab.write(project, action="leader", agent=agent)
            lab.write(project, action="create", outcome=project.upper() + "-TASK", scope="api", acceptance="ok")
            before[project] = lab.board(project)
        for project in before:
            api.stage = project
            say(tty, f"看看 {project} 的工单")
            tty.wait("读取许可", also=(project,), timeout=35)
            tty.keys("1", "Enter")
            tty.wait("OBSERVED-" + project, absent=("正在回复",), timeout=35)
        posts = api.posts
        say(tty, "/links")
        tty.wait("关联工作", also=("打开工单", "west", "east"))
        tty.type("west")
        tty.keys("Enter")
        tty.wait("WEST-TASK", absent=("OBSERVED-east",))
        tty.keys("Escape")
        tty.wait("OBSERVED-east")
        say(tty, "/suggest")
        tty.wait("追问建议", also=("排队工单",))
        tty.keys("Down", "Enter")
        tty.wait("现在有哪些排队工单", absent=("追问建议",))
        assert api.posts == posts and not turns(lab)["pending"]
        assert all(lab.board(p) == b for p, b in before.items())
        print("F1 clarified an ambiguous request, switched projects, followed the earlier task, returned and prefilled only")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="mpa-home-f1-") as root:
        run(Lab(Path(root), review_reads=True))
