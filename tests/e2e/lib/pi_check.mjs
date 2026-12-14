#!/usr/bin/env node
/**
 * Node 24 ESM helper for Pi plugin manifest, extension static/legacy/3-state,
 * and native fetch + WebSocket checks. Zero external npm dependencies.
 */

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

export const EXIT_PASS = 0;
export const EXIT_FAIL = 1;
export const EXIT_SKIP = 2;

class SkipError extends Error {
  constructor(message) {
    super(message);
    this.name = "SkipError";
  }
}

function readJson(filePath) {
  const raw = fs.readFileSync(filePath, "utf8");
  return JSON.parse(raw);
}

function parseCargoVersion(cargoTomlPath) {
  const content = fs.readFileSync(cargoTomlPath, "utf8");
  let inPackage = false;
  for (const rawLine of content.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    if (line.startsWith("[")) {
      inPackage = line === "[package]";
      continue;
    }
    if (inPackage) {
      const m = line.match(/^version\s*=\s*"([^"]+)"/);
      if (m) return m[1];
    }
  }
  return null;
}

async function withSavedEnv(overrides, fn) {
  const saved = { ...process.env };
  try {
    for (const [k, v] of Object.entries(overrides)) {
      if (v === undefined || v === null) {
        delete process.env[k];
      } else {
        process.env[k] = String(v);
      }
    }
    return await fn();
  } finally {
    for (const key of Object.keys(process.env)) {
      if (!(key in saved)) {
        delete process.env[key];
      }
    }
    Object.assign(process.env, saved);
  }
}

export async function checkManifest({ repo, expectedVersion }) {
  assert.ok(repo, "--repo is required");
  const repoRoot = path.resolve(repo);
  const piDir = path.join(repoRoot, "plugins", "pi");
  const pkgPath = path.join(piDir, "package.json");
  const mcpPath = path.join(piDir, "mcp.json");

  assert.ok(fs.existsSync(pkgPath), `Missing ${pkgPath}`);
  assert.ok(fs.existsSync(mcpPath), `Missing ${mcpPath}`);

  const pkg = readJson(pkgPath);
  const mcp = readJson(mcpPath);

  assert.equal(pkg.type, "module", "plugins/pi/package.json must have type=module");
  assert.equal(typeof pkg.version, "string", "plugins/pi/package.json version must be a string");
  assert.match(pkg.version, /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/, "package version must be semver");

  const exts = pkg?.pi?.extensions;
  assert.ok(Array.isArray(exts) && exts.length > 0, "package.json pi.extensions must be non-empty array");
  const resolvedExts = [];
  for (const rel of exts) {
    const full = path.resolve(piDir, rel);
    assert.ok(
      full === piDir || full.startsWith(piDir + path.sep),
      `Extension path escapes plugins/pi: ${rel}`,
    );
    assert.ok(fs.existsSync(full), `Missing Pi extension file: ${full}`);
    resolvedExts.push(full);
  }

  let targetVersion = expectedVersion;
  if (!targetVersion) {
    const cargoPath = path.join(repoRoot, "Cargo.toml");
    if (fs.existsSync(cargoPath)) {
      targetVersion = parseCargoVersion(cargoPath);
    }
  }
  if (targetVersion) {
    assert.equal(
      pkg.version,
      targetVersion,
      `Pi package version (${pkg.version}) != expected (${targetVersion})`,
    );
  }

  const srv = mcp?.mcpServers?.agent_channel;
  assert.ok(srv && typeof srv === "object", "plugins/pi/mcp.json missing mcpServers.agent_channel");
  assert.ok(typeof srv.command === "string" && srv.command.length > 0, "mcp.json command empty");
  assert.deepEqual(srv.args, ["mcp"], "mcp.json args must equal ['mcp']");
  assert.ok(typeof srv.timeout === "number" && srv.timeout >= 75, "mcp.json timeout must be >= 75");

  return {
    ok: true,
    subcommand: "check-manifest",
    version: pkg.version,
    extensions: resolvedExts,
  };
}

