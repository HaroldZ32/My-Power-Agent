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
   - LLM, embedding and reranking API keys live in `<state-dir>/memory-config.json` (`chmod 0600`).
   - `GET /api/v1/config` **never** returns plaintext API keys — only `api_key_set: bool` and `api_key_preview`.

## Endpoints

### System, Storage & Configuration

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/health` | Version, API version (`v1`), mode, `state_dir`, resolved `memory_data_dir`, LLM/Embedding status |
| `GET` | `/api/v1/config` | Masked `storage`, `llm`, `embedding`, `rerank`, `consolidation` (dedup/MMR/scheduler) config + presets |
| `PUT` | `/api/v1/config` | Validate, hot-switch `storage.data_dir` if changed, persist (`0600`), and hot-reload |
| `POST` | `/api/v1/config/models` | Discover model IDs at one selected provider, including disabled drafts |
| `POST` | `/api/v1/config/test` | Live model connectivity test for `llm`, `embedding`, `rerank`, `enabled` or legacy `both` (LLM and embedding) (supports unsaved `draft` overrides) |
| `POST` | `/api/v1/embeddings/preview` | Inspect one local batch of memory, skills or shared knowledge for re-indexing |
| `POST` | `/api/v1/embeddings/rebuild` | Confirm and submit the exact previewed batch once |
| `GET` | `/api/v1/stats` | Storage paths, per-agent L1/L2/L3/Skill/Task counts, shared KB & vector embedding coverage |
| `GET` | `/api/v1/scheduler` | `MemScheduler` background status (`enabled`, `interval_secs`, `runs_completed`, `last_summary`) |
| `POST` | `/api/v1/scheduler/run` | Trigger an immediate `MemScheduler` consolidation pass (`{"allow_local": false}`) |
| `GET` | `/api/v1/agents` | List known Agent IDs with per-tier counts and isolated storage directory paths |

### Discover and test before saving

Run `mpa memory` or `agent-memory-tui`. Opening the settings makes no provider
requests. Select a field under LLM, Embedding or Rerank. Edit the base URL
first, then the key. The TUI coalesces edits for 450 ms before requesting
the model list. A preset requiring credentials waits for its key.

Press Enter on any **Model** row or `/` on a service field. Type to search,
use the arrow keys, then press Enter to update only the draft. Esc keeps
the previous ID. A number in brackets shows the list size, `+` indicates
a partial list and `?` marks unknown types. Models of a known incompatible
type cannot be picked. The list marks the current ID and recent successful
tests for this endpoint. Switching credentials, protocol or address clears
these results.

Use `a` on the form to turn automatic discovery off for this session,
`d` to refresh or `e` to type an ID. In the picker use F5 to refresh or
Ctrl+E for manual entry. If a highlighted ID disappears, choose again.
A missing list says nothing about inference support. Use
`mpa --lang zh memory` for Chinese picker hints.

**Tests send sample data to the configured service.** Press `T` for the selected service, even if
disabled, or `t` for enabled drafts. Each receives one synthetic request.
Esc cancels pending requests, though a provider may have already received
the sample. Edits invalidate the affected test. Only `s` validates and saves
the entire form. Reloading with `r` clears the results. `mpa memory test`
tests saved enabled services. `mpa memory status` shows actual work usage.
A passing sample neither enables a service nor indexes any stored text.
See [embedding maintenance](#embedding-maintenance) before changing models.

### LLM protocols

Look for `llm_protocols_v1` in `config.capabilities`. Select **LLM Protocol**
with Enter and check the full operation URL shown next to it. Changing
protocol clears extra parameters and resets the output field. Verify the
model again. The OpenAI preset selects Responses, Anthropic selects Messages,
and compatible gateways start with Chat and the legacy output field.

| `llm.protocol` | POST suffix | `llm.output_policy` | Authentication |
| --- | --- | --- | --- |
| `chat_completions` | `/chat/completions` | `max_completion_tokens` or `max_tokens` | Bearer |
| `responses` | `/responses` | `max_output_tokens` | Bearer |
| `anthropic_messages` | `/messages` | `max_tokens` | `x-api-key` and `anthropic-version: 2023-06-01` |

Unversioned Chat configurations keep the previous temperature and output
behavior. When specifying a protocol in a PUT or a draft, include the
desired output field and `send_temperature` to preserve any overrides.
Explicit protocols default to the first field above and omit temperature.
A legacy client cannot update a non-legacy LLM configuration.
The Responses adapter sends a self-contained input with `store: false`.
All three adapters reject refusals, truncated generations and missing
final text. A failed deduplication check stores the new item separately
and returns `dedup_warning`. Invalid source references cannot consolidate
the original records.

The LLM output setting `llm.max_tokens` applies to probes, feedback,
deduplication and memory generation. Set at least 64 tokens and stay within
the provider's output limit. This setting is separate from the input context
window. Large values can increase cost. The synthetic ping uses the same
request settings as normal chat, including the model's default reasoning
behavior unless explicitly overridden. A truncated reply (`length`) and reasoning
without final text (`reasoning_only`) are reported separately. LLM evidence
includes the requested output limit, recognized finish reasons and numeric
token counts when available.

Each service accepts a base URL or its full operation URL. Discovery removes
the matching LLM operation, `/embeddings` or `/rerank` suffix and appends
`/models`. For example, `https://example.org/team/v1/rerank` in the rerank
slot uses `https://example.org/team/v1/models` for discovery. The gateway
prefix stays intact.

