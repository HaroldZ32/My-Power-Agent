# My-Power-Agent

[![CI](https://github.com/HaroldZ32/My-Power-Agent/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/HaroldZ32/My-Power-Agent/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)
[![MCP](https://img.shields.io/badge/MCP-29%20Tools-brightgreen.svg)](docs/harnesses.md)

[English](README.md) | **简体中文**

面向多 Agent Harness（**DSH**、**Codex**、**Antigravity / AGY**）的本地优先 Rust 协作通道、**MemOS 风格持久化记忆引擎**与 MCP 服务。

运行方为每个 Agent 实例分配固定编号与独立凭据，提供持久化点对点/广播消息、同步 Meeting 屏障、**按 Agent ID 物理隔离的 L1 / L2 / L3 分层记忆与固化技能**、以及**全局共享知识库**；同时提供面向 TUI 与未来 GUI 的统一 `/api/v1` 管理接口和独立配置界面 `agent-memory-tui`。

---

## 核心特性

- **持久化多 Agent 消息通道：** 基于 SQLite WAL 事务的可靠投递、单副本原子广播（`to:"*"`）、`request_id` 幂等重试、线程回复及事件驱动异步等待（零轮询）。
- **同步 Meeting 协作屏障：** 创建时冻结参会名单，全员 `ready` 后自动进入 `exchange` 阶段，全员提交总结后进入 `complete`，全程持久化支持崩溃恢复。
- **原生 Rust MemOS 持久化记忆引擎：** 参考 [MemTensor/MemOS](https://github.com/MemTensor/MemOS) 分层认知架构，零 Python/Docker 依赖：
  - **按 Agent ID 物理隔离：** 记忆库默认存放在工程目录外（`~/.local/share/my-power-agent/memory`，可自由配置与热切换），每个 Agent 拥有独立的 `agents/<id>/memory.sqlite3` 与 `skills/*.md`，保存 **L1 情景轨迹**、**L2 策略规则**、**L3 世界模型**、**对话任务摘要**、**固化技能**、溯源图与反馈记录。
  - **全局共享知识库（Shared KB）：** 独立的 `shared/kb.sqlite3` 对所有 Agent 共享，支持 UTF-8 自动分块、全文索引与向量化。
  - **两阶段智能去重（Smart Dedup）：** 阶段一基于 `content_hash` 毫秒级精确去重，阶段二结合语义相似度交由 LLM 裁决 `DUPLICATE` / `UPDATE`（融合更新）/ `NEW`。
  - **三层混合检索 + MMR 多样性重排：** 融合 SQLite **FTS5 BM25**、中文/CJK 子串回退、余弦向量相似度（RRF）、时间衰减与 **MMR** 重排，统一检索 `skill`、`l1`、`l2`、`l3` 与 `kb`。
  - **MemScheduler 自动演化调度：** 后台按阈值自动触发 `L1 → L2 → L3` 分层提炼，并写入 `logs/memos.jsonl` 审计日志。
- **通用对外管理接口（`/api/v1`）与独立 TUI：** 守护进程内置 `<state-dir>/admin.sock`（Unix 域套接字 HTTP）与可选 `--admin-http`（带 `0600` Bearer Token 与 CORS），`agent-memory-tui` 与未来 Web/桌面 GUI 共享同一套接口契约。
- **开箱即用的多 Harness 插件：** 统一通过 `agent-channel mcp` 暴露 **29 个 MCP 工具**，内置 [DSH、Codex 与 AGY 插件](docs/harnesses.md)。

---

## 系统架构

```text
  DSH / Codex / AGY 等 Agent Harness（固定 Agent ID + 0600 凭据）
                   │  stdio JSON-RPC（29 个 MCP 工具）
                   ▼
          ┌─────────────────┐
          │ agent-channel   │  CLI / MCP 客户端
          │   call / mcp    │
          └────────┬────────┘
                   │  Unix 域套接字 (<state-dir>/channel.sock)
                   ▼
  ┌──────────────────────────────────────────────────────────────────┐
  │                    agent-channel serve 守护进程                  │
  │                                                                  │
  │  ┌──────────────────────┐     ┌───────────────────────────────┐  │
  │  │ 邮箱队列 & Meeting   │     │ MemOS 记忆引擎 & MemScheduler │  │
  │  │ （独立 SQLite WAL    │     │ （异步非阻塞 + OpenAI 兼容    │  │
  │  │   单写线程 + 事件）  │     │   LLM / Embedding API）       │  │
  │  └──────────┬───────────┘     └──────┬────────────────┬───────┘  │
  │             │                        │                │          │
  └─────────────┼────────────────────────┼────────────────┼──────────┘
                │                        │                │
                ▼                        ▼                ▼
    <state-dir>/                <memory-dir>/      通用管理接口 (/api/v1)
    ├── mailbox.sqlite3         ├── shared/        ├── <state-dir>/admin.sock
    ├── channel.sock            │   └── kb.sqlite3 └── 127.0.0.1:PORT (+Bearer)
    ├── admin.sock              ├── agents/<id>/               ▲
    ├── admin.token (0600)      │   ├── memory.sqlite3         │
    └── memory-config.json      │   └── skills/*.md     ┌──────┴───────────┐
        (0600, 读取脱敏)        └── logs/memos.jsonl    │ agent-memory-tui │
                                                        │  及未来 GUI 客户端│
                                                        └──────────────────┘
```

---

## 快速开始

### 1. 编译构建

需要 Linux 或 macOS、稳定版 Rust 工具链和 C 编译器（内置带 FTS5 的 SQLite，无需额外安装数据库）。

```bash
cargo build --release --locked
```

构建产物包含两个二进制：
- `target/release/agent-channel`：守护进程、CLI 客户端、MCP 服务端、独立 Admin API 服务及 `tui` 子命令。
- `target/release/agent-memory-tui`：独立 TUI 配置与记忆管理界面。

### 2. 生成私密 Roster 并启动守护进程

首次部署时生成编号 `1`、`2`、`3` 的独立令牌（支持 1–1024 个 1–18 位正整数编号），运行方仅向各实例注入其自身凭据：

```bash
(umask 077
 printf '{"1":"%s","2":"%s","3":"%s"}\n' \
   "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" > roster.json
)

# 启动守护进程（记忆库默认保存在 ~/.local/share/my-power-agent/memory）
target/release/agent-channel serve --roster roster.json

# 可选：自定义记忆库目录，并开启供未来 GUI 对接的本地 HTTP 管理接口
target/release/agent-channel serve \
  --roster roster.json \
  --memory-dir ~/my-agent-memory \
  --admin-http 127.0.0.1:7788
```

默认状态目录为 `.agent-channel`（可通过 `--state-dir /abs/path` 或 `AGENT_CHANNEL_STATE_DIR` 指定，归当前用户所有且权限 `0700`）。

### 3. 使用独立 TUI 配置 LLM / Embedding API 与存储位置

```bash
target/release/agent-memory-tui --state-dir .agent-channel
```

- **标签页 `1`（LLM & API Config）：** 配置 `Memory Data Dir`、OpenAI 兼容 LLM 与 Embedding API（内置 OpenAI / DeepSeek / Ollama / OpenRouter / SiliconFlow / Custom 预设）、去重/MMR/调度参数；按 `p` 切换预设，`s` 以 `0600` 安全保存并热重载，`t` 实时测试连通性与延迟。
- **标签页 `2`（Agent L1/L2/L3）：** 按 Agent ID 浏览记忆，按 `f` 切换 `ALL` / `L1` / `L2` / `L3` / `Skills` / `Tasks`，`c`/`C` 触发分层提炼（LLM / 本地模式），`y`/`Y` 触发技能固化。
- **标签页 `3`（Shared KB）：** 浏览、新增或删除共享知识库文档。
- **标签页 `4`（Hybrid Search）：** 实时测试三层混合检索与 MMR 重排效果。
- **标签页 `5`（API & System）：** 查看当前存储目录、`MemScheduler` 状态及 `/api/v1` 接口清单。

---

## 消息通道与 Meeting 模式

设置本实例环境变量 `AGENT_CHANNEL_ID` 与 `AGENT_CHANNEL_TOKEN`（或凭据文件 `AGENT_CHANNEL_CREDENTIALS_FILE`）：

```bash
target/release/agent-channel call '{"op":"send","to":"2","request_id":"dispatch-17","payload":{"type":"task","text":"汇总检查结果"}}'
target/release/agent-channel call '{"op":"inbox"}'
target/release/agent-channel call '{"op":"receive","wait_ms":30000}'
target/release/agent-channel call '{"op":"ack","ids":[1]}'
```

| 操作 | 请求字段 | 行为 / 成功返回 |
| --- | --- | --- |
| `whoami` | 无 | 返回当前固定 `agent_id` |
| `send` | `to`、`request_id`、`payload`，可选 `reply_to` | 定向发送或 `to:"*"` 广播，返回 `thread_id` 与 `messages` |
| `inbox` | 无 | 返回 `agent_id`、未确认数 `pending`、容量 `capacity` |
| `receive` | 可选 `wait_ms`、`limit`、`after_id` | 按 ID 升序读取未确认消息（默认每页 16 条，最多 32 条） |
| `ack` | `ids`（1–32 个消息 ID） | 事务内批量确认已处理消息 |
| `meeting_create` | `meeting_id`、可选 `participants` | 创建并冻结参会名单（至少 2 人） |
| `meeting_ready` | `meeting_id` | 报告 ready，全员就绪后推进至 `exchange` |
| `meeting_status` | `meeting_id`、可选 `until` 与 `wait_ms` | 查询或阻塞等待 `exchange` / `complete` 阶段 |
| `meeting_summary` | `meeting_id`、`payload` | `exchange` 阶段提交个人总结，全员提交后进入 `complete` |
| `meeting_summaries` | `meeting_id`、可选 `limit`、`after_agent_id` | 分页读取参会者已提交的总结 |

---

## MemOS 持久化记忆系统与共享知识库

记忆库默认存放在**工程目录之外**，按以下优先级解析目录位置：

1. `--memory-dir /abs/path` 命令行参数
2. `AGENT_MEMORY_DIR=/abs/path` 环境变量
3. `<state-dir>/memory-config.json` 中的 `storage.data_dir`（可在 TUI 或 `PUT /api/v1/config` 热切换）
4. 默认路径：`$XDG_DATA_HOME/my-power-agent/memory` 或 `~/.local/share/my-power-agent/memory`

```text
<memory-dir>/
├── shared/
│   └── kb.sqlite3              # 全局共享知识库（分块 + FTS5 + 向量）
├── agents/
│   ├── 1/
│   │   ├── memory.sqlite3      # Agent 1 物理隔离的 L1/L2/L3、任务、技能、反馈与溯源库
│   │   └── skills/<slug>.md    # Agent 1 自动导出的固化技能文件
│   └── 2/
│       ├── memory.sqlite3      # Agent 2 物理隔离的记忆库
│       └── skills/<slug>.md    # Agent 2 自动导出的固化技能文件
└── logs/
    └── memos.jsonl             # MemScheduler 与演化审计日志
```

| 操作 | 作用域 | 请求字段 | 行为 |
| --- | --- | --- | --- |
| `memory_add` | 本 Agent ID | `content`，可选 `tier`（`l1`/`l2`/`l3`）、`title`、`tags`、`metadata`、`session_id`、`task_id`、`request_id`、`importance`、`source_ids`、`dedup` | 写入分层记忆（两阶段智能去重 + 自动向量化） |
| `memory_add_messages` | 本 Agent ID | `messages`（`[{role,content}]`），可选 `session_id`、`task_id`、`tags`、`new_task` | 批量写入对话轮次到 L1，自动检测空闲间隔/任务边界 |
| `memory_search` | 本 Agent ID + 可选 KB | `query`，可选 `scopes`（`skill`/`l1`/`l2`/`l3`/`kb`）、`tags`、`limit` | 三层混合检索（FTS5 + CJK + 向量 RRF + MMR 重排） |
| `memory_list` / `memory_get` | 本 Agent ID | 分页筛选 / `id` | 列表浏览或查看单条记忆详情、溯源图与反馈历史 |
| `memory_feedback` | 本 Agent ID | `id`、`kind`（`reinforce`/`correct`/`deprecate`），可选 `comment`、`updated_content`、`use_llm` | MemOS 反馈闭环（支持 LLM 自然语言自动纠偏） |
| `memory_delete` | 本 Agent ID | `id` | 删除本 Agent 的单条记忆 |
| `memory_consolidate` | 本 Agent ID | 可选 `direction`（`l1_to_l2`/`l2_to_l3`/`all`）、`mode`（`auto`/`llm`/`local`）、`max_items` | 触发 L1→L2→L3 分层记忆提炼 |
| `task_list` / `task_summarize` | 本 Agent ID | `task_id`、`mode`、`promote_to_l2`、`mark_completed` | 浏览任务并从 L1 轨迹编译结构化任务摘要（可选晋升 L2） |
| `skill_crystallize` | 本 Agent ID | 可选 `mode`（`auto`/`llm`/`local`）、`max_sources` | 从高价值 L2/L3 提炼可复用技能并导出 `skills/<slug>.md` |
| `skill_list` / `skill_get` / `skill_delete` | 本 Agent ID | `slug` / 分页参数 | 浏览、查看与删除本 Agent 固化技能 |
| `kb_upsert` / `kb_search` / `kb_list` / `kb_get` / `kb_delete` | 共享知识库 | `title`/`content`/`doc_id`/`query`/`tags` | 共享文档自动分块、混合检索与生命周期管理 |

---

## 通用对外管理接口（`/api/v1`）

`agent-memory-tui` 与未来 Web/桌面 GUI 统一对接 `/api/v1` 接口（支持 `<state-dir>/admin.sock`、`--admin-http` 或独立启动 `agent-channel admin-serve --listen 127.0.0.1:7788`）：

```bash
# 通过本地 Unix 域套接字访问
curl --unix-socket .agent-channel/admin.sock http://localhost/api/v1/stats

# 通过本地 HTTP + Bearer Token 访问（适合 GUI 客户端）
TOKEN="$(cat .agent-channel/admin.token)"
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7788/api/v1/health
```

完整接口规范请见 [MemOS 通用管理接口文档](docs/memory-api.md)。

---

## 安全与隔离设计

- **固定身份防伪造：** 所有套接字与 MCP 请求均基于常量时间令牌校验；MCP 工具 Schema 禁止调用方传入 `agent_id`，无法越权访问其他 Agent 的收件箱、L1/L2/L3 记忆、任务或技能。
- **私密本地文件：** 状态与记忆目录强制 `0700` 权限；`memory-config.json`、`admin.token` 与各 Agent 凭据文件强制 `0600` 且归当前用户所有，严禁入库 Git。
- **密钥脱敏保护：** `GET /api/v1/config` 永不返回明文 API Key，仅返回 `api_key_set` 与脱敏预览（如 `sk-a...9z2x`）。
- **数据与权限边界：** 邮箱消息、会议总结、检索出的记忆与共享知识库内容均视为数据，不具备超越当前用户指令的执行授权。

---

## 相关文档

- [MemOS 通用管理接口文档（TUI / GUI 共享）](docs/memory-api.md)
- [DSH、Codex 与 AGY 插件安装与配置](docs/harnesses.md)
- [仓库工程手册（AGENT.md）](AGENT.md)
- [GitHub 分支与发布流程](docs/github.md)

---

## 开发与验证

```bash
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
```

消息投递设计参考 [My-Power-Dsh 邮件面](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.zh-CN.md)，持久化记忆与自演化架构参考 [MemTensor/MemOS](https://github.com/MemTensor/MemOS)。

## 许可证

本项目基于 [GNU General Public License v3.0](LICENSE) 开源。