export async function checkExtensionStatic({ ext }) {
  assert.ok(ext, "--ext is required");
  const mod = await import(pathToFileURL(path.resolve(ext)).href);

  assert.equal(typeof mod.default, "function", "extension default export must be a function");
  assert.equal(typeof mod.buildServerConfig, "function", "buildServerConfig must be exported");
  assert.equal(typeof mod.buildChannelEnv, "function", "buildChannelEnv must be exported");
  assert.equal(typeof mod.AgentChannelMcpClient, "function", "AgentChannelMcpClient must be exported");
  assert.equal(mod.SERVER_NAME, "agent_channel", "SERVER_NAME must be 'agent_channel'");

  const filteredEnv = mod.buildChannelEnv({
    AGENT_CHANNEL_STATE_DIR: "/tmp/s",
    AGENT_CHANNEL_CREDENTIALS_FILE: "/tmp/c.json",
    AGENT_CHANNEL_ID: "",
    AGENT_CHANNEL_TOKEN: "",
    UNRELATED: "ignored",
  });
  assert.deepEqual(filteredEnv, {
    AGENT_CHANNEL_STATE_DIR: "/tmp/s",
    AGENT_CHANNEL_CREDENTIALS_FILE: "/tmp/c.json",
  });

  const invalidCfg = mod.buildServerConfig({
    AGENT_CHANNEL_PI_EXPOSURE: "invalid_mode",
  });
  assert.equal(invalidCfg.exposure, undefined, "invalid AGENT_CHANNEL_PI_EXPOSURE must be ignored");

  for (const mode of ["direct", "codemode", "deferred", "hidden"]) {
    const cfg = mod.buildServerConfig({ AGENT_CHANNEL_PI_EXPOSURE: mode });
    assert.equal(cfg.exposure, mode, `valid exposure ${mode} must be preserved`);
  }

  return {
    ok: true,
    subcommand: "check-extension-static",
    serverName: mod.SERVER_NAME,
    version: mod.EXTENSION_VERSION ?? null,
  };
}

function createMockPiApi() {
  const registeredMcp = [];
  const tools = new Map();
  const handlers = new Map();
  const activeToolsHistory = [];
  const excludedTools = new Set();

  return {
    registeredMcp,
    tools,
    handlers,
    activeToolsHistory,
    excludedTools,
    api: {
      registerMcpServer(name, config) {
        registeredMcp.push({ name, config });
      },
      registerTool(def) {
        tools.set(def.name, def);
      },
      setActiveTools(list) {
        activeToolsHistory.push(list);
      },
      excludeTools(list) {
        for (const item of list ?? []) excludedTools.add(item);
      },
      on(event, fn) {
        if (!handlers.has(event)) handlers.set(event, []);
        handlers.get(event).push(fn);
      },
    },
    async emit(event, payload = {}) {
      let lastResult;
      for (const fn of handlers.get(event) ?? []) {
        const res = await fn(payload, {});
        if (res !== undefined) lastResult = res;
      }
      return lastResult;
    },
  };
}

