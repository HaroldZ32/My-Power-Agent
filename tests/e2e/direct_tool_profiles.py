"""Private idle replies with real CLI tool discovery, a loopback model and a fresh mailbox."""
import argparse
import contextlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading

from harness_profiles import MODELS, REPO, endpoint, login
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def reply(api, request, result):
    assert "dialogue" in str(result)
    assert "private-question" in str(request)
    assert "unshared-history" not in str(request)
    assert not any(tool in str(request["tools"]) for tool in
                   ("project_plan", "project_info", "project_snapshot", "secretary_context", "mpa_git_sync"))
    return dict(action="reply", text="private-answer")


def exercise(home, kind):
    lab = Lab(home)
    cli = shutil.which(kind)
    assert cli, kind
    lab.env.update(MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
    lab.env[f"MPA_{kind.upper()}_BIN"] = cli
    print(subprocess.check_output([cli, "--version"], env=lab.env, cwd=home, timeout=20).decode().strip(),
          flush=True)
    with contextlib.ExitStack() as stack:
        api = lab.apis["reader"] = stack.enter_context(endpoint(kind, 0))
        api.owner, api.barrier, api.workflow = "8161", threading.Barrier(1), reply
        folder = home / "private-reader"
        login(folder, api)
        mode = "agy-gemini" if kind == "agy" else kind
        lab.refs["reader"] = lab.cli("mpa", "models", "source", "import", mode, "reader",
                                     str(folder))["source_ref"]
        stack.enter_context(lab.serve())
        lab.new_project("a")
        lab.spawn(api.owner)
        lab.write(action="join", agent=api.owner, harness=kind)
        lab.write(action="leader", agent=api.owner)
        lab.profile("reader")
        lab.batch([dict(agent=api.owner, profile_id="reader", revision=1)])
        board = lab.board()
        contact = lab.api("contacts", id=api.owner)
        address = contact["contacts"][0]["address"]
        lab.api("direct", action="send", to=[address], text="unshared-history", request_id=nonce())
        if kind == "pi":
            tty = Terminal(lab)
            with tty.open("zh", 106, 33):
                tty.project_view()
                tty.type("secretary-draft")
                tty.keys("C-d")
                tty.wait("联系人")
                tty.type("8161")
                tty.keys("Enter")
                tty.wait("unshared-history", also=["仅此人"])
                assert not api.calls
                tty.keys("C-w")
                tty.wait("15 分钟")
                tty.keys("y")
                tty.wait("已允许")
                tty.type("private-question")
                tty.keys("Enter")
                tty.wait("不会派单")
                tty.keys("y")
                tty.wait("private-answer", timeout=55)
                tty.keys("C-a")
                tty.wait("已读")
                tty.keys("C-x")
                tty.wait("立即撤销")
                tty.keys("y")
                tty.wait("已撤销")
                tty.keys("Escape")
                tty.wait("secretary-draft")
        else:
            params = {"to": address, "from": contact["me"]["address"], "project": "a"}
            grant = lab.api("direct", action="policy.preview", **params)
            assert not api.calls
            lab.api("direct", action="policy.set", version=grant["version"], scope=grant["scope"],
                    budget=1, seconds=180, request_id=nonce(), **params)
            lab.api("direct", action="send", to=[address], text="private-question", request_id=nonce())
            lab.until(lambda: lab.api("direct", action="inbox"), lambda r: api.error or r["pending"] == 1)
        assert not api.error, api.error
        assert api.checked == 1, api.checked
        mail = lab.api("direct", action="list")["items"]
        assert len(mail) == 3
        assert mail[-1]["reply_to"] == mail[1]["message_id"]
        assert mail[-1]["text"] == "private-answer"
        assert mail[0]["to"][0]["read_ms"] is None
        assert mail[1]["to"][0]["read_ms"] is not None
        assert board == lab.board()
        assert not lab.api("conversation", action="messages", project="a")["messages"]
        assert not lab.work(action="run.history")["items"]
        print(kind, "one authenticated idle reply, isolated history, no work or secretary side effects", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    with tempfile.TemporaryDirectory(prefix="dm-") as work:
        exercise(Path(work), parser.parse_args().kind)
