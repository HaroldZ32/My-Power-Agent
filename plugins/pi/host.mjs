#!/usr/bin/env node
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

import {
  CAPTAIN_BLOCKED_TOOLS,
  READ_ONLY_MEMBER_BLOCKED_TOOLS,
  SUBAGENT_READER_BLOCKED_TOOLS,
  SUBAGENT_READONLY_TOOLS,
  SUBAGENT_STRIPPED_ENV_VARS,
  SUBAGENT_WORKER_BLOCKED_TOOLS,
  SUBAGENT_WORKER_TOOLS,
  captainToolPolicy,
  createMpaExtensionFactory,
  normalizeSubagentRole,
  verifySessionNonce,
} from "./extensions/agent-channel.js";

const require = createRequire(import.meta.url);

function writeJsonLine(obj) {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
}

function flushStdout() {
  return new Promise((resolve) => {
    if (!process.stdout.writable || process.stdout.writableEnded) {
      resolve();
      return;
    }
    const ok = process.stdout.write("", () => resolve());
    if (ok) {
      resolve();
    }
  });
}

function ensureDir0700(dirPath) {
  mkdirSync(dirPath, { recursive: true, mode: 0o700 });
}

function findExecutableInPath(name) {
  const pathEnv = process.env.PATH ?? "";
  for (const dir of pathEnv.split(path.delimiter)) {
    if (!dir) continue;
    const candidate = path.join(dir, name);
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  return null;
}

function walkUpForPackage(startDir, packageRelativeEntry) {
  let cur = startDir;
  for (let i = 0; i < 8; i++) {
    const candidate = path.join(cur, "node_modules", packageRelativeEntry);
    if (existsSync(candidate)) {
      return candidate;
    }
    const parent = path.dirname(cur);
    if (parent === cur) break;
    cur = parent;
  }
  return null;
}

function resolvePiCodingAgentEntry() {
  const relEntry = path.join("@earendil-works", "pi-coding-agent", "dist", "index.js");
  const envCandidates = [
    process.env.PI_CODING_AGENT_SDK_PATH,
    process.env.MPA_PI_SDK_PATH,
    process.env.PI_PACKAGE_DIR ? path.join(process.env.PI_PACKAGE_DIR, "dist", "index.js") : null,
  ];
  for (const raw of envCandidates) {
    if (!raw || !raw.trim()) continue;
    const trimmed = raw.trim();
    if (existsSync(trimmed)) {
      if (trimmed.endsWith(".js")) return trimmed;
      const nested = path.join(trimmed, "dist", "index.js");
      if (existsSync(nested)) return nested;
    }
  }

  try {
    return require.resolve("@earendil-works/pi-coding-agent");
  } catch {
    // Fall through to binary/install resolution.
  }

  const home = os.homedir();
  const resolveFromPiAgentRoot = (root) => {
    if (!root) return null;
    const verFile = path.join(root, "install", "current-version");
    if (existsSync(verFile)) {
      try {
        const ver = readFileSync(verFile, "utf8").trim();
        if (ver) {
          const releaseEntry = path.join(
            root,
            "install",
            "releases",
            ver,
            "node_modules",
            relEntry,
          );
          if (existsSync(releaseEntry)) return releaseEntry;
        }
      } catch {
        // Ignore unreadable current-version.
      }
    }
    const direct = path.join(root, "node_modules", relEntry);
    if (existsSync(direct)) return direct;
    return null;
  };

  const piCandidates = [
    process.env.MPA_PI_BIN,
    process.env.PI_BIN,
    findExecutableInPath("pi"),
    path.join(home, ".local", "bin", "pi"),
    path.join(home, ".pi", "agent", "bin", "pi"),
  ].filter(Boolean);

  for (const binPath of piCandidates) {
    if (!existsSync(binPath)) continue;
    try {
      const real = realpathSync(binPath);
      const fromReal = walkUpForPackage(path.dirname(real), relEntry);
      if (fromReal) return fromReal;
      const fromParentRoot = resolveFromPiAgentRoot(path.resolve(path.dirname(real), ".."));
      if (fromParentRoot) return fromParentRoot;
      const fromBinDirRoot = resolveFromPiAgentRoot(path.dirname(real));
      if (fromBinDirRoot) return fromBinDirRoot;
    } catch {
      // Ignore broken symlinks.
    }
  }

  const piAgentRoots = [
    process.env.MPA_PI_SOURCE_AGENT_DIR,
    path.join(home, ".pi", "agent"),
    process.env.PI_CODING_AGENT_DIR,
  ].filter(Boolean);

  for (const root of piAgentRoots) {
    const resolved = resolveFromPiAgentRoot(root);
    if (resolved) return resolved;
  }

  const nodeGlobalCandidate = path.resolve(
    path.dirname(process.execPath),
    "..",
    "lib",
    "node_modules",
    relEntry,
  );
  if (existsSync(nodeGlobalCandidate)) {
    return nodeGlobalCandidate;
  }

  throw new Error("Could not locate @earendil-works/pi-coding-agent SDK entry");
}

function resolvePiDependency(sdkEntryPath, name) {
  try {
    const sdkReq = createRequire(sdkEntryPath);
    return sdkReq.resolve(`@earendil-works/${name}`);
  } catch {
    // Pi 1.10 publishes ESM-only entry points without a "require" export.
    // Resolve from the selected SDK installation, never the project cwd.
    return walkUpForPackage(
      path.dirname(sdkEntryPath),
      path.join("@earendil-works", name, "dist", "index.js"),
    );
  }
}

let sdk;
let sdkEntry;
let piMcp = null;
try {
  sdkEntry = resolvePiCodingAgentEntry();
  sdk = await import(pathToFileURL(sdkEntry).href);
  const mcpEntry = resolvePiDependency(sdkEntry, "pi-mcp");
  if (mcpEntry) {
    piMcp = await import(pathToFileURL(mcpEntry).href);
  }
} catch (err) {
  writeJsonLine({
    type: "startup_error",
    error: `pi_sdk_unavailable: ${err instanceof Error ? err.message : String(err)}`,
  });
  await flushStdout();
  process.exit(12);
}

async function localModelRuntime(agentDir) {
  const modelsJson = path.join(agentDir, "models.json");
  return sdk.ModelRuntime.create({
    authPath: path.join(agentDir, "auth.json"),
    modelsPath: existsSync(modelsJson) ? modelsJson : null,
    modelsStorePath: path.join(agentDir, "models-store.json"),
    allowModelNetwork: false,
    refreshOnCreate: true,
  });

}

let levelsForModel;
async function supportedLevels(model) {
  try {
    if (!levelsForModel) {
      const entry = resolvePiDependency(sdkEntry, "pi-ai");
      if (!entry) return undefined;
      const ai = await import(pathToFileURL(entry).href);
      levelsForModel = ai.getSupportedThinkingLevels;
    }
    return levelsForModel?.(model);
  } catch {
    // Missing metadata in older SDKs is unknown, never a guessed list.
    return undefined;
  }
}

// No sessions, MCP transport, nonce check or prompt on this path. Only export
// model identities from an isolated, offline registry snapshot.
if (process.argv[2] === "--discover-models") {
  try {
    const runtime = await localModelRuntime(process.env.PI_CODING_AGENT_DIR);
    const models = runtime.getAvailableSnapshot().slice(0, 257);
    const rows = [];
    for (const model of models) {
      const { provider, id, reasoning } = model;
      rows.push({ provider, id, reasoning, levels: await supportedLevels(model) });
    }
    writeJsonLine({ models: rows });
    await flushStdout();
    process.exit(0);
  } catch {
    process.exit(13);
  }
}

const activeTransports = new Set();
const sessions = new Map();
let modelRuntime = null;
let initState = null;
let shuttingDown = false;

// SDK UI runs only for a live, explicitly bound personal turn. Its
// prompts and results never enter the model-event stream or session file.
function closeUi(entry) {
  for (const pending of entry.ui.values()) pending.cancel();
  entry.calls.clear();
}

function askUi(entry, method, title, choices, options) {
  if (!entry.interactive || !entry.turnActive || sessions.get(entry.sessionId) !== entry) {
    throw new Error("pi_ui_unavailable");
  }
  if (entry.calls.size > 1 || entry.ui.size >= 8 || typeof title !== "string" ||
      !title.trim() || title.length > 1024 || !Array.isArray(choices) ||
      choices.length > 8 || choices.some(x => typeof x !== "string" || !x.trim() || x.length > 240) ||
      new Set(choices).size !== choices.length || (method === "select" && !choices.length)) {
    throw new Error("pi_ui_invalid_prompt");
  }
  const id = randomUUID();
  const signal = options?.signal;
  if (signal?.aborted) throw new Error("pi_ui_cancelled");
  return new Promise((resolve, reject) => {
    const cancel = () => {
      writeJsonLine({type: "ui_cancel", session_id: entry.sessionId, id});
      finish(null);
    };
    const finish = (value) => {
      if (!entry.ui.delete(id)) return;
      clearTimeout(timer);
      signal?.removeEventListener("abort", cancel);
      if (entry.turnActive && sessions.get(entry.sessionId) === entry) {
        if (method === "input" && typeof value?.text === "string" && value.text.trim()) {
          resolve(value.text);
          return;
        }
        const index = value?.choice;
        if (Number.isSafeInteger(index) && index >= 0 && index < choices.length) {
          resolve(method === "confirm" ? index === 0 : choices[index]);
          return;
        }
      }
      reject(new Error("pi_ui_cancelled"));
    };
    const timeout = Number.isFinite(options?.timeout) && options.timeout > 0
      ? Math.min(options.timeout, 76000) : 76000;
    const timer = setTimeout(cancel, timeout);
    entry.ui.set(id, {finish, cancel});
    signal?.addEventListener("abort", cancel, {once: true});
    writeJsonLine({type: "ui_request", session_id: entry.sessionId, id,
      call_id: entry.calls.values().next().value ?? id, method, question: title, choices});
  });
}

function buildUiContext(entry) {
  const noop = () => {};
  return {
    select: async (title, options, opts) => askUi(entry, "select", title, options, opts),
    confirm: async (title, message, opts) => askUi(entry, "confirm",
      [title, message].filter(Boolean).join("\n"), ["Yes · 确认", "No · 否"], opts),
    input: async (title, _placeholder, opts) => askUi(entry, "input", title, [], opts),
    notify: noop,
    onTerminalInput: () => noop,
    setStatus: noop,
    setWorkingMessage: noop,
    setWorkingVisible: noop,
    setWorkingIndicator: noop,
    setHiddenThinkingLabel: noop,
    setWidget: noop,
    setFooter: noop,
    setHeader: noop,
    setTitle: noop,
    custom: async () => undefined,
    pasteToEditor: noop,
    setEditorText: noop,
    getEditorText: () => "",
    editor: async () => undefined,
    addAutocompleteProvider: noop,
    setEditorComponent: noop,
    getEditorComponent: () => undefined,
    getAllThemes: () => [],
    getTheme: () => undefined,
    setTheme: () => ({ success: false, error: "headless" }),
    getToolsExpanded: () => false,
    setToolsExpanded: noop,
  };
}

function createRoleAwareTransportFactory() {
  return function createTransport(entry, cwd, authProvider) {
    const config = entry?.config ?? {};
    if ("url" in config && config.url) {
      if (!piMcp?.StreamableHttpTransport) {
        throw new Error("pi-mcp StreamableHttpTransport unavailable");
      }
      const headers = {};
      for (const [k, v] of Object.entries(config.headers ?? {})) {
        if (typeof v === "string") headers[k] = v;
      }
      const transport = new piMcp.StreamableHttpTransport({
        url: config.url,
        headers,
        authProvider,
      });
      activeTransports.add(transport);
      return transport;
    }

    if (!piMcp?.StdioTransport) {
      throw new Error("pi-mcp StdioTransport unavailable");
    }

    const isSubagent = initState?.role === "subagent";
    const env = {};
    if (isSubagent) {
      for (const key of [
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "TERM",
        "PI_CODING_AGENT_DIR",
      ]) {
        const val = process.env[key];
        if (typeof val === "string" && val.length > 0) {
          env[key] = val;
        }
      }
      for (const [k, v] of Object.entries(config.env ?? {})) {
        if (!SUBAGENT_STRIPPED_ENV_VARS.includes(k) && typeof v === "string") {
          env[k] = v;
        }
      }
    } else {
      for (const [k, v] of Object.entries(process.env)) {
        if (k !== "MPA_SESSION_NONCE" && typeof v === "string") {
          env[k] = v;
        }
      }
      for (const [k, v] of Object.entries(config.env ?? {})) {
        if (typeof v === "string") {
          env[k] = v;
        }
      }
    }

    const transport = new piMcp.StdioTransport({
      command: config.command,
      args: Array.isArray(config.args) ? [...config.args] : [],
      cwd: config.cwd ? path.resolve(cwd, config.cwd) : cwd,
      env,
      inheritEnv: false,
      stderr: "pipe",
    });

    activeTransports.add(transport);
    const origClose = transport.close.bind(transport);
    transport.close = async () => {
      activeTransports.delete(transport);
      try {
        await origClose();
      } catch {
        // Ignore close errors during teardown.
      }
    };
    return transport;
  };
}

function sessionMetaPath(sessionId) {
  const safeId = String(sessionId).replace(/[^A-Za-z0-9._-]/g, "_");
  return path.join(initState.agentDir, "session-meta", `${safeId}.json`);
}

function saveSessionMeta(meta) {
  try {
    ensureDir0700(path.join(initState.agentDir, "session-meta"));
    writeFileSync(sessionMetaPath(meta.session_id), JSON.stringify(meta, null, 2), {
      encoding: "utf8",
      mode: 0o600,
    });
  } catch {
    // Non-fatal metadata persistence failure.
  }
}

function loadSessionMeta(sessionId) {
  try {
    const raw = readFileSync(sessionMetaPath(sessionId), "utf8");
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

function extractLastAssistantSummary(session, fallbackText) {
  const messages = session?.state?.messages ?? [];
  for (let i = messages.length - 1; i >= 0; i--) {
    const msg = messages[i];
    if (msg?.role !== "assistant") continue;
    const textParts = Array.isArray(msg.content)
      ? msg.content
          .filter((c) => c?.type === "text" && typeof c.text === "string")
          .map((c) => c.text)
      : [];
    return {
      stopReason: msg.stopReason,
      errorMessage: msg.errorMessage,
      text: textParts.join("") || fallbackText || "",
    };
  }
  return {
    stopReason: undefined,
    errorMessage: undefined,
    text: fallbackText || "",
  };
}

async function resolveModelOrThrow(modelSpec, explicitEffort) {
  if (!modelSpec || !String(modelSpec).trim()) {
    if (explicitEffort != null) throw new Error("host_effort_requires_model");
    return { model: undefined, thinkingLevel: undefined };
  }
  const spec = String(modelSpec).trim();
  const resolved = sdk.resolveCliModel({ cliModel: spec, modelRuntime });
  if (resolved?.error || !resolved?.model) {
    throw new Error(resolved?.error || `model_unavailable: ${spec}`);
  }
  // The SDK distinguishes a literal colon in an ID from a thinking suffix.
  // Give it the original spec once and never construct a second suffix.
  const { model, thinkingLevel: legacy } = resolved;
  if (legacy != null && explicitEffort != null && legacy !== explicitEffort) {
    throw new Error("pi_effort_conflict");
  }
  const thinkingLevel = explicitEffort ?? legacy;
  if (thinkingLevel != null) {
    const levels = await supportedLevels(model);
    if (model.reasoning === false ||
        (levels != null && (!Array.isArray(levels) || !levels.includes(thinkingLevel))) ||
        (explicitEffort != null && (levels == null || resolved.warning))) {
      throw new Error("host_effort_not_offered");
    }
  }
  return { model, thinkingLevel };
}

function openSessionManager({ cwd, sessionDir, resumeFrom }) {
  if (resumeFrom && String(resumeFrom).trim()) {
    const target = String(resumeFrom).trim();
    if (existsSync(target)) {
      if (process.env.MPA_ISOLATED_MODEL === "1" &&
          !realpathSync(target).startsWith(realpathSync(sessionDir) + path.sep)) {
        throw new Error("foreign_source_session");
      }
      return sdk.SessionManager.open(target, sessionDir, cwd);
    }
    const foundPath = sdk.SessionManager.findById(cwd, target, sessionDir);
    if (foundPath && existsSync(foundPath)) {
      return sdk.SessionManager.open(foundPath, sessionDir, cwd);
    }
  }
  return sdk.SessionManager.create(cwd, sessionDir);
}

async function createAndBindSession({
  interactive = false,
  sessionId,
  role,
  subagentRole,
  modelSpec,
  effort,
  systemPrompt,
  workingDir,
  resumeFrom,
}) {
  if (!initState || !modelRuntime) {
    throw new Error("host not initialized");
  }
  if (sessions.has(sessionId)) {
    const existing = sessions.get(sessionId);
    try {
      closeUi(existing);
      await existing.session.abort();
      if (existing.session.extensionRunner?.hasHandlers?.("session_shutdown")) {
        await existing.session.extensionRunner.emit({
          type: "session_shutdown",
          reason: "replace",
        });
      }
      existing.unsubscribe?.();
      existing.session.dispose();
    } catch {
      // Best-effort cleanup of replaced session.
    }
    sessions.delete(sessionId);
  }

  const effectiveRole = role ?? initState.role;
  if (effectiveRole !== initState.role) {
    throw new Error(
      `session role mismatch: host is ${initState.role}, requested ${effectiveRole}`,
    );
  }
  const effectiveSubRole =
    effectiveRole === "subagent" ? normalizeSubagentRole(subagentRole) : null;
  const resolvedModelSpec =
    modelSpec ?? (effectiveRole === "subagent" ? initState.subModel : initState.model);
  const { model, thinkingLevel } = await resolveModelOrThrow(resolvedModelSpec, effort);

  const cwd = workingDir || initState.workingDir;
  const sessionDir = initState.sessionDir;
  ensureDir0700(sessionDir);

  const settingsManager = sdk.SettingsManager.create(cwd, initState.agentDir);
  const sessionManager = openSessionManager({
    cwd,
    sessionDir,
    resumeFrom,
  });

  const mcpFactory = sdk.createMcpExtension({
    createTransport: createRoleAwareTransportFactory(),
    logPath: path.join(initState.agentDir, "mcp.log"),
  });

  const guardFactory = createMpaExtensionFactory({
    mode: effectiveRole,
    subagentRole: effectiveSubRole,
    preverifiedCaptain: initState.verifiedCaptain,
    stateDir: initState.stateDir,
    execSocket: initState.execSocket,
    ownerAgentId: initState.agentId,
    projectName: initState.project,
    subagentId: sessionId,
    defaultCwd: cwd,
    channelEnv: initState.channelEnv,
    mcpBin: initState.mcpBin,
    env: process.env,
  });

  const loader = new sdk.DefaultResourceLoader({
    cwd,
    agentDir: initState.agentDir,
    settingsManager,
    noExtensions: true,
    noSkills: false,
    noPromptTemplates: true,
    noThemes: true,
    noContextFiles: true,
    systemPrompt: systemPrompt || undefined,
    extensionFactories: [mcpFactory, guardFactory],
  });
  await loader.reload();

  let toolOptions;
  if (process.env.MPA_EXCERPT_ONLY === "1") {
    toolOptions = { noTools: "builtin" };
  } else if (effectiveRole === "captain") {
    const policy = captainToolPolicy(initState.channelEnv);
    if (policy === "read-only-member") {
      toolOptions = { excludeTools: READ_ONLY_MEMBER_BLOCKED_TOOLS };
    } else if (policy === "member") {
      toolOptions = {};
    } else {
      toolOptions = { noTools: "builtin", excludeTools: CAPTAIN_BLOCKED_TOOLS };
    }
  } else if (effectiveSubRole === "worker") {
    toolOptions = {
      tools: SUBAGENT_WORKER_TOOLS,
      excludeTools: SUBAGENT_WORKER_BLOCKED_TOOLS,
    };
  } else {
    toolOptions = {
      tools: SUBAGENT_READONLY_TOOLS,
      excludeTools: SUBAGENT_READER_BLOCKED_TOOLS,
    };
  }

  const { session } = await sdk.createAgentSession({
    cwd,
    agentDir: initState.agentDir,
    modelRuntime,
    model,
    thinkingLevel,
    ...toolOptions,
    resourceLoader: loader,
    sessionManager,
    settingsManager,
    sessionStartEvent: {
      type: "session_start",
      reason: resumeFrom ? "resume" : "startup",
      ...(resumeFrom ? { previousSessionFile: resumeFrom } : {}),
    },
  });

  if (model && session.model && (model.id !== session.model.id ||
      (model.provider && session.model.provider && model.provider !== session.model.provider))) {
    await session.dispose?.();
    throw new Error("pi_model_mismatch");
  }

  if (thinkingLevel != null && session.thinkingLevel != null &&
      thinkingLevel !== session.thinkingLevel) {
    const mismatch = new Error("host_effort_mismatch");
    mismatch.report = { sent_effort: thinkingLevel, effort: session.thinkingLevel };
    await session.dispose?.();
    throw mismatch;
  }

  const entry = {
    interactive: interactive === true && effectiveRole === "captain" &&
      ["personal", "personal_secretary", "personal_dispatch"].includes(initState.channelEnv.MPA_PROJECT_ROLE),
    calls: new Set(),
    ui: new Map(),
    sessionId,
    thinkingLevel,
    role: effectiveRole,
    subagentRole: effectiveSubRole,
    modelSpec: resolvedModelSpec ?? null,
    systemPrompt: systemPrompt ?? "",
    workingDir: cwd,
    session,
    sessionManager,
    turnBuffer: "",
    turnActive: false,
    lastHeartbeatMs: 0,
    lastModelActivityMs: -Infinity,
    unsubscribe: null,
  };

  const emitHeartbeat = (force = false) => {
    const now = Date.now();
    if (force || now - entry.lastHeartbeatMs >= 250) {
      entry.lastHeartbeatMs = now;
      writeJsonLine({
        type: "event",
        event: "heartbeat",
        session_id: sessionId,
        timestamp_ms: now,
      });
    }
  };

  entry.unsubscribe = session.subscribe((ev) => {
    if (!ev || typeof ev !== "object") return;
    if (ev.type === "agent_start" || ev.type === "turn_start" || ev.type === "turn_end") {
      emitHeartbeat(true);
      return;
    }
    if (ev.type === "message_update") {
      emitHeartbeat(false);
      const ame = ev.assistantMessageEvent;
      // Report only that this live turn received a model delta. Keep reasoning
      // and partial tool arguments out of the bridge, logs and turn buffer.
      if (entry.turnActive && sessions.get(sessionId) === entry &&
          ev.message?.role === "assistant" &&
          (ame?.type === "text_delta" || ame?.type === "thinking_delta" || ame?.type === "toolcall_delta") &&
          typeof ame.delta === "string" && ame.delta.length > 0) {
        const now = performance.now();
        if (now - entry.lastModelActivityMs >= 1000) {
          entry.lastModelActivityMs = now;
          writeJsonLine({ type: "event", event: "model_activity", session_id: sessionId });
        }
      }
      if (ame?.type === "text_delta" && typeof ame.delta === "string" && ame.delta.length > 0) {
        entry.turnBuffer += ame.delta;
        writeJsonLine({
          type: "event",
          event: "delta",
          session_id: sessionId,
          text: ame.delta,
        });
      }
      return;
    }
    if (ev.type === "tool_execution_start") {
      if (ev.toolCallId) entry.calls.add(ev.toolCallId);
      emitHeartbeat(true);
      writeJsonLine({
        type: "event",
        event: "tool_call",
        session_id: sessionId,
        toolCallId: ev.toolCallId,
        tool_name: String(ev.toolName ?? ""),
      });
      return;
    }
    if (ev.type === "tool_execution_update" || ev.type === "tool_execution_end") {
      emitHeartbeat(true);
      if (ev.type === "tool_execution_end") {
        entry.calls.delete(ev.toolCallId);
        const content = ev.result?.content;
        const text = Array.isArray(content)
          ? content.find((part) => part?.type === "text")?.text
          : undefined;
        writeJsonLine({
          type: "event",
          event: "tool_result",
          session_id: sessionId,
          toolCallId: ev.toolCallId,
          tool_name: String(ev.toolName ?? ""),
          isError: ev.isError === true,
          result: typeof text === "string" ? text.slice(0, 384) : "",
        });
      }
      return;
    }
    if (ev.type === "agent_settled") {
      if (!entry.turnActive) return;
      entry.turnActive = false;
      closeUi(entry);
      const summary = extractLastAssistantSummary(session, entry.turnBuffer);
      entry.turnBuffer = "";
      const extId =
        session.sessionFile || sessionManager.getSessionFile?.() || session.sessionId || null;
      saveSessionMeta({
        session_id: sessionId,
        role: effectiveRole,
        subagent_role: effectiveSubRole,
        model: resolvedModelSpec ?? null,
        effort: effort ?? null,
        system_prompt: systemPrompt ?? "",
        working_dir: cwd,
        external_session_id: extId,
      });

      if (ev.aborted || summary.stopReason === "aborted") {
        writeJsonLine({
          type: "event",
          event: "failed",
          session_id: sessionId,
          error: summary.errorMessage || "session turn aborted",
          recoverable: false,
        });
      } else if (summary.stopReason === "error") {
        writeJsonLine({
          type: "event",
          event: "failed",
          session_id: sessionId,
          error: summary.errorMessage || "assistant turn error",
          recoverable: true,
        });
      } else {
        writeJsonLine({
          type: "event",
          event: "completed",
          session_id: sessionId,
          output: summary.text,
          external_session_id: extId,
        });
      }
    }
  });

  await session.bindExtensions({
    mode: "rpc",
    uiContext: buildUiContext(entry),
    commandContextActions: {
      waitForIdle: () => session.waitForIdle(),
      newSession: async () => ({ cancelled: true }),
      fork: async () => ({ cancelled: true }),
      navigateTree: async () => ({ cancelled: true }),
      switchSession: async () => ({ cancelled: true }),
      reload: async () => {
        await session.reload();
      },
    },
    onError: (err) => {
      process.stderr.write(
        `[pi-host][${sessionId}] extension error (${err?.extensionPath ?? "unknown"}): ${err?.error ?? err}\n`,
      );
    },
  });

  const extId =
    session.sessionFile || sessionManager.getSessionFile?.() || session.sessionId || null;
  saveSessionMeta({
    session_id: sessionId,
    role: effectiveRole,
    subagent_role: effectiveSubRole,
    model: resolvedModelSpec ?? null,
    effort: effort ?? null,
    system_prompt: systemPrompt ?? "",
    working_dir: cwd,
    external_session_id: extId,
  });

  sessions.set(sessionId, entry);
  return { entry, externalSessionId: extId };
}

function modelReport(entry) {
  const model = entry.session.model;
  return {
    model: model?.id ?? null,
    provider: model?.provider ?? null,
    model_version: model?.version ?? null,
    sent_effort: entry.thinkingLevel ?? null,
    effort: entry.session.thinkingLevel ?? null,
  };
}

function dispatchPromptAsync(entry, promptText) {
  if (!promptText || !String(promptText).trim()) {
    return;
  }
  entry.turnBuffer = "";
  entry.lastModelActivityMs = -Infinity;
  entry.turnActive = true;
  const opts = {
    expandPromptTemplates: false,
    source: "rpc",
    ...(entry.session.isStreaming ? { streamingBehavior: "followUp" } : {}),
  };
  Promise.resolve()
    .then(() => entry.session.prompt(String(promptText), opts))
    .catch((err) => {
      if (!entry.turnActive) return;
      entry.turnActive = false;
      closeUi(entry);
      writeJsonLine({
        type: "event",
        event: "failed",
        session_id: entry.sessionId,
        error: err instanceof Error ? err.message : String(err),
        recoverable: true,
      });
    });
}

async function handleInit(msg) {
  const role = String(msg.role ?? "").trim().toLowerCase();
  if (role !== "captain" && role !== "subagent") {
    throw new Error(`invalid role '${role}'`);
  }
  const agentDir = path.resolve(String(msg.agent_dir ?? ""));
  const sessionDir = msg.session_dir
    ? path.resolve(String(msg.session_dir))
    : path.join(path.dirname(agentDir), "sessions");
  ensureDir0700(agentDir);
  ensureDir0700(sessionDir);
  ensureDir0700(path.join(agentDir, "session-meta"));

  process.env.PI_CODING_AGENT_DIR = agentDir;

  let verifiedCaptain = false;
  if (role === "captain") {
    const nonce = String(msg.session_nonce ?? process.env.MPA_SESSION_NONCE ?? "").trim();
    delete process.env.MPA_SESSION_NONCE;
    await verifySessionNonce({
      nonce,
      agentId: msg.agent_id,
      projectName: msg.project,
      role: "captain",
      harness: "pi",
      adminSocket: msg.admin_socket ?? process.env.MPA_ADMIN_SOCKET,
      daemonApiBase: msg.daemon_api_base ?? process.env.MPA_DAEMON_API_BASE,
      adminToken: msg.admin_token ?? process.env.MPA_ADMIN_TOKEN,
      stateDir: msg.state_dir ?? process.env.AGENT_CHANNEL_STATE_DIR,
    });
    delete process.env.MPA_ADMIN_TOKEN;
    verifiedCaptain = true;
  } else {
    for (const stripped of SUBAGENT_STRIPPED_ENV_VARS) {
      delete process.env[stripped];
    }
  }

  modelRuntime = await localModelRuntime(agentDir);

  initState = {
    role,
    agentId: String(msg.agent_id ?? ""),
    project: String(msg.project ?? ""),
    workingDir: path.resolve(String(msg.working_dir ?? process.cwd())),
    agentDir,
    sessionDir,
    model: msg.model ?? null,
    subModel: msg.sub_model ?? null,
    mcpBin: msg.mcp_bin ?? process.env.AGENT_CHANNEL_BIN ?? "agent-channel",
    stateDir: msg.state_dir ?? null,
    execSocket: msg.exec_socket ?? null,
    channelEnv: role === "captain" && msg.channel_env ? { ...msg.channel_env } : {},
    verifiedCaptain,
  };

  return { pid: process.pid, sdk_version: sdk.VERSION ?? null };
}

async function shutdownHost(exitCode = 0) {
  if (shuttingDown) return;
  shuttingDown = true;

  for (const [, entry] of sessions.entries()) {
    try {
      entry.turnActive = false;
      closeUi(entry);
      await entry.session.abort();
    } catch {
      // Ignore abort error.
    }
    try {
      if (entry.session.extensionRunner?.hasHandlers?.("session_shutdown")) {
        await entry.session.extensionRunner.emit({
          type: "session_shutdown",
          reason: "quit",
        });
      }
    } catch {
      // Ignore shutdown hook error.
    }
    try {
      entry.unsubscribe?.();
      entry.session.dispose();
    } catch {
      // Ignore dispose error.
    }
  }
  sessions.clear();

  for (const transport of [...activeTransports]) {
    const pid = transport.pid;
    try {
      await transport.close();
    } catch {
      // Ignore close error.
    }
    if (typeof pid === "number" && pid > 1) {
      try {
        process.kill(-pid, "SIGTERM");
      } catch {
        // Ignore if already exited.
      }
    }
  }
  activeTransports.clear();

  try {
    if (modelRuntime?.settleCredentialWrites) {
      await modelRuntime.settleCredentialWrites();
    }
  } catch {
    // Ignore credential settle errors.
  }

  await flushStdout();
  process.exit(exitCode);
}

async function handleMessage(msg) {
  const id = msg?.id;
  const cmd = msg?.type ?? msg?.op;
  const replyOk = (extra = {}) => {
    if (id !== undefined) {
      writeJsonLine({ type: "response", id, command: cmd, ok: true, ...extra });
    }
  };
  const replyErr = (error) => {
    if (id !== undefined) {
      writeJsonLine({
        type: "response",
        id,
        command: cmd,
        ok: false,
        error: error instanceof Error ? error.message : String(error),
        ...(error?.message === "host_effort_mismatch" ? {
          sent_effort: error.report?.sent_effort,
          effort: error.report?.effort,
        } : {}),
      });
    }
  };

  try {
    if (cmd === "init") {
      const info = await handleInit(msg);
      replyOk(info);
      return;
    }
    if (cmd === "ui_reply") {
      const entry = sessions.get(msg.session_id);
      entry?.ui.get(msg.request_id)?.finish(msg.answer);
      return;
    }
    if (cmd === "start_session") {
      const sessionId = String(msg.session_id ?? "");
      if (!sessionId) throw new Error("missing session_id");
      const { entry, externalSessionId } = await createAndBindSession({
        sessionId,
        interactive: msg.interactive,
        role: msg.role,
        subagentRole: msg.subagent_role,
        modelSpec: msg.model,
        effort: msg.effort,
        systemPrompt: msg.system_prompt,
        workingDir: msg.working_dir,
        resumeFrom: msg.resume_from,
      });
      replyOk({
        session_id: sessionId,
        external_session_id: externalSessionId,
        ...modelReport(entry),
      });
      dispatchPromptAsync(entry, msg.initial_prompt);
      return;
    }
    if (cmd === "resume_session") {
      const sessionId = String(msg.session_id ?? "");
      if (!sessionId) throw new Error("missing session_id");
      const existing = sessions.get(sessionId);
      const meta = loadSessionMeta(sessionId);
      const resumeTarget =
        msg.external_id ??
        existing?.session?.sessionFile ??
        existing?.sessionManager?.getSessionFile?.() ??
        meta?.external_session_id ??
        null;

      const effort = Object.hasOwn(msg, "effort") ? msg.effort : meta?.effort;
      if (existing && !msg.force_reopen) {
        if (effort != null && (existing.thinkingLevel !== effort ||
            (existing.session.thinkingLevel != null && existing.session.thinkingLevel !== effort))) {
          const mismatch = new Error("host_effort_mismatch");
          mismatch.report = {
            sent_effort: existing.thinkingLevel,
            effort: existing.session.thinkingLevel,
          };
          throw mismatch;
        }
        const extId =
          existing.session.sessionFile ||
          existing.sessionManager.getSessionFile?.() ||
          existing.session.sessionId ||
          resumeTarget;
        replyOk({ session_id: sessionId, external_session_id: extId, ...modelReport(existing) });
        dispatchPromptAsync(existing, msg.prompt);
        return;
      }

      const { entry, externalSessionId } = await createAndBindSession({
        sessionId,
        role: msg.role ?? meta?.role ?? initState?.role,
        subagentRole: msg.subagent_role ?? meta?.subagent_role ?? null,
        modelSpec: msg.model ?? meta?.model ?? null,
        effort,
        systemPrompt: msg.system_prompt ?? meta?.system_prompt ?? "",
        workingDir: msg.working_dir ?? meta?.working_dir ?? initState?.workingDir,
        resumeFrom: resumeTarget,
      });
      replyOk({ session_id: sessionId, external_session_id: externalSessionId, ...modelReport(entry) });
      dispatchPromptAsync(entry, msg.prompt);
      return;
    }
    if (cmd === "send_prompt") {
      const sessionId = String(msg.session_id ?? "");
      const entry = sessions.get(sessionId);
      if (!entry) {
        throw new Error(`session not found: ${sessionId}`);
      }
      replyOk({ session_id: sessionId });
      dispatchPromptAsync(entry, msg.prompt);
      return;
    }
    if (cmd === "cancel_session") {
      const sessionId = String(msg.session_id ?? "");
      const entry = sessions.get(sessionId);
      if (entry) {
        entry.turnActive = false;
        closeUi(entry);
        await entry.session.abort();
      }
      replyOk({ session_id: sessionId });
      return;
    }
    if (cmd === "shutdown") {
      replyOk();
      await shutdownHost(0);
      return;
    }
    throw new Error(`unknown command '${cmd}'`);
  } catch (err) {
    replyErr(err);
    if (cmd === "init" && String(err?.message ?? err).includes("invalid_session_nonce")) {
      await flushStdout();
      process.exit(13);
    }
  }
}

process.on("SIGTERM", () => {
  void shutdownHost(0);
});
process.on("SIGINT", () => {
  void shutdownHost(0);
});

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
let opChain = Promise.resolve();

rl.on("line", (line) => {
  if (!line.trim()) return;
  let parsed;
  try {
    parsed = JSON.parse(line);
  } catch (err) {
    writeJsonLine({
      type: "error",
      error: `invalid_json: ${err instanceof Error ? err.message : String(err)}`,
    });
    return;
  }
  opChain = opChain.then(() => handleMessage(parsed));
});

rl.on("close", () => {
  opChain = opChain.then(() => shutdownHost(0));
});

writeJsonLine({ type: "ready", pid: process.pid });
