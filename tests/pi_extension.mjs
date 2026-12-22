import assert from "node:assert/strict";
import path from "node:path";
import { pathToFileURL } from "node:url";

const [extensionPath, binPath, stateDir, cred1Path, cred2Path] =
  process.argv.slice(2);

assert.ok(
  extensionPath && binPath && stateDir && cred1Path && cred2Path,
  "Usage: node tests/pi_extension.mjs <extension.js> <agent-channel-bin> <state-dir> <cred-1> <cred-2>",
);

const mod = await import(pathToFileURL(path.resolve(extensionPath)).href);
const agentChannelExtension = mod.default;

function createMockPiLegacy() {
  const tools = new Map();
  const handlers = new Map();
  return {
    tools,
    handlers,
    api: {
      registerTool(def) {
        tools.set(def.name, def);
      },
      on(event, fn) {
        if (!handlers.has(event)) {
          handlers.set(event, []);
        }
        handlers.get(event).push(fn);
      },
    },
    async emit(event, payload = {}) {
      for (const fn of handlers.get(event) ?? []) {
        await fn(payload, {});
      }
    },
  };
}

// 1. Verify Pi 1.x native registerMcpServer mode.
{
  const savedEnv = { ...process.env };
  try {
    process.env.AGENT_CHANNEL_BIN = binPath;
    process.env.AGENT_CHANNEL_STATE_DIR = stateDir;
    process.env.AGENT_CHANNEL_CREDENTIALS_FILE = cred1Path;
    process.env.AGENT_CHANNEL_ID = "";
    process.env.AGENT_CHANNEL_TOKEN = "";
    process.env.AGENT_CHANNEL_PI_EXPOSURE = "direct";

    const registered = [];
    await agentChannelExtension({
      registerMcpServer(name, config) {
        registered.push({ name, config });
      },
      registerTool() {
        throw new Error("should not fall back to registerTool when registerMcpServer exists");
      },
    });

    assert.equal(registered.length, 1);
    assert.equal(registered[0].name, "agent_channel");
    assert.equal(registered[0].config.command, binPath);
    assert.deepEqual(registered[0].config.args, ["mcp"]);
    assert.equal(registered[0].config.timeout, 75);
    assert.equal(registered[0].config.exposure, "direct");
    assert.deepEqual(registered[0].config.env, {
      AGENT_CHANNEL_STATE_DIR: stateDir,
      AGENT_CHANNEL_CREDENTIALS_FILE: cred1Path,
    });
  } finally {
    for (const key of Object.keys(process.env)) {
      if (!(key in savedEnv)) {
        delete process.env[key];
      }
    }
    Object.assign(process.env, savedEnv);
  }
}

// 2. Verify legacy Pi 0.x registerTool bridge end-to-end with two authenticated agents.
async function initLegacyInstance(credPath) {
  const savedEnv = { ...process.env };
  process.env.AGENT_CHANNEL_BIN = binPath;
  process.env.AGENT_CHANNEL_STATE_DIR = stateDir;
  process.env.AGENT_CHANNEL_CREDENTIALS_FILE = credPath;
  process.env.AGENT_CHANNEL_ID = "";
  process.env.AGENT_CHANNEL_TOKEN = "";
  delete process.env.AGENT_CHANNEL_PI_TOOL_PREFIX;

  const mock = createMockPiLegacy();
  try {
    await agentChannelExtension(mock.api);
  } finally {
    for (const key of Object.keys(process.env)) {
      if (!(key in savedEnv)) {
        delete process.env[key];
      }
    }
    Object.assign(process.env, savedEnv);
  }
  return mock;
}

const agent1 = await initLegacyInstance(cred1Path);
const agent2 = await initLegacyInstance(cred2Path);

