"""Private idle replies with real CLI tool discovery, a loopback model and a fresh mailbox."""
import argparse
import contextlib
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import threading

from harness_profiles import MODELS, REPO, endpoint, login
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def reply(api, request, result):
    assert "dialogue" in str(result)
    assert api.questions[api.checked - 1] in str(request)
    assert api.unshared not in str(request)
    assert not any(tool in str(request["tools"]) for tool in
                   ("project_plan", "project_info", "project_snapshot", "secretary_context", "mpa_git_sync"))
    return dict(action="reply", text=api.answer)


def exercise(home, kind, queued=False):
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
        api.questions = [nonce() for _ in range(12 if queued else 1)]
        api.unshared, api.answer = nonce(), nonce()
        if queued:
            # Discovery may take more than one POST per short-lived host.
            api.max_calls = 12 * 14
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
        lab.api("direct", action="send", to=[address], text=api.unshared, request_id=nonce())
        def human_actions():
            path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
            with contextlib.closing(sqlite3.connect(path, uri=True)) as db:
                return db.execute("SELECT count(*) FROM direct_receipts WHERE identity='human:0'").fetchone()[0]

        before = human_actions()
        if kind == "pi":
            tty = Terminal(lab)
            with tty.open("zh", 106, 33):
                tty.project_view()
                tty.type("secretary-draft")
                tty.keys("C-d")
                tty.wait("联系人")
                tty.type("8161")
                tty.keys("Enter")
                tty.wait(api.unshared, also=["仅此人"])
                assert not api.calls
                tty.keys("C-w")
                tty.wait("允许回复你新发的单人私信", also=["直至撤销"])
                tty.keys("y")
                tty.wait("已允许")
                tty.type(api.questions[0])
                tty.keys("Enter")
                tty.wait("不会派单")
                tty.keys("y")
                tty.wait(api.answer, timeout=55)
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
                    seconds=180, request_id=nonce(), **params)
            lab.api("direct", action="send", to=[address], text=api.questions[0], request_id=nonce())
            lab.until(lambda: lab.api("direct", action="inbox"), lambda r: api.error or r["pending"] == 1)
        assert not api.error, api.error
        assert api.checked == 1, api.checked
        mail = lab.api("direct", action="list")["items"]
        assert len(mail) == 3
        assert mail[-1]["reply_to"] == mail[1]["message_id"]
        assert mail[-1]["text"] == api.answer
        assert mail[0]["to"][0]["read_ms"] is None
        assert mail[1]["to"][0]["read_ms"] is not None
        if queued:
            params = {"to": address, "from": contact["me"]["address"], "project": "a"}
            preview = lab.api("direct", action="policy.preview", **params)
            change = dict(action="policy.set", version=preview["version"], scope=preview["scope"],
                          request_id=nonce(), **params)
            old = lab.request("direct", dict(change, budget=1), code=400)
            assert "upgrade_client_direct_reply_scope" in str(old)
            policy = lab.api("direct", **change)
            assert policy.get("deadline_ms") is None and "remaining" not in policy
            ids = []
            for marker in api.questions[1:]:
                request = dict(action="send", to=[address], text=marker, request_id=nonce())
                sent = lab.api("direct", **request)
                assert lab.api("direct", **request) == sent
                ids.append(sent["message_id"])
            def later():
                return lab.api("direct", action="list", after=mail[-1]["seq"], limit=25)["items"]

            replies = lab.until(
                lambda: [item["reply_to"] for item in later()
                         if item.get("reply_to") in ids],
                lambda values: api.error or len(values) >= len(ids), timeout=180)
            assert not api.error and replies == ids and api.checked == 12, (api.error, replies, api.checked)
            lab.api("direct", action="policy.revoke", to=address, version=policy["version"], request_id=nonce())
            lab.api("direct", action="send", to=[address], text=api.unshared, request_id=nonce())
            items = later()
            assert len(items) == 23 and items[-1]["to"][0]["read_ms"] is None
            assert api.checked == 12 and not api.error
        assert board == lab.board()
        assert not lab.api("conversation", action="messages", project="a")["messages"]
        assert not lab.work(action="run.history")["items"]
        print(kind, api.checked, "authenticated replies, private history isolated, no extra work", flush=True)
        if queued:
            print("AUTONOMY " + json.dumps(dict(user_actions=human_actions()-before, model_requests=api.posts,
                                                approvals=0, roots=0, runs=0, dispatches=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    parser.add_argument("--case", choices=["V08"])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="dm-") as work:
        exercise(Path(work), args.kind, args.case == "V08")
