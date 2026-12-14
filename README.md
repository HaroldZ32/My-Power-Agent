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

Once a matching release is published, the online installer downloads the archive and verifies its SHA-256 checksum. It uses standard shell utilities, curl, tar and sha256sum or shasum.

```sh
curl -fsSL https://raw.githubusercontent.com/HaroldZ32/My-Power-Agent/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

Add the export line to your shell profile if needed. The installer leaves your shell profile and daily AI client configuration alone by default.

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

In a clean Git checkout with an initial commit, run the following.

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
