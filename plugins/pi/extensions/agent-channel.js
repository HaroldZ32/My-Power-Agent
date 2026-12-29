import { spawn } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import http from "node:http";
import path from "node:path";
import { createInterface } from "node:readline";

export const SERVER_NAME = "agent_channel";
export const EXEC_SERVER_NAME = "agent_channel_exec";
export const DEFAULT_BIN = "agent-channel";
export const DEFAULT_TIMEOUT_SECONDS = 75;
export const DEFAULT_TOOL_PREFIX = "mcp__agent_channel__";
export const MCP_PROTOCOL_VERSION = "2025-11-25";

export const SUBAGENT_STRIPPED_ENV_VARS = [
  "AGENT_CHANNEL_ID",
  "AGENT_CHANNEL_TOKEN",
  "AGENT_CHANNEL_CREDENTIALS_FILE",
  "AGENT_CHANNEL_STATE_DIR",
  "MPA_SESSION_NONCE",
  "CHANNEL_ID",
  "CHANNEL_TOKEN",
  "CHANNEL_STATE_DIR",
];

export const CAPTAIN_BLOCKED_TOOLS = [
  "read",
  "write",
  "edit",
  "bash",
  "powershell",
  "grep",
  "find",
  "ls",
  "codemode",
  "tool_search",
  "list_mcp_resources",
  "list_mcp_resource_templates",
  "read_mcp_resource",
  "mcp__agent_channel_exec__*",
  "mcp__agent-channel-exec__*",
];

export const READ_ONLY_MEMBER_BLOCKED_TOOLS = [
  "write",
  "edit",
  "bash",
  "powershell",
  "codemode",
  "mcp__agent_channel_exec__*",
  "mcp__agent-channel-exec__*",
];

// Work members run in a captain process. Keep the same policy when the
// SDK starts or resumes a session and when the CLI loads the extension.
export function captainToolPolicy(channelEnv) {
  if (channelEnv?.MPA_PROJECT_ROLE !== "member") return "captain";
  return channelEnv.MPA_SOURCE_READ_ONLY === "1" ? "read-only-member" : "member";
}

export const SUBAGENT_READONLY_TOOLS = [
  "read",
  "grep",
  "find",
  "ls",
  "mcp__agent_channel_exec__bash_status",
  "mcp__agent_channel_exec__bash_output",
];

export const SUBAGENT_READER_BLOCKED_TOOLS = [
  "write",
  "edit",
  "bash",
  "powershell",
  "codemode",
  "tool_search",
  "list_mcp_resources",
  "list_mcp_resource_templates",
  "read_mcp_resource",
  "mcp__agent_channel__*",
  "mcp__agent-channel__*",
  "mcp__mpa_subagent__*",
  "mcp__agent_channel_exec__bash_start",
  "mcp__agent_channel_exec__bash_kill",
  "mcp__agent-channel-exec__bash_start",
  "mcp__agent-channel-exec__bash_kill",
  "*__bash_start",
  "*__bash_kill",
];

export const SUBAGENT_WORKER_TOOLS = [
  "read",
  "edit",
  "write",
  "grep",
  "find",
  "ls",
  "mcp__agent_channel_exec__*",
];

export const SUBAGENT_WORKER_BLOCKED_TOOLS = [
  "bash",
  "powershell",
  "codemode",
  "tool_search",
  "list_mcp_resources",
  "list_mcp_resource_templates",
  "read_mcp_resource",
  "mcp__agent_channel__*",
  "mcp__agent-channel__*",
  "mcp__mpa_subagent__*",
];

function readPackageVersion() {
  try {
    const raw = readFileSync(new URL("../package.json", import.meta.url), "utf8");
    const parsed = JSON.parse(raw);
    if (typeof parsed?.version === "string" && parsed.version.length > 0) {
      return parsed.version;
    }
  } catch {
    // Fall back to default version when bundled without package.json.
  }
  return "0.7.1";
}

export const EXTENSION_VERSION = readPackageVersion();

const FORWARDED_ENV_KEYS = [
  "MPA_PROJECT_ROLE",
  "MPA_MANAGED_SUBAGENTS",
  "AGENT_CHANNEL_STATE_DIR",
  "AGENT_CHANNEL_CREDENTIALS_FILE",
  "AGENT_CHANNEL_ID",
  "AGENT_CHANNEL_TOKEN",
];

const EXEC_FORWARDED_ENV_KEYS = [
  "MPA_EXEC_SOCKET",
  "MPA_EXEC_OWNER_AGENT_ID",
  "MPA_EXEC_PROJECT_NAME",
  "MPA_EXEC_SUBAGENT_ID",
  "MPA_EXEC_DEFAULT_CWD",
];

