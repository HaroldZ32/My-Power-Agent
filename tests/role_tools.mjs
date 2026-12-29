import assert from "node:assert/strict";
import { evaluateAgyToolPolicy } from "../plugins/agy/mpa-hook.mjs";
import { evaluateCodexToolPolicy } from "../plugins/codex/hooks/mpa-hook.mjs";
import { evaluatePiToolPolicy } from "../plugins/pi/extensions/agent-channel.js";

// The server still selects tools for the authenticated channel role. The
// harness must transport those calls, including the host's qualified names.
for (const evaluate of [evaluateAgyToolPolicy, evaluateCodexToolPolicy, evaluatePiToolPolicy]) {
  for (const tool of [
    "manager_submit", "project_lookup", "project_propose",
    "requirement_meeting_get", "requirement_meeting_submit",
  ]) {
    for (const call of [tool, `mcp__agent_channel__${tool}`]) {
      assert.equal(evaluate("captain", null, call).allow, true, `${evaluate.name} ${call}`);
      for (const role of ["reader", "reviewer", "worker"]) {
        assert.equal(evaluate("subagent", role, call).allow, false, `${evaluate.name} ${role} ${call}`);
      }
    }
  }
}