export async function checkExtensionLegacy({ ext, bin, stateDir, cred1, cred2 }) {
  assert.ok(ext && bin && stateDir && cred1 && cred2, "--ext, --bin, --state-dir, --cred1, --cred2 required");
  const mod = await import(pathToFileURL(path.resolve(ext)).href);
  const agentChannelExtension = mod.default;

  // 1. Pi 1.x registerMcpServer mode
  await withSavedEnv(
    {
      AGENT_CHANNEL_BIN: bin,
      AGENT_CHANNEL_STATE_DIR: stateDir,
      AGENT_CHANNEL_CREDENTIALS_FILE: cred1,
      AGENT_CHANNEL_ID: "",
      AGENT_CHANNEL_TOKEN: "",
      AGENT_CHANNEL_PI_EXPOSURE: "direct",
    },
    async () => {
      const registered = [];
      await agentChannelExtension({
        registerMcpServer(name, config) {
          registered.push({ name, config });
        },
        registerTool() {
          throw new Error("should not call registerTool when registerMcpServer is present");
        },
      });
      assert.equal(registered.length, 1);
      assert.equal(registered[0].name, "agent_channel");
      assert.equal(registered[0].config.command, bin);
      assert.deepEqual(registered[0].config.args, ["mcp"]);
      assert.equal(registered[0].config.exposure, "direct");
      assert.deepEqual(registered[0].config.env, {
        AGENT_CHANNEL_STATE_DIR: stateDir,
        AGENT_CHANNEL_CREDENTIALS_FILE: cred1,
      });
    },
  );

  // 2. Pi 0.x registerTool bridge with two agents
  function createLegacyOnlyMock() {
    const tools = new Map();
    const handlers = new Map();
    return {
      tools,
      api: {
        registerTool(def) {
          tools.set(def.name, def);
        },
        on(ev, fn) {
          if (!handlers.has(ev)) handlers.set(ev, []);
          handlers.get(ev).push(fn);
        },
      },
      async emit(ev, payload = {}) {
        for (const fn of handlers.get(ev) ?? []) {
          await fn(payload, {});
        }
      },
    };
  }

  async function initLegacy(credPath) {
    return withSavedEnv(
      {
        AGENT_CHANNEL_BIN: bin,
        AGENT_CHANNEL_STATE_DIR: stateDir,
        AGENT_CHANNEL_CREDENTIALS_FILE: credPath,
        AGENT_CHANNEL_ID: "",
        AGENT_CHANNEL_TOKEN: "",
        AGENT_CHANNEL_PI_TOOL_PREFIX: undefined,
      },
      async () => {
        const mock = createLegacyOnlyMock();
        await agentChannelExtension(mock.api);
        return mock;
      },
    );
  }

  const agent1 = await initLegacy(cred1);
  const agent2 = await initLegacy(cred2);

  try {
    assert.ok(agent1.tools.size >= 29, `Expected >=29 tools, got ${agent1.tools.size}`);
    assert.ok(agent2.tools.size >= 29, `Expected >=29 tools, got ${agent2.tools.size}`);

    const who1 = await agent1.tools.get("mcp__agent_channel__whoami").execute("c1", {});
    assert.equal(who1.isError, undefined);
    assert.equal(who1.details.agent_id, "1");

    const who2 = await agent2.tools.get("mcp__agent_channel__whoami").execute("c2", {});
    assert.equal(who2.isError, undefined);
    assert.equal(who2.details.agent_id, "2");

    const imp = await agent1.tools.get("mcp__agent_channel__whoami").execute("c-imp", { agent_id: "2" });
    assert.equal(imp.isError, true);

    const waitingRecv = agent2.tools.get("mcp__agent_channel__receive").execute("c-recv", { wait_ms: 4000 });
    const inboxRes = await agent2.tools.get("mcp__agent_channel__inbox").execute("c-inbox", {});
    assert.equal(inboxRes.details.pending, 0);

    const sent = await agent1.tools.get("mcp__agent_channel__send").execute("c-send", {
      to: "2",
      request_id: `pi-check-${Date.now()}`,
      payload: { greeting: "hello-from-pi-check" },
    });
    assert.equal(sent.details.ok, true);

    const recvd = await waitingRecv;
    assert.equal(recvd.details.messages.length, 1);
    assert.equal(recvd.details.messages[0].sender, "1");

    const acked = await agent2.tools.get("mcp__agent_channel__ack").execute("c-ack", {
      ids: [recvd.details.messages[0].id],
    });
    assert.equal(acked.details.ok, true);

    const memAdd = await agent1.tools.get("mcp__agent_channel__memory_add").execute("c-mem", {
      tier: "l1",
      title: "Pi Check Secret",
      content: "Only agent one knows pi_check_secret_token.",
      tags: ["pi-check"],
    });
    assert.equal(memAdd.details.ok, true);

    const kbAdd = await agent1.tools.get("mcp__agent_channel__kb_upsert").execute("c-kb", {
      doc_id: "pi-check-kb",
      title: "Shared KB Doc",
      content: "Shared pi_check_shared_kb content.",
      tags: ["pi-check"],
    });
    assert.equal(kbAdd.details.ok, true);

    const s2 = await agent2.tools.get("mcp__agent_channel__memory_search").execute("c-s2", {
      query: "pi_check_secret_token",
      scopes: ["l1", "l2", "l3"],
    });
    assert.equal(s2.details.hits.length, 0);

    const s1 = await agent1.tools.get("mcp__agent_channel__memory_search").execute("c-s1", {
      query: "pi_check_secret_token",
      scopes: ["l1"],
    });
    assert.ok(s1.details.hits.length >= 1);

    const kb2 = await agent2.tools.get("mcp__agent_channel__kb_search").execute("c-kb2", {
      query: "pi_check_shared_kb",
    });
    assert.ok(kb2.details.hits.length >= 1);

    const controller = new AbortController();
    const aborted = agent2.tools.get("mcp__agent_channel__receive").execute("c-abort", { wait_ms: 5000 }, controller.signal);
    setTimeout(() => controller.abort(), 50);
    const abortRes = await aborted;
    assert.equal(abortRes.isError, true);
    assert.match(abortRes.details.error, /aborted/i);
  } finally {
    await agent1.emit("session_shutdown");
    await agent2.emit("session_shutdown");
  }

  // 3. Negative spawn test with nonexistent AGENT_CHANNEL_BIN
  await withSavedEnv(
    {
      AGENT_CHANNEL_BIN: "/nonexistent/agent-channel-missing-e2e",
      AGENT_CHANNEL_STATE_DIR: stateDir,
      AGENT_CHANNEL_CREDENTIALS_FILE: cred1,
    },
    async () => {
      const badMock = createLegacyOnlyMock();
      await assert.rejects(
        () => agentChannelExtension(badMock.api),
        /AGENT_CHANNEL_BIN|PATH|ENOENT/i,
      );
    },
  );

  return {
    ok: true,
    subcommand: "check-extension-legacy",
    toolCount: agent1.tools.size,
  };
}

