"""V15. Exercise the four real personal hosts with isolated loopback providers."""
import argparse
import contextlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time

from chat_budget import limit
from harness_profiles import REPO, endpoint, login
from personal_tools import say, turns
from roadmap_lab import Lab
from run_tool_profiles import RunTools
from terminal_lab import Terminal


PERSONAL_TOOLS = (
    "whoami",
    "chat_lookup",
    "chat_question",
    "chat_assignment",
    "chat_person",
    "chat_briefing",
    "chat_governance",
    "chat_group",
    "chat_model_config",
    "chat_import",
    "chat_project",
    "chat_goal",
    "chat_order",
    "chat_inquiry",
    "chat_message",
    "chat_meeting",
    "chat_coordination",
    "chat_delivery",
    "chat_staffing",
    "chat_follow",
)


def discovered(kind, req):
    """Read only advertised names. Prompts and tool descriptions also mention tools."""
    if kind == "agy":
        system = "\n".join(p.get("text", "") for p in req["systemInstruction"]["parts"])
        servers = system.split("<mcp_servers>")[-1].split("</mcp_servers>")[0]
        section = servers.partition("# agent_channel\n")[2].partition("\n# ")[0]
        return set(section.splitlines()) - {"", "Eager:", "Lazy:"}
    if kind == "codex":
        # RunTools includes any deferred tool_search_output in this list.
        return {tool["name"] for ns in req["tools"] if ns.get("name") == "mcp__agent_channel"
                for tool in ns["tools"]}
    prefix = "mcp__agent_channel__"
    tools = (t.get("function", t) for t in req["tools"])
    return {t["name"][len(prefix):] for t in tools if t.get("name", "").startswith(prefix)}


def check_identity(api, result):
    if api.kind == "agy":
        assert result["name"] == "call_mcp_tool"
        result = result["response"]["output"]
    elif api.kind == "dsh":
        result = result[0]["text"]
    elif api.kind == "codex":
        result = result.split("Output:\n")[-1]
    identity = json.loads(result)
    assert identity["ok"] and identity["role"] == "secretary" and identity["agent_id"] == api.owner


class PersonalTools(RunTools):
    @staticmethod
    def route(api, req):
        # Check every provider request, including tool discovery and identity.
        wire = str(req)
        assert api.secret not in wire
        assert not any(name in wire for name in ("secretary_step", "secretary_context", "secretary_team",
                                                 "mpa_git_sync", "project_snapshot"))
        assert "DENIED-CANARY" not in wire
        assert api.phase == "resumed" or "ALLOWED-CANARY" not in wire
        return RunTools.route(api, req)


def continuation(req):
    # DSH and AGY wrap the JSON in a prefix or in <USER_REQUEST> tags.
    # Tool descriptions themselves can contain "answered" and "continuation".
    messages = req.get("input") or req.get("messages") or req.get("contents")
    for msg in messages:
        if msg.get("role") != "user":
            continue
        parts = msg.get("content") or msg.get("parts", [])
        for part in ([dict(text=parts)] if isinstance(parts, str) else parts):
            for line in part.get("text", "").splitlines():
                if '"continuation"' not in line:
                    continue
                payload = json.loads(line)
                if "continuation" in payload and "user" in payload:
                    return payload["continuation"]
    raise AssertionError("missing personal turn input")


def respond(api, req, results):
    assert len(results) == 1
    check_identity(api, results[0])
    if api.phase == "discovery":
        assert "HELLO-USER" in str(req)
        api.discovered = discovered(api.kind, req)
        return "IDENTITY-VERIFIED"
    current = continuation(req)
    if api.phase == "choose":
        if current is None:
            return "chat_question", dict(question="PICK-ZONE", choices=["DAWN", "TWILIGHT"])
        assert current["tool"] == "chat_question" and current["state"] == "answered"
        assert current["call_id"] == api.question_call
        assert current["question"] == "PICK-ZONE" and current["choices"] == ["TWILIGHT"]
        return "PICK-CONFIRMED"
    if api.phase == "resumed":
        assert current["tool"] == "chat_lookup" and current["state"] == "verified"
        assert current["call_id"] == api.allowed_call and current["observed_ms"] > 0
        assert current["source"]["view"] == "progress" and current["source"]["project"] == "blue"
        assert current["instance"] == api.instance
        order, = current["orders"]
        assert order["order_id"] == api.order and order["title"] == "ALLOWED-CANARY"
        return "READ-CONFIRMED"
    assert current is None
    return "chat_lookup", dict(view="progress", project=api.phase)