const VALID_EXPOSURES = new Set(["direct", "codemode", "deferred", "hidden"]);
const SERVER_DESCRIPTION =
  "Local multi-agent channel, synchronized meetings, MemOS persistent memory, skills, and shared knowledge base.";
const EXEC_SERVER_DESCRIPTION =
  "Credential-free managed asynchronous bash execution (bash_start, bash_status, bash_output, bash_kill).";

const NATIVE_SHELL_TOOLS = new Set([
  "bash",
  "sh",
  "shell",
  "run_command",
  "exec_command",
  "pwsh",
  "powershell",
  "tool-bash",
  "tool-pwsh",
  "tool-jobs",
  "command_status",
  "send_command_input",
  "read_terminal",
  "codemode",
  "tool_search",
]);

const EXEC_MCP_TOOLS = new Set([
  "bash_start",
  "bash_status",
  "bash_output",
  "bash_kill",
]);

const FILE_WRITE_TOOLS = new Set([
  "write",
  "write_file",
  "write_to_file",
  "edit",
  "edit_file",
  "replace_file_content",
  "multi_replace_file_content",
  "multi_edit",
  "apply_patch",
  "delete",
  "delete_file",
  "remove_file",
]);

const FILE_READ_TOOLS = new Set([
  "read",
  "read_file",
  "view_file",
  "view_file_outline",
  "view_code_item",
  "glob",
  "grep",
  "grep_search",
  "find",
  "find_by_name",
  "list_dir",
  "ls",
  "cat",
  "rg",
  "tool-fs",
  "tool-fs-search",
]);

const CHANNEL_MCP_TOOLS = new Set([
  "whoami",
  "contacts",
  "direct",
  "chat_lookup",
  "chat_question",
  "chat_assignment",
  "chat_person",
  "chat_briefing",
  "chat_governance",
  "chat_group",
  "chat_model_config",
  "chat_import",
  "chat_project",
  "chat_goal",
  "chat_order",
  "chat_inquiry",
  "chat_message",
  "chat_meeting",
  "chat_coordination",
  "chat_delivery",
  "manager_submit",
  "project_lookup",
  "project_propose",
  "requirement_meeting_get",
  "requirement_meeting_submit",
  "chat_staffing",
  "chat_follow",
  "secretary_context",
  "secretary_team",
  "secretary_step",
  "send",
  "receive",
  "inbox",
  "ack",
  "meeting_create",
  "meeting_ready",
  "meeting_summary",
  "meeting_status",
  "meeting_summaries",
  "memory_add",
  "memory_add_messages",
  "memory_search",
  "memory_list",
  "memory_get",
  "memory_feedback",
  "memory_delete",
  "memory_consolidate",
  "task_list",
  "task_summarize",
  "skill_crystallize",
  "skill_list",
  "skill_get",
  "skill_delete",
  "kb_upsert",
  "kb_search",
  "kb_list",
  "kb_get",
  "kb_delete",
  "project_kb_search",
  "project_kb_get",
  "project_kb_history",
  "project_context",
  "project_question",
  "project_work",
  "project_candidate",
  "project_snapshot",
  "project_info",
  "project_peers",
  "project_plan",
  "project_assign",
  "ask_human",
  "question_status",
  "mpa_git_status",
  "mpa_git_sync",
  "mpa_git_request_merge",
  "subagent_spawn",
  "subagent_status",
  "subagent_output",
  "subagent_cancel",
  "repo_git_status",
  "repo_git_log",
  "repo_tree",
]);

const REPO_META_TOOLS = new Set([
  "repo_git_status",
  "repo_git_log",
  "repo_tree",
]);

const MCP_META_TOOLS = new Set([
  "list_mcp_resources",
  "list_mcp_resource_templates",
  "read_mcp_resource",
]);

export function normalizePiToolName(raw) {
  const trimmed = String(raw ?? "").trim().toLowerCase();
  const prefixes = [
    "mcp__agent_channel_exec__",
    "mcp__agent-channel-exec__",
    "mcp__agent_channel__",
    "mcp__agent-channel__",
    "mcp__mpa_subagent__",
    "mcp__mpa-subagent__",
    "agent_channel_exec:",
    "agent-channel-exec:",
    "agent_channel:",
    "agent-channel:",
  ];
  for (const prefix of prefixes) {
    if (trimmed.startsWith(prefix)) {
      return trimmed.slice(prefix.length);
    }
  }
  return trimmed;
}

export function normalizeSubagentRole(raw) {
  const norm = String(raw ?? "").trim().toLowerCase();
  if (norm === "worker") return "worker";
  if (norm === "reviewer") return "reviewer";
  return "reader";
}

