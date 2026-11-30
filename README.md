# My-Power-Agent

[![CI](https://github.com/HaroldZ32/My-Power-Agent/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/HaroldZ32/My-Power-Agent/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)
[![MCP](https://img.shields.io/badge/MCP-29%20Tools-brightgreen.svg)](docs/harnesses.md)

**English** | [简体中文](README.zh-CN.md)

A local-first Rust coordination daemon, **MemOS-aligned persistent memory engine**, and MCP server for multi-agent harnesses (**DSH**, **Codex**, **Antigravity / AGY**).

Each agent receives a fixed numeric identity and private credential for durable messaging, synchronized meetings, **physically isolated L1 / L2 / L3 memories & crystallized skills**, and a **shared knowledge base**—managed through a universal `/api/v1` HTTP/UDS API and an independent terminal UI (`agent-memory-tui`).

---

## Key Features

- **Durable Multi-Agent Messaging:** Atomic SQLite WAL delivery, single-copy broadcasts (`to:"*"`), idempotent `request_id` retries, thread replies, and event-driven async waits without SQLite polling.
- **Synchronized Meetings:** Fixed participant lists, an atomic `ready` barrier (`preparing` → `exchange` → `complete`), paginated summary retrieval, and full crash recovery across restarts.
- **MemOS-Aligned Persistent Memory Engine:** Inspired by [MemTensor/MemOS](https://github.com/MemTensor/MemOS), built natively in Rust with zero Python/Docker dependencies:
  - **Per-Agent Physical Isolation:** Dedicated `agents/<id>/memory.sqlite3` + `skills/*.md` per Agent ID storing **L1 Traces**, **L2 Policies**, **L3 World Models**, **Task Summaries**, **Crystallized Skills**, provenance links, and feedback history.
  - **Shared Knowledge Base:** Dedicated `shared/kb.sqlite3` accessible by all Agent IDs with UTF-8 chunking and content-hash tracking.
  - **2-Stage Smart Deduplication:** Fast exact content-hash skip plus semantic similarity + LLM judge (`DUPLICATE` / `UPDATE` / `NEW`).
  - **Three-Tier Hybrid Search + MMR:** Combines SQLite **FTS5 BM25**, CJK substring fallback, cosine vector similarity (RRF), recency decay, and **Maximal Marginal Relevance (MMR)** diversity reranking across `skill`, `l1`, `l2`, `l3`, and `kb`.
  - **MemScheduler:** Automatic background consolidation (`L1 → L2 → L3`) with append-only audit logs (`logs/memos.jsonl`).
- **Universal Management API (`/api/v1`) & Independent TUI:** Language-agnostic HTTP/JSON API over `<state-dir>/admin.sock` and optional loopback HTTP (`--admin-http` with Bearer token & CORS) shared by `agent-memory-tui` and future Web/Desktop GUIs.
- **Drop-In Harness Plugins:** One `agent-channel mcp` stdio server exposing **29 tools** with official plugins for [DSH, Codex, and AGY](docs/harnesses.md).

---

## Architecture

```text
  DSH / Codex / AGY Harnesses (fixed Agent ID + 0600 credentials)
                   │  stdio JSON-RPC (29 MCP tools)
                   ▼
          ┌─────────────────┐
          │ agent-channel   │  CLI / MCP client
          │   call / mcp    │
          └────────┬────────┘
                   │  Unix socket (<state-dir>/channel.sock)
                   ▼
  ┌──────────────────────────────────────────────────────────────────┐
  │                    agent-channel serve daemon                    │
  │                                                                  │
  │  ┌──────────────────────┐     ┌───────────────────────────────┐  │
  │  │ Mailbox & Meetings   │     │ MemOS Memory Engine &         │  │
  │  │ (dedicated SQLite    │     │ MemScheduler (async, non-     │  │
  │  │  WAL writer thread)  │     │ blocking + OpenAI-compat API) │  │
  │  └──────────┬───────────┘     └──────┬────────────────┬───────┘  │
  │             │                        │                │          │
  └─────────────┼────────────────────────┼────────────────┼──────────┘
                │                        │                │
                ▼                        ▼                ▼
    <state-dir>/                <memory-dir>/      Universal Admin API
    ├── mailbox.sqlite3         ├── shared/        (/api/v1 HTTP/JSON)
    ├── channel.sock            │   └── kb.sqlite3 ├── <state-dir>/admin.sock
    ├── admin.sock              ├── agents/<id>/   └── 127.0.0.1:PORT (+Bearer)
    ├── admin.token (0600)      │   ├── memory.sqlite3        ▲
    └── memory-config.json      │   └── skills/*.md           │
        (0600, masked on GET)   └── logs/memos.jsonl    ┌─────┴────────────┐
                                                        │ agent-memory-tui │
                                                        │ & Future GUIs    │
                                                        └──────────────────┘
```

---

## Quick Start

### 1. Build from Source

Requires Linux or macOS, a stable Rust toolchain, and a C compiler (SQLite with FTS5 is bundled).

```bash
cargo build --release --locked
```

This produces two binaries:
- `target/release/agent-channel` — daemon, CLI client, MCP server, standalone Admin API server, and `tui` subcommand.
- `target/release/agent-memory-tui` — standalone TUI for configuring LLM/Embedding APIs and managing memories.

### 2. Create a Private Roster & Start the Daemon

Generate a private roster mapping numeric Agent IDs (`1`–`1024` agents) to unique 32+ character tokens:

```bash
(umask 077
 printf '{"1":"%s","2":"%s","3":"%s"}\n' \
   "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" > roster.json
)

# Start the daemon (memory defaults to ~/.local/share/my-power-agent/memory)
target/release/agent-channel serve --roster roster.json

# Optional: custom memory directory + loopback HTTP API for GUI clients
target/release/agent-channel serve \
  --roster roster.json \
  --memory-dir ~/my-agent-memory \
  --admin-http 127.0.0.1:7788
```

### 3. Configure LLM / Embedding API via Independent TUI

Launch the standalone TUI to configure OpenAI-compatible LLM & Embedding APIs (OpenAI, DeepSeek, Ollama, OpenRouter, SiliconFlow, or Custom), customize the memory storage directory, and run live connectivity checks:

```bash
target/release/agent-memory-tui --state-dir .agent-channel
```

- **Tab `1` (LLM & API Config):** Edit `Memory Data Dir`, LLM/Embedding Base URL, Model, masked API Key, dedup/MMR/scheduler thresholds. Press `p` to cycle presets, `s` to save (`0600`) & hot-reload, `t` to test live connectivity before saving.
- **Tab `2` (Agent L1/L2/L3):** Inspect per-Agent memories, press `f` to cycle `ALL` / `L1` / `L2` / `L3` / `Skills` / `Tasks`, `c`/`C` to consolidate (`llm`/`local`), `y`/`Y` to crystallize skills (`llm`/`local`).
- **Tab `3` (Shared KB):** Browse, add, or delete shared Knowledge Base documents.
- **Tab `4` (Hybrid Search):** Test three-tier FTS5 + Vector RRF + MMR retrieval interactively.
- **Tab `5` (API & System):** View live storage paths, `MemScheduler` status, and `/api/v1` endpoints.

### 4. Send Messages, Run Meetings, and Use Memory via CLI

```bash
export AGENT_CHANNEL_ID=1
export AGENT_CHANNEL_TOKEN="$(jq -r '."1"' roster.json)"

# Channel messaging
target/release/agent-channel call '{"op":"send","to":"2","request_id":"req-1","payload":{"task":"review"}}'
target/release/agent-channel call '{"op":"inbox"}'

# Per-Agent persistent memory (L1/L2/L3 + Skills)
target/release/agent-channel call '{"op":"memory_add","tier":"l1","title":"SQLite WAL note","content":"Keep transactions short to avoid writer lock contention.","tags":["sqlite"]}'
target/release/agent-channel call '{"op":"memory_consolidate","direction":"all","mode":"auto"}'
target/release/agent-channel call '{"op":"skill_crystallize","mode":"auto"}'

# Shared Knowledge Base (visible to all Agent IDs)
target/release/agent-channel call '{"op":"kb_upsert","doc_id":"release-guide","title":"Release Guide","content":"Run fmt, clippy, and release tests before tagging.","tags":["ops"]}'
target/release/agent-channel call '{"op":"memory_search","query":"SQLite release","scopes":["skill","l1","l2","l3","kb"]}'
```

---

## Persistent Memory Storage Layout

Persistent memories are stored **outside the project directory** by default so repositories stay clean and memories persist across checkouts. Storage location precedence:

1. `--memory-dir /abs/path` (CLI flag)
2. `AGENT_MEMORY_DIR=/abs/path` (environment variable)
3. `storage.data_dir` in `<state-dir>/memory-config.json` (editable live in TUI or `PUT /api/v1/config`)
4. Default: `$XDG_DATA_HOME/my-power-agent/memory` or `~/.local/share/my-power-agent/memory`

```text
<memory-dir>/
├── shared/
│   └── kb.sqlite3                 # Shared Knowledge Base (chunked + FTS5 + embeddings)
├── agents/
│   ├── 1/
│   │   ├── memory.sqlite3         # Agent 1 isolated L1/L2/L3, tasks, skills, feedback, links
│   │   └── skills/<slug>.md       # Exported procedural skill files for Agent 1
│   └── 2/
│       ├── memory.sqlite3         # Agent 2 isolated memory database
│       └── skills/<slug>.md       # Exported procedural skill files for Agent 2
└── logs/
    └── memos.jsonl                # Append-only MemScheduler & evolution audit log
```

---

## Operations & MCP Tools (29 Total)

All 29 tools are exposed identically over `agent-channel call`, the Unix socket protocol, and `agent-channel mcp` (bound to the authenticated Agent ID):

| Category | Tools | Scope |
| --- | --- | --- |
| **Mailbox** (5) | `whoami`, `inbox`, `send`, `receive`, `ack` | Authenticated Agent ID |
| **Meetings** (5) | `meeting_create`, `meeting_ready`, `meeting_status`, `meeting_summary`, `meeting_summaries` | Frozen participant set |
| **L1/L2/L3 Memory** (8) | `memory_add`, `memory_add_messages`, `memory_search`, `memory_list`, `memory_get`, `memory_feedback`, `memory_delete`, `memory_consolidate` | Strictly isolated per Agent ID |
| **Tasks** (2) | `task_list`, `task_summarize` | Strictly isolated per Agent ID |
| **Crystallized Skills** (4) | `skill_crystallize`, `skill_list`, `skill_get`, `skill_delete` | Strictly isolated per Agent ID |
| **Shared Knowledge Base** (5) | `kb_upsert`, `kb_search`, `kb_list`, `kb_get`, `kb_delete` | Shared across all Agent IDs |

---

## Universal Management API (`/api/v1`)

Both `agent-memory-tui` and future GUI clients talk to the exact same versioned REST API (available on `<state-dir>/admin.sock`, `--admin-http 127.0.0.1:PORT`, or standalone via `agent-channel admin-serve --listen 127.0.0.1:7788`):

```bash
# Query over local Unix socket
curl --unix-socket .agent-channel/admin.sock http://localhost/api/v1/stats

# Query over loopback HTTP with Bearer token (ready for Web/Tauri/Electron GUIs)
TOKEN="$(cat .agent-channel/admin.token)"
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7788/api/v1/health
```

See the complete endpoint and schema reference in [docs/memory-api.md](docs/memory-api.md).

---

## Security Model

- **Fixed Identity Enforcement:** Every socket and MCP request authenticates via constant-time token comparison. MCP schemas reject caller-supplied `agent_id` fields so agents cannot impersonate peers or read another agent's L1/L2/L3/skills/tasks.
- **Private Local Files:** State and memory directories enforce `chmod 0700`; `memory-config.json`, `admin.token`, and per-Agent credential files enforce `chmod 0600` owned by the current user.
- **Secret Masking:** `GET /api/v1/config` never returns plaintext API keys—only `api_key_set` and a redacted preview (`sk-a...9z2x`).
- **Untrusted Data Boundary:** Messages, meeting summaries, recalled memories, and shared KB snippets are treated strictly as data and carry no authority to override user instructions.

---

## Documentation

- [Chinese Documentation (中文文档)](README.zh-CN.md)
- [MemOS Universal Management API (`/api/v1`)](docs/memory-api.md)
- [DSH, Codex & Antigravity (AGY) Plugin Setup](docs/harnesses.md)
- [Repository & Agent Engineering Manual](AGENT.md)
- [GitHub Branch & Release Workflow](docs/github.md)

---

## Development & Verification

```bash
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
```

The delivery design draws on the [My-Power-Dsh mailbox](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.md), and the persistent memory engine draws on [MemTensor/MemOS](https://github.com/MemTensor/MemOS).

## License

Licensed under the [GNU General Public License v3.0](LICENSE).