try {
  // All 47 tools discovered dynamically from Rust MCP server.
  assert.equal(agent1.tools.size, 47);
  assert.equal(agent2.tools.size, 47);
  assert.ok(agent1.tools.has("mcp__agent_channel__whoami"));
  assert.ok(agent1.tools.has("mcp__agent_channel__memory_search"));
  assert.ok(agent1.tools.has("mcp__agent_channel__kb_upsert"));
  assert.ok(agent1.tools.has("mcp__agent_channel__project_info"));
  assert.ok(agent1.tools.has("mcp__agent_channel__subagent_status"));
  assert.ok(agent1.tools.has("mcp__agent_channel__mpa_git_status"));
  assert.ok(agent1.tools.has("mcp__agent_channel__repo_tree"));
  assert.ok(!agent1.tools.has("mcp__agent_channel__bash_start"));

  // Identity verification.
  const who1 = await agent1.tools
    .get("mcp__agent_channel__whoami")
    .execute("call-1", {});
  assert.equal(who1.isError, undefined);
  assert.equal(who1.details.agent_id, "1");

  const who2 = await agent2.tools
    .get("mcp__agent_channel__whoami")
    .execute("call-2", {});
  assert.equal(who2.isError, undefined);
  assert.equal(who2.details.agent_id, "2");

  const to = await agent1.tools.get("mcp__agent_channel__contacts")
    .execute("lookup", {request:{id:"2"}});
  const address = to.details.contacts[0].address;
  const dict = {action:"send", to:[address], text:"private", request_id:"dm"};
  const mail = await agent1.tools.get("mcp__agent_channel__direct")
    .execute("send-private", {request:dict});
  assert.equal(mail.details.status, "delivered");
  const pending = await agent2.tools.get("mcp__agent_channel__whoami")
    .execute("notice", {});
  assert.equal(pending.details.direct_unread, 1);
  const denied = await agent1.tools.get("mcp__agent_channel__direct")
    .execute("deny-ack", {request:{action:"ack", message_id:mail.details.message_id, request_id:"deny"}});
  assert.equal(denied.isError, true);
  const ackMail = await agent2.tools.get("mcp__agent_channel__direct")
    .execute("read", {request:{action:"ack", message_id:mail.details.message_id, request_id:"ack"}});
  assert.equal(ackMail.details.status, "read");

  // Caller-supplied agent_id is rejected by MCP schema.
  const impersonate = await agent1.tools
    .get("mcp__agent_channel__whoami")
    .execute("call-impersonate", { agent_id: "2" });
  assert.equal(impersonate.isError, true);

  // Concurrent wait on receive + send + ack over persistent stdio bridge.
  const waitingReceive = agent2.tools
    .get("mcp__agent_channel__receive")
    .execute("call-recv", { wait_ms: 4000 });
  const inboxWhileWaiting = await agent2.tools
    .get("mcp__agent_channel__inbox")
    .execute("call-inbox", {});
  assert.equal(inboxWhileWaiting.details.pending, 0);

  const sent = await agent1.tools.get("mcp__agent_channel__send").execute("call-send", {
    to: "2",
    request_id: "pi-e2e-1",
    payload: { greeting: "hello-from-pi" },
  });
  assert.equal(sent.details.ok, true);

  const received = await waitingReceive;
  assert.equal(received.details.messages.length, 1);
  assert.equal(received.details.messages[0].sender, "1");
  assert.equal(received.details.messages[0].payload.greeting, "hello-from-pi");

  const acked = await agent2.tools
    .get("mcp__agent_channel__ack")
    .execute("call-ack", { ids: [received.details.messages[0].id] });
  assert.equal(acked.details.ok, true);

  // Memory isolation & shared KB verification.
  const memAdd = await agent1.tools
    .get("mcp__agent_channel__memory_add")
    .execute("call-mem-add", {
      tier: "l1",
      title: "Agent 1 Private Note",
      content: "Only agent one should recall pi_secret_alpha.",
      tags: ["pi-test"],
    });
  assert.equal(memAdd.details.ok, true);

  const kbUpsert = await agent1.tools
    .get("mcp__agent_channel__kb_upsert")
    .execute("call-kb", {
      doc_id: "pi-shared-doc",
      title: "Pi Shared Doc",
      content: "Shared handbook entry pi_shared_beta visible to every agent.",
      tags: ["pi-test"],
    });
  assert.equal(kbUpsert.details.ok, true);

  const agent2PrivateSearch = await agent2.tools
    .get("mcp__agent_channel__memory_search")
    .execute("call-search-private", {
      query: "pi_secret_alpha",
      scopes: ["l1", "l2", "l3"],
    });
  assert.equal(agent2PrivateSearch.details.hits.length, 0);

  const agent1PrivateSearch = await agent1.tools
    .get("mcp__agent_channel__memory_search")
    .execute("call-search-own", {
      query: "pi_secret_alpha",
      scopes: ["l1"],
    });
  assert.ok(agent1PrivateSearch.details.hits.length >= 1);

  const agent2KbSearch = await agent2.tools
    .get("mcp__agent_channel__kb_search")
    .execute("call-search-kb", {
      query: "pi_shared_beta",
    });
  assert.ok(agent2KbSearch.details.hits.length >= 1);

  // AbortSignal cancellation of a waiting call.
  const controller = new AbortController();
  const abortedCall = agent2.tools
    .get("mcp__agent_channel__receive")
    .execute("call-abort", { wait_ms: 5000 }, controller.signal);
  setTimeout(() => controller.abort(), 50);
  const abortRes = await abortedCall;
  assert.equal(abortRes.isError, true);
  assert.match(abortRes.details.error, /aborted/i);
} finally {
  await agent1.emit("session_shutdown");
  await agent2.emit("session_shutdown");
}