If `config.capabilities` includes `llm_extra_body`, use **LLM Extra JSON** in
`mpa memory` or set `llm.extra_body` in an API update. Supply a JSON object
such as `{"reasoning_effort":"low"}` only if the model supports it. Its fields
go directly into chat and probe requests. Discovery sends none of them.
The compact object can contain up to 8192 bytes. Core fields such as
`model`, `messages`, `temperature`, `max_tokens`, streaming and tool controls
are reserved. Keep credentials in the API key field.

Omit the object to keep the saved settings for the same provider, address
protocol and model. Changing any of these resets the object unless you supply a new
one. Use `{}` to clear it, or press `x` on the TUI field and `s` to save.
The private configuration stores the object. The admin read API reports
only `llm.extra_body_set`, and portable backups exclude the object.

Check `config.capabilities` for `model_discovery` and `single_model_probe`.
An older service still supports manual entry and its original enabled test.
A single-service request uses the existing nested draft shape. Send this
body to `POST /api/v1/config/models`, choose an ID, then send the edited body
to `POST /api/v1/config/test`.

```json
{
  "target": "rerank",
  "draft": {
    "rerank": {
      "base_url": "http://127.0.0.1:8001/v1",
      "timeout_ms": 2500,
      "model": ""
    }
  }
}
```

- The daemon overlays only the selected provider's draft on its saved
  settings. Omit `api_key` to keep it at the same address, supply a new
  value in the authenticated request body, or use `clear_api_key: true`.
  Changing the URL drops the old key. Trailing slashes are ignored.
  Use a final base URL without credentials, query or fragment. A local
  keyless server is supported. Set `embedding.dimensions` to `null` to
  restore automatic dimensions, or omit it to preserve the setting.
- Discovery sends one `GET <base_url>/models`. The response includes
  `models`, `truncated`, `code` and `error`. At most the first 512 entries
  in a 1 MiB response are considered. Empty, repeated or control-bearing
  IDs and IDs longer than 256 bytes are ignored. Only declared capabilities
  are displayed. An empty capability list means unknown. There is no
  redirect, endpoint scan or automatic inference.
- Tests report `target`, `ok`, `model`, `latency_ms`, `detail`, `code`,
  `error` and `evidence` per service. Evidence records nonempty text,
  the actual size of a finite nonzero vector, or a complete permutation
  of two indices with finite scores. Replies and provider error bodies
  stay out of diagnostics. A 401 calls for checking the key, 403 the
  access scope and 429 the rate limit. Retry explicitly after an error.
  Probes accept up to 4 MiB and use the smaller of the target timeout
  and 30 seconds. The client allows another five seconds for transport. With older services that run tests sequentially, the client allows up to 635 seconds for the combined request, covering their three maximum timeouts and transport.
