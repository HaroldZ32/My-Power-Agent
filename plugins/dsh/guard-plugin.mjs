import { readFileSync } from "node:fs";

export const name = "mpa-dsh-guard";
export const inject = ["tools"];

const READ_ONLY_FS_TOOLS = new Set([
  "read",
  "read_image",
  "glob",
  "grep",
  "find",
  "ls",
  "read_file",
  "view_file",
  "view_file_outline",
  "view_code_item",
  "grep_search",
  "find_by_name",
  "list_dir",
  "cat",
  "rg",
]);

const WRITE_FS_TOOLS = new Set([
  "write",
  "edit",
  "apply_patch",
  "write_file",
  "write_to_file",
  "edit_file",
  "replace_file_content",
  "multi_replace_file_content",
  "multi_edit",
  "delete",
  "delete_file",
  "remove_file",
]);

const EXEC_READ_TOOLS = new Set(["bash_status", "bash_output"]);
const EXEC_ALL_TOOLS = new Set([
  "bash_start",
  "bash_status",
  "bash_output",
  "bash_kill",
]);

const BLOCKED_NATIVE_TOOLS = new Set([
  "bash",
  "sh",
  "shell",
  "run_command",
  "exec_command",
  "pwsh",
  "powershell",
  "job_output",
  "job_list",
  "job_kill",
  "command_status",
  "send_command_input",
  "read_terminal",
  "subagent",
  "list_subagent_models",
  "subagent_fork",
  "list_agents",
  "wait_agent",
  "send_message",
  "interrupt_agent",
  "workflow",
  "team_task_create",
  "team_task_list",
  "team_task_get",
  "team_task_update",
  "web_search",
  "web_fetch",
  "exit_plan_mode",
  "get_goal",
  "create_goal",
  "update_goal",
  "todo_write",
  "skill",
  "working_directory",
  "list_mcp_resources",
  "list_mcp_resource_templates",
  "read_mcp_resource",
]);

const CHANNEL_PREFIXES = [
  "mcp__agent_channel__",
  "mcp__agent-channel__",
  "agent-channel:",
  "agent_channel:",
  "mcp__mpa_subagent__",
  "mcp__mpa-subagent__",
];

const EXEC_PREFIXES = [
  "mcp__agent_channel_exec__",
  "mcp__agent-channel-exec__",
  "agent-channel-exec:",
  "agent_channel_exec:",
];

const ALL_PREFIXES = [...EXEC_PREFIXES, ...CHANNEL_PREFIXES];

export function normalizeDshToolName(rawName) {
  const trimmed = String(rawName ?? "").trim().toLowerCase();
  for (const prefix of ALL_PREFIXES) {
    if (trimmed.startsWith(prefix)) {
      return trimmed.slice(prefix.length);
    }
  }
  return trimmed;
}

function hasChannelPrefix(rawLower) {
  return CHANNEL_PREFIXES.some((prefix) => rawLower.startsWith(prefix));
}

function normalizeValidSubagentRole(rawRole) {
  if (typeof rawRole !== "string") return null;
  const norm = rawRole.trim().toLowerCase();
  if (norm === "reader" || norm === "reviewer" || norm === "worker") {
    return norm;
  }
  return null;
}

function readRoleMapFromFile(mapPath) {
  if (!mapPath || typeof mapPath !== "string") {
    return null;
  }
  try {
    const raw = readFileSync(mapPath, "utf8");
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return null;
    }
    const clean = Object.create(null);
    for (const [k, v] of Object.entries(parsed)) {
      clean[k] = v;
    }
    return clean;
  } catch {
    return null;
  }
}

