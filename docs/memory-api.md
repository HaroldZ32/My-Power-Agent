# MemOS Universal Memory Management API (`/api/v1`)

`agent-channel` exposes a language-agnostic local HTTP/JSON management API for the MemOS persistent memory engine. Both the independent TUI (`agent-memory-tui`) and future GUI clients (Web, Tauri, Electron, native desktop) connect to this exact same interface.

## Storage Layout (Outside Project Workspace)

By default, persistent memories are stored **outside the repository/working directory** under `$XDG_DATA_HOME/my-power-agent/memory` (or `~/.local/share/my-power-agent/memory`). Users can override this location via:

1. CLI flag `--memory-dir /absolute/path/to/memory`
2. Environment variable `AGENT_MEMORY_DIR=/absolute/path/to/memory`
3. Persistent config `storage.data_dir` (editable live in `agent-memory-tui` or `PUT /api/v1/config`)

Inside the configured `<memory-dir>`, shared knowledge and per-Agent memories are physically separated:

```text
<memory-dir>/
├── shared/
│   └── kb.sqlite3              # Shared Knowledge Base (all Agent IDs)
├── agents/
│   ├── 1/
│   │   ├── memory.sqlite3      # Agent 1 isolated L1/L2/L3, tasks, skills, feedback, links
│   │   └── skills/*.md         # Agent 1 crystallized reusable skill files
│   └── 2/
│       ├── memory.sqlite3      # Agent 2 isolated L1/L2/L3, tasks, skills, feedback, links
│       └── skills/*.md         # Agent 2 crystallized reusable skill files
└── logs/
    └── memos.jsonl             # Append-only MemScheduler & evolution audit log
```

## Transports & Security

1. **Local Unix Domain Socket (Always Enabled in `serve`):**
   - Path: `<state-dir>/admin.sock` (`chmod 0700` state directory).
   - Speaks standard HTTP/1.1 + JSON (`curl --unix-socket .agent-channel/admin.sock http://localhost/api/v1/health`).

2. **Loopback HTTP REST Server (GUI-Ready):**
   - Enable on the main daemon:
     ```bash
     agent-channel serve --roster roster.json --admin-http 127.0.0.1:7788
     ```
   - Or run standalone without a channel roster:
     ```bash
     agent-channel admin-serve --listen 127.0.0.1:7788 --memory-dir ~/.local/share/my-power-agent/memory
     ```
   - Protected by a 32-byte hex Bearer token automatically generated at `<state-dir>/admin.token` (`chmod 0600`).
   - CORS headers are enabled for local Web/Tauri/Electron GUI clients.

3. **Secret Handling:**
   - LLM and Embedding API keys live in `<state-dir>/memory-config.json` (`chmod 0600`).
   - `GET /api/v1/config` **never** returns plaintext API keys — only `api_key_set: bool` and `api_key_preview`.

## Endpoints

### System, Storage & Configuration

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/health` | Version, API version (`v1`), mode, `state_dir`, resolved `memory_data_dir`, LLM/Embedding status |
| `GET` | `/api/v1/config` | Masked `storage`, `llm`, `embedding`, `consolidation` (dedup/MMR/scheduler) config + presets |
| `PUT` | `/api/v1/config` | Validate, hot-switch `storage.data_dir` if changed, persist (`0600`), and hot-reload |
| `POST` | `/api/v1/config/test` | Live LLM and/or Embedding connectivity test (supports unsaved `draft` overrides) |
| `GET` | `/api/v1/stats` | Storage paths, per-agent L1/L2/L3/Skill/Task counts, shared KB & vector embedding coverage |
| `GET` | `/api/v1/scheduler` | `MemScheduler` background status (`enabled`, `interval_secs`, `runs_completed`, `last_summary`) |
| `POST` | `/api/v1/scheduler/run` | Trigger an immediate `MemScheduler` consolidation pass (`{"allow_local": false}`) |
| `GET` | `/api/v1/agents` | List known Agent IDs with per-tier counts and isolated storage directory paths |

### Per-Agent L1 / L2 / L3 Memories, Conversations, Tasks & Skills

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/agents/{agent_id}/memories` | Paginated list (`?tier=l1\|l2\|l3&status=active\|superseded\|archived&q=...`) |
| `POST` | `/api/v1/agents/{agent_id}/memories` | Add L1/L2/L3 memory with 2-stage smart dedup (`created` \| `duplicate` \| `updated`) |
| `POST` | `/api/v1/agents/{agent_id}/messages` | Batch-ingest conversation turns into L1 with automatic idle-gap task boundary detection |
| `GET` | `/api/v1/agents/{agent_id}/memories/{id}` | Full item with provenance links (`sources`, `derived`) and `feedback` history |
| `PATCH` | `/api/v1/agents/{agent_id}/memories/{id}` | Update memory content, tags, metadata, importance, or status |
| `POST` | `/api/v1/agents/{agent_id}/memories/{id}/feedback` | MemOS feedback (`reinforce`, `correct`, `deprecate`) with optional LLM rewrite |
| `DELETE` | `/api/v1/agents/{agent_id}/memories/{id}` | Delete a memory item |
| `POST` | `/api/v1/agents/{agent_id}/consolidate` | Trigger `l1_to_l2`, `l2_to_l3`, or `all` distillation (`mode`: `auto` \| `llm` \| `local`) |
| `GET` | `/api/v1/agents/{agent_id}/tasks` | List tracked tasks and compiled summaries for this agent |
| `POST` | `/api/v1/agents/{agent_id}/tasks/{task_id}/summarize` | Compile structured task summary (goal, key steps, outcome, artifacts) and optionally promote to L2 |
| `GET` | `/api/v1/agents/{agent_id}/skills` | List crystallized procedural Skills for this agent |
| `POST` | `/api/v1/agents/{agent_id}/skills/crystallize` | Crystallize L2/L3 memories into Skills (DB + `agents/{id}/skills/{slug}.md`) |
| `GET` | `/api/v1/agents/{agent_id}/skills/{slug}` | Inspect a single crystallized Skill |
| `DELETE` | `/api/v1/agents/{agent_id}/skills/{slug}` | Delete a Skill from DB and `skills/{slug}.md` |

### Shared Knowledge Base & Unified Hybrid Search

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/kb/documents` | Paginated list (`?tag=...&q=...`) |
| `POST` | `/api/v1/kb/documents` | Add/update shared document (auto-chunked + FTS5 + optional vector embeddings) |
| `GET` | `/api/v1/kb/documents/{doc_id}` | Full document + chunks |
| `DELETE` | `/api/v1/kb/documents/{doc_id}` | Delete document + chunks |
| `POST` | `/api/v1/search` | Three-tier hybrid search (FTS5 BM25 + CJK substring + Cosine Vector + RRF + **MMR** reranking across `skill`, `l1`, `l2`, `l3`, `kb`) |
