// Loaded by the real DSH ACP profile together with the repository's MCP client.
// A local maintenance call goes through the Agent's scoped root tool registry.
export const name = "v27-probe";
export const inject = ["agents", "tools"];

async function check(ctx) {
  const { agent } = await ctx.agents.create({
    sessionId: "v27-" + Date.now(),
    meta: { cwd: process.cwd() },
  });
  const name = "mcp__agent_channel__whoami";
  // MCP connects asynchronously. Wait for registration before calling it once.
  for (let attempt = 0; attempt < 30; attempt++) {
    const tools = ctx.tools
      .getAll(agent)
      .filter((tool) => tool.name.startsWith("mcp__agent_channel__"));
    if (tools.some((tool) => tool.name === name)) {
      return agent.runMaintenance(async (signal) => {
        const batch = await ctx.agents.withInitiator(agent, () =>
          ctx.tools.execute({
            calls: [{ type: "tool-call", id: "v27", name, arguments: "{}" }],
            agent,
            signal,
          }),
        );
        const result = batch.results[0].result;
        if (result.isError) throw new Error("call failed");
        const reply = JSON.parse(result.content.find((x) => x.type === "text").text);
        return { tools: tools.map((t) => t.name), name, ok: reply.ok, agent_id: reply.agent_id };
      });
    }
    await new Promise((resolve) => setTimeout(resolve, 150));
  }
  throw new Error("missing tool");
}

export function apply(ctx) {
  setTimeout(() => {
    check(ctx).then(
      (result) => console.error("V27 " + JSON.stringify(result)),
      () => console.error('V27 {"ok":false}'),
    );
  }, 500);
}