export function evaluatePiToolPolicy(role, subagentRole, toolName) {
  const rawLower = String(toolName ?? "").trim().toLowerCase();
  const tool = normalizePiToolName(rawLower);
  const isNativeShell = NATIVE_SHELL_TOOLS.has(tool);
  const isExecMcp = EXEC_MCP_TOOLS.has(tool);
  const isFileWrite = FILE_WRITE_TOOLS.has(tool);
  const isFileRead = FILE_READ_TOOLS.has(tool);
  const isChannelMcp = CHANNEL_MCP_TOOLS.has(tool);

  if (role === "captain" || role === "read-only-member") {
    if (role === "read-only-member" && FILE_READ_TOOLS.has(rawLower)) {
      return { allow: true };
    }
    if (isNativeShell || isExecMcp || MCP_META_TOOLS.has(tool)) {
      return {
        allow: false,
        reason: `${role} role forbids shell/exec tool '${toolName}'`,
      };
    }
    if (isFileRead || isFileWrite) {
      return {
        allow: false,
        reason: `${role} role forbids native file tool '${toolName}'`,
      };
    }
    if (
      isChannelMcp ||
      rawLower.startsWith("mcp__agent_channel__") ||
      rawLower.startsWith("mcp__agent-channel__") ||
      rawLower.startsWith("mcp__mpa_subagent__") ||
      rawLower.startsWith("mcp__mpa-subagent__")
    ) {
      return { allow: true };
    }
    return {
      allow: false,
      reason: `${role} role does not permit tool '${toolName}'`,
    };
  }

  // Subagent policy (fail-closed default to reader if role unset/unknown).
  if (isChannelMcp && !REPO_META_TOOLS.has(tool)) {
    return {
      allow: false,
      reason: `subagent role forbids channel/captain tool '${toolName}'`,
    };
  }
  if (
    rawLower.startsWith("mcp__agent_channel__") ||
    rawLower.startsWith("mcp__agent-channel__") ||
    rawLower.startsWith("mcp__mpa_subagent__") ||
    rawLower.startsWith("mcp__mpa-subagent__")
  ) {
    if (!REPO_META_TOOLS.has(tool)) {
      return {
        allow: false,
        reason: `subagent role forbids channel/captain tool '${toolName}'`,
      };
    }
  }
  if (isNativeShell || MCP_META_TOOLS.has(tool)) {
    return {
      allow: false,
      reason: `subagent role forbids synchronous shell/meta tool '${toolName}'; use mpa-exec bash_start`,
    };
  }

  const effectiveRole = normalizeSubagentRole(subagentRole);
  if (effectiveRole === "reader" || effectiveRole === "reviewer") {
    if (isFileWrite || tool === "bash_start" || tool === "bash_kill") {
      return {
        allow: false,
        reason: `subagent role '${effectiveRole}' forbids mutating tool '${toolName}'; bash_start/bash_kill/writes are disabled — do NOT retry; finish with read-only tools or report that a worker subagent is required`,
      };
    }
    if (
      isFileRead ||
      tool === "bash_status" ||
      tool === "bash_output" ||
      REPO_META_TOOLS.has(tool)
    ) {
      return { allow: true };
    }
    return {
      allow: false,
      reason: `subagent role '${effectiveRole}' permits read-only tools only (denied '${toolName}')`,
    };
  }

  // Worker subagent
  if (isFileRead || isFileWrite || isExecMcp || REPO_META_TOOLS.has(tool)) {
    return { allow: true };
  }
  return {
    allow: false,
    reason: `worker subagent denied unknown tool '${toolName}'`,
  };
}

export function resolveAgentChannelBin(env = process.env) {
  const configured = env?.AGENT_CHANNEL_BIN;
  if (typeof configured === "string" && configured.trim().length > 0) {
    return configured.trim();
  }
  return DEFAULT_BIN;
}

export function buildChannelEnv(env = process.env) {
  const forwarded = {};
  for (const key of FORWARDED_ENV_KEYS) {
    const value = env?.[key];
    if (typeof value === "string" && value.length > 0) {
      forwarded[key] = value;
    }
  }
  return forwarded;
}

export function buildServerConfig(env = process.env, overrides = {}) {
  const config = {
    command: overrides.command ?? resolveAgentChannelBin(env),
    args: ["mcp"],
    timeout: DEFAULT_TIMEOUT_SECONDS,
    description: SERVER_DESCRIPTION,
  };
  const channelEnv =
    overrides.channelEnv && typeof overrides.channelEnv === "object"
      ? { ...overrides.channelEnv }
      : buildChannelEnv(env);
  if (Object.keys(channelEnv).length > 0) {
    config.env = channelEnv;
  }
  const exposure = overrides.exposure ?? env?.AGENT_CHANNEL_PI_EXPOSURE;
  if (typeof exposure === "string" && VALID_EXPOSURES.has(exposure.trim())) {
    config.exposure = exposure.trim();
  }
  return config;
}

