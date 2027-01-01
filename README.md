<div align="center">

<img src="docs/assets/logo.svg" alt="My-Power-Agent Logo" width="124" height="124" />

# My-Power-Agent

**Local-first multi-agent orchestration, snapshot isolation, controlled delivery, and MemOS persistent memory — with you in charge as Agent 0.**

[![Release](https://img.shields.io/github/v/release/HaroldZ32/My-Power-Agent?style=flat-square&color=056657&label=Release)](https://github.com/HaroldZ32/My-Power-Agent/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/HaroldZ32/My-Power-Agent/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/HaroldZ32/My-Power-Agent/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/github/license/HaroldZ32/My-Power-Agent?style=flat-square&color=0d7a68&label=License)](LICENSE)
[![Rust 2021](https://img.shields.io/badge/Rust-2021-dea584?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%7C%20macOS-152e33?style=flat-square)](#install)
[![Protocol](https://img.shields.io/badge/Protocol-MCP%20%C2%B7%20UDS%20%C2%B7%20HTTP-238873?style=flat-square)](#architecture)

**English** | [简体中文](README.zh-CN.md)

[Highlights](#highlights) · [Architecture](#architecture) · [Quick Start](#quick-start) · [Dashboard](#terminal-dashboard) · [Agent 0](#how-to-step-in-as-agent-0) · [MemOS Memory](#memos-persistent-memory--shared-knowledge-base) · [Docs](#documentation)

</div>

---

Give a team a goal in plain language. A read-only **Leader** breaks work into atomic tasks, **Members** execute in isolated checkouts or ephemeral snapshots, and **you (Agent 0)** review the evidence before approving any delivery. Everything persists in a local Rust daemon backed by SQLite WAL — close your terminal and come back anytime without losing queues, conversations, or memory.

## Highlights

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/helm.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>Agent 0 Control &amp; Continuous Secretary</strong><br/>
      Run <code>mpa</code> for a bilingual 1-on-1 chat UI: the local Secretary directly inspects staff directory, per-appointment configs, and host-discoverable models (even from an empty profile catalog), tracks open matters across restarts, reads project records directly, and presents secretary-led changes for review. Private memories remain isolated by agent identity. Switch to the project workbench with <code>/desk</code>, or pair a browser/phone over HTTP <code>/desk</code> with scoped device permissions.
    </td>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/snapshot.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>Project Snapshots &amp; Isolated Runs</strong><br/>
      Preview and import plain directories (no <code>.git</code> required) or exact Git commits. Each run executes in a clean ephemeral workspace guarded by <code>write_paths</code>.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/delivery.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>Controlled Multi-Target Delivery</strong><br/>
      Promote one verified project version, then independently review and approve exports to a local folder, <code>.tar</code> archive, local Git branch, or GitHub PR — never auto-merged.
    </td>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/harnesses.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>Mix-and-Match AI Harnesses</strong><br/>
      Combine <strong>Codex</strong>, <strong>DSH</strong>, <strong>AGY</strong>, and <strong>Pi</strong> in the same team over one unified local Rust stdio MCP server. Bring your own installed AI clients with zero lock-in.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/memory.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>MemOS Persistent Memory &amp; Shared KB</strong><br/>
      Per-Agent physically isolated L1/L2/L3 memory tiers, task episodes, and crystallized skills, plus a shared knowledge base with FTS5 + vector RRF + MMR search and <code>mpa memory</code> TUI.
    </td>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/recovery.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>Durable Channel, Backups &amp; Handover</strong><br/>
      Transactional SQLite WAL mailbox, barrier-synced Meeting Mode, offline storage preflight, verified backups, isolated restore, and signed machine-to-machine handover.
    </td>
  </tr>
</table>

## Architecture

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-light.svg" />
    <img src="docs/assets/architecture-light.svg" alt="My-Power-Agent System Architecture" width="100%" />
  </picture>
</p>

### Supported AI Harnesses & Binaries

All AI clients are installed and signed in to separately by you — the installer never downloads or forces a specific vendor.

| Harness | Runtime Adapter | Notes |
| --- | --- | --- |
| **Codex** | `app-server` | On-demand teams, snapshots, and optional daily plugin (`plugins/codex/`) |
| **DSH** | ACP host | Managed teams, snapshots, and optional daily plugin (`plugins/dsh/`) |
| **AGY** | ACP / Gemini API | Supports explicit Gemini API key (`MPA_AGY_GEMINI_KEY_FILE`, mode `0600`) for snapshot runs |
| **Pi** | Native extension | On-demand teams, snapshots, and optional daily plugin (`plugins/pi/`) |

Installing My-Power-Agent places **5 Rust binaries** in `~/.local/bin`:

| Binary | Role |
| --- | --- |
| `mpa` | Interactive Conversation & Settings TUI (`mpa` / `mpa 0`), quick project CLI, demo, and `mpa doctor` maintenance |
| `agent-channel` | Local daemon (`serve`), stdio MCP server (`mcp`), standalone Admin API (`admin-serve`), and low-level `call` CLI |
| `agent-memory-tui` | Standalone TUI (`mpa memory`) for MemOS provider setup, connectivity tests, and memory/KB inspection |
| `mpa_project` | Advanced project, work order, snapshot, secretary, conversation, knowledge, and delivery CLI |
| `mpa_agent` | Advanced agent lifecycle CLI (`spawn`, `hire`, `list`) for custom and resident teams |

---

## Quick Start

### Install

> [!IMPORTANT]
> **Pause writes and verify a backup before upgrading to 0.7.1.** The minimum writer versions are unchanged from 0.7.0 at 54 for the mailbox, 3 for private and work memory, and 2 for shared knowledge. Upgrading from 0.6.0 raises the mailbox minimum from 53 to 54. Keep a compatible copy and [test the restore](docs/storage-preflight.zh-CN.md) in a separate directory.

> **Development builds** require mailbox writer **63**. Pause writes, verify a backup with the original program and rehearse the upgrade on an isolated copy. Experimental format 58 supports read-only preflight. Keep the original program and backup for rollback. Never lower the writer version or use an older program to write to an upgraded mailbox. See [storage preflight](docs/storage-preflight.zh-CN.md) and [recovery](docs/recovery.zh-CN.md).

- **Linux x86_64** prebuilt archives bundle local **Git** and **Node** and run on clean Debian 12 slim or Ubuntu 24.04 containers with no compiler, Python, or preinstalled AI client.
- **macOS** archives require local Git and the appropriate runtime.

#### Online Installer (Recommended)

Downloads the latest archive for your platform and verifies its SHA-256 checksum (requires `sh`, `curl`, `tar`, and `sha256sum` or `shasum`):

```sh
curl -fsSL https://raw.githubusercontent.com/HaroldZ32/My-Power-Agent/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

#### Offline Archive

Download the archive for your platform and its matching `.sha256` file from [GitHub Releases](https://github.com/HaroldZ32/My-Power-Agent/releases). Run these commands in the download directory to verify and install it.

```sh
(
  asset="agent-channel-$(uname -s)-$(uname -m).tar.gz"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c "$asset.sha256"
  else
    shasum -a 256 -c "$asset.sha256"
  fi &&
    mkdir mpa-release &&
    tar -xzf "$asset" -C mpa-release &&
    cd mpa-release &&
    ./mpa install
) && export PATH="$HOME/.local/bin:$PATH"
```

<details>
<summary><strong>Build from source or customize install flags</strong></summary>

The installer leaves your shell profile and daily AI client configuration untouched by default. Add `export PATH="$HOME/.local/bin:$PATH"` to `~/.bashrc` or `~/.zshrc` if needed.

```sh
# Build and install local changes from a source checkout (requires Rust + C compiler)
./install.sh --from-source --no-plugins

# Inspect PATH and installed AI clients without modifying anything
./install.sh --check-only

# Opt into daily plugins for standalone AI client sessions
./mpa install --interactive
```

In a source checkout, `./install.sh` downloads the latest published release. In an unpacked release, the same script installs the local files.

On Linux the installer drains a changed, locally managed daemon, verifies a private backup next to the state directory, then restarts and checks the installed program. Busy resident sessions and execution jobs defer the upgrade. Retry the installation after they finish. Pass `--no-restart` to keep the current process. Restart manually managed services separately.

</details>

### 1. Try Without an AI Account (Zero Cost)

You can explore the entire review and approval workflow with **no AI client, account, model calls, or project changes**:

- **Interactive sandbox**: Run `mpa`, press `/`, jump to **Get started**, and choose **Try a sample** to practice requesting changes and accepting a delivery.
- **CLI sample queue**:
  ```sh
  cd "$HOME"
  mpa demo
  cd mpa-demo
  mpa status
  ```
  This creates a sample repository, starts the local daemon, and prepares an empty queue. If `~/mpa-demo` already exists, enter it and run `mpa status`.

### 2. Connect Your AI Client & Run a Task

Install and sign in to any of `codex`, `dsh`, `agy`, or `pi`, then run `mpa doctor` to verify detection:

```sh
mpa doctor
mpa init                 # or pick explicitly: mpa init codex | dsh | agy | pi
mpa task "Read README.md and explain the sample with one exact quote. Leave all files unchanged."
mpa status
```

Confirm you see two agents and a `READY` order with a `WO-` ID before enabling execution.

> [!WARNING]
> **Cost & privacy notice:** Running `mpa start` (or enabling auto-run in `mpa`) sends task context to your model provider and may incur charges. Auto-run stays active for future tasks until you run `mpa stop`. Only enable it in trusted projects.

```sh
mpa start
mpa status
```

| Queue State | What It Means & Next Step |
| --- | --- |
| `READY` / `RUNNING` | Queued or actively executing. Run `mpa status` again to check progress |
| `WAITING` / `LOCKED` | Waiting on a dependency or your input. Reply with `mpa answer ID "your answer"` when prompted |
| `SUBMITTED` | Evidence is ready for review. Inspect it, then run `mpa accept ID "note"` or `mpa rework ID "note"` (acceptance does not merge code) |
| `FAILED` | Check the error, client login, and workspace, then run `mpa retry ID` |

For a single trial, run `mpa stop` once the leader submits. In-flight tasks can finish, and you can still review and accept submissions.

### 3. Bring Your Own Project

In an empty folder or a Git repository with at least one commit:

```sh
mpa doctor
mpa init
mpa task "List the startup commands and cite the files that document them. Do not change any files."
mpa status
```

Or import any plain folder (without initializing `.git`) or a specific commit via **read-only snapshots**:

```sh
mpa init --snapshot-store my-app ~/projects/my-app
```

Review the paths and exclusions. To confirm, repeat the command and append `--confirm` followed by the digest from the preview.

> [!TIP]
> - Default state lives under `~/.local/state/my-power-agent` (check `daemon.log` for startup issues); managed data and memory default to `~/.local/share/my-power-agent`.
> - To use `mpa_project` against the same daemon, set `export AGENT_CHANNEL_STATE_DIR="$HOME/.local/state/my-power-agent"` and run `mpa_project list`.
> - For **AGY** snapshot runs, export `MPA_AGY_GEMINI_KEY_FILE` pointing to an absolute path of a user-owned `0600` key file before starting the daemon. This opts managed AGY sessions into Gemini API billing — see [AGY setup and loopback rehearsal](docs/harnesses.md#守护进程中的-gemini-api-登录).

---

## Terminal Dashboard

Run **`mpa`** (or **`mpa 0`**) in an interactive terminal to open **Conversation**, [**Work**](docs/work-overview.md), [**People**](docs/people.md) and **Settings**. Press **G** from a project or team to open [project groups](docs/groups.md). Use an 80 × 24 or larger terminal for side-by-side panes (narrow windows stack vertically).

Choose a secretary model in **Settings**, then type a message and press Enter. You can talk before creating a project. The heading shows the recipient. Their model receives your words and eligible recent history. Project records, work orders and old direct messages stay separate.

New personal messages use Dispatch v2. Upgrade the daemon and terminal together. An older client can retrieve a matching receipt but cannot start work from an unversioned message. See the [protocol and retry guide in Chinese](docs/dispatch-v2.zh-CN.md).

Try **“Hire two new developers for the login project. Use Codex for both and keep the other defaults.”** Review the proposed people, accounts, roles and work that could start immediately. You can change or decline the plan. If a model cannot use the relevant tool, its text alone cannot create an approval or change your team.

| Keys | Action |
| --- | --- |
| Enter / Ctrl+N | Send to the current person / insert a newline. Bracketed paste never submits |
| `/links`, `/suggest` | Open verified work from the secretary conversation and return with Esc. A suggestion fills the editor. Edit it and press Enter to send |
| PgUp / PgDn, Ctrl+F | Read older messages and fold individual long messages, tool logs or receipts. In direct messages use Ctrl+K and search for `fold` |
| Ctrl+D / Esc | Switch conversations / return to the secretary from an idle contact. Each person has a separate draft |
| Ctrl+O / `/pending` | Reopen a question, a request for permission or a proposed change. Choose with the mouse or a number and confirm with Enter. Esc defers |
| Ctrl+L / `/history` | Hide earlier messages in this conversation / bring them back. Pending requests remain available |
| `/profile` / `/org-chat` | Choose a personal chat profile or an organization default for contacts without their own profile |
| `/receipts` | Search this person’s recorded tool results and decisions by message or tool name. Viewing a receipt makes no new call |
| `/revoke` | End this chat session’s permissions |
| F8 | Toggle terminal selection and copy. Set `MPA_MOUSE=off` before starting to disable mouse capture |
| / or Ctrl+K | Search commands, including /chat, /ask, /tasks and /settings |
| `/project` / Tab | Select or add a project / switch pages without losing your draft |
| `/desk` / `/home` | Open the local workbench / return to one-to-one chat |
| `/dm` | Open the separate [direct mailbox](docs/direct-messages.zh-CN.md). Ctrl+A acknowledges a message. Ctrl+X revokes idle replies |
| Ctrl+B / `/briefing` | Read a [return briefing](docs/briefings.zh-CN.md). Press Enter to choose an item and see its available actions |
| `/scope` / `/coordinate` | Review [write requests](docs/work-scope.zh-CN.md) or [conflicts across delegated projects](docs/manager-coordination.zh-CN.md) |
| Ctrl+Y / Y in the project workbench | Inspect a staffing or settings proposal / confirm the reviewed step |
| Ctrl+G / `/theme` | Expand goal progress / preview terminal colors |
| A on the Work page | Ask about the current work item, open group or project-scoped person |
| ? / Shift+Tab | Show help with an empty draft / switch to the previous page |
| Esc | Browse activity, dismiss a preview or interrupt the current model reply |
| I or Esc while browsing | Resume typing |
| ↑ ↓ / Enter while browsing | Select an item and inspect its actions |
| PgUp / PgDn | Scroll details and receipts |
| Ctrl+R / Ctrl+C | Refresh or reconnect / quit. In browse mode R, L and Q refresh, change language and quit |
| `/exit` | Type it in the empty home prompt and press Enter, or select it from Ctrl+K. This closes the console and leaves background work running. Pasting the command or entering a partial match won't quit |

### Permissions and project work

A question settles a missing detail. It grants no permission. A read request shows the tool, model and scope. Allow once or, where available, allow the same scope in this session for 15 minutes. A refusal blocks repeat requests for that scope. An approval covers only the displayed revision. Review the additional calls and destination before you start work or publish a delivery. **Stop remaining steps** blocks pending writes under that delivery approval. Check the receipt for any operation already sent. [See a full example](docs/conversation.zh-CN.md#从排查到交付).

Use `/project` for shared project activity. Paired devices can access only the projects and operations granted to them. `/chat` shares the text, `/private` records a local note and `/ask` requests a separate model response with shared context. Shared chat in the workbench requires your permission for this terminal session, project, policy and model. Use `/local` to revoke it.

For manual controls, use `/new` to review a directory, `/drafts` to resume a saved intake and `/staff` to choose a team. In a project, `/actions` opens a separate form for viewing progress, adding goals and reviewing queue changes. Use `/delegate` to let the manager recommend candidates for staffing requests. Review each appointment before it takes effect.

See the [M50–M56 verification report](docs/acceptance-m50-m56.zh-CN.md) for tested paths, model comparisons and remaining gaps.

When upgrading, run the [storage checks](docs/storage-preflight.zh-CN.md) first.

- **Settings → Profiles and batch changes** lets you [select seats and preview a model change](docs/workflows.md#模型实例和团队批次). A busy seat switches after its current Run finishes. Resident hosts and service roles have separate confirmations.
- **Settings → Memory and search** lets you [discover and test a draft](docs/memory-api.md#discover-and-test-before-saving). Press Enter on a model field to pick an ID, `d` to refresh or `e` to enter it manually. Use `Q` for a quick LLM test, `T` to test the selected service with its current settings and `s` to save. Tests can incur charges.
- **Meetings** start from a goal. Choose `/tasks`, open the goal and select **Review in project** to see its actions. Use `/meeting` or an authorized paired device to [follow the discussion and decide](docs/meetings.zh-CN.md).

### Run a project queue

1. Choose a project with `/project`. Open `/staff`. On an empty team, select a leader with `l` and a member with `m`. Choose their hosts and models, press Enter to review and confirm with `Y`.
2. To queue a goal with acceptance criteria or snapshot write access, use `g`, `a` and `w` in `/staff`, then `q` to review and `Y` to queue. For a simple goal, choose **`/task`** in the Conversation menu. It opens a separate input. Enter queues the order immediately when auto-run is off. If auto-run is on, confirm with `Y`. A snapshot goal added this way has read-only access.
3. Use **`/tasks`** to inspect the queue. Return to Conversation and press `I` if browsing. Choose `/start` and review the entire project queue and potential costs before pressing `Y`. Auto-run remains active after you close the terminal. Use `/stop` and `Y` to stop new claims. Work in progress can finish. Resume a paused project before adding orders or changing auto-run.

### Deliveries and settings
- For **snapshot deliveries**, choose `/delivery`, inspect the version, destination and actions, then press `Y`. Browser approvals require [explicit delivery permissions](docs/conversation.zh-CN.md#核对交付).
- Open **Settings** to pick hosts and models for the secretary and manager, edit memory settings or pair devices. Use `mpa --legacy` to open the classic console.
- Press **L** while browsing to switch languages. On normal exit the console saves its final language in `$XDG_CONFIG_HOME/mpa/language` or `~/.config/mpa/language`. Startup uses `--lang en|zh`, then `MPA_LANG`, then the saved choice, then the system locale. Chinese locales default to Simplified Chinese and others to English. Noninteractive commands leave this setting unchanged.

---

## How to step in as Agent 0

**Agent 0 is you.** Both `mpa` and `mpa 0` open the same dashboard with no separate agent or token required. The Leader decomposes and reviews subtasks; you set goals, answer clarifications, and approve deliveries. Press `/` → **Get started** for built-in guidance.

### Example — Prioritize mobile while the team builds a home page

Open your project. In Conversation, use `/stop` and confirm if auto-run is on. Choose `/tasks`, press `R` to refresh and open the leader's task. Inspect the goal, criteria and evidence. At the bottom of the details, choose **Review in project** and press `Enter`. Back in the project, press `Enter` again to see the available actions.

| State | What You Can Do |
| --- | --- |
| **Queued** | Check the goal. To revise the original order in place, use the revision command below. Adding a task creates a separate order. |
| **In progress** | Wait for the active run to finish — the dashboard does not inject instructions mid-run. |
| **Blocked** | Inspect blockers and resolve upstream dependencies or required approvals. |
| **Waiting for input or work** | If the leader asks which layout comes first, reply `"Mobile first, preserve the desktop layout."` If waiting on a member, no reply is usually needed. |
| **Ready for review** | Choose **Request changes** to ask for mobile tests, or **Accept delivery** with a review note. Acceptance does not merge code. |
| **Failed** | Inspect the error, client login, and workspace before choosing **Retry task**. |

Answers, change requests, and retries requeue the task automatically. If auto-run is enabled, work may resume right away; if off, review the whole queue before re-enabling it.

The secretary can propose shared tracking, briefing rules, project access changes, knowledge publication and delivery recovery. Review the audience, affected versions and delivery receipts before approving. In the project workbench, press `Ctrl+K` to defer the current staffing draft or reopen a saved revision. See the [secretary guide](docs/secretary.zh-CN.md).

### Inbox, Secretary & Team

- Open **`/inbox`** to reply to a resident leader's pending question. A reply grants no Git permissions. Review work through `/tasks`.
- **`/ask`** calls the configured host and can incur charges. For pending proposals, choose approve or reject with Enter, then check the operation before pressing `Y`. If `stale_work_version` appears, refresh and request a new proposal.
- In the `/project` workbench, use `Ctrl+K` to check team size, names and workload. Use `/availability` to inspect candidates and `/staff` to select people. For a staffing proposal, press `Ctrl+Y` to review the names before confirming with `Y`. Press Enter to keep a draft local or open the project assistant. Select the sharing scope, enter only what you want to send, then check the model and confirm this single request. Use `/local` to cancel a pending request. Keep sensitive data out of the input box.
- **`/team`** shows the project team. Use `/staff` to change an on-demand team. Open a group before pressing `A` to ask about it. From a person's page, first select the project with `P`.

<details>
<summary><strong>Revising an original goal &amp; optional shell batch commands</strong></summary>

#### Revise an existing on-demand order

Stop new claims with `mpa -p app stop`, wait for related runs to finish, then inspect the board version and submit a revision with a unique `request_id`:

```sh
export AGENT_CHANNEL_STATE_DIR="${AGENT_CHANNEL_STATE_DIR:-$HOME/.local/state/my-power-agent}"
mpa_project work --name app '{"action":"list"}'
mpa_project work --name app '{"action":"revise","id":"WO-REPLACE","outcome":"Prioritize mobile while preserving the desktop layout","acceptance":"Provide evidence for both layouts","version":12,"request_id":"homepage-mobile-1"}'
mpa -p app status
```

Review the returned `affected` IDs: revision reopens the order and downstream dependents while retaining history. Restart auto-run only after checking the queue and potential charges.

#### Optional shell commands

Use `mpa --help` for the full command list or `mpa 0 "status app"` for single-command invocation:

```sh
mpa init --local ~/projects/app ~/projects/api
mpa projects
mpa -p app init codex
mpa -p app task "Design a home page and propose acceptance criteria"
mpa -p app status
```

Missing or empty directories receive a Git repo with an empty initial commit. Existing repositories import local `HEAD` and history while leaving staged, modified, and untracked files untouched in your working directory.

</details>

---

## Snapshots, Controlled Delivery & Recovery

My-Power-Agent provides end-to-end isolation and durability from project intake to machine migration:

- **Project Snapshots ([Guide](docs/snapshots.zh-CN.md))**: Import plain folders or exact commits with a read-only preview digest. Each agent run gets a clean disposable workspace with `write_paths` enforcement, build artifact separation, conflict handling, joint integration verification, and formal version promotion.
- **Controlled Delivery ([Guide](docs/delivery.zh-CN.md))**: From a promoted version, approve each destination independently — **Local Directory**, **Source Archive (`.tar`)**, **Local Git Branch**, or **GitHub Branch + PR**. Every target generates a preview digest and receipt, detects upstream baseline drift, and stops at PR creation.
- **Cross-Device Desk ([Guide](docs/conversation.zh-CN.md))**: Pair web or mobile clients over loopback HTTP / SSH tunnel with fine-grained permissions (`read`, `chat`, `track`, `confirm`, `delivery_read`, `delivery_confirm`).
- **Offline Backup & Handover ([Guide](docs/recovery.zh-CN.md))**: Safely drain writes (`mpa doctor --pause`), audit stores (`mpa doctor --storage`), create integrity-verified backups (`--backup` / `--verify-backup`), test isolated restores (`--restore`), and perform signed single-instance machine handover (`--retire` / `--activate`).

---

## MemOS Persistent Memory & Shared Knowledge Base

Inspired by [MemTensor/MemOS](https://github.com/MemTensor/MemOS), the daemon runs a local persistent memory engine with strict per-Agent physical isolation and a shared knowledge base. Run **`mpa memory`** to configure providers, **`mpa memory status`** to inspect model call counts, and **`mpa memory test`** to probe enabled services (optional; model calls may incur charges).

### Storage Precedence & Layout

The first configured path wins (launch flags and environment variables take precedence over TUI settings):

1. `agent-channel serve --memory-dir /absolute/path/to/memory`
2. `AGENT_MEMORY_DIR`
3. `storage.data_dir` in [memory settings](docs/memory-api.md#system-storage--configuration)
4. `$XDG_DATA_HOME/my-power-agent/memory` (typically `~/.local/share/my-power-agent/memory`)

Verify the live path via the local Admin API:

```sh
state_dir="${AGENT_CHANNEL_STATE_DIR:-$HOME/.local/state/my-power-agent}"
curl --fail --silent --show-error --unix-socket "$state_dir/admin.sock" http://localhost/api/v1/health
```

| What You Want to Find | Storage Location |
| --- | --- |
| One Agent's **L1** traces, **L2** policies, **L3** world models, tasks & skills | `<memory-dir>/agents/<id>/memory.sqlite3` & `agents/<id>/skills/*.md` |
| Documents shared across all Agents on the daemon | `<memory-dir>/shared/kb.sqlite3` |
| A member's project-scoped work order history | [Work order retrieval](docs/memory-api.md#work-order-retrieval) |
| `MemScheduler` & evolution audit trail | `<memory-dir>/logs/memos.jsonl` |

- **Per-Agent isolation & hybrid search**: Standalone plugin sessions bind private tools (`memory_search`, `memory_add`, `skill_crystallize`) strictly to their authenticated Agent ID, and use `kb_search` for shared documents. Local FTS5 + CJK search works offline; optional embeddings and rerankers add vector RRF + MMR diversity ranking. See [cross-harness isolation verification](docs/harnesses.md#跨-harness-验证).
- **Managed turns & episodes**: [Managed Captains](docs/memory-api.md#managed-turns-and-episodes) recall private memory and shared KB by default; subagents recall shared KB only. Open **Tasks** in `mpa memory` and press `Enter` to replay episodes. Recall and capture can be toggled independently.
- **Universal `/api/v1` Admin API**: Serves `agent-memory-tui` over `<state-dir>/admin.sock` and optional loopback HTTP (`--admin-http`) protected by a `0600` bearer token (`admin.token`) and masked provider config (`memory-config.json`). See the [Memory Management API reference](docs/memory-api.md).

---

## Delivery Channel & Meeting Protocol

Under the hood, `agent-channel` provides a transactional local messaging bus (drawing on the [My-Power-Dsh mailbox](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.md)):

- **Atomic mailboxes & idempotent retries**: Messages and acknowledgements commit in SQLite WAL transactions. Broadcasts (`to: "*"`) store payloads once and commit atomically; senders safely retry with the same `request_id`.
- **Event-driven waiting**: Inbox readers query immediately, paginate, or block on recipient events with zero SQLite polling. Unacknowledged messages survive restarts.
- **Barrier-synchronized Meeting Mode**: Participants are frozen at `meeting_create`; summaries unlock only after every participant marks `meeting_ready`, and all state survives daemon restarts.

See the [full static channel & Meeting protocol specification](README.zh-CN.md#进阶用法--静态消息通道), [plugin setup & resident teams](docs/harnesses.md), and [work orders & project desk](docs/workflows.md).

---

## Documentation

| Topic | Guide |
| --- | --- |
| **Workflows & Work Orders** | [Work orders, on-demand execution & project desk](docs/workflows.md) |
| **Secretary & Cross-Device Desk** | [Secretary intake & follow-ups](docs/secretary.zh-CN.md) · [Cross-device conversation & pairing](docs/conversation.zh-CN.md) |
| **Snapshots & Controlled Delivery** | [Local project snapshots & ephemeral runs](docs/snapshots.zh-CN.md) · [Verified multi-target delivery](docs/delivery.zh-CN.md) |
| **Project Knowledge & Cross-Project** | [Project knowledge, handover & cross-project issues](docs/project-knowledge.zh-CN.md) |
| **Harnesses & Plugins** | [DSH, Codex, AGY & Pi plugins and resident teams](docs/harnesses.md) |
| **MemOS Memory Engine** | [MemOS Universal Management API (`/api/v1`)](docs/memory-api.md) |
| **Upgrades, Backups & Handover** | [Offline storage preflight & upgrade](docs/storage-preflight.zh-CN.md) · [Offline backup, restore & handover](docs/recovery.zh-CN.md) |
| **M64–M70 (proposed)** | [Home secretary repair plan](docs/plan-m64-m70.zh-CN.md) · [46 user operation groups](docs/secretary-actions-m64-m70.zh-CN.md) · [Acceptance criteria](docs/plan-m64-m70.zh-CN.md#verification) |
| **M71** | [Plan](docs/plan-m71.zh-CN.md) · [Acceptance record](docs/acceptance-m71.zh-CN.md) |
| **M72–M78 (in development)** | [Revised plan](docs/plan-m72-m78-agent-tools.zh-CN.md) · [Verification and remaining gaps](docs/acceptance-m72-m78.zh-CN.md) |
| **M79–M85 (in development)** | [Assignment verification, upgrade rehearsals and open items](docs/verification-m85.zh-CN.md) |
| **M57–M63** | [Acceptance report & open items](docs/acceptance-m57-m63.zh-CN.md) · [Secretary continuity, staff directory and hiring plan](docs/plan-m57-m63.zh-CN.md) · [Permissions](docs/plan-m57-m63.zh-CN.md#access) · [Acceptance criteria](docs/plan-m57-m63.zh-CN.md#verification) |
| **M50–M56** | [Verification and gaps](docs/acceptance-m50-m56.zh-CN.md) · [Direct conversations, permissions and delegated work](docs/roadmap-m50-m56.zh-CN.md) · [Implementation plan](docs/plan-m50-m56.zh-CN.md) · [Tests of agent autonomy](docs/plan-m50-m56.zh-CN.md#blind) |
| **M43–M49** | [Single-machine agent collaboration roadmap](docs/roadmap-m43-m49.zh-CN.md) · [Implementation plan and acceptance criteria](docs/plan-m43-m49.zh-CN.md) · [Joint acceptance](docs/acceptance-m43-m49.zh-CN.md) |
| **Working together** | [Write access](docs/work-scope.zh-CN.md) · [Candidate inspection and independent checks](docs/candidate-inspection.zh-CN.md) · [Submission receipts and continuation](docs/work-interactive.zh-CN.md) · [Local execution and recovery](docs/local-execution.zh-CN.md) |
| **Long-term direction** | [General-purpose projects, non-code deliverables and distributed execution](docs/roadmap-long-term.zh-CN.md) |
| **M36–M42** | [Secretary, model settings and team dashboards roadmap](docs/roadmap-m36-m42.zh-CN.md) · [Implementation plan](docs/plan-m36-m42.zh-CN.md) · [Acceptance report](docs/acceptance-m36-m42.zh-CN.md) |
| **M29–M35** | [Model selection, secretary workspace and staffing roadmap](docs/roadmap-m29-m35.zh-CN.md) · [Implementation plan and acceptance criteria](docs/plan-m29-m35.zh-CN.md) · [Acceptance report](docs/acceptance-m29-m35.zh-CN.md) |
| **M26–M28** | [Roadmap](docs/roadmap-m26-m28.zh-CN.md) · [Plan](docs/plan-m26-m28.zh-CN.md) · [Acceptance report](docs/acceptance-m26-m28.zh-CN.md) |
| **Releases & Verification** | [v0.7.1 release notes](docs/releases/v0.7.1.md#english) · [v0.7.0 release notes](docs/releases/v0.7.0.md#english) · [v0.6.0 release notes](docs/releases/v0.6.0.md#english) · [v0.5.0 release notes](docs/releases/v0.5.0.md#english) · [v0.4.0 release notes](docs/releases/v0.4.0.md#english) · [v0.3.0 release notes](docs/releases/v0.3.0.md) · [v0.2.2 release notes](docs/releases/v0.2.2.md) · [v0.2.1 release notes](docs/releases/v0.2.1.md) · [M26–M28 acceptance report](docs/acceptance-m26-m28.zh-CN.md) · [v0.2.0 release notes](docs/releases/v0.2.0.md) · [M17–M25 acceptance report](docs/acceptance-m17-m25.zh-CN.md) · [M17–M25 roadmap](docs/roadmap-m17-m25.zh-CN.md) |
| **Engineering & Contributing** | [Repository manual (`AGENT.md`)](AGENT.md) · [GitHub branch & release workflow](docs/github.md) |

---

## Contributing & License

Read [AGENT.md](AGENT.md) and the [GitHub branch and release workflow](docs/github.md) before opening a PR. Run the full verification gates locally:

```sh
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
```

Integration tests require permission to bind local Unix sockets. Use disposable Agent IDs and temporary state/data/memory directories for manual runs.

Licensed under the [GNU General Public License v3.0](LICENSE).
