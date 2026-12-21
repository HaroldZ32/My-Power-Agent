"""Exercise the real Pi bridge and inspect every SDK call without model traffic."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

BRIDGE = Path(__file__).resolve().parents[2] / "plugins/pi/host.mjs"

SDK = """
import { appendFileSync } from 'node:fs';
export const ModelRuntime = { create: async () => ({
  getAvailableSnapshot: () => [{provider:"fixture",id:"bench",reasoning:true}]
}) };
export const SessionManager = { create: () => ({}), findById: () => null };
export const SettingsManager = { create: () => ({}) };
export class DefaultResourceLoader { async reload() {} }
export function createMcpExtension() { return () => {}; }
export function resolveCliModel({ cliModel }) {
  const [provider, spec] = cliModel.split("/");
  const [id, thinkingLevel] = spec.split(":");
  return { model: { provider, id, reasoning: id !== "plain" }, thinkingLevel };
}
export async function createAgentSession({ model, thinkingLevel }) {
  appendFileSync("calls", JSON.stringify([model?.provider, model?.id, thinkingLevel])+"\\n");
  return { session: {
    model, thinkingLevel: model?.id === "clamp" ? "low" : thinkingLevel ?? "medium",
    sessionId: "fixture", bindExtensions: async () => {}, subscribe: () => () => {},
    abort: async () => {}, dispose: () => {},
    prompt: async () => { appendFileSync("prompts", "unexpected"); }
  }};
}
"""


def exercise(root, esm):
    (root / "package.json").write_text('{"type":"module"}')
    sdk = root / "fixture.js"
    sdk.write_text(SDK)
    ai = root / "node_modules/@earendil-works/pi-ai"
    ai.mkdir(parents=True)
    if esm:
        # Like Pi 1.10, publish an import-only entry that require.resolve cannot see.
        (ai / "package.json").write_text(json.dumps(dict(
            type="module", exports={".": {"import": "./dist/index.js"}})))
        ai = ai / "dist"
        ai.mkdir()
    export = "export const " if esm else "exports."
    (ai / "index.js").write_text(
        export + 'getSupportedThinkingLevels = m => m.reasoning ? ["off","low","medium","high"] : ["off"];')
    env = dict(HOME=str(root), PATH=os.environ["PATH"], MPA_PI_SDK_PATH=str(sdk),
               PI_CODING_AGENT_DIR=str(root))
    listing = subprocess.check_output(["node", BRIDGE, "--discover-models"], env=env,
                                      text=True, timeout=15, cwd=root)
    model, = json.loads(listing)["models"]
    assert model.get("levels") == ["off", "low", "medium", "high"], model

    def session(key, model, **kwargs):
        return dict(type="start_session", session_id=key, model=model, **kwargs)

    def send(*requests):
        cmds = [dict(type="init", role="subagent", working_dir=str(root),
                     agent_dir=str(root / "agent")), *requests, dict(type="shutdown")]
        lines = "".join(json.dumps(dict(id=i, **cmd)) + "\n" for i, cmd in enumerate(cmds))
        output = subprocess.check_output(["node", BRIDGE], input=lines, env=env,
                                         text=True, timeout=15, cwd=root)
        replies = [r for r in map(json.loads, output.splitlines()) if r["type"] == "response"]
        assert len(replies) == len(cmds) and replies[0]["ok"] and replies[-1]["ok"], replies
        return replies[1:-1]

    actual = send(session("default", "fixture/bench"),
                  session("spec", "fixture/bench:low"),
                  session("explicit", "fixture/bench", effort="high"),
                  session("both", "fixture/bench:high", effort="high"),
                  session("conflict", "fixture/bench:low", effort="high", initial_prompt="stop"),
                  session("unsupported", "fixture/plain", effort="high", initial_prompt="stop"),
                  session("unlisted", "fixture/bench", effort="max", initial_prompt="stop"),
                  session("clamped", "fixture/clamp", effort="high", initial_prompt="stop"))
    assert [row["ok"] for row in actual] == [True] * 4 + [False] * 4, actual
    assert [row["effort"] for row in actual[:4]] == ["medium", "low", "high", "high"]
    assert [row["sent_effort"] for row in actual[:4]] == [None, "low", "high", "high"]
    assert send(dict(type="resume_session", session_id="explicit"))[0]["effort"] == "high"
    calls = [json.loads(line) for line in (root / "calls").read_text().splitlines()]
    assert calls == [["fixture", "bench", level] for level in (None, "low", "high", "high")] + [
        ["fixture", "clamp", "high"], ["fixture", "bench", "high"]], calls
    assert not (root / "prompts").exists()


if __name__ == "__main__":
    for esm in [False, True]:
        with tempfile.TemporaryDirectory(prefix="pi-fixture-") as tmp:
            exercise(Path(tmp), esm)
    print("Pi bridge effort and resume OK")
