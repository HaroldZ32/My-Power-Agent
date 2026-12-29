import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  renameSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import path from "node:path";
import { pathToFileURL } from "node:url";

const NATIVE_SHELL_TOOLS = new Set([
  "bash",
  "sh",
  "shell",
  "shell_command",
  "shell_exec",
  "exec_command",
  "local_shell",
  "write_stdin",
  "run_command",
  "pwsh",
  "powershell",
  "tool-bash",
  "tool-pwsh",
  "tool-jobs",
  "command_status",
  "send_command_input",
  "read_terminal",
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
  "delete_directory",
  "remove_file",
  "move",
  "code_action",
  "file_change",
  "write_blob",
  "edit_notebook",
  "propose_code",
  "git_commit",
]);

const FILE_READ_TOOLS = new Set([
  "read",
  "read_file",
  "view_file",
  "view_file_outline",
  "view_code_item",
  "view_content_chunk",
  "view_image",
  "read_image",
  "glob",
  "grep",
  "grep_search",
  "find",
  "find_all_references",
  "find_by_name",
  "code_search",
  "list_dir",
  "list_directory",
  "ls",
  "cat",
  "rg",
  "read_notebook",
  "read_resource",
  "list_resources",
  "tool-fs",
  "tool-fs-search",
]);

const EXEC_READ_TOOLS = new Set(["bash_status", "bash_output"]);
const EXEC_ALL_TOOLS = new Set([
  "bash_start",
  "bash_status",
  "bash_output",
  "bash_kill",
]);

const REPO_META_TOOLS = new Set([
  "repo_git_status",
  "repo_git_log",
  "repo_tree",
]);