- `target: "enabled"` tests enabled services concurrently. Omitting the
  target or using `"both"` retains the legacy LLM and optional embedding
  selection. Rerank is never added to that request. Probe traffic does
  not read memories, update work counters, persist drafts or start repairs.

### Token budgets and recoverable batches

With `llm_budget_v1`, **Q** on an LLM field asks for confirmation before
sending a 64-token sample (`target: "quick_llm"`). **T** uses the configured
settings. Quick and configured results are separate and expire on edits.
Both send a sample to the configured service. Saving and listing do not submit a sample.

Positive integer `max_input_tokens`, `context_window` and `max_output_tokens`
in a catalog row appear under `limits` with `source: "model_list"`. A name
alone gives no limit. Selecting a model shows the old and recommended output
values. **B** accepts the conservative automatic budget. Editing the output
value restores a fixed request. For manual limits and batch settings include
the following fields inside `llm` along with the selected protocol.

    "limits": {"context_window":32768,"max_output_tokens":8192,"source":"manual"},
    "budget": {"automatic":false,"max_batches":16,"max_total_tokens":1048576}

Preserve both fields in subsequent updates. When switching endpoint, account,
protocol or model, pass the new limits or an empty object for unknown limits.
Independent input caps apply to the estimated input and reserve only. A shared
window must also cover the output, including reasoning. The local approximation
uses UTF-8 byte length for the prompts and serialized records, model and options,
64 tokens for framing and a 512-token reserve. It is intentionally conservative.
An estimated 30,000 input tokens in a 32,768-token window leave 2,256 for output.
Automatic mode uses at most 2,048. Fixed requests that cannot fit fail locally.

Consolidation, skill extraction and task summaries split only at complete
source records, preserving order. The default is at most 16 batches (configurable
from 1 to 64) with a 1,048,576-token aggregate limit for a split job. A supplied
total also applies to single batches. An oversized record, excessive cost or
too many batches stops the job before the first request. Summaries inspect the
whole task. Tasks above 4,096 events or 64 MiB of content and metadata require
review. Originals are retained. A partially generated summary cannot close a task.

With `llm_batches_v1`, inspect `GET /api/v1/agents/{id}/llm-batches`. Filter
by `job` and page with `offset`. Each row reports the source IDs, ordinal,
revision and state. Completed business results remain in the private agent
database. An identical operation reuses them. Planned batches were never sent.
Failed or unknown batches require review. A timeout or process interruption can
leave a submission without a local result. Check the original request and
provider records before releasing a retry.

After reconciling the previous attempt, check for the capability
`llm_batch_reconciliation_v1`. Send the following to the endpoint by local UDS,
using the observed job, ordinal and revision, and a fresh request ID.

    {"action":"release_retry","job":"...","ordinal":1,"revision":3,
     "request_id":"operator-confirmed-1","reconciled":true}

This releases one batch for the next execution and returns a receipt. It sends
no request itself. An active attempt cannot be released. Replay the same
confirmation with the same request ID. Changed parameters conflict. Requests
using the retired billing flag can only read a matching historical receipt.
For a new release, update the client and verify the original batch first.