export function resolveSessionRole(sessionId, options = {}) {
  const env = options.env ?? process.env;
  const sid = typeof sessionId === "string" && sessionId.length > 0 ? sessionId : null;

  let mapObj = null;
  if (options.roles && typeof options.roles === "object" && !Array.isArray(options.roles)) {
    mapObj = options.roles;
  } else {
    const inlineEnv = env.MPA_DSH_GUARD_ROLES;
    if (typeof inlineEnv === "string" && inlineEnv.trim().length > 0) {
      try {
        const parsed = JSON.parse(inlineEnv);
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
          mapObj = parsed;
        }
      } catch {
        mapObj = null;
      }
    }
    if (!mapObj) {
      const mapPath =
        (typeof options.mapPath === "string" && options.mapPath) ||
        env.MPA_DSH_ROLE_MAP_FILE ||
        env.MPA_DSH_GUARD_MAP ||
        "";
      mapObj = readRoleMapFromFile(mapPath);
    }
  }

  if (sid && mapObj && Object.prototype.hasOwnProperty.call(mapObj, sid)) {
    const mapped = normalizeValidSubagentRole(mapObj[sid]);
    if (mapped) {
      return mapped;
    }
    return "reader";
  }

  if (
    env.MPA_DSH_SINGLE_SESSION === "1" &&
    env.MPA_ROLE === "subagent"
  ) {
    return normalizeValidSubagentRole(env.MPA_SUBAGENT_ROLE) ?? "reader";
  }

  return "reader";
}

export function evaluateDshToolPolicy(role, toolName) {
  const effectiveRole = normalizeValidSubagentRole(role) ?? "reader";
  const rawLower = String(toolName ?? "").trim().toLowerCase();
  const normalized = normalizeDshToolName(rawLower);

  if (!rawLower || !normalized) {
    return {
      allow: false,
      reason: `Blocked by MPA ${effectiveRole} guard: ${toolName}`,
    };
  }

  if (hasChannelPrefix(rawLower)) {
    return {
      allow: false,
      reason: `Blocked by MPA ${effectiveRole} guard: ${toolName}`,
    };
  }

  if (BLOCKED_NATIVE_TOOLS.has(normalized) || normalized.startsWith("job_")) {
    return {
      allow: false,
      reason: `Blocked by MPA ${effectiveRole} guard: ${toolName}`,
    };
  }

  if (effectiveRole === "reader" || effectiveRole === "reviewer") {
    if (READ_ONLY_FS_TOOLS.has(normalized) || EXEC_READ_TOOLS.has(normalized)) {
      return { allow: true };
    }
    return {
      allow: false,
      reason: `Blocked by MPA ${effectiveRole} guard: ${toolName}`,
    };
  }

  if (effectiveRole === "worker") {
    if (
      READ_ONLY_FS_TOOLS.has(normalized) ||
      WRITE_FS_TOOLS.has(normalized) ||
      EXEC_ALL_TOOLS.has(normalized)
    ) {
      return { allow: true };
    }
    return {
      allow: false,
      reason: `Blocked by MPA ${effectiveRole} guard: ${toolName}`,
    };
  }

  return {
    allow: false,
    reason: `Blocked by MPA reader guard: ${toolName}`,
  };
}

export function createGuardFn(options = {}) {
  return function mpaDshGuard(exec) {
    if ((options.env ?? process.env).MPA_EXCERPT_ONLY === "1") {
      return "Read only the supplied work excerpt.";
    }
    const toolName = exec?.name ?? "";
    // DSH 0.3 dropped tool-working-directory and added new native tools.
    // Restrict leaders by namespace even when the profile gains other tools.
    if (options.leader === true) {
      return toolName.startsWith("mcp__agent_channel__")
        ? undefined
        : "Project Leader can only plan, coordinate and review.";
    }
    const sessionId = exec?.agent?.session?.id ?? exec?.agent?.id ?? null;
    const role = resolveSessionRole(sessionId, options);
    const verdict = evaluateDshToolPolicy(role, toolName);
    if (verdict.allow) {
      return undefined;
    }
    return verdict.reason;
  };
}

export function apply(ctx, config = {}) {
  ctx.tools.guard(createGuardFn(config));
}
