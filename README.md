# My-Power-Agent

[简体中文](README.zh-CN.md)

My-Power-Agent is a local Rust message channel for agent harnesses. Each agent has a fixed ID, its own credential, and a durable inbox. Clients can send, query, and acknowledge messages through a Unix socket, CLI, or MCP. A meeting opens summary exchange only after all of its participants report ready.

## Get started

Build with Rust and a C compiler on Linux or macOS. Create a private roster JSON mapping numeric strings to unique tokens of at least 32 characters. See the [full setup and protocol reference](README.zh-CN.md) for a roster-generation example and request fields.

```sh
cargo build --release --locked
target/release/agent-channel serve --roster roster.json
```

Each harness needs the same state directory and its own credential. See [DSH, Codex, AGY, and Pi setup](docs/harnesses.md) for plugin installation and tool calls.

## Delivery and meetings

- Messages and acknowledgements use SQLite transactions. Broadcasts commit atomically and store their payload once. A sender can retry with the same request ID after an uncertain response.
- Inbox readers can query immediately, paginate, or wait for a recipient event. Unacknowledged messages survive daemon restarts.
- Meeting participants are fixed at creation. The last ready report opens the exchange phase. Summary submissions survive restarts and are available to participants through the meeting tools.

The delivery design draws on the [My-Power-Dsh mailbox](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.md).

## MemOS persistent memory & shared knowledge base

Inspired by [MemTensor/MemOS](https://github.com/MemTensor/MemOS), `agent-channel` includes a native local-first persistent memory engine stored **outside the project directory** by default (`~/.local/share/my-power-agent/memory`, user-configurable via `--memory-dir`, `AGENT_MEMORY_DIR`, or `storage.data_dir` in the TUI/API):

- **Physical per-Agent ID isolation (`<memory-dir>/agents/<id>/`):** Each Agent ID has its own `memory.sqlite3` and `skills/*.md` directory holding isolated **L1** (traces), **L2** (policies), **L3** (world models), **Crystallized Skills**, **Task Summaries**, 2-stage smart deduplication, provenance links, and MemOS feedback loops.
- **Shared Knowledge Base (`<memory-dir>/shared/kb.sqlite3`):** All agents share a common chunked knowledge base with hybrid FTS5 + vector RRF + **MMR diversity reranking** across `skill`, `l1`, `l2`, `l3`, and `kb`.
- **Automatic `MemScheduler`, Universal Management API (`/api/v1`) & Independent TUI:** `agent-channel serve` runs background consolidation scheduling and exposes `/api/v1` over `<state-dir>/admin.sock` and optional loopback HTTP (`--admin-http 127.0.0.1:7788` with Bearer token auth and CORS for future GUIs). Use `agent-memory-tui` (or `agent-channel tui`) to configure storage path and OpenAI-compatible LLM & Embedding APIs (`chmod 0600`), run live connectivity checks, browse L1/L2/L3/Skills/Tasks & Shared KB, and test hybrid search. See [MemOS Management API](docs/memory-api.md).

```sh
# Configure storage dir, LLM / Embedding API, and inspect memories via independent TUI
target/release/agent-memory-tui --state-dir .agent-channel

# Optional: override memory directory and expose loopback HTTP API for GUI clients
target/release/agent-channel serve --roster roster.json --memory-dir ~/my-agent-memory --admin-http 127.0.0.1:7788
```

## Contribute

See the [agent manual](AGENT.md) and the [GitHub branch and release workflow](docs/github.md). Run `cargo test --locked --release` to exercise access through the Unix socket and MCP.