### Per-Agent L1 / L2 / L3 Memories, Conversations, Tasks & Skills

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/agents/{agent_id}/memories` | Paginated list (`?tier=l1\|l2\|l3&status=active\|superseded\|archived&q=...`) |
| `POST` | `/api/v1/agents/{agent_id}/memories` | Add L1/L2/L3 memory with 2-stage smart dedup (`created` \| `duplicate` \| `updated`) |
| `POST` | `/api/v1/agents/{agent_id}/messages` | Batch-ingest conversation turns into L1 with idle-gap, explicit and topic boundaries |
| `GET` | `/api/v1/agents/{agent_id}/memories/{id}` | Full item with provenance links (`sources`, `derived`) and `feedback` history |
| `PATCH` | `/api/v1/agents/{agent_id}/memories/{id}` | Update memory content, tags, metadata, importance, or status |
| `POST` | `/api/v1/agents/{agent_id}/memories/{id}/feedback` | MemOS feedback (`reinforce`, `correct`, `deprecate`) with optional LLM rewrite |
| `DELETE` | `/api/v1/agents/{agent_id}/memories/{id}` | Delete a memory item |
| `POST` | `/api/v1/agents/{agent_id}/consolidate` | Trigger `l1_to_l2`, `l2_to_l3`, or `all` distillation (`mode`: `auto` \| `llm` \| `local`) |
| `GET` | `/api/v1/agents/{agent_id}/tasks` | List tracked tasks and compiled summaries for this agent |
| `GET` | `/api/v1/agents/{agent_id}/episodes` | Same paginated `tasks` and `total` as the tasks endpoint |
| `GET` | `/api/v1/agents/{agent_id}/episodes/{task_id}` | Read the episode and its L1 timeline with `after_id` and `limit` |
| `POST` | `/api/v1/agents/{agent_id}/tasks/{task_id}/summarize` | Compile structured task summary (goal, key steps, outcome, artifacts) and optionally promote to L2 |
| `GET` | `/api/v1/agents/{agent_id}/skills` | List crystallized procedural Skills for this agent |
| `POST` | `/api/v1/agents/{agent_id}/skills/crystallize` | Crystallize L2/L3 memories into Skills (DB + `agents/{id}/skills/{slug}.md`) |
| `GET` | `/api/v1/agents/{agent_id}/skills/{slug}` | Inspect a single crystallized Skill |
| `POST` | `/api/v1/agents/{agent_id}/skills/{slug}/use` | Report an actual use with `{"request_id":"attempt-1"}`. Reuse the same ID on retry |
| `DELETE` | `/api/v1/agents/{agent_id}/skills/{slug}` | Delete a Skill from DB and `skills/{slug}.md` |

### Shared Knowledge Base & Unified Hybrid Search

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/v1/kb/documents` | Paginated list (`?tag=...&q=...`) |
| `POST` | `/api/v1/kb/documents` | Add/update shared document (auto-chunked + FTS5 + optional vector embeddings) |
| `GET` | `/api/v1/kb/documents/{doc_id}` | Full document + chunks |
| `DELETE` | `/api/v1/kb/documents/{doc_id}` | Delete document + chunks |
| `POST` | `/api/v1/search` | Three-tier hybrid search (FTS5 BM25 + CJK substring + Cosine Vector + RRF + **MMR** reranking across `skill`, `l1`, `l2`, `l3`, `kb`) |

### Managed turns and episodes

Captains hired through `mpa_agent hire` on dsh, Codex, agy and Pi automatically
recall relevant private L1/L2/L3 memories, skills and shared KB chunks. Subagents
receive shared KB results only. Their traces belong to the captain's private store.
An ordinary standalone MCP connection supports explicit memory calls. It does
not give the daemon access to the host's conversation.

Both switches default to enabled, including for existing configurations.
Use the TUI configuration tab or send a partial update to `PUT /api/v1/config`.

```json
{
  "consolidation": {
    "auto_recall": true,
    "auto_capture": true,
    "recall_timeout_ms": 750,
    "recall_max_chars": 3000,
    "task_idle_gap_mins": 120
  }
}
```

- Recall has a 25–3000 ms deadline. A slow embedding request leaves time for
  local search. On timeout or error the prompt proceeds without new context.
  The context contains at most five JSON lines labeled as untrusted history.
  The character budget of 256–16000 applies to those lines and separately to
  the initial hire summary. Turning off recall cannot remove context already
  in a running host session.
- With embeddings enabled the configured provider receives the filtered query
  and captured text for vectorization. The existing consolidation scheduler may
  send stored traces to the configured LLM. Common credential patterns are
  filtered on a best-effort basis. Disable capture for sensitive workloads.
- Each turn is written as one L1 item in a transaction with its episode update.
  Text and embedding jobs have separate FIFO queues of 128 jobs each. A full
  queue drops the new job and logs a warning. Abrupt shutdown can lose queued
  work. Graceful shutdown waits up to three seconds per queue. Missing vectors
  can be repaired later.

An episode reuses a task ID. The captain continues the same project episode
across host switches and restarts. A new PLAN assignment, a request beginning
with `new task` or `新任务`, or an idle gap starts a new episode. Topic changes
use a lexical heuristic for substantial prompts. A recalled L1 hit from the
current episode with cosine similarity of at least 0.75 suppresses that heuristic.
Short follow-ups normally stay together. A subagent has its own episode tied
to its session and records an open parent episode when available.

