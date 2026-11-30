import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";

export const SERVER_NAME = "agent_channel";
export const DEFAULT_BIN = "agent-channel";
export const DEFAULT_TIMEOUT_SECONDS = 75;
export const DEFAULT_TOOL_PREFIX = "mcp__agent_channel__";
export const MCP_PROTOCOL_VERSION = "2025-11-25";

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
  return "0.1.0";
}

export const EXTENSION_VERSION = readPackageVersion();

const FORWARDED_ENV_KEYS = [
  "AGENT_CHANNEL_STATE_DIR",
  "AGENT_CHANNEL_CREDENTIALS_FILE",
  "AGENT_CHANNEL_ID",
  "AGENT_CHANNEL_TOKEN",
];

const VALID_EXPOSURES = new Set(["direct", "codemode", "deferred", "hidden"]);
const SERVER_DESCRIPTION =
  "Local multi-agent channel, synchronized meetings, MemOS persistent memory, skills, and shared knowledge base.";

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

export function buildServerConfig(env = process.env) {
  const config = {
    command: resolveAgentChannelBin(env),
    args: ["mcp"],
    timeout: DEFAULT_TIMEOUT_SECONDS,
    description: SERVER_DESCRIPTION,
  };
  const channelEnv = buildChannelEnv(env);
  if (Object.keys(channelEnv).length > 0) {
    config.env = channelEnv;
  }
  const exposure = env?.AGENT_CHANNEL_PI_EXPOSURE;
  if (typeof exposure === "string" && VALID_EXPOSURES.has(exposure.trim())) {
    config.exposure = exposure.trim();
  }
  return config;
}

export class AgentChannelMcpClient {
  constructor(options = {}) {
    this.env = options.env ?? process.env;
    this.command = options.command ?? resolveAgentChannelBin(this.env);
    this.args = options.args ?? ["mcp"];
    this.timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_SECONDS * 1000;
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
    const childEnv = { ...this.env, ...buildChannelEnv(this.env) };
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

export default async function agentChannelExtension(pi) {
  if (typeof pi?.registerMcpServer === "function") {
    pi.registerMcpServer(SERVER_NAME, buildServerConfig());
    return;
  }

  if (typeof pi?.registerTool !== "function") {
    throw new Error(
      "Unsupported Pi extension API: expected registerMcpServer or registerTool.",
    );
  }

  const client = new AgentChannelMcpClient();
  const toolPrefix =
    typeof process.env.AGENT_CHANNEL_PI_TOOL_PREFIX === "string"
      ? process.env.AGENT_CHANNEL_PI_TOOL_PREFIX
      : DEFAULT_TOOL_PREFIX;

  try {
    const discovered = await client.listTools();
    for (const tool of discovered) {
      const mcpName = tool.name;
      pi.registerTool({
        name: `${toolPrefix}${mcpName}`,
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