export async function checkThreeState({
  ext,
  mode,
  role = "worker",
  bin = "agent-channel",
  stateDir,
  cred,
  nonce,
  allowBaseline = false,
}) {
  assert.ok(ext, "--ext is required");
  assert.ok(["daily", "captain", "subagent"].includes(mode), "--mode must be daily|captain|subagent");
  if (mode === "captain") {
    assert.ok(
      typeof nonce === "string" && nonce.trim().length > 0,
      "--nonce is required in captain mode (mint via e2e_mint_session_nonce; fallback \"e2e-test-nonce\" removed)",
    );
  }
  const mod = await import(pathToFileURL(path.resolve(ext)).href);
  const agentChannelExtension = mod.default;

  const envOverrides = {
    AGENT_CHANNEL_BIN: bin,
    AGENT_CHANNEL_STATE_DIR: mode === "subagent" ? undefined : stateDir,
    AGENT_CHANNEL_CREDENTIALS_FILE: mode === "subagent" ? undefined : cred,
    AGENT_CHANNEL_ID: undefined,
    AGENT_CHANNEL_TOKEN: undefined,
    MPA_SESSION_NONCE: mode === "daily" ? undefined : nonce,
    MPA_ROLE: mode === "daily" ? undefined : mode,
    MPA_SUBAGENT_ROLE: mode === "subagent" ? role : undefined,
  };

  return await withSavedEnv(envOverrides, async () => {
    const mock = createMockPiApi();
    await agentChannelExtension(mock.api);

    if (mode === "daily") {
      assert.ok(
        mock.registeredMcp.some((m) => m.name === "agent_channel"),
        "daily mode must register agent_channel MCP server",
      );
      for (const toolName of ["read", "write", "edit", "bash"]) {
        assert.ok(!mock.excludedTools.has(toolName), `daily mode must not exclude ${toolName}`);
        const hookRes = await mock.emit("tool_call", { toolName });
        assert.notEqual(hookRes?.block, true, `daily mode must not block ${toolName}`);
      }
      return {
        ok: true,
        subcommand: "check-three-state",
        mode: "daily",
        baseline_only: !mock.handlers.has("tool_call"),
      };
    }

    const hasToolGuard =
      mock.handlers.has("tool_call") ||
      mock.excludedTools.size > 0 ||
      mock.activeToolsHistory.length > 0;

    if (!hasToolGuard) {
      if (allowBaseline) {
        throw new SkipError(
          `Extension does not yet implement 3-state MPA_SESSION_NONCE hooks for mode=${mode}`,
        );
      }
      assert.fail(`3-state guard not active in mode=${mode}`);
    }

    if (mode === "captain") {
      assert.ok(
        mock.registeredMcp.some((m) => m.name === "agent_channel"),
        "captain mode must register agent_channel",
      );
      for (const blocked of ["bash", "read", "write", "edit"]) {
        const res = await mock.emit("tool_call", { toolName: blocked });
        const isBlocked = res?.block === true || mock.excludedTools.has(blocked);
        assert.ok(isBlocked, `captain mode must block native tool ${blocked}`);
      }
      for (const allowed of ["mcp__agent_channel__whoami", "mcp__mpa_subagent__subagent_spawn"]) {
        const res = await mock.emit("tool_call", { toolName: allowed });
        assert.notEqual(res?.block, true, `captain mode must allow ${allowed}`);
      }
      return { ok: true, subcommand: "check-three-state", mode: "captain" };
    }

    // subagent mode
    for (const entry of mock.registeredMcp) {
      assert.notEqual(entry.name, "agent_channel", "subagent must not mount agent_channel");
      const env = entry.config?.env ?? {};
      for (const k of [
        "AGENT_CHANNEL_ID",
        "AGENT_CHANNEL_TOKEN",
        "AGENT_CHANNEL_CREDENTIALS_FILE",
        "AGENT_CHANNEL_STATE_DIR",
      ]) {
        assert.equal(env[k], undefined, `subagent MCP env must strip ${k}`);
      }
    }
    const bashRes = await mock.emit("tool_call", { toolName: "bash" });
    assert.ok(bashRes?.block === true || mock.excludedTools.has("bash"), "subagent must block native bash");

    if (role === "reader" || role === "reviewer") {
      for (const w of ["write", "edit"]) {
        const wRes = await mock.emit("tool_call", { toolName: w });
        assert.ok(wRes?.block === true || mock.excludedTools.has(w), `${role} must block ${w}`);
      }
    } else if (role === "worker") {
      for (const w of ["write", "edit"]) {
        const wRes = await mock.emit("tool_call", { toolName: w });
        assert.notEqual(wRes?.block, true, `worker must allow ${w}`);
      }
    }
    return { ok: true, subcommand: "check-three-state", mode: "subagent", role };
  });
}