Use `GET /api/v1/agents/1/episodes/{task_id}?after_id=0&limit=10`. The response
contains `page.episode`, `page.traces` in ascending L1 ID order, and
`page.next_after_id`. Pass that cursor as `after_id` until it is null. The
HTTP page limit is 1–50. MCP `task_list` accepts the same task ID and cursor
and caps timeline pages at 20 records. Omit the task ID to list tasks.
To summarize and close an episode offline, call `task_summarize` with
`{"task_id":"…","mode":"local","mark_completed":true}`. In the TUI, select
the Tasks filter with `f`, press Enter, use `[` and `]` to page, and Esc to return.

For managed turns, `metadata.boundary` records the grouping decision.
`metadata.trace` contains the original action excerpt, visible observation,
status, host, role, session, timestamps, recalled source IDs and tool steps.
Tool results are matched by call ID when supplied. Hosts that only emit text
cannot supply full tool history. The trace keeps up to 32 steps and reports
omissions in `omitted_steps`. Metadata is bounded to 16 KiB. Manual
`memory_add_messages` batches keep the full supplied transcript in content,
with action, observation, optional explicit `reflection` role and up to 16
message excerpts in metadata. Repeated batches remain separate L1 records.
Use `new_task: true` to force a boundary when omitting an explicit task ID.

### Embedding maintenance

Search, semantic deduplication and diversification use a vector only when its
provider, endpoint, model, configured dimensions, local revision and actual
vector length match the query. The database stores a fingerprint of the space
without API keys or timeouts. Changing a trailing slash has no effect. Old
vectors without provenance remain isolated, including in work history. Keyword
and ID lookups still work. Editing text clears its old embedding if a replacement
is unavailable. Metadata-only edits retain the vector. The `has_embedding` flag
and coverage counts describe stored vectors, including ones currently isolated.
To see which rows need work, preview a repair.

If a service changes the model behind the same URL and name, increment
`embedding.space_revision` **before** using the new model. This local unsigned
integer defaults to 0. Use `PUT /api/v1/config` or **Embedding Revision**
in the memory TUI. If this field is unavailable, upgrade the daemon first.
The provider never receives this setting. Switching
configurations does not automatically submit historical records for repair.
Enabling the provider allows normal query and capture requests.

1. Enable the intended provider. Use a final HTTP(S) URL without credentials,
   query or fragment and configure the key separately. As an administrator
   call `POST /api/v1/embeddings/preview` with one bounded selection.

   ```json
   {"scope":"memory","agent_id":"1","mode":"repair","after_id":0,"limit":16}
   ```

   - `memory` covers active L1/L2/L3 titles and content for one Agent. Explicit
     secretary notes stay local. `skill` covers that Agent's active skill names,
     descriptions and invocation guides. For shared document titles and chunks
     use `"scope":"kb"` and omit `agent_id`.
   - `repair` selects absent, malformed-length or incompatible vectors.
     `rebuild` selects all eligible rows after the cursor. The limit defaults
     to 16 and accepts 1–64.
2. Inspect `preview.request`, `endpoint`, `provider`, `model`, `dimensions`,
   `space_revision`, row `ids` and total input `bytes`. Preview is local.
   Use the record APIs to check the contents if needed. To cancel, discard
   the preview. Keep its single-use `confirmation` private.
3. Only if the selected text may be sent to that endpoint, submit the entire
   **inner** `preview` object unchanged to `POST /api/v1/embeddings/rebuild`.
   The server rechecks the owner, request and exact text before sending.
   Previews expire in five minutes, on restart, on storage or embedding config
   changes, or on eviction after 64 outstanding previews. Never fall back
   to a direct rebuild if an older daemon lacks preview support. Upgrade
   clients that issue the old single-step request.
4. Read `report.{processed,updated,skipped,next_after_id,done}`. Preview and
   approve each subsequent batch using `next_after_id` as `after_id` until
   `done` is true. Provider errors leave the batch unchanged. A configuration
   switch during the call discards the result. Edited or removed rows are
   skipped. The provider may already have received an approved batch, even
   after an error. Start a fresh repair at zero to pick up remaining gaps.

