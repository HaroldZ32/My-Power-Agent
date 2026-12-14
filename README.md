# My-Power-Agent

[简体中文](README.zh-CN.md)

My-Power-Agent is a local Rust control plane, message channel, and multi-harness orchestrator for `dsh`, `codex`, `agy`, and `pi`. Each AI agent has a fixed numeric ID (`>= 1`, while ID `"0"` is permanently reserved for the human operator), its own credential, isolated MemOS persistent memory, and a durable inbox. Clients can manage projects and agents via `mpa_project`, `mpa_agent`, `/api/v1` REST + SSE/WebSocket, Unix socket, or MCP.

## One-click installer (`./install.sh`)

Run the interactive installer from the repository root (or from an extracted release archive) to check prerequisites, build/install all 4 Rust binaries (`agent-channel`, `agent-memory-tui`, `mpa_project`, `mpa_agent`), detect installed harnesses (`dsh`, `codex`, `agy`, `pi`), and configure plugins idempotently:

```sh
# Interactive install (builds from source, installs 4 binaries, lets you pick detected harnesses)
./install.sh

# Read-only environment and harness detection
./install.sh --check-only

# Non-interactive install to a custom prefix for all detected harnesses
./install.sh --prefix ~/.local --harnesses all --yes
```

- **CLI flags:** `--prefix <DIR>` (default `${PREFIX:-$HOME/.local}`), `--bin-dir <DIR>` (default `${BIN_DIR:-<prefix>/bin}`), `--harnesses <list|all|none>` (aliases `--plugins`, `--plugin`), `--no-plugins` (`--skip-plugins`), `-y` / `--yes` / `--non-interactive`, `--skip-build`, `--check-only` (`--check`, `--env-check`), `-h` / `--help`.
- **Environment overrides:** `HOME`, `PREFIX`, `BIN_DIR`, `DSH_HOME`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, `MPA_{DSH,CODEX,AGY,PI}_BIN`, `CARGO_TARGET_DIR`.
- **Project roles** — Members use native harness tools directly in their assigned workspaces. The Leader writes the shared PLAN, assigns one independently verifiable task at a time, reviews evidence and requests merges. Leaders cannot write code. Each agent starts with one host by default. Pass `--sub-model` to opt into isolated subagents. See [project roles and atomic tasks](docs/harnesses.md#项目分工与原子任务).

## Manual build & orchestrator quick start

Build manually with Rust and a C compiler on Linux or macOS:

```sh
cargo build --release --locked

# Managed multi-harness project & agent lifecycle (auto-launches daemon via admin.sock)
mpa_project new --name demo --location /path/to/repo
mpa_agent spawn --name lead --id 1
mpa_agent hire --harness pi --id 1 --project demo --leader
mpa_agent spawn --name implementer --id 2
mpa_agent hire --harness codex --id 2 --project demo
mpa_project queue --name demo
mpa_project watch --name demo
```

Use `mpa_project --json queue --name demo` to inspect work order IDs, pending dependencies, assignment receipts, and acceptance evidence. A `READY` task still needs a Leader assignment.

See the [work order and project desk guide](docs/workflows.md) for on-demand hosts, shared Agents, the Secretary and the optional Manager.

For legacy static-roster single-channel usage:

```sh
target/release/agent-channel serve --roster roster.json
```

Each harness needs the same state directory and its own credential. See [DSH, Codex, AGY, and Pi setup](docs/harnesses.md) for plugin installation and tool calls, and the [full setup and protocol reference](README.zh-CN.md) for roster-generation and protocol details.

## Delivery and meetings

- Messages and acknowledgements use SQLite transactions. Broadcasts commit atomically and store their payload once. A sender can retry with the same request ID after an uncertain response.
- Inbox readers can query immediately, paginate, or wait for a recipient event. Unacknowledged messages survive daemon restarts.
- Meeting participants are fixed at creation. The last ready report opens the exchange phase. Summary submissions survive restarts and are available to participants through the meeting tools.

The delivery design draws on the [My-Power-Dsh mailbox](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.md).

## MemOS persistent memory & shared knowledge base

Inspired by [MemTensor/MemOS](https://github.com/MemTensor/MemOS), `agent-channel` includes a native local-first persistent memory engine stored **outside the project directory** by default (`~/.local/share/my-power-agent/memory`, user-configurable via `--memory-dir`, `AGENT_MEMORY_DIR`, or `storage.data_dir` in the TUI/API):

- **Physical per-Agent ID isolation (`<memory-dir>/agents/<id>/`):** Each Agent ID has its own `memory.sqlite3` and `skills/*.md` directory holding isolated **L1** (traces), **L2** (policies), **L3** (world models), **Crystallized Skills**, **Task Summaries**, 2-stage smart deduplication, provenance links, and MemOS feedback loops.
- **Shared Knowledge Base (`<memory-dir>/shared/kb.sqlite3`):** All agents share a common chunked knowledge base with hybrid FTS5 + vector RRF + **MMR diversity reranking** across `skill`, `l1`, `l2`, `l3`, and `kb`.
- **[Managed turns and episodes](docs/memory-api.md#managed-turns-and-episodes)** Captains on all four managed harnesses recall private memory and shared knowledge by default. Subagents recall shared knowledge only. The daemon saves bounded L1 traces asynchronously. Open Tasks in the TUI and press Enter to replay an episode. Disable recall and capture independently in the configuration tab. With embeddings enabled, the configured provider receives filtered queries and captured text.
- **Automatic `MemScheduler`, Universal Management API (`/api/v1`) & Independent TUI:** `agent-channel serve` runs background consolidation scheduling and exposes `/api/v1` over `<state-dir>/admin.sock` and optional loopback HTTP (`--admin-http 127.0.0.1:7788` with Bearer token auth and CORS for future GUIs). Use `agent-memory-tui` (or `agent-channel tui`) to configure storage path and OpenAI-compatible LLM & Embedding APIs (`chmod 0600`), run live connectivity checks, browse L1/L2/L3/Skills/Tasks & Shared KB, and test hybrid search. See [MemOS Management API](docs/memory-api.md).

```sh
# Configure storage dir, LLM / Embedding API, and inspect memories via independent TUI
target/release/agent-memory-tui --state-dir .agent-channel

# Optional: override memory directory and expose loopback HTTP API for GUI clients
target/release/agent-channel serve --roster roster.json --memory-dir ~/my-agent-memory --admin-http 127.0.0.1:7788
```

## Contribute

See the [agent manual](AGENT.md) and the [GitHub branch and release workflow](docs/github.md). Run `cargo test --locked --release` to exercise access through the Unix socket and MCP.