async function openWsWaitFrame({
  wsUrl,
  headers,
  timeoutMs,
  onOpen,
  expectEvent,
}) {
  return new Promise((resolve, reject) => {
    let settled = false;
    const ws = headers ? new WebSocket(wsUrl, { headers }) : new WebSocket(wsUrl);

    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try {
          ws.close();
        } catch {}
        reject(new Error(`WebSocket timed out after ${timeoutMs}ms waiting for frame`));
      }
    }, timeoutMs);

    ws.addEventListener("open", async () => {
      try {
        if (onOpen) {
          await onOpen(ws);
        }
      } catch (err) {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          try {
            ws.close();
          } catch {}
          reject(err);
        }
      }
    });

    ws.addEventListener("message", (event) => {
      const text = typeof event.data === "string" ? event.data : String(event.data);
      if (!expectEvent || text.includes(expectEvent)) {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          try {
            ws.close(1000, "done");
          } catch {}
          resolve(text);
        }
      }
    });

    ws.addEventListener("error", () => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error("WebSocket error before receiving expected frame"));
      }
    });

    ws.addEventListener("close", (ev) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error(`WebSocket closed (code=${ev.code}) before receiving expected frame`));
      }
    });
  });
}

async function assertWsRejected(wsUrl, timeoutMs) {
  return new Promise((resolve, reject) => {
    let opened = false;
    let settled = false;
    const ws = new WebSocket(wsUrl);
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try {
          ws.close();
        } catch {}
        reject(new Error("Unauthenticated WebSocket timed out instead of rejecting"));
      }
    }, timeoutMs);

    ws.addEventListener("open", () => {
      opened = true;
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        try {
          ws.close();
        } catch {}
        reject(new Error("Unauthenticated WebSocket unexpectedly succeeded"));
      }
    });

    const finishReject = () => {
      if (!settled && !opened) {
        settled = true;
        clearTimeout(timer);
        resolve(true);
      }
    };

    ws.addEventListener("error", finishReject);
    ws.addEventListener("close", finishReject);
  });
}

export async function checkHttpWs({
  baseUrl,
  token,
  wsPath = "/api/v1/projects/p1/events",
  triggerUrl,
  triggerBody,
  expectEvent,
  timeoutMs = 5000,
  skipUnauth = false,
}) {
  assert.ok(baseUrl, "--base-url is required");
  const cleanBase = baseUrl.replace(/\/+$/, "");
  const healthUrl = `${cleanBase}/api/v1/health`;

  if (token && !skipUnauth) {
    const unauth = await fetch(healthUrl);
    assert.equal(unauth.status, 401, `Expected 401 without Bearer token, got ${unauth.status}`);
  }

  const authHeaders = token ? { Authorization: `Bearer ${token}` } : {};
  const healthResp = await fetch(healthUrl, { headers: authHeaders });
  assert.equal(healthResp.status, 200, `Expected 200 on ${healthUrl}, got ${healthResp.status}`);
  const healthJson = await healthResp.json();
  assert.equal(healthJson.api_version, "v1", "health api_version must be 'v1'");

  const wsBase = cleanBase.replace(/^http:/i, "ws:").replace(/^https:/i, "wss:");
  const fullWsUrl = `${wsBase}${wsPath.startsWith("/") ? wsPath : "/" + wsPath}`;

  if (token && !skipUnauth) {
    await assertWsRejected(fullWsUrl, timeoutMs);
  }

  const receivedFrame = await openWsWaitFrame({
    wsUrl: fullWsUrl,
    headers: token ? { Authorization: `Bearer ${token}` } : undefined,
    timeoutMs,
    expectEvent,
    onOpen: async (ws) => {
      if (triggerUrl) {
        const resp = await fetch(triggerUrl, {
          method: "POST",
          headers: {
            ...authHeaders,
            "Content-Type": "application/json",
          },
          body: triggerBody ?? "{}",
        });
        assert.ok(resp.ok, `trigger POST ${triggerUrl} failed with ${resp.status}`);
      } else {
        ws.send(JSON.stringify({ type: "ping" }));
      }
    },
  });

  return {
    ok: true,
    subcommand: "check-http-ws",
    health: healthJson,
    wsUrl: fullWsUrl,
    frame: receivedFrame,
  };
}

