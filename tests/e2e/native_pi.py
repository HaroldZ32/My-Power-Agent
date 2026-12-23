"""V10. Drive the installed Pi SDK through its real extension UI.
A disposable extension is the caller. No native request is injected into
the daemon or adapter. All provider traffic goes to the loopback fixture.
"""
from contextlib import ExitStack
import json
import subprocess
from pathlib import Path
import tempfile

from personal_tools import setup, turns, say
from roadmap_lab import Lab, REPO
from terminal_lab import Terminal


def sdk(lab):
    host = REPO / "plugins/pi/host.mjs"
    plugin = (host.parent / "extensions/agent-channel.js").as_uri()
    proof = lab.home / "native-answers.json"
    bridge = lab.home / "test-bridge.mjs"
    code = host.read_text().replace("./extensions/agent-channel.js", plugin)
    hook = """
    (pi) => {
      pi.on("before_agent_start", async (event, ctx) => {
        const write = (v) => writeFileSync(PROOF, JSON.stringify(v));
        try {
          if (event.prompt.includes("RevokeNative")) {
            await ctx.ui.select("Withdraw live access?", ["Keep", "Withdraw"]);
          } else if (event.prompt.includes("ExpireNative")) {
            const abort = new AbortController();
            const t = setTimeout(() => abort.abort(), 2400);
            try {
              await ctx.ui.input("Expired note?", "", {signal: abort.signal});
            } finally { clearTimeout(t); }
          } else if (event.prompt.includes("CancelNative")) {
            await ctx.ui.confirm("Cancel this question?", "No changes");
          } else if (event.prompt.includes("TestNative")) {
            const choice = await ctx.ui.select("Pick a size", ["Small", "Large"]);
            const confirm = await ctx.ui.confirm("Display appendix?", "Details only");
            const input = await ctx.ui.input("Which caption?");
            write({choice, confirm, input});
          }
        } catch (err) { write({error: err.message}); }
      });
    }""".replace("PROOF", json.dumps(str(proof)))
    factory = "extensionFactories: [mcpFactory, guardFactory]"
    assert code.count(factory) == 1
    bridge.write_text(code.replace(factory, factory[:-1] + ", " + hook + "]"))
    lab.env["MPA_PI_HOST_SCRIPT"] = str(bridge)
    return proof


def report(api, messages, names):
    # The probe values aren't made available as standing privileges.
    assert "exec_command" not in str(names) and "write_file" not in str(names)
    assert "Private Caption" not in str(messages)
    return "NATIVE-RETURN-" + str(api.posts + 1)


def exercise(lab):
    proof = sdk(lab)
    with ExitStack() as stack:
        api = setup(lab, stack, report)
        with Terminal(lab).open("zh", 104, 32) as tty:
            say(tty, "TestNative")
            tty.wait("宿主提问", also=("仅当前在线会话", "Pick a size", "Small", "Large"), timeout=30)
            item, = turns(lab)["pending"]
            assert item["native"] and item["state"] == "pending" and not item["session_allowed"]
            assert turns(lab)["items"][-1]["status"] == "generating"
            tty.keys("Escape")
            tty.wait("已暂缓", absent=("Pick a size",))
            assert turns(lab)["pending"][0]["state"] == "deferred"
        with Terminal(lab).open("zh", 104, 32) as tty:
            tty.wait("待办")
            tty.keys("C-o")
            tty.wait("Pick a size", also=("宿主提问",))
            tty.keys("2", "Enter")
            tty.wait("Display appendix?", also=("Yes", "No"))
            replay = lab.api("secretary", action="personal.decide", id=item["id"], revision=1,
                             decision="answer", choices=[2])
            assert replay["replay"] and "native_dispatch" not in replay
            tty.keys("2", "Enter")
            tty.wait("Which caption?", also=("自填答案",))
            tty.keys("e")
            tty.type("Private Caption")
            tty.keys("Enter")
            tty.wait("NATIVE-RETURN-1", absent=("正在回复",), timeout=30)
            assert json.loads(proof.read_text()) == dict(choice="Large", confirm=False, input="Private Caption")
            assert not turns(lab)["pending"] and api.posts == 1
            say(tty, "CancelNative")
            tty.wait("Cancel this question?", timeout=25)
            tty.keys("x")
            tty.wait("NATIVE-RETURN-2", absent=("正在回复",), timeout=30)
            assert json.loads(proof.read_text()) == dict(error="pi_ui_cancelled")
            say(tty, "ExpireNative")
            tty.wait("Expired note?", timeout=25)
            exp, = turns(lab)["pending"]
            tty.wait("NATIVE-RETURN-3", absent=("正在回复", "宿主提问"), timeout=30)
            assert lab.api("secretary", action="personal.request", id=exp["id"])["state"] == "expired"
            lab.request("secretary", dict(action="personal.decide", id=exp["id"], revision=exp["revision"],
                                         decision="answer", text="late"), code=409)
            assert not turns(lab)["pending"] and api.posts == 3
            say(tty, "RevokeNative")
            tty.wait("Withdraw live access?", timeout=25)
            page = turns(lab)
            old, = page["pending"]
            lab.api("secretary", action="personal.revoke", session=page["session"])
            tty.wait("一对一", absent=("宿主提问", "正在回复"), timeout=20)
            assert lab.api("secretary", action="personal.request", id=old["id"])["state"] == "revoked"
            lab.request("secretary", dict(action="personal.decide", id=old["id"], revision=old["revision"],
                                         decision="answer", choices=[1]), code=409)
            assert turns(lab)["items"][-1]["status"] == "interrupted" and not turns(lab)["pending"]
            print("V10 Pi SDK select, negative confirm, input, reconnect, cancel, abort, late, revoke", api.posts)