def recovery(lab, api):
    api.required, api.phase = "chat_question", "choose"
    for project, owner, outcome in (("red", "8781", "DENIED-CANARY"), ("blue", "8782", "ALLOWED-CANARY")):
        lab.spawn(owner)
        lab.new_project(project)
        lab.write(project, action="join", agent=owner, harness=api.kind)
        lab.write(project, action="leader", agent=owner)
        lab.write(project, action="create", outcome=outcome, scope="s", acceptance="a")
    before = {project: lab.board(project) for project in ("red", "blue")}
    api.instance = before["blue"]["instance"]
    api.order = before["blue"]["orders"][0]["id"]
    with Terminal(lab).open("zh", 124, 38) as tty:
        say(tty, "选个时间段")
        tty.wait("PICK-ZONE", also=("DAWN", "TWILIGHT"), timeout=90)
        question, = turns(lab)["pending"]
        assert question["tool"] == "chat_question" and question["requester"]["id"] == api.owner
        api.question_call = question["call_id"]
        tty.keys("2", "Enter")
        tty.wait("PICK-CONFIRMED", absent=("正在回复",), timeout=90)
        assert lab.api("secretary", action="personal.request", id=question["id"])["state"] == "answered"
        api.phase, api.required = "red", "chat_lookup"
        say(tty, "核对 red 的进度")
        tty.wait("读取许可", also=("red",), timeout=90)
        denied, = turns(lab)["pending"]
        assert denied["tool"] == "chat_lookup" and denied["operation"] == "read"
        assert denied["resource"]["project"] == "red" and denied["requester"]["id"] == api.owner
        assert denied["resource"]["instance"] == before["red"]["instance"]
        tty.keys("n")
        tty.wait("已拒绝")
        assert lab.api("secretary", action="personal.request", id=denied["id"])["state"] == "denied"
        api.phase = "blue"
        limit(tty)
        say(tty, "核对 blue 的进度")
        tty.wait("读取许可", also=("blue", "允许一次"), timeout=90)
        waiting, = turns(lab)["pending"]
        assert waiting["tool"] == "chat_lookup" and waiting["operation"] == "read"
        assert waiting["resource"]["project"] == "blue" and waiting["requester"]["id"] == api.owner
        assert waiting["resource"]["instance"] == api.instance
        api.allowed_call = waiting["call_id"]
        posts = api.posts
        tty.keys("1", "Enter")
        tty.wait("对话轮次已用完", also=("/budget",))
        tty.keys("Escape")
        tty.wait("待处理请求", absent=("对话轮次已用完", "允许一次"))
        page = turns(lab)
        held, = page["pending"]
        assert held["id"] == waiting["id"] and not held.get("decision")
        assert page["budget"]["started"] == 1 and api.posts == posts
        assert page["items"][-1]["starts"] == 1 and page["items"][-1]["status"] == "waiting"
        limit(tty)
        tty.keys("C-o")
        tty.wait("读取许可", also=("blue", "允许一次"))
        assert api.posts == posts
        api.phase = "resumed"
        tty.keys("1", "Enter")
        tty.wait("READ-CONFIRMED", also=("剩余轮次 0",), absent=("正在回复",), timeout=90)
        page = turns(lab)
        last = page["items"][-1]
        assert not page["pending"] and last["starts"] == 2 and last["status"] == "done"
        assert page["budget"]["started"] == 1 and api.posts > posts
        assert lab.api("secretary", action="personal.request", id=waiting["id"])["state"] == "allowed_once"
        # One identity check per start: discovery, two for the question,
        # one refused read, then the original and resumed blue read.
        assert api.checked == 6 and not api.error, (api.checked, api.error)
        assert before == {project: lab.board(project) for project in before}
        print(api.kind, "choice, refusal, budget stop and one scoped continuation verified", api.posts, "posts")


def sustained(lab, api, interval=76):
    """Read five distinct project facts in one host, then revoke another live turn."""
    projects = [f"clock{n}" for n in range(5)]
    for n, project in enumerate(projects):
        agent = str(8790 + n)
        lab.spawn(agent)
        lab.new_project(project)
        lab.write(project, action="join", agent=agent, harness=api.kind)
        lab.write(project, action="leader", agent=agent)
        lab.write(project, action="create", outcome=f"DAY-{n}", scope="calendar", acceptance="day")
    checked = []
    received, release = threading.Event(), threading.Event()

    def script(api, req, results):
        check_identity(api, results[0])
        n = len(results) - 1
        if n:
            assert f"DAY-{n - 1}" in str(results[-1]) and "verified" in str(results[-1])
            if api.phase == "revoked":
                assert n == 1
                received.set()
                assert release.wait(25)
            else:
                checked.append(time.monotonic())
                print("Verified project", n, "at", round(checked[-1] - start), "s", flush=True)
                if n == len(projects):
                    return "ALL-FIVE-VERIFIED"
        return "chat_lookup", dict(view="progress", project=projects[n])

    api.script, api.required = script, "chat_lookup"
    api.interval = interval
    with Terminal(lab).open("en", 74, 25) as tty:
        start = time.monotonic()
        say(tty, "Check the five clock projects")
        if api.delay >= 121:
            tty.wait("Slow response", timeout=145, also=("Esc to interrupt",))
        tty.wait("ALL-FIVE-VERIFIED", timeout=425)
        turn = lab.until(lambda: turns(lab), lambda p: p["items"][-1]["status"] == "done",
                         timeout=20)["items"][-1]
        assert api.attempts == turn["starts"] == 1, (api.attempts, turn["starts"])
        assert len(checked) == turn["progress"]["version"] == len(projects)
        assert checked[0] - start >= api.delay and checked[-1] - checked[0] >= 4 * interval
        assert all(b - a < 120 for a, b in zip(checked, checked[1:]))
        api.phase = "revoked"
        say(tty, "Check the same five projects again")
        try:
            assert received.wait(30), api.error
            page = turns(lab)
            assert page["items"][-1]["status"] == "generating"
            assert lab.api("secretary", action="personal.revoke", session=page["session"])["revoked"]
        finally:
            release.set()
        stopped = lab.until(lambda: turns(lab), lambda v: v["items"][-1]["status"] == "interrupted",
                            timeout=35)["items"][-1]
        assert len(stopped["calls"]) == stopped["starts"] == 1 and not api.error
        print("V2 AGY first tool delay", int(api.waited), "s, progress span", int(checked[-1] - checked[0]),
              "s, one host, no tool after revocation", flush=True)