const CHANNEL_MCP_TOOLS = new Set([
  "send",
  "receive",
  "inbox",
  "ack",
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
  "roster",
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

const EXEC_PREFIXES = [
  "mcp__agent-channel-exec_agent-channel-exec__",
  "mcp__agent_channel_exec_agent_channel_exec__",
  "mcp__agent-channel-exec__",
  "mcp__agent_channel_exec__",
  "mcp__mpa_exec__",
  "mcp__mpa-exec__",
  "mcp_agent-channel-exec_agent-channel-exec_",
  "mcp_agent_channel_exec_agent_channel_exec_",
  "mcp_agent-channel-exec_",
  "mcp_agent_channel_exec_",
  "mcp_mpa_exec_",
  "mcp_mpa-exec_",
  "agent-channel-exec:",
  "agent_channel_exec:",
  "mpa_exec:",
  "mpa-exec:",
];

const READ_PREFIXES = [
  "mcp__mpa_read__",
  "mcp__mpa-read__",
  "mcp_mpa_read_",
  "mcp_mpa-read_",
  "mpa_read:",
  "mpa-read:",
];

const CHANNEL_PREFIXES = [
  "mcp__agent-channel_agent-channel__",
  "mcp__agent-channel_agent_channel__",
  "mcp__agent_channel_agent_channel__",
  "mcp__agent-channel__",
  "mcp__agent_channel__",
  "mcp__mpa_subagent__",
  "mcp__mpa-subagent__",
  "mcp_agent-channel_agent-channel_",
  "mcp_agent-channel_agent_channel_",
  "mcp_agent_channel_agent_channel_",
  "mcp_agent-channel_",
  "mcp_agent_channel_",
  "mcp_mpa_subagent_",
  "mcp_mpa-subagent_",
  "agent-channel:",
  "agent_channel:",
  "mpa-subagent:",
  "mpa_subagent:",
];

export function normalizeCodexToolName(rawName) {
  const trimmed = String(rawName ?? "").trim().toLowerCase();
  for (const prefix of EXEC_PREFIXES) {
    if (trimmed.startsWith(prefix)) {
      return trimmed.slice(prefix.length);
    }
  }
  for (const prefix of READ_PREFIXES) {
    if (trimmed.startsWith(prefix)) {
      return trimmed.slice(prefix.length);
    }
  }
  for (const prefix of CHANNEL_PREFIXES) {
    if (trimmed.startsWith(prefix)) {
      return trimmed.slice(prefix.length);
    }
  }
  return trimmed;
}

function hasPrefix(rawLower, prefixes) {
  return prefixes.some((prefix) => rawLower.startsWith(prefix));
}

export function normalizeSubagentRole(rawRole) {
  if (typeof rawRole !== "string") {
    return null;
  }
  const norm = rawRole.trim().toLowerCase();
  if (norm === "reader" || norm === "reviewer" || norm === "worker") {
    return norm;
  }
  return null;
}

export function resolveCodexHome(env = process.env) {
  const explicit = String(env?.CODEX_HOME ?? "").trim();
  if (explicit) {
    return explicit;
  }
  const home = String(env?.HOME ?? "").trim();
  if (home) {
    return path.join(home, ".codex");
  }
  return "";
}

function writePrivateAtomic(filePath, content) {
  const dir = path.dirname(filePath);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const tmpPath = path.join(
    dir,
    `.${path.basename(filePath)}.tmp.${process.pid}.${Date.now()}`,
  );
  writeFileSync(tmpPath, content, { mode: 0o600 });
  chmodSync(tmpPath, 0o600);
  renameSync(tmpPath, filePath);
  chmodSync(filePath, 0o600);
}

function nonceCacheDigest(nonce, agentId, projectName, role) {
  return createHash("sha256")
    .update(
      `${nonce}\0${agentId ?? ""}\0${projectName ?? ""}\0${role ?? "captain"}`,
    )
    .digest("hex");
}

function readCachedVerifiedNonce(codexHome, digest) {
  if (!codexHome) {
    return null;
  }
  const cachePath = path.join(codexHome, ".mpa-verified-nonce.json");
  try {
    const st = lstatSync(cachePath);
    if (st.isSymbolicLink() || !st.isFile()) {
      return null;
    }
    const raw = readFileSync(cachePath, "utf8");
    const parsed = JSON.parse(raw);
    if (
      parsed &&
      parsed.valid === true &&
      parsed.digest === digest &&
      typeof parsed.role === "string"
    ) {
      return parsed;
    }
  } catch {
    return null;
  }
  return null;
}

function writeCachedVerifiedNonce(codexHome, record) {
  if (!codexHome) {
    return;
  }
  try {
    const cachePath = path.join(codexHome, ".mpa-verified-nonce.json");
    writePrivateAtomic(cachePath, JSON.stringify(record, null, 2));
  } catch {
    // Non-fatal if cache path cannot be written
  }
}

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function inspectRuntimeState(codexHome) {
  if (!codexHome) {
    return { status: "missing", state: null, reason: null };
  }
  const statePath = path.join(codexHome, ".mpa-runtime-state.json");
  let stat;
  try {
    stat = lstatSync(statePath);
  } catch (err) {
    if (err && typeof err === "object" && err.code === "ENOENT") {
      return { status: "missing", state: null, reason: null };
    }
    return {
      status: "invalid",
      state: null,
      reason: `unable to stat .mpa-runtime-state.json: ${err instanceof Error ? err.message : String(err)}`,
    };
  }

  if (stat.isSymbolicLink() || !stat.isFile()) {
    return {
      status: "invalid",
      state: null,
      reason: ".mpa-runtime-state.json must be a regular file (symlinks rejected)",
    };
  }

  let raw;
  try {
    raw = readFileSync(statePath, "utf8");
  } catch (err) {
    return {
      status: "invalid",
      state: null,
      reason: `unable to read .mpa-runtime-state.json: ${err instanceof Error ? err.message : String(err)}`,
    };
  }

  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (err) {
    return {
      status: "invalid",
      state: null,
      reason: `corrupted .mpa-runtime-state.json JSON: ${err instanceof Error ? err.message : String(err)}`,
    };
  }

  if (!isPlainObject(parsed)) {
    return {
      status: "invalid",
      state: null,
      reason: ".mpa-runtime-state.json must be a JSON object",
    };
  }
  if (parsed.version !== undefined && parsed.version !== 1) {
    return {
      status: "invalid",
      state: null,
      reason: `.mpa-runtime-state.json unsupported version '${String(parsed.version)}'`,
    };
  }
  if (parsed.verified !== true) {
    return {
      status: "invalid",
      state: null,
      reason: ".mpa-runtime-state.json verified flag is not true",
    };
  }
  if (parsed.harness !== "codex") {
    return {
      status: "invalid",
      state: null,
      reason: `.mpa-runtime-state.json harness mismatch '${String(parsed.harness ?? "")}'`,
    };
  }
  if (typeof parsed.codex_home !== "string" || !parsed.codex_home.trim()) {
    return {
      status: "invalid",
      state: null,
      reason: ".mpa-runtime-state.json missing codex_home",
    };
  }
  if (path.resolve(parsed.codex_home) !== path.resolve(codexHome)) {
    return {
      status: "invalid",
      state: null,
      reason: ".mpa-runtime-state.json codex_home does not match CODEX_HOME",
    };
  }
  if (parsed.role !== "captain" && parsed.role !== "subagent") {
    return {
      status: "invalid",
      state: null,
      reason: `.mpa-runtime-state.json invalid role '${String(parsed.role ?? "")}'`,
    };
  }
  if (parsed.session_roles !== undefined && !isPlainObject(parsed.session_roles)) {
    return {
      status: "invalid",
      state: null,
      reason: ".mpa-runtime-state.json session_roles must be an object",
    };
  }

  return { status: "valid", state: parsed, reason: null };
}

export function readRuntimeState(codexHome) {
  const checked = inspectRuntimeState(codexHome);
  if (checked.status === "missing") {
    return null;
  }
  if (checked.status === "invalid") {
    return { invalid: true, reason: checked.reason };
  }
  return checked.state;
}

function postJsonOverUnixSocket(
  socketPath,
  urlPath,
  payload,
  extraHeaders = {},
  timeoutMs = 5000,
) {
  const body = JSON.stringify(payload);
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        socketPath,
        path: urlPath,
        method: "POST",
        headers: {
          host: "localhost",
          "content-type": "application/json",
          "content-length": Buffer.byteLength(body),
          ...extraHeaders,
        },
      },
      (res) => {
        let raw = "";
        res.setEncoding("utf8");
        res.on("data", (chunk) => {
          raw += chunk;
        });
        res.on("end", () => {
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
  const harness = options.harness ?? "codex";
  const stateDir = String(
    options.stateDir ??
      env?.MPA_STATE_DIR ??
      env?.AGENT_CHANNEL_STATE_DIR ??
      "",
  ).trim();
  const explicitAdminSocket = String(
    options.adminSocket ?? env?.MPA_ADMIN_SOCKET ?? "",
  ).trim();
  const fallbackAdminSocket =
    !explicitAdminSocket && stateDir ? path.join(stateDir, "admin.sock") : "";
  const socketPath =
    explicitAdminSocket ||
    (fallbackAdminSocket && existsSync(fallbackAdminSocket)
      ? fallbackAdminSocket
      : "");
  const daemonApiBase = String(
    options.daemonApiBase ?? env?.MPA_DAEMON_API_BASE ?? "",
  ).trim();
  const adminToken = String(
    options.adminToken ?? env?.MPA_ADMIN_TOKEN ?? "",
  ).trim();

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
      throw new Error(
        `invalid_session_nonce: admin socket not found at ${socketPath}`,
      );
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
    throw new Error(
      `invalid_session_nonce: non-JSON verify response (status=${status})`,
    );
  }

  if (status < 200 || status >= 300 || parsed?.ok !== true || parsed?.valid !== true) {
    const detail = parsed?.message ?? parsed?.error ?? `status=${status}`;
    throw new Error(`invalid_session_nonce: ${detail}`);
  }
  if (expectedRole && parsed?.role && parsed.role !== expectedRole) {
    throw new Error(
      `invalid_session_nonce: role mismatch (expected ${expectedRole}, got ${parsed.role})`,
    );
  }
  if (agentId && parsed?.agent_id && String(parsed.agent_id) !== String(agentId)) {
    throw new Error(
      `invalid_session_nonce: agent_id mismatch (expected ${agentId}, got ${parsed.agent_id})`,
    );
  }

  return parsed;
}

export async function resolveHookContext(input = {}, options = {}) {
  const env = options.env ?? process.env;
  const codexHome = options.codexHome ?? resolveCodexHome(env);
  const nonce = String(env?.MPA_SESSION_NONCE ?? "").trim();

  if (nonce) {
    const agentId = env?.AGENT_CHANNEL_ID ? String(env.AGENT_CHANNEL_ID) : "";
    const projectName = env?.MPA_PROJECT_NAME
      ? String(env.MPA_PROJECT_NAME)
      : "";
    const expectedRole = "captain";
    const digest = nonceCacheDigest(nonce, agentId, projectName, expectedRole);
    const cached = readCachedVerifiedNonce(codexHome, digest);
    if (cached) {
      return {
        mode: cached.role === "subagent" ? "subagent" : "captain",
        subagentRole:
          cached.role === "subagent"
            ? normalizeSubagentRole(env?.MPA_SUBAGENT_ROLE) ?? "reader"
            : null,
        error: null,
      };
    }

    try {
      const verified = await verifySessionNonce({
        env,
        nonce,
        role: expectedRole,
        agentId: agentId || undefined,
        projectName: projectName || undefined,
        harness: "codex",
      });
      const verifiedRole = verified?.role === "subagent" ? "subagent" : "captain";
      writeCachedVerifiedNonce(codexHome, {
        valid: true,
        digest,
        role: verifiedRole,
        agent_id: verified?.agent_id ?? agentId,
        project_name: verified?.project_name ?? projectName,
        verified_at_ms: Date.now(),
      });
      return {
        mode: verifiedRole,
        subagentRole: null,
        error: null,
      };
    } catch (err) {
      return {
        mode: "invalid_nonce",
        subagentRole: null,
        error: err instanceof Error ? err.message : String(err),
      };
    }
  }

  const stateCheck = inspectRuntimeState(codexHome);
  if (stateCheck.status === "invalid") {
    return {
      mode: "invalid_state",
      subagentRole: null,
      error: stateCheck.reason,
    };
  }
  if (stateCheck.status === "valid") {
    const runtimeState = stateCheck.state;
    if (runtimeState.role === "captain") {
      return {
        mode: runtimeState.native_member === true ? "member" : "captain",
        subagentRole: null,
        error: null,
      };
    }
    const sid =
      typeof input?.session_id === "string" && input.session_id.trim()
        ? input.session_id.trim()
        : "";
    const mappedRole =
      sid &&
      runtimeState.session_roles &&
      typeof runtimeState.session_roles === "object"
        ? normalizeSubagentRole(runtimeState.session_roles[sid])
        : null;
    const allowEnvSubRole = runtimeState.execution_mode === "headless";
    const envRole = allowEnvSubRole
      ? normalizeSubagentRole(env?.MPA_SUBAGENT_ROLE)
      : null;
    const stateRole = normalizeSubagentRole(runtimeState.subagent_role);
    const effectiveSubRole = mappedRole ?? envRole ?? stateRole ?? "reader";
    return {
      mode: "subagent",
      subagentRole: effectiveSubRole,
      error: null,
    };
  }

  // Daily mode: neither MPA_SESSION_NONCE nor isolated .mpa-runtime-state.json.
  // Never activate on unverified MPA_ROLE / MPA_SUBAGENT_ROLE env vars alone.
  return {
    mode: "daily",
    subagentRole: null,
    error: null,
  };
}

export function evaluateCodexToolPolicy(mode, subagentRole, toolName) {
  const rawLower = String(toolName ?? "").trim().toLowerCase();
  const normalized = normalizeCodexToolName(rawLower);

  if (!rawLower || !normalized) {
    return {
      allow: false,
      reason: `Blocked by MPA ${mode} policy: empty or unknown tool name`,
    };
  }

  if (mode === "invalid_nonce") {
    return {
      allow: false,
      reason: `Blocked by MPA fail-closed policy: invalid or unverified MPA_SESSION_NONCE (${toolName})`,
    };
  }

  if (mode === "invalid_state") {
    return {
      allow: false,
      reason: `Blocked by MPA fail-closed policy: invalid or tampered .mpa-runtime-state.json (${toolName})`,
    };
  }

  if (mode === "daily" || mode === "member") {
    return { allow: true };
  }

  const isExecPrefixed = hasPrefix(rawLower, EXEC_PREFIXES);
  const isChannelPrefixed =
    !isExecPrefixed && hasPrefix(rawLower, CHANNEL_PREFIXES);

  if (mode === "captain") {
    if (isExecPrefixed || EXEC_ALL_TOOLS.has(normalized)) {
      return {
        allow: false,
        reason: `Captain role forbids mpa-exec tool '${toolName}'`,
      };
    }
    if (NATIVE_SHELL_TOOLS.has(normalized)) {
      return {
        allow: false,
        reason: `Captain role forbids native shell tool '${toolName}'`,
      };
    }
    if (FILE_READ_TOOLS.has(normalized) || FILE_WRITE_TOOLS.has(normalized)) {
      return {
        allow: false,
        reason: `Captain role forbids native file tool '${toolName}'`,
      };
    }
    if (CHANNEL_MCP_TOOLS.has(normalized)) {
      return { allow: true };
    }
    return {
      allow: false,
      reason: `Captain role permits only agent-channel/mpa-subagent/meta MCP tools (denied '${toolName}')`,
    };
  }

  if (mode === "subagent") {
    const effectiveRole = normalizeSubagentRole(subagentRole) ?? "reader";
    if (
      (isChannelPrefixed || CHANNEL_MCP_TOOLS.has(normalized)) &&
      !REPO_META_TOOLS.has(normalized)
    ) {
      return {
        allow: false,
        reason: `Subagent role '${effectiveRole}' forbids captain/channel tool '${toolName}'`,
      };
    }
    if (NATIVE_SHELL_TOOLS.has(normalized)) {
      return {
        allow: false,
        reason: `Subagent role '${effectiveRole}' forbids synchronous native shell tool '${toolName}'; use mpa-exec bash_start`,
      };
    }
    if (effectiveRole === "reader" || effectiveRole === "reviewer") {
      if (
        FILE_WRITE_TOOLS.has(normalized) ||
        normalized === "bash_start" ||
        normalized === "bash_kill"
      ) {
        return {
          allow: false,
          reason: `Subagent role '${effectiveRole}' forbids mutating tool '${toolName}'`,
        };
      }
      if (
        FILE_READ_TOOLS.has(normalized) ||
        EXEC_READ_TOOLS.has(normalized) ||
        REPO_META_TOOLS.has(normalized)
      ) {
        return { allow: true };
      }
      return {
        allow: false,
        reason: `Subagent role '${effectiveRole}' permits read-only tools only (denied '${toolName}')`,
      };
    }

    if (effectiveRole === "worker") {
      if (
        FILE_READ_TOOLS.has(normalized) ||
        FILE_WRITE_TOOLS.has(normalized) ||
        EXEC_ALL_TOOLS.has(normalized) ||
        REPO_META_TOOLS.has(normalized)
      ) {
        return { allow: true };
      }
      return {
        allow: false,
        reason: `Worker subagent denied non-allowlisted tool '${toolName}'`,
      };
    }
  }

  return {
    allow: false,
    reason: `Blocked by MPA policy for unknown mode '${mode}'`,
  };
}

export function buildPreToolUseAllow() {
  return {
    hookSpecificOutput: {
      hookEventName: "PreToolUse",
      permissionDecision: "allow",
    },
  };
}

export function buildPreToolUseDeny(reason) {
  const nonEmptyReason =
    String(reason ?? "").trim() || "Blocked by MPA Codex policy";
  return {
    hookSpecificOutput: {
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: nonEmptyReason,
    },
  };
}

export function buildSessionStartOutput(additionalContext) {
  const ctx = String(additionalContext ?? "").trim();
  if (!ctx) {
    return {};
  }
  return {
    hookSpecificOutput: {
      hookEventName: "SessionStart",
      additionalContext: ctx,
    },
  };
}

export async function handleHookInput(input = {}, options = {}) {
  const inputIsObject = isPlainObject(input);
  const hookEventName = inputIsObject
    ? String(input.hook_event_name ?? "").trim()
    : "";
  const ctx = await resolveHookContext(inputIsObject ? input : {}, options);

  if (ctx.mode === "daily" || ctx.mode === "member") {
    return {};
  }

  if (options.stdinError || !inputIsObject) {
    return buildPreToolUseDeny(
      `MPA hook fail-closed (${ctx.mode}): ${options.stdinError ?? "hook stdin JSON must be a plain object"}`,
    );
  }

  if (hookEventName === "SessionStart") {
    if (ctx.mode === "invalid_nonce") {
      return buildSessionStartOutput(
        `MPA session nonce verification failed (${ctx.error}); all tool executions will be denied fail-closed.`,
      );
    }
    if (ctx.mode === "invalid_state") {
      return buildSessionStartOutput(
        `MPA runtime state validation failed (${ctx.error}); all tool executions will be denied fail-closed.`,
      );
    }
    if (ctx.mode === "captain") {
      return buildSessionStartOutput(
        "MPA project Leader. Write the PLAN with project_plan and assign one atomic task at a time with project_assign. Never write code or execute commands.",
      );
    }
    if (ctx.mode === "subagent") {
      if (ctx.subagentRole === "worker") {
        return buildSessionStartOutput(
          "MPA Worker subagent isolation active: workspace file R/W and async `mpa_exec` (`bash_start`/`bash_status`/`bash_output`/`bash_kill`) are enabled; native synchronous shell and `agent-channel` are disabled.",
        );
      }
      return buildSessionStartOutput(
        `MPA ${ctx.subagentRole} subagent isolation active: strict read-only mode; mutating file/shell tools and \`agent-channel\` are disabled.`,
      );
    }
    return buildPreToolUseDeny(
      `MPA hook fail-closed: unsupported mode '${ctx.mode}'`,
    );
  }

  if (hookEventName === "PreToolUse") {
    if ((options.env ?? process.env).MPA_EXCERPT_ONLY === "1") {
      return buildPreToolUseDeny("Read only the supplied work excerpt.");
    }
    if (ctx.mode === "invalid_nonce") {
      return buildPreToolUseDeny(
        `MPA session nonce verification failed: ${ctx.error ?? "invalid nonce"}`,
      );
    }
    if (ctx.mode === "invalid_state") {
      return buildPreToolUseDeny(
        `MPA runtime state invalid: ${ctx.error ?? "corrupted or tampered .mpa-runtime-state.json"}`,
      );
    }
    const verdict = evaluateCodexToolPolicy(
      ctx.mode,
      ctx.subagentRole,
      input?.tool_name ?? "",
    );
    if (verdict.allow) {
      return buildPreToolUseAllow();
    }
    return buildPreToolUseDeny(verdict.reason);
  }

  return buildPreToolUseDeny(
    `MPA hook fail-closed (${ctx.mode}): missing or unsupported hook_event_name '${hookEventName}'`,
  );
}

async function readStdinText() {
  const chunks = [];
  for await (const chunk of process.stdin) {
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString("utf8");
}

function isMainModule() {
  const entry = process.argv[1];
  if (!entry) {
    return false;
  }
  try {
    return import.meta.url === pathToFileURL(path.resolve(entry)).href;
  } catch {
    return false;
  }
}

async function main() {
  const raw = await readStdinText();
  let input = {};
  let stdinError = null;
  if (!raw.trim()) {
    stdinError = "empty hook stdin JSON";
  } else {
    try {
      const parsed = JSON.parse(raw);
      if (!isPlainObject(parsed)) {
        stdinError = "hook stdin JSON must be a plain object";
      } else {
        input = parsed;
      }
    } catch (err) {
      stdinError = `malformed hook stdin JSON: ${err instanceof Error ? err.message : String(err)}`;
    }
  }

  const out = await handleHookInput(input, { env: process.env, stdinError });
  process.stdout.write(`${JSON.stringify(out)}\n`);
}

if (isMainModule()) {
  main().catch((err) => {
    const msg = err instanceof Error ? err.message : String(err);
    process.stdout.write(
      `${JSON.stringify(buildPreToolUseDeny(`MPA hook internal error: ${msg}`))}\n`,
    );
    process.exit(0);
  });
}
