// Use the CLI's published MCP factory. Forward registrations to the session
// unchanged and keep a handle to the tool definition for one local call.
import { createMcpExtension } from "@earendil-works/pi-coding-agent";

export default async function probe(pi) {
  const name = "mcp__agent_channel__whoami";
  let target;
  const observed = Object.create(pi);
  observed.registerTool = (definition) => {
    pi.registerTool(definition);
    if (definition.name === name) target = definition;
  };
  await createMcpExtension()(observed);
  pi.on("session_start", async (_event, ctx) => {
    try {
      for (let i = 0; i < 30 && !target; i++) {
        await new Promise((resolve) => setTimeout(resolve, 150));
      }
      const channel = (n) => n.startsWith("mcp__agent_channel__");
      const registered = pi.getAllTools().map((t) => t.name).filter(channel).sort();
      const tools = pi.getActiveTools().filter(channel).sort();
      if (!target || !tools.includes(name) || JSON.stringify(registered) !== JSON.stringify(tools)) {
        throw new Error("missing or inactive tool");
      }
      const result = await target.execute("v27", {}, undefined, undefined, ctx);
      if (result.isError) throw new Error("call failed");
      const reply = JSON.parse(result.content.find((x) => x.type === "text").text);
      const proof = { tools, name, ok: reply.ok, agent_id: reply.agent_id };
      console.error("V27 " + JSON.stringify(proof));
    } catch {
      console.error('V27 {"ok":false}');
    }
  });
}