export function buildExecServerConfig(env = process.env, overrides = {}) {
  const execEnv = {};
  for (const key of EXEC_FORWARDED_ENV_KEYS) {
    const val = overrides[key] ?? env?.[key];
    if (typeof val === "string" && val.length > 0) {
      execEnv[key] = val;
    }
  }
  if (typeof overrides.execSocket === "string" && overrides.execSocket.length > 0) {
    execEnv.MPA_EXEC_SOCKET = overrides.execSocket;
  }
  if (typeof overrides.ownerAgentId === "string" && overrides.ownerAgentId.length > 0) {
    execEnv.MPA_EXEC_OWNER_AGENT_ID = overrides.ownerAgentId;
  }
  if (typeof overrides.projectName === "string" && overrides.projectName.length > 0) {
    execEnv.MPA_EXEC_PROJECT_NAME = overrides.projectName;
  }
  if (typeof overrides.subagentId === "string" && overrides.subagentId.length > 0) {
    execEnv.MPA_EXEC_SUBAGENT_ID = overrides.subagentId;
  }
  if (typeof overrides.defaultCwd === "string" && overrides.defaultCwd.length > 0) {
    execEnv.MPA_EXEC_DEFAULT_CWD = overrides.defaultCwd;
  }
  for (const stripped of SUBAGENT_STRIPPED_ENV_VARS) {
    delete execEnv[stripped];
  }

  const stateDir =
    typeof overrides.stateDir === "string" && overrides.stateDir.trim().length > 0
      ? overrides.stateDir.trim()
      : typeof env?.MPA_STATE_DIR === "string" && env.MPA_STATE_DIR.trim().length > 0
        ? env.MPA_STATE_DIR.trim()
        : null;

  const args = stateDir ? ["--state-dir", stateDir, "exec-mcp"] : ["exec-mcp"];
  return {
    command: overrides.command ?? resolveAgentChannelBin(env),
    args,
    timeout: DEFAULT_TIMEOUT_SECONDS,
    description: EXEC_SERVER_DESCRIPTION,
    exposure: "direct",
    env: execEnv,
  };
}

function postJsonOverUnixSocket(socketPath, reqPath, payload, headers = {}, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    const body = JSON.stringify(payload);
    const req = http.request(
      {
        socketPath,
        path: reqPath,
        method: "POST",
        headers: {
          "content-type": "application/json",
          "content-length": Buffer.byteLength(body),
          ...headers,
        },
      },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const raw = Buffer.concat(chunks).toString("utf8");
          resolve({ status: res.statusCode ?? 0, body: raw });
        });
      },
    );
    req.setTimeout(timeoutMs, () => {
      req.destroy(new Error(`nonce verification timed out after ${timeoutMs}ms`));
    });
    req.on("error", reject);
    req.write(body);
    req.end();
  });
}

export async function verifySessionNonce(options = {}) {
  const env = options.env ?? process.env;
  const nonce = String(options.nonce ?? env?.MPA_SESSION_NONCE ?? "").trim();
  if (!nonce) {
    throw new Error("invalid_session_nonce: missing MPA_SESSION_NONCE");
  }

  const expectedRole = options.role ?? "captain";
  const agentId = options.agentId ?? env?.AGENT_CHANNEL_ID ?? undefined;
  const projectName = options.projectName ?? env?.MPA_PROJECT_NAME ?? undefined;
  const harness = options.harness ?? "pi";
  const stateDir = options.stateDir ?? env?.MPA_STATE_DIR ?? env?.AGENT_CHANNEL_STATE_DIR ?? "";
  const explicitAdminSocket = String(options.adminSocket ?? env?.MPA_ADMIN_SOCKET ?? "").trim();
  const fallbackAdminSocket =
    !explicitAdminSocket && stateDir ? path.join(stateDir, "admin.sock") : "";
  const socketPath = explicitAdminSocket || (fallbackAdminSocket && existsSync(fallbackAdminSocket) ? fallbackAdminSocket : "");
  const daemonApiBase = String(options.daemonApiBase ?? env?.MPA_DAEMON_API_BASE ?? "").trim();
  const adminToken = String(options.adminToken ?? env?.MPA_ADMIN_TOKEN ?? "").trim();

  const payload = {
    nonce,
    role: expectedRole,
    harness,
    ...(agentId ? { agent_id: String(agentId) } : {}),
    ...(projectName ? { project_name: String(projectName) } : {}),
  };

  let status = 0;
  let rawBody = "";

  if (socketPath) {
    if (!existsSync(socketPath)) {
      throw new Error(`invalid_session_nonce: admin socket not found at ${socketPath}`);
    }
    const headers = adminToken ? { authorization: `Bearer ${adminToken}` } : {};
    const res = await postJsonOverUnixSocket(
      socketPath,
      "/api/v1/orchestrator/sessions/verify",
      payload,
      headers,
    );
    status = res.status;
    rawBody = res.body;
  } else if (daemonApiBase) {
    const url = `${daemonApiBase.replace(/\/+$/, "")}/api/v1/orchestrator/sessions/verify`;
    const headers = {
      "content-type": "application/json",
      ...(adminToken ? { authorization: `Bearer ${adminToken}` } : {}),
    };
    const res = await fetch(url, {
      method: "POST",
      headers,
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(5000),
    });
    status = res.status;
    rawBody = await res.text();
  } else {
    throw new Error(
      "invalid_session_nonce: neither MPA_ADMIN_SOCKET, MPA_DAEMON_API_BASE, nor existing state_dir/admin.sock is available",
    );
  }

  let parsed;
  try {
    parsed = JSON.parse(rawBody);
  } catch {
    throw new Error(`invalid_session_nonce: non-JSON verify response (status=${status})`);
  }

  if (status !== 200 || parsed?.ok !== true || parsed?.valid !== true) {
    const detail = parsed?.error ?? `status=${status}`;
    throw new Error(`invalid_session_nonce: ${detail}`);
  }
  if (expectedRole && parsed?.role && parsed.role !== expectedRole) {
    throw new Error(
      `invalid_session_nonce: role mismatch (expected ${expectedRole}, got ${parsed.role})`,
    );
  }

  return parsed;
}