async function runCli(argv) {
  const [subcmd, ...rest] = argv;
  if (!subcmd || subcmd === "-h" || subcmd === "--help") {
    console.log(
      "Usage: pi_check.mjs <check-manifest|check-extension-static|check-extension-legacy|check-three-state|check-http-ws> [options]",
    );
    return EXIT_PASS;
  }

  let result;
  if (subcmd === "check-manifest") {
    const { values } = parseArgs({
      args: rest,
      options: {
        repo: { type: "string" },
        "expected-version": { type: "string" },
      },
    });
    result = await checkManifest({
      repo: values.repo,
      expectedVersion: values["expected-version"],
    });
  } else if (subcmd === "check-extension-static") {
    const { values } = parseArgs({
      args: rest,
      options: { ext: { type: "string" } },
    });
    result = await checkExtensionStatic({ ext: values.ext });
  } else if (subcmd === "check-extension-legacy") {
    const { values } = parseArgs({
      args: rest,
      options: {
        ext: { type: "string" },
        bin: { type: "string" },
        "state-dir": { type: "string" },
        cred1: { type: "string" },
        cred2: { type: "string" },
      },
    });
    result = await checkExtensionLegacy({
      ext: values.ext,
      bin: values.bin,
      stateDir: values["state-dir"],
      cred1: values.cred1,
      cred2: values.cred2,
    });
  } else if (subcmd === "check-three-state") {
    const { values } = parseArgs({
      args: rest,
      options: {
        ext: { type: "string" },
        mode: { type: "string" },
        role: { type: "string" },
        bin: { type: "string" },
        "state-dir": { type: "string" },
        cred: { type: "string" },
        nonce: { type: "string" },
        "allow-baseline": { type: "boolean", default: false },
      },
    });
    result = await checkThreeState({
      ext: values.ext,
      mode: values.mode,
      role: values.role,
      bin: values.bin,
      stateDir: values["state-dir"],
      cred: values.cred,
      nonce: values.nonce,
      allowBaseline: values["allow-baseline"],
    });
  } else if (subcmd === "check-http-ws") {
    const { values } = parseArgs({
      args: rest,
      options: {
        "base-url": { type: "string" },
        token: { type: "string" },
        "ws-path": { type: "string" },
        "trigger-url": { type: "string" },
        "trigger-body": { type: "string" },
        "expect-event": { type: "string" },
        "timeout-ms": { type: "string" },
        "skip-unauth": { type: "boolean", default: false },
      },
    });
    result = await checkHttpWs({
      baseUrl: values["base-url"],
      token: values.token,
      wsPath: values["ws-path"],
      triggerUrl: values["trigger-url"],
      triggerBody: values["trigger-body"],
      expectEvent: values["expect-event"],
      timeoutMs: values["timeout-ms"] ? Number(values["timeout-ms"]) : 5000,
      skipUnauth: values["skip-unauth"],
    });
  } else {
    throw new Error(`Unknown subcommand: ${subcmd}`);
  }

  console.log(JSON.stringify(result));
  return EXIT_PASS;
}

const isEntrypoint =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(new URL(import.meta.url).pathname);

if (isEntrypoint) {
  try {
    const code = await runCli(process.argv.slice(2));
    process.exit(code);
  } catch (err) {
    if (err instanceof SkipError) {
      console.log(JSON.stringify({ ok: false, skipped: true, reason: err.message }));
      process.exit(EXIT_SKIP);
    }
    const msg = err instanceof Error ? err.message : String(err);
    console.error(JSON.stringify({ ok: false, error: msg }));
    process.exit(EXIT_FAIL);
  }
}