def disabled(lab):
    lab.env["MPA_NATIVE_REQUESTS"] = "off"
    proof = sdk(lab)
    with ExitStack() as stack:
        api = setup(lab, stack, report)
        with Terminal(lab).open("zh", 104, 32) as tty:
            say(tty, "TestNative")
            tty.wait("NATIVE-RETURN-1", absent=("宿主提问", "正在回复"), timeout=30)
            assert json.loads(proof.read_text()) == dict(error="pi_ui_unavailable")
            assert not turns(lab)["pending"] and api.posts == 1
            print("Pi UI disabled, no invented selection")


def cli_probe(lab):
    """Probe the CLI's real RPC envelope separately, without a provider prompt."""
    import select
    import time
    plugin = lab.home / "fixture.mjs"
    plugin.write_text("""
export default function (pi) {
  pi.on("session_start", async (event, ctx) => {
    setTimeout(async () => {
      await ctx.ui.select("Pick", ["One", "Two"]);
      await ctx.ui.confirm("Decide", "Simple check");
      await ctx.ui.input("Name");
      ctx.ui.notify("cancelled-fixture");
    }, 50);
  });
}
""")
    env = dict(lab.env, PI_OFFLINE="1", PI_SKIP_VERSION_CHECK="1", PI_CODING_AGENT_DIR=str(lab.home / "pi"))
    args = ["pi", "--agent-dir", env["PI_CODING_AGENT_DIR"], "--mode", "rpc", "--no-session", "--no-extensions",
            "--no-tools", "-e", str(plugin)]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                          cwd=lab.home, env=env) as proc:
        try:
            observed = []
            until = time.monotonic() + 15
            while time.monotonic() < until:
                if not select.select([proc.stdout], [], [], 1)[0]:
                    continue
                line = proc.stdout.readline()
                if not line:
                    break
                obj = json.loads(line)
                if obj.get("type") != "extension_ui_request":
                    continue
                if obj["method"] == "notify" and obj["message"] == "cancelled-fixture":
                    break
                observed.append(obj["method"])
                print(json.dumps(dict(type="extension_ui_response", id=obj["id"], cancelled=True)),
                      file=proc.stdin, flush=True)
            assert observed == ["select", "confirm", "input"], (observed, proc.poll())
            print("Pi CLI RPC (standalone) · select, confirm, input accept explicit cancellation")
        finally:
            proc.terminate()
            proc.wait(timeout=10)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-pi-rpc-") as folder:
        cli_probe(Lab(Path(folder)))
    with tempfile.TemporaryDirectory(prefix="mpa-native-") as folder:
        exercise(Lab(Path(folder)))
    with tempfile.TemporaryDirectory(prefix="mpa-no-ui-") as folder:
        disabled(Lab(Path(folder)))
