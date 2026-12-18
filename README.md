# My-Power-Agent

[简体中文](README.zh-CN.md)

Give a team a goal in plain language. A leader delegates work, members work in their own checkouts, and you review the evidence before accepting a delivery. The local service keeps the queue when you close your terminal.

## Install

The **Linux x86_64** release includes Git for local repositories and Node. It runs on a clean Debian 12 slim or Ubuntu 24.04 image without a compiler, package manager, Python or a preinstalled AI client. The macOS package requires Git and the appropriate runtime. All AI clients are installed separately by the user.

Download the binary archive for your platform from [Releases](https://github.com/HaroldZ32/My-Power-Agent/releases). On Linux, run the following from your downloads directory.

```sh
mkdir -p mpa-release
tar -xzf agent-channel-Linux-x86_64.tar.gz -C mpa-release
cd mpa-release
./mpa install
export PATH="$HOME/.local/bin:$PATH"
```

The online installer downloads the latest archive for your platform and verifies its SHA-256 checksum. It uses standard shell utilities, curl, tar and sha256sum or shasum.

```sh
curl -fsSL https://raw.githubusercontent.com/HaroldZ32/My-Power-Agent/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

Add the export line to your shell profile if needed. The installer leaves your shell profile and daily AI client configuration alone by default.

For changes in a source checkout, use `./install.sh --from-source --no-plugins`. Running `./install.sh` alone downloads the latest published release.

## First steps

Run **`mpa`** in a terminal to open **Conversation**. Press `/` and jump to **Get started**, then select **Try a sample** to practice requesting changes and accepting a delivery without an account, model calls or project changes.

| Keys | Action |
| --- | --- |
| ↑ ↓ / Enter | Select an item and act on it |
| ← → / Tab | Switch between Conversation and Settings |
| P / I | Pick or add a project / write to the secretary |
| `/` | Jump to messages, matters, tasks, reports or team members |
| PgUp / PgDn | Scroll long details |
| R / L | Refresh data / switch languages |
| Esc / Q | Cancel a dialog, interrupt a model reply or return to Conversation / quit |

Type paths, goals and replies directly in the input field. Enter continues, Esc cancels. Press Y to approve a confirmation dialog. Use 80 × 24 or larger for side-by-side panes. Narrow terminals stack the panes vertically.

**Settings** lets you select a secretary or manager host, choose a model, open memory settings and pair project devices. Reading records works offline. Use `mpa --legacy` to switch back to the classic console. See the [shared conversation protocol](docs/conversation.zh-CN.md) for device permissions and resuming a conversation in the browser.

The dashboard uses Simplified Chinese for Chinese locales and English otherwise. Use `mpa --lang en` or `mpa --lang zh` for one invocation, or add `export MPA_LANG=en` or `export MPA_LANG=zh` to your shell profile.

### Give the team a task

1. Press P, select **Add project** and enter a folder such as `~/projects/app` or `.` for the current directory. Empty folders get a Git repository. Existing repositories import committed files only.
2. Press `/` and jump to **Team**. Select an installed AI client you have signed in to and confirm. You can add the project first and press R after installing a client.
3. Press `/` and jump to **Tasks and evidence**. Select **New task** and describe the goal. Try “Read the README and cite the startup steps. Leave files unchanged.”
4. Review the queue, select **Enable auto-run** and press Y. **Tasks and project context go to your provider and may incur charges.** Auto-run stays on after you quit. Choose **Stop auto-run** to prevent further claims. Current tasks can finish.

## How to step in as Agent 0

**Agent 0 is you.** Both `mpa` and `mpa 0` open the same dashboard. You need no separate agent or token. The leader delegates and reviews subtasks. You set goals and review deliveries. Use `/` and choose **Get started** for guidance.

### Example — prioritize mobile while the team builds a home page

Jump to **Tasks and evidence**, stop auto-run, press R to refresh and select the leader’s task. Review the goal, criteria and evidence in the detail pane. Enter shows available actions.

| State | What you can do |
| --- | --- |
| Queued | Check the goal. To change the original order use the advanced revision instructions below. Adding a task creates a separate order. |
| In progress | Wait for this run to finish. The dashboard cannot inject instructions into an active run. |
| Blocked | Inspect blockers and resolve dependencies or required approvals. |
| Waiting for input or work | If the leader asks which layout to prioritize, answer “Mobile first, preserve the desktop layout.” If waiting on a member, a reply is usually unnecessary. |
| Ready for review | Choose **Request changes** and ask for mobile tests, or **Accept delivery** and enter a review note. Acceptance does not merge code. |
| Failed | Check the error, login and workspace before choosing **Retry task**. |

Answers, changes and retries normally requeue the task. If auto-run is on, work can resume immediately. If off, review the whole queue before enabling it again.

### Inbox and Team

- Use `/` and select **Questions, reports and proposals**. Select a pending question and press Enter to reply to the resident leader. Text replies grant no Git permissions. Check **Tasks and evidence** for deliveries.
- **Ask assistant** uses the selected host or defaults to Codex and may incur charges. Read the proposed operation before choosing approve or reject. Approval applies the operation. If you see `stale_work_version`, refresh and request a fresh proposal.
- **Team** shows on-demand team members. Projects with a resident leader offer **Message leader**. Delivery confirms a queued message. Use task actions for on-demand teams.

### Changing the original goal

To change the goal or acceptance criteria of an on-demand task, stop new claims with `mpa -p app stop`. Set `export AGENT_CHANNEL_STATE_DIR="${AGENT_CHANNEL_STATE_DIR:-$HOME/.local/state/my-power-agent}"` and run `mpa_project work --name app '{"action":"list"}'`. Wait for related runs to finish. Replace the task ID and top-level board version in this example. Use a unique request ID for each new change.

```sh
mpa_project work --name app '{"action":"revise","id":"WO-REPLACE","outcome":"Prioritize mobile while preserving the desktop layout","acceptance":"Provide evidence for both layouts","version":12,"request_id":"homepage-mobile-1"}'
mpa -p app status
```

Review the returned `affected` IDs. Revision reopens the task and downstream dependents, clearing their current results, commits and notes while retaining history. Drafts remain drafts. If the version changed, refresh and review the new state. Restart only after reviewing the queue and potential charges.

## Optional shell commands

Use `mpa --help` for shell commands or `mpa 0 "status app"` to run one console command. The separate browser desk still requires HTTP and device pairing.

```sh
mpa init --local ~/projects/app ~/projects/api
mpa projects
mpa -p app init codex
mpa -p app task "Design a home page and propose acceptance criteria"
mpa -p app status
```

Missing paths and empty directories get a Git repository and an empty first commit. Existing projects import the current local HEAD and its history. Staged, modified and untracked files stay in the original directory. For a nonempty directory without a commit, commit the intended files first. Repeating setup keeps the existing team and hub.

Open `mpa memory` to configure retrieval. Use `mpa memory status` for work model call counters and `mpa memory test` to probe enabled services with sample data. Model use is optional and may incur charges. See [work order retrieval](docs/memory-api.md#work-order-retrieval).

## Try the queue without a model account

```sh
cd "$HOME"
mpa demo
cd mpa-demo
mpa status
```

The demo creates a sample repository, starts the local service and sets up an empty queue. No AI client is selected. If the directory already exists, enter it and run `mpa status`.

## Connect your own AI client

Install and sign in to one of `codex`, `dsh`, `agy` or `pi`. Run `mpa doctor` to see which clients are available. With a single client you can use the commands below. With several, specify your choice, for example `mpa init codex`.

```sh
mpa init
mpa task "Read README.md and explain the sample with one exact quote. Leave all files unchanged."
mpa status
```

Look for two agents and a **READY** order with a `WO-` ID.

**Starting execution sends task context to your provider and may incur charges.** This setting also applies to future tasks until you run `mpa stop`. Only enable it in trusted projects.

```sh
mpa start
mpa status
```

- **RUNNING** means an agent has started. Run `mpa status` again for updates.
- **WAITING** or **LOCKED** shows a question or dependency. If the leader needs your input, use `mpa answer ID "your answer"`.
- **SUBMITTED** includes evidence. Check the README quote, then copy the suggested `mpa accept` or `mpa rework` command with the actual ID. Acceptance does not merge code.
- **FAILED** includes a reason. Check provider access and the workspace before using `mpa retry ID`.

For a single trial, run `mpa stop` once the leader submits. In-flight tasks can finish. You can still review and accept submissions.

## Bring your own project

In an empty directory or a Git checkout with a commit, run the following.

```sh
mpa doctor
mpa init
mpa task "List the startup commands and cite the files that document them. Do not change any files."
mpa status
```

If several tools are available, pick one with `mpa init pi`, `mpa init codex`, `mpa init agy` or `mpa init dsh`. The check detects executables only. Sign in before starting work. Running init again keeps your existing team. Run `mpa start` when the queue looks right.

The short commands identify projects by Git root and keep state under `~/.local/state/my-power-agent` by default. See `daemon.log` there for startup failures. To use the advanced CLIs against the same daemon, set `export AGENT_CHANNEL_STATE_DIR="$HOME/.local/state/my-power-agent"` or keep your existing absolute override. Run `mpa_project list` to see project names.

See [plugin setup and resident teams](docs/harnesses.md), [work orders and the project desk](docs/workflows.md) and the [channel protocol](README.zh-CN.md). Developers can build explicitly with `./install.sh --from-source`.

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