class SlowDiscovery(PersonalTools):
    """Delay only the first tool call. AGY also sends a background request without tools."""

    def write_events(self, reply):
        api = self.server
        if api.phase == "discovery" and b"call_mcp_tool" in reply and b"whoami" in reply:
            api.attempts = getattr(api, "attempts", 0) + 1
            start = time.monotonic()
            time.sleep(api.delay)
            api.waited = time.monotonic() - start
        if (api.phase == "discovery" and hasattr(api, "interval") and b"chat_lookup" in reply
                and b"clock0" not in reply):
            time.sleep(api.interval)
        try:
            self.wfile.write(reply)
        except (BrokenPipeError, ConnectionResetError):
            if api.phase != "revoked":
                raise


def exercise(home, kind, slow=False, extended=False, delay=121, interval=76):
    lab = Lab(home, review_reads=not extended)
    binary = shutil.which(kind)
    assert binary
    lab.env.update(MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
    lab.env[f"MPA_{kind.upper()}_BIN"] = binary
    print(subprocess.check_output([binary, "--version"], env=lab.env, cwd=home, timeout=20).decode().strip(),
          flush=True)

    with contextlib.ExitStack() as stack:
        api = lab.apis["local"] = stack.enter_context(endpoint(kind, 0))
        api.RequestHandlerClass = SlowDiscovery if slow or extended else PersonalTools
        api.delay = delay
        api.script, api.required, api.phase = respond, "whoami", "discovery"
        folder = home / "source"
        login(folder, api)
        mode = "agy-gemini" if kind == "agy" else kind
        lab.refs["local"] = lab.cli("mpa", "models", "source", "import", mode, "local", str(folder))["source_ref"]
        stack.enter_context(lab.serve())
        lab.profile("local")
        lab.service("secretary", "local")
        api.owner = lab.api("secretary", action="status")["agent_id"]
        if extended:
            return sustained(lab, api, interval)
        with Terminal(lab).open("en", 102, 30) as tty:
            tty.type("HELLO-USER")
            tty.keys("Enter")
            turn = lab.until(lambda: lab.api("secretary", action="personal.list"),
                             lambda v: v["items"] and v["items"][-1]["status"] in ("interrupted", "done"),
                             timeout=200 if slow else 115)["items"][-1]
            assert turn["status"] == "done", api.error or turn.get("reason")
            if slow:
                assert getattr(api, "waited", 0) >= 121 and api.attempts == turn["starts"] == 1, (api.posts, turn["starts"])
                print(kind, "first authenticated tool at", int(api.waited), "s, one host, no retry", flush=True)
            tty.wait("IDENTITY-VERIFIED")
            assert api.checked == 1 and api.discovered == set(PERSONAL_TOOLS), (api.checked, api.discovered)
            print(kind, "personal tool discovery", sorted(api.discovered), "verified secretary whoami", api.posts, "posts")
        try:
            recovery(lab, api)
        finally:
            if api.error:
                print(kind, api.error, flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("personal_hosts requires enabled assertions")
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=["pi", "codex", "dsh", "agy"])
    parser.add_argument("--slow", action="store_true", help="delay the first tool by 121 seconds")
    parser.add_argument("--sustained", action="store_true", help="verify V2 over seven minutes and revoke a live turn")
    args = parser.parse_args()
    if (args.slow or args.sustained) and args.kind != "agy":
        parser.error("--slow and --sustained require agy")
    with tempfile.TemporaryDirectory(prefix="mpa-private-") as root:
        exercise(Path(root), args.kind, args.slow, args.sustained)