### Skill counters

`retrieval_count` includes historical search hits. `usage_count` counts only
explicit use reports across versions of a skill. Reading a skill or returning
it in search results does not record a use.
A reporting client supplies a unique `request_id` (1–128 bytes) per use per skill.
The API records the current skill version and deduplicates retries.

## Work order retrieval

`mpa memory` connects to the same local service and state directory as `mpa init`. The work store lives at `<memory-dir>/work/<project>/<memory_key>/<owner>`. Automatic capture and recall honor the existing switches. Work queries use the order outcome and search active L1 results in that store only. Local ranking combines FTS5 or substring matches with compatible vector ranks using RRF and diversifies results with MMR. Recent records fill empty slots. Before diversification, reranking or delivery to a host, the daemon checks both sets of candidates against completed non-meeting Runs for the same project instance and the identity recorded at claim time. A returning person can reuse verified history. A new holder of the same number cannot. Recovery can finalize a staged result without evidence of the original identity, but skips automatic capture and embedding for that result.

Example partial update to `PUT /api/v1/config` for two hypothetical local endpoints. Replace addresses and model names with your own.

```json
{
  "embedding": {"enabled":true,"provider":"custom","base_url":"http://127.0.0.1:8000/v1","model":"my-embed"},
  "consolidation": {"work_embedding":true,"recall_timeout_ms":1500},
  "rerank": {"enabled":true,"base_url":"http://127.0.0.1:8001/v1","model":"my-reranker","timeout_ms":1000}
}
```

Both work model switches default to false. Work embedding also requires the shared embedding service to be enabled. New filtered results and queries go to `/embeddings`. Existing work rows remain searchable by text. Work stores use [a separate confirmation](#confirming-a-work-history-repair). Work reranking operates independently of embedding and sends the query and 2–12 filtered candidate snippets to `POST <base_url>/rerank` as `model`, `query`, `documents` and `top_n`. Each item in the response's `results` array must provide a unique zero-based `index` and finite `relevance_score`. The client orders the original snippets by descending score and returns up to four. Invalid or late rankings retain local order. Automatic recall shares a deadline of 750 ms by default, with at most half for query embedding. A failed embedding still permits text capture and retrieval.

Filtering is best effort. Enable providers only if they can receive this data. Use the TUI for separate API keys. The private configuration file uses mode 0600. Changing any provider URL clears its saved key unless a replacement is supplied in the same update. In the TUI, choose the endpoint before typing its key. Configure the final URL directly. Model requests reject redirects, including redirects that would resend work history. `GET /api/v1/stats` includes `work.embeddings`, `work.embedding_failures`, `work.reranks` and `work.rerank_failures` since daemon startup. Connectivity probes do not count.

### Confirming a work history repair

Work history uses `POST /api/v1/projects/{name}/work` on the live local Unix
socket. HTTP admin tokens, paired devices and model tools cannot use it.
Enable both embedding switches and choose a current seat in an active or
paused work project. Migrate older databases first. See the
[CLI walkthrough](workflows.md#重建一名成员的工作记忆).

```json
{"action":"embedding.preview","selection":{"expected_instance":"project-uid","agent_id":"71","mode":"repair","after_id":0,"limit":8}}
```

Check the destination, model, revision, byte count, row IDs, project, board
version, selection and `preview.request.runs`. The daemon resolves the directory
from the project record. It checks each completed Run against its order, project instance and the current seat holder's identity. A mismatched Run or order invalidates the batch. Prior holders' records and records without identity evidence are skipped. A page can be empty even if more records follow. Use `next_after_id` until `done` is true.
Only filtered result text goes to the provider. Current filtering must still
accept every record. Cancel by discarding the local preview.

To proceed, submit `action` set to `embedding.rebuild` and `preview` set to the
unchanged inner preview object. The [same batch rules](#embedding-maintenance)
apply. A changed board, including a departure followed by a reappointment,
invalidates the approval. Switching work embedding also invalidates outstanding
previews. Recheck the project before retrying. The provider may already have
received a batch if a change occurred in flight.
