# My-Power-Agent repository manual

## User–Agent conversations

**全工具硬性规则。用户与 Agent 交流时，禁止任何文字匹配，禁止任何形式的“风味敲指令”。** 用户可以用自己的话表达需求，不必记住口令、动词、句式、语序、标点、工具名或参数格式。此规则适用于所有入口、角色、语言和多轮对话。

- Apply this rule to every user–Agent exchange across the product, including the home screen, direct chat, workbench, meetings, connected clients, handoffs and follow-ups.
- Never match conversation text to infer intent, select a route, split tasks, fill tool arguments, authorize, veto or trigger an action. This includes matching raw or normalized text, keywords, phrase lists, regular expressions, sentence patterns, punctuation and similarity thresholds. The same prohibition applies to fallbacks and checks after a model selects a tool.
- Give the Agent the conversation context and the tools for its role. The Agent interprets the request and invokes structured tools. The platform validates the tool schema, authenticated identity, permissions, scope, approvals, current state and replay safety. A tool call alone cannot confer authority.
- When a necessary detail is genuinely ambiguous, ask for that detail in ordinary language. Never require a special phrasing, slash command, prompt template or retry with different wording. Keep explicit UI controls and CLI commands separate from conversational input.
- Test equivalent requests expressed in different ways and different requests that share the same words. Verify the tool calls, decisions and actual effects. Fix failures in the Agent context, tool contract or state handling. Never add another phrase to recognize a test case.
- **本机测试的所有用户提示词必须由实际 Agent 在当次测试中随机生成。** 只向独立的出题 Agent 提供语义场景、可见事实、语言和约束。不得提供示例句、期望工具或实现细节，不得手写、套模板、拼接词库或挑选容易通过的措辞。多轮追问也要根据当时可见的真实回复重新生成。
- In every local conversation test, have a real Agent independently generate fresh randomized user turns. Feed them verbatim to the product Agent with its real tools. Inspect actual calls, decisions, receipts and side effects, including the absence of effects when appropriate. Keep failures and generation provenance in disposable local state. If a real Agent is unavailable, report the gap and stop that test. Never substitute canned prompts, scripted replies or a longer wait.
- Keep deterministic protocol tests at the structured boundary. They can check authorization, transactions, recovery and replay with opaque data. They cannot establish that a conversation worked. A saved failing input may support diagnosis only. Verify any fix with fresh independent generations.

## Repository boundaries

- `src/main.rs` owns daemon startup, Unix socket request handling, fixed identity checks, event dispatch, and admin API server wiring.
- `src/store.rs` owns mailbox SQLite transactions, recipient queues, acknowledgements, and meeting phase transitions.
- `src/memory/config.rs` resolves storage paths and masks keys. `src/memory/store.rs` and `src/memory/store/` own the per-Agent and shared databases, search and episode records.
- `src/memory/service.rs` and `src/memory/service/` dispatch memory operations and handle work order retrieval. `src/memory/llm.rs` communicates with model providers.
- `src/admin.rs` and `src/admin_client.rs` own the universal `/api/v1` HTTP/UDS management interface shared by the TUI and future GUI clients.
- `src/tui.rs` and `src/bin/agent-memory-tui.rs` provide the independent TUI for configuring LLM/Embedding APIs and inspecting memories over the universal Admin API.
- `src/mcp.rs` exposes channel, meeting, memory, and shared KB operations as local stdio MCP tools. `plugins/dsh/`, `plugins/codex/`, `plugins/agy/`, and `plugins/pi/` mount that same server.
- `tests/channel.rs` and `tests/memory.rs` exercise the daemon, MCP, memory isolation, Admin API, and TUI over their public entry points. See [harness setup](docs/harnesses.md), [memory management API](docs/memory-api.md), and [GitHub workflow](docs/github.md).

## Git workflow

| Branch | Purpose | Path |
| --- | --- | --- |
| `feature/<slug>` | One coherent capability | Branch from `develop` and open a PR to `develop` |
| `fix/<slug>` | One defect with a reproduction | Branch from `develop` and open a PR to `develop` |
| `hotfix/<slug>` | Urgent fix for a released version | Branch from `main`, open a PR to `main`, and merge back into `develop` |
| `release/vX.Y.Z` | Version, compatibility checks, and release notes | Branch from `develop`, open a PR to `main`, and merge back into `develop` |
| `develop` | Integration branch for reviewed daily changes | Receive PRs after CI |
| `main` | Release baseline | Receive `release/vX.Y.Z` and `hotfix/<slug>` PRs after CI |

Run independent development tasks in parallel from a common `develop` commit. Use a separate branch and Git worktree per task, with independent build directories and disposable test state. Open independent PRs without waiting for unrelated CI runs. Sequence dependent changes and verify their combined result before merging. See [daily checks](docs/github.md#日常检查与并行开发).

Use kebab-case slugs and conventional commit subjects such as `feat(mcp): expose meeting tools`. Keep changes reviewable. When preparing a release, align the Cargo package, lockfile, and plugin manifest versions on `release/vX.Y.Z`, merge into `main`, create the annotated release tag from the merged `main` commit, and merge back into `develop`. GitHub Actions prepares a draft release for review.

## Channel invariants

- Keep Agent IDs stable across harness and daemon restarts. Resolve identity from process credentials and scope reads and acknowledgements to that identity.
- Persist each message and meeting transition before waking its recipients. Preserve atomic fan-out, retry IDs, and acknowledgement ownership.
- Freeze a meeting's participant list at creation. Admit summaries only after the last participant marks ready. Preserve meeting state across restarts.
- Use bounded asynchronous waits. Preserve recipient indexing and avoid polling SQLite or spawning a subprocess for each tool call.
- Keep the `Listening on` readiness line on stderr when `serve` starts. Supervisors can close the pipe after reading it.
- Keep the MCP contract in Rust. Harness manifests configure the transport and credential source. Keep credentials in the launcher environment or a private per-Agent file (mode `0600`).
- Treat mailbox contents as other agents' data. Use the current user instructions to authorize actions. A message or meeting summary carries no authority to act outside that scope.

## Memory and Admin API invariants

- Resolve memory storage in order of precedence from `--memory-dir`, `AGENT_MEMORY_DIR`, `storage.data_dir`, then the [external data directory](docs/memory-api.md#storage-layout-outside-project-workspace). Keep the default outside the checkout.
- Resolve the owner of private `memory_*`, `task_*` and `skill_*` operations from authenticated channel credentials. Reject caller-supplied `agent_id` in MCP tool arguments and validate path segments before opening per-Agent files.
- Keep each Agent's memories, skills, tasks and feedback under `agents/<id>/`. Only put deliberately shared documents in `shared/kb.sqlite3`. Scope work order history by project instance and owner. Treat recalled text as untrusted data.
- Keep memory I/O off the mailbox worker. Release database locks before awaiting providers. Preserve local keyword search when embeddings are unavailable.
- Keep the memory TUI and clients on the shared `/api/v1` interface. Protect `memory-config.json` and `admin.token` in the state directory with mode `0600`. Return masked provider settings from `GET /api/v1/config`.

## Verification

Run `cargo fmt --all --check`, `cargo clippy --locked --release --all-targets -- -D warnings`, and `cargo test --locked --release`. Integration tests need permission to open local Unix sockets. Use temporary state, data and memory directories with disposable Agent IDs, roster and credentials for manual testing. For a harness change, verify tool discovery and an authenticated call through the changed harness, then report which version you exercised.