const verificationCache = new Map();

async function verifyCaptainNonceOnceCached(options) {
  const env = options.env ?? process.env;
  const nonce = String(options.nonce ?? env?.MPA_SESSION_NONCE ?? "").trim();
  const key = [
    nonce,
    options.adminSocket ?? env?.MPA_ADMIN_SOCKET ?? "",
    options.daemonApiBase ?? env?.MPA_DAEMON_API_BASE ?? "",
    options.stateDir ?? env?.MPA_STATE_DIR ?? env?.AGENT_CHANNEL_STATE_DIR ?? "",
  ].join("\0");
  if (!nonce) {
    throw new Error("invalid_session_nonce: missing MPA_SESSION_NONCE");
  }
  let promise = verificationCache.get(key);
  if (!promise) {
    promise = verifySessionNonce(options).catch((err) => {
      verificationCache.delete(key);
      throw err;
    });
    verificationCache.set(key, promise);
  }
  return promise;
}

export class AgentChannelMcpClient {
  constructor(options = {}) {
    this.env = options.env ?? process.env;
    this.command = options.command ?? resolveAgentChannelBin(this.env);
    this.args = options.args ?? ["mcp"];
    this.timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_SECONDS * 1000;
    this.stripChannelEnv = Boolean(options.stripChannelEnv);
    this.child = null;
    this.rl = null;
    this.readyPromise = null;
    this.nextId = 1;
    this.pending = new Map();
    this.stderrChunks = [];
    this.stderrBytes = 0;
    this.closed = false;
    this.onProcessExit = () => {
      this.terminateChild();
    };
    process.once("exit", this.onProcessExit);
  }

  updateRefState() {
    if (!this.child) {
      return;
    }
    if (this.pending.size > 0) {
      this.child.ref?.();
      this.child.stdout?.ref?.();
      this.child.stderr?.ref?.();
      this.child.stdin?.ref?.();
    } else {
      this.child.unref?.();
      this.child.stdout?.unref?.();
      this.child.stderr?.unref?.();
      this.child.stdin?.unref?.();
    }
  }

  recordStderr(chunk) {
    const text = chunk.toString("utf8");
    this.stderrChunks.push(text);
    this.stderrBytes += text.length;
    while (this.stderrBytes > 4096 && this.stderrChunks.length > 1) {
      const dropped = this.stderrChunks.shift();
      this.stderrBytes -= dropped.length;
    }
  }

  formatStderr() {
    const detail = this.stderrChunks.join("").trim();
    return detail.length > 0 ? `: ${detail}` : "";
  }

  rejectAllPending(error) {
    for (const [id, entry] of this.pending.entries()) {
      this.pending.delete(id);
      clearTimeout(entry.timer);
      entry.cleanupAbort?.();
      entry.reject(error);
    }
    this.updateRefState();
  }

  async ensureStarted() {
    if (this.closed) {
      throw new Error("agent-channel MCP client is closed");
    }
    if (this.readyPromise) {
      return this.readyPromise;
    }
    this.readyPromise = this.startAndInitialize().catch((error) => {
      this.readyPromise = null;
      this.terminateChild();
      throw error;
    });
    return this.readyPromise;
  }

  async startAndInitialize() {
    this.stderrChunks = [];
    this.stderrBytes = 0;
    const childEnv = this.stripChannelEnv
      ? { ...this.env }
      : { ...this.env, ...buildChannelEnv(this.env) };
    if (this.stripChannelEnv) {
      for (const stripped of SUBAGENT_STRIPPED_ENV_VARS) {
        delete childEnv[stripped];
      }
    }
    const child = spawn(this.command, this.args, {
      env: childEnv,
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.child = child;

    child.stderr?.on("data", (chunk) => this.recordStderr(chunk));

    const rl = createInterface({ input: child.stdout, crlfDelay: Infinity });
    this.rl = rl;
    rl.on("line", (line) => {
      if (!line.trim()) {
        return;
      }
      let message;
      try {
        message = JSON.parse(line);
      } catch {
        return;
      }
      if (message && Object.prototype.hasOwnProperty.call(message, "id")) {
        const entry = this.pending.get(message.id);
        if (!entry) {
          return;
        }
        this.pending.delete(message.id);
        clearTimeout(entry.timer);
        entry.cleanupAbort?.();
        this.updateRefState();
        if (message.error) {
          const code = message.error.code ?? -32000;
          const msg = message.error.message ?? "MCP error";
          entry.reject(new Error(`MCP error (${code}): ${msg}`));
        } else {
          entry.resolve(message.result);
        }
      }
    });

    child.once("error", (error) => {
      const wrapped = new Error(
        `Failed to spawn "${this.command} ${this.args.join(" ")}": ${error.message}. Set AGENT_CHANNEL_BIN or add agent-channel to PATH.`,
      );
      this.readyPromise = null;
      this.child = null;
      this.rl?.close();
      this.rl = null;
      this.rejectAllPending(wrapped);
    });

    child.once("exit", (code, signal) => {
      const reason = signal ? `signal ${signal}` : `exit code ${code}`;
      const err = new Error(
        `agent-channel mcp exited (${reason})${this.formatStderr()}`,
      );
      if (this.child === child) {
        this.child = null;
        this.readyPromise = null;
        this.rl?.close();
        this.rl = null;
      }
      this.rejectAllPending(err);
    });

    await this.sendRequest(
      "initialize",
      {
        protocolVersion: MCP_PROTOCOL_VERSION,
        capabilities: {},
        clientInfo: {
          name: "my-power-agent-pi",
          version: EXTENSION_VERSION,
        },
      },
      { timeoutMs: 10_000 },
    );
    this.sendNotification("notifications/initialized");
    this.updateRefState();
  }

  sendNotification(method, params) {
    if (!this.child || !this.child.stdin || this.child.stdin.destroyed) {
      return;
    }
    const payload =
      params === undefined
        ? { jsonrpc: "2.0", method }
        : { jsonrpc: "2.0", method, params };
    this.child.stdin.write(`${JSON.stringify(payload)}\n`);
  }

  sendRequest(method, params, options = {}) {
    const child = this.child;
    if (!child || !child.stdin || child.stdin.destroyed) {
      return Promise.reject(new Error("agent-channel mcp process is not running"));
    }
    const signal = options.signal;
    if (signal?.aborted) {
      return Promise.reject(new Error("Tool call aborted"));
    }

    const id = this.nextId++;
    const timeoutMs = options.timeoutMs ?? this.timeoutMs;
    return new Promise((resolve, reject) => {
      let cleanupAbort = null;
      const timer = setTimeout(() => {
        if (this.pending.delete(id)) {
          cleanupAbort?.();
          this.updateRefState();
          reject(new Error(`agent-channel mcp timed out waiting for ${method}`));
        }
      }, timeoutMs);

      if (signal) {
        const onAbort = () => {
          if (this.pending.delete(id)) {
            clearTimeout(timer);
            this.updateRefState();
            reject(new Error("Tool call aborted"));
          }
        };
        signal.addEventListener("abort", onAbort, { once: true });
        cleanupAbort = () => signal.removeEventListener("abort", onAbort);
      }

      this.pending.set(id, { resolve, reject, timer, cleanupAbort });
      this.updateRefState();

      const payload = {
        jsonrpc: "2.0",
        id,
        method,
        params: params ?? {},
      };
      child.stdin.write(`${JSON.stringify(payload)}\n`, (writeError) => {
        if (writeError && this.pending.delete(id)) {
          clearTimeout(timer);
          cleanupAbort?.();
          this.updateRefState();
          reject(writeError);
        }
      });
    });
  }

  async listTools(signal) {
    await this.ensureStarted();
    const result = await this.sendRequest("tools/list", {}, { signal });
    return Array.isArray(result?.tools) ? result.tools : [];
  }

  async callTool(name, args, signal) {
    await this.ensureStarted();
    const normalizedArgs =
      args && typeof args === "object" && !Array.isArray(args) ? args : {};
    return this.sendRequest(
      "tools/call",
      { name, arguments: normalizedArgs },
      { signal },
    );
  }

  terminateChild() {
    const child = this.child;
    this.child = null;
    this.readyPromise = null;
    this.rl?.close();
    this.rl = null;
    if (child) {
      try {
        child.stdin?.end();
      } catch {
        // Ignore pipe shutdown errors.
      }
      if (child.exitCode === null && !child.killed) {
        try {
          child.kill("SIGTERM");
        } catch {
          // Ignore ESRCH if process already exited.
        }
      }
    }
  }

  async close() {
    if (this.closed) {
      return;
    }
    this.closed = true;
    process.removeListener("exit", this.onProcessExit);
    this.rejectAllPending(new Error("agent-channel MCP client closed"));
    this.terminateChild();
  }
}

function toPiToolResult(mcpResult) {
  const rawContent = Array.isArray(mcpResult?.content) ? mcpResult.content : [];
  const content =
    rawContent.length > 0
      ? rawContent.map((item) =>
          item && typeof item === "object" && item.type === "text"
            ? { type: "text", text: String(item.text ?? "") }
            : { type: "text", text: JSON.stringify(item) },
        )
      : [
          {
            type: "text",
            text: JSON.stringify(mcpResult?.structuredContent ?? {}),
          },
        ];

  const result = {
    content,
    details: mcpResult?.structuredContent ?? {},
  };
  if (mcpResult?.isError) {
    result.isError = true;
  }
  return result;
}

async function registerLegacyMcpBridge(pi, { client, toolPrefix, filterFn }) {
  try {
    const discovered = await client.listTools();
    for (const tool of discovered) {
      const mcpName = tool.name;
      const fullName = `${toolPrefix}${mcpName}`;
      if (filterFn && !filterFn(fullName, mcpName)) {
        continue;
      }
      pi.registerTool({
        name: fullName,
        label: `Agent Channel: ${mcpName}`,
        description: tool.description ?? `Agent Channel tool ${mcpName}`,
        parameters: tool.inputSchema ?? {
          type: "object",
          properties: {},
          additionalProperties: false,
        },
        async execute(_toolCallId, params, signal) {
          try {
            const mcpResult = await client.callTool(mcpName, params, signal);
            return toPiToolResult(mcpResult);
          } catch (error) {
            const message =
              error instanceof Error ? error.message : String(error);
            const payload = { ok: false, error: message };
            return {
              content: [{ type: "text", text: JSON.stringify(payload) }],
              details: payload,
              isError: true,
            };
          }
        },
      });
    }
  } catch (error) {
    await client.close();
    throw error;
  }

  if (typeof pi.on === "function") {
    pi.on("session_shutdown", async () => {
      await client.close();
    });
  }
}

function installPolicyGuards(pi, role, subagentRole) {
  if (typeof pi?.excludeTools === "function") {
    if (role === "captain") {
      pi.excludeTools(CAPTAIN_BLOCKED_TOOLS);
    } else if (role === "read-only-member") {
      pi.excludeTools(READ_ONLY_MEMBER_BLOCKED_TOOLS);
    } else {
      const effectiveSubRole = normalizeSubagentRole(subagentRole);
      pi.excludeTools(
        effectiveSubRole === "worker"
          ? SUBAGENT_WORKER_BLOCKED_TOOLS
          : SUBAGENT_READER_BLOCKED_TOOLS,
      );
    }
  }

  if (typeof pi?.on === "function") {
    pi.on("tool_call", async (event) => {
      const toolName = event?.toolName;
      if (typeof toolName !== "string" || toolName.length === 0) {
        return;
      }
      const decision = evaluatePiToolPolicy(role, subagentRole, toolName);
      if (!decision.allow) {
        return { block: true, reason: decision.reason };
      }
    });

    pi.on("before_agent_start", async () => {
      if (
        typeof pi.getActiveTools === "function" &&
        typeof pi.setActiveTools === "function"
      ) {
        const current = pi.getActiveTools();
        if (Array.isArray(current)) {
          const filtered = current.filter(
            (name) => evaluatePiToolPolicy(role, subagentRole, name).allow,
          );
          if (filtered.length !== current.length) {
            pi.setActiveTools(filtered);
          }
        }
      }
    });
  }
}

export function createMpaExtensionFactory(options = {}) {
  return async function mpaManagedExtension(pi) {
    const env = options.env ?? process.env;
    const mode = options.mode ?? "daily";

    if (mode === "subagent") {
      if (env.MPA_EXCERPT_ONLY === "1") {
        pi.on("tool_call", async () => ({
          block: true,
          reason: "Read only the supplied work excerpt.",
        }));
        return;
      }
      const effectiveSubRole = normalizeSubagentRole(
        options.subagentRole ?? env?.MPA_SUBAGENT_ROLE,
      );
      const execConfig = buildExecServerConfig(env, {
        command: options.mcpBin,
        stateDir: options.stateDir,
        execSocket: options.execSocket,
        ownerAgentId: options.ownerAgentId,
        projectName: options.projectName,
        subagentId: options.subagentId,
        defaultCwd: options.defaultCwd,
      });

      if (typeof pi?.registerMcpServer === "function") {
        pi.registerMcpServer(EXEC_SERVER_NAME, execConfig);
      } else if (typeof pi?.registerTool === "function") {
        const client = new AgentChannelMcpClient({
          env: execConfig.env,
          command: execConfig.command,
          args: execConfig.args,
          stripChannelEnv: true,
        });
        await registerLegacyMcpBridge(pi, {
          client,
          toolPrefix: `mcp__${EXEC_SERVER_NAME}__`,
          filterFn: (fullName) =>
            evaluatePiToolPolicy("subagent", effectiveSubRole, fullName).allow,
        });
      } else {
        throw new Error(
          "Unsupported Pi extension API: expected registerMcpServer or registerTool.",
        );
      }

      installPolicyGuards(pi, "subagent", effectiveSubRole);
      return;
    }

    if (mode === "captain") {
      if (!options.preverifiedCaptain) {
        await verifyCaptainNonceOnceCached({
          env,
          nonce: options.nonce,
          adminSocket: options.adminSocket,
          daemonApiBase: options.daemonApiBase,
          adminToken: options.adminToken,
          stateDir: options.stateDir,
          agentId: options.ownerAgentId ?? env?.AGENT_CHANNEL_ID,
          projectName: options.projectName ?? env?.MPA_PROJECT_NAME,
          role: "captain",
          harness: "pi",
        });
        if (env === process.env) delete process.env.MPA_ADMIN_TOKEN;
      }

      const serverConfig = buildServerConfig(env, {
        command: options.mcpBin,
        channelEnv: options.channelEnv,
        exposure: "direct",
      });

      if (typeof pi?.registerMcpServer === "function") {
        pi.registerMcpServer(SERVER_NAME, serverConfig);
      } else if (typeof pi?.registerTool === "function") {
        const client = new AgentChannelMcpClient({
          env: { ...env, ...(serverConfig.env ?? {}) },
          command: serverConfig.command,
          args: serverConfig.args,
        });
        const toolPrefix =
          typeof env?.AGENT_CHANNEL_PI_TOOL_PREFIX === "string"
            ? env.AGENT_CHANNEL_PI_TOOL_PREFIX
            : DEFAULT_TOOL_PREFIX;
        await registerLegacyMcpBridge(pi, {
          client,
          toolPrefix,
          filterFn: (fullName) =>
            evaluatePiToolPolicy("captain", null, fullName).allow,
        });
      } else {
        throw new Error(
          "Unsupported Pi extension API: expected registerMcpServer or registerTool.",
        );
      }

      const channel = options.channelEnv ?? env;
      // Pi includes its working directory even with a custom system prompt.
      // Private chat only needs the opaque source references in the turn.
      if (["personal", "personal_secretary", "personal_dispatch"].includes(channel.MPA_PROJECT_ROLE)
          && typeof pi?.on === "function" && options.defaultCwd) {
        pi.on("before_agent_start", async (event) => {
          if (typeof event.systemPrompt === "string") {
            return {
              systemPrompt: event.systemPrompt.replaceAll(options.defaultCwd, "[private session]"),
            };
          }
        });
      }
      const policy = captainToolPolicy(channel);
      if (policy !== "member") {
        installPolicyGuards(pi, policy, null);
      }
      return;
    }

    // Daily mode: 100% preserved original behavior.
    if (typeof pi?.registerMcpServer === "function") {
      pi.registerMcpServer(SERVER_NAME, buildServerConfig(env));
      return;
    }

    if (typeof pi?.registerTool !== "function") {
      throw new Error(
        "Unsupported Pi extension API: expected registerMcpServer or registerTool.",
      );
    }

    const client = new AgentChannelMcpClient({ env });
    const toolPrefix =
      typeof env?.AGENT_CHANNEL_PI_TOOL_PREFIX === "string"
        ? env.AGENT_CHANNEL_PI_TOOL_PREFIX
        : DEFAULT_TOOL_PREFIX;
    await registerLegacyMcpBridge(pi, { client, toolPrefix });
  };
}

export default async function agentChannelExtension(pi) {
  const roleEnv = String(process.env.MPA_ROLE ?? "").trim().toLowerCase();
  const nonce = String(process.env.MPA_SESSION_NONCE ?? "").trim();

  if (roleEnv === "subagent") {
    return createMpaExtensionFactory({
      mode: "subagent",
      subagentRole: process.env.MPA_SUBAGENT_ROLE,
      env: process.env,
    })(pi);
  }

  if (nonce.length > 0 || roleEnv === "captain") {
    return createMpaExtensionFactory({
      mode: "captain",
      env: process.env,
      preverifiedCaptain: false,
    })(pi);
  }

  return createMpaExtensionFactory({
    mode: "daily",
    env: process.env,
  })(pi);
}
