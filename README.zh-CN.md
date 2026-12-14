# My-Power-Agent 本地消息通道与多 Harness 编排控制面

[English](README.md)

My-Power-Agent 提供基于 Rust 的常驻控制面、本地消息通道与多 Harness（`dsh`、`codex`、`agy`、`pi`）编排能力。每个 AI Agent 分配固定数字编号（`>= 1`，数字 `"0"` 永久保留给人类用户）和独立凭据，在重启或原地 `switch` 切换 Harness/模型后沿用同一编号及隔离的 MemOS 持久化记忆。

实现参考 My-Power-Dsh 的 [邮件面](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.zh-CN.md)，沿用持久化后唤醒、逐收件人广播和收件人确认。通用 JSON 载荷可承载任务、问题、回答及框架自定义字段。

## 一键安装（`./install.sh`）

在仓库根目录（或 Release 压缩包解压目录）运行交互式一键安装脚本，即可完成环境检查、构建安装全部 4 个核心二进制（`agent-channel`、`agent-memory-tui`、`mpa_project`、`mpa_agent`）、自动检测本机已安装的 Harness，并交互式勾选安装对应日常插件：

```bash
# 交互式一键安装（源码构建 + 安装 4 个二进制 + 检测并勾选 Harness 插件）
./install.sh

# 只读检查基础工具与 Harness 安装状态
./install.sh --check-only

# 非交互安装到指定前缀并配置所有已检测到的 Harness
./install.sh --prefix ~/.local --harnesses all --yes
```

- **CLI 参数**：`--prefix <DIR>`（默认 `${PREFIX:-$HOME/.local}`）、`--bin-dir <DIR>`（默认 `${BIN_DIR:-<prefix>/bin}`）、`--harnesses <list|all|none>`（别名 `--plugins` / `--plugin`）、`--no-plugins`（别名 `--skip-plugins`）、`-y` / `--yes` / `--non-interactive`、`--skip-build`、`--check-only`（别名 `--check` / `--env-check`）、`-h` / `--help`。
- **环境变量覆盖**：`HOME`、`PREFIX`、`BIN_DIR`、`DSH_HOME`、`CODEX_HOME`、`PI_CODING_AGENT_DIR`、`MPA_{DSH,CODEX,AGY,PI}_BIN`、`CARGO_TARGET_DIR`。
- **项目权限**　普通成员可在自己的受管工作区直接使用 Harness 原生工具。Leader 只负责写 PLAN、逐项派单、审查证据和申请合并，禁止编写代码。默认只启动一个宿主，显式传入 `--sub-model` 可开启可选的隔离子代理。详见[项目分工与原子任务](docs/harnesses.md#项目分工与原子任务)。

## 多 Harness 编排与手动启动

使用 `mpa_project` 与 `mpa_agent` CLI（首次调用自动通过 `admin.sock` 拉起常驻守护进程）：

```bash
cargo build --release --locked
mpa_project new --name demo --location /path/to/repo
mpa_agent spawn --name lead --id 1
mpa_agent hire --harness pi --id 1 --project demo --leader
mpa_agent spawn --name implementer --id 2
mpa_agent hire --harness codex --id 2 --project demo
mpa_project queue --name demo
mpa_project watch --name demo
```

查看[工单队列](docs/harnesses.md#查看工单队列)可核对当前 PLAN 的派单状态、依赖和验收证据。

使用[外置工单和项目指挥台](docs/workflows.md)可启用按需宿主、多项目任职、秘书与可选总经理。

参阅[项目知识与交接使用指南](docs/project-knowledge.zh-CN.md)和 [M10–M16 开发计划](docs/roadmap-m10-m16.zh-CN.md)。

若使用传统静态 `--roster` 单通道模式，需要 Linux 或 macOS、Rust 工具链和 C 编译器（构建会编译内置 SQLite）。下面使用 OpenSSL 生成编号 1、2、3 的令牌，仅在首次部署时生成 roster。运行方分别向各实例注入自己的令牌。

```bash
cargo build --release
(umask 077
 printf '{"1":"%s","2":"%s","3":"%s"}\n' \
   "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" > roster.json
)
target/release/agent-channel serve --roster roster.json
```

默认监听 `.agent-channel/channel.sock`。在子命令前加 `--state-dir /path/to/private-dir` 可为不同调度组隔离状态。客户端须使用相同目录，状态目录归当前用户所有且权限为 `0700`。编号是 1–18 位的正十进制数字字符串，每组支持 1–1024 个编号。服务启动时加载 roster。

## 按编号发送、查询和确认

每个 harness 设置 `AGENT_CHANNEL_ID` 和 `AGENT_CHANNEL_TOKEN`。示例中由编号 1 执行发送，编号 2 执行后续命令。确认时填入实际收到的消息 ID。

```bash
target/release/agent-channel call '{"op":"send","to":"2","request_id":"dispatch-17","payload":{"type":"task","text":"汇总检查结果"}}'
target/release/agent-channel call '{"op":"inbox"}'
target/release/agent-channel call '{"op":"receive","wait_ms":30000}'
target/release/agent-channel call '{"op":"ack","ids":[1]}'
```

| 操作 | 请求字段 | 成功返回 |
| --- | --- | --- |
| `whoami` | 无 | `agent_id` |
| `send` | `to`、`request_id`、`payload`，可选 `reply_to` | `thread_id` 和包含 `id`、`recipient` 的 `messages` |
| `inbox` | 无 | 自己的 `agent_id`、未确认数 `pending`、容量 `capacity` |
| `receive` | 可选 `wait_ms`、`limit`、`after_id` | 按 ID 升序排列的未确认 `messages` |
| `ack` | `ids`，1–32 个消息 ID | `acked` |

- `receive` 返回 `id`、`sender`、`recipient`、`thread_id`、`reply_to`、`payload` 和 `created_ms`。每页默认 16 条，最多 32 条，用上一页最后一条的 ID 作为 `after_id` 查询后续消息。处理结束再确认，未确认消息在重启后仍可查询。同一编号有多个并发消费者时，可能读到同一条消息。
- `to:"*"` 向 roster 内除发送者外的所有 Agent 广播。任一目标收件箱已满时，整批返回 `inbox_full:<编号>`。通过 `serve --capacity` 配置每个编号的待确认上限，默认 256。
- `request_id` 在发送方下唯一，最长 128 个 UTF-8 字节。如果发送结果不明确，使用同一个 ID 重发相同内容以取得原始消息 ID。确认也可重试，批量确认使用同一个事务。
- 回复时将 `reply_to` 设为自己收到的原消息 ID，目的编号设为原发送方。回复继承原线程 ID，广播的所有副本也共享同一个线程 ID。

## Meeting 模式

调度器调用 `meeting_create` 并把同一个 `meeting_id` 提供给参会者，例如通过普通消息队列。默认包含 roster 中的所有 Agent，也可在创建时显式传入 `participants`。每轮至少两名参会者，创建后名单固定。创建者也要报告 ready。

| 操作 | 请求字段 | 行为 |
| --- | --- | --- |
| `meeting_create` | `meeting_id`、可选 `participants` | 冻结该轮参会名单 |
| `meeting_ready` | `meeting_id` | 以当前编号报告 ready，可重复调用 |
| `meeting_status` | `meeting_id`、可选 `until` 与 `wait_ms` | 查询当前阶段，可等待 `exchange` 或 `complete` |
| `meeting_summary` | `meeting_id`、`payload` | 全员 ready 后提交自己的总结，可用相同内容重试 |
| `meeting_summaries` | `meeting_id`、可选 `limit` 与 `after_agent_id` | 读取已提交的总结，按编号字符串分页 |

每个 Agent 按以下顺序执行。服务返回 `phase:"exchange"` 或 `"complete"` 才表示 ready 屏障已打开。在此之前提交总结会收到 `meeting_not_ready`。

```bash
target/release/agent-channel call '{"op":"meeting_ready","meeting_id":"review-17"}'
target/release/agent-channel call '{"op":"meeting_status","meeting_id":"review-17","until":"exchange","wait_ms":60000}'
target/release/agent-channel call '{"op":"meeting_summary","meeting_id":"review-17","payload":{"text":"我的检查已完成"}}'
target/release/agent-channel call '{"op":"meeting_status","meeting_id":"review-17","until":"complete","wait_ms":60000}'
target/release/agent-channel call '{"op":"meeting_summaries","meeting_id":"review-17"}'
```

`meeting_status` 立即查询时返回每位参会者的 `ready` 和 `submitted` 状态。指定 `until` 时返回精简阶段快照，超时也返回当前阶段，调用方可按需继续等待。所有总结提交后阶段为 `complete`。总结一经提交即可由所有参会者读取，每页默认 16 条、最多 32 条，使用返回的 `next_after_agent_id` 翻页。SQLite 持久化 ready、提交和阶段数据，服务重启后可以继续同一轮。成员长期缺席时，调用会按超时返回，阶段继续等待该成员。

## 直连协议与调度

每个请求是一行 UTF-8 JSON，以 LF 结尾，包含 `agent_id`、`token`、`op` 和操作字段。请求上限为 64 KiB（含 LF），载荷上限为 32 KiB（按紧凑 JSON 编码计算）。响应同样是一行 JSON，包含 `"ok":true` 或 `{"ok":false,"error":"…"}`。CLI 支持用 `call -` 从标准输入构造请求。每条连接串行处理，可复用连接，同时发送与等待时使用不同连接。等待默认 0 毫秒，上限 60000 毫秒。

Tokio 处理套接字和事件等待，单独的 SQLite 写入线程使用 WAL 和完整同步。收件箱有按编号和消息 ID 建立的待确认索引，广播载荷仅存一份。持久化提交后按收件人发出通知，meeting 等待只在相应阶段推进时收到通知，空闲等待期间无需轮询数据库。已确认消息与会议记录保存在数据库中，供幂等重试和线程引用使用。

## 工程与插件

- [MemOS 通用管理接口文档（TUI / GUI 共享）](docs/memory-api.md)
- [DSH、Codex、AGY 与 Pi 插件](docs/harnesses.md)
- [GitHub 分支与发布流程](docs/github.md)
- [Agent 工程指南](AGENT.md)

## MemOS 持久化记忆系统与共享知识库

参考 [MemTensor/MemOS](https://github.com/MemTensor/MemOS) 的分层记忆与自演化架构，守护进程内置原生 Rust 持久化记忆引擎。记忆数据默认存放在**工程目录之外**的 `~/.local/share/my-power-agent/memory`（支持通过 `--memory-dir`、`AGENT_MEMORY_DIR` 或 TUI / API 中的 `storage.data_dir` 自由配置并热切换），并在内部按 Agent ID 物理隔离存放：

```text
<memory-dir>/
├── shared/kb.sqlite3              # 所有 Agent 共享的知识库
├── agents/<agent_id>/
│   ├── memory.sqlite3             # 该 Agent 独立的 L1/L2/L3、任务摘要、固化技能与反馈库
│   └── skills/<slug>.md           # 自动导出的可复用技能文件
└── logs/memos.jsonl               # MemScheduler 与演化审计日志
```

- **按 Agent ID 物理隔离的 L1 / L2 / L3、任务与技能：** 每个 Agent ID 通过固定凭据鉴权，只能访问自己的 **L1（Trace 情景记录）**、**L2（Policy 策略与偏好）**、**L3（World Model 世界模型）**、**Task Summary（对话边界与任务摘要）** 与 **Crystallized Skills（固化可复用技能）**；写入内置两阶段智能去重（Content-Hash + 语义相似度 + LLM `DUPLICATE/UPDATE/NEW` 裁决），检索支持三层融合（FTS5 + CJK 子串 + 余弦向量 RRF + **MMR 多样性重排**），并配有后台 **MemScheduler** 自动演化调度。
- **全局共享知识库（Shared KB）：** 所有 Agent ID 共享同一套文档知识库，自动分块、FTS5 + 向量混合检索。
- **托管会话自动记忆（M2）** 通过 `mpa_agent hire` 启动的 dsh、Codex、agy 和 Pi 默认按轮召回并异步写入记忆。主 Agent 可召回自己的记忆、技能和共享 KB，子 Agent 只能召回共享 KB。TUI 可分别关闭自动召回和采集。已启用 Embedding 时，过滤后的查询和轨迹会发送给配置的服务。敏感任务建议关闭采集。日常独立插件会话仍通过 MCP 显式读写。
- **任务轨迹（M3）** 按 Agent 和项目组织 Episode，跨宿主切换或重启后继续。每轮保留任务、工具状态与结果摘要、回复和来源。TUI 切到 Tasks 后按 Enter 查看，按 `[` 和 `]` 翻页。MCP 使用 `task_list` 传入 `task_id` 回放。详见[划分规则、配置及存储限制](docs/memory-api.md#managed-turns-and-episodes)。
- **向量维护** 支持通过 [管理接口](docs/memory-api.md#embedding-maintenance) 按 Agent 记忆、技能或共享 KB 分批补建向量。升级前曾在关闭 Embedding 时编辑过记忆，或在相同模型名下更换了模型时，建议使用 `rebuild`。仅补齐缺失向量或处理模型名、配置维度变化时可使用 `repair`。两种模式都会把所选文本发送给已配置的 Embedding 服务。
- **技能统计** 历史搜索命中保留在 `retrieval_count`。`usage_count` 仅统计通过[管理接口](docs/memory-api.md#skill-counters)主动上报的使用记录，同一技能下重复的 `request_id` 只计一次。
- **独立 TUI 配置与通用外部管理接口（`/api/v1`）：**
  - `agent-channel serve` 自动监听本地 `<state-dir>/admin.sock`，并可通过 `--admin-http 127.0.0.1:7788` 暴露带 Bearer Token 鉴权（`<state-dir>/admin.token`，权限 `0600`）与 CORS 的 HTTP REST API，供 TUI 及未来 GUI 统一对接；也可运行 `agent-channel admin-serve` 独立启动。
  - 使用独立二进制 `agent-memory-tui`（或 `agent-channel tui`）配置记忆库存放路径、OpenAI 兼容 LLM/Embedding API（凭据以 `0600` 保存在 `<state-dir>/memory-config.json`）、去重/MMR/调度参数、执行实时连通性测试、按 Agent ID 浏览 L1/L2/L3/Skills/Tasks 与共享知识库。

```bash
# 启动独立 TUI 配置记忆库位置、LLM / Embedding API 并浏览管理
target/release/agent-memory-tui --state-dir .agent-channel

# 指定自定义记忆库目录并开启供未来 GUI 对接的本地 HTTP 管理接口
target/release/agent-channel serve --roster roster.json --memory-dir ~/my-agent-memory --admin-http 127.0.0.1:7788
```

| 操作 | 作用域 | 请求字段 | 行为 |
| --- | --- | --- | --- |
| `memory_add` | 本 Agent ID | `content`，可选 `tier`（`l1`/`l2`/`l3`）、`title`、`tags`、`metadata`、`session_id`、`task_id`、`request_id`、`importance`、`source_ids`、`dedup` | 写入本 Agent 分层记忆（两阶段智能去重 + 自动向量化） |
| `memory_add_messages` | 本 Agent ID | `messages`（`[{role,content}]`），可选 `session_id`、`task_id`、`tags`、`new_task` | 批量写入对话轮次到 L1，自动检测空闲间隔/任务边界 |
| `memory_search` | 本 Agent ID + 可选 KB | `query`，可选 `scopes`（`skill`/`l1`/`l2`/`l3`/`kb`）、`tags`、`limit` | FTS5 + 向量 RRF + MMR 多样性混合检索 |
| `memory_list` | 本 Agent ID | 可选 `tier`、`status`、`query`、`limit`、`offset` | 分页浏览本 Agent 记忆 |
| `memory_get` | 本 Agent ID | `id` | 查看单条记忆详情、溯源链接与反馈记录 |
| `memory_feedback` | 本 Agent ID | `id`、`kind`（`reinforce`/`correct`/`deprecate`），可选 `comment`、`updated_content`、`use_llm` | MemOS 反馈闭环（可选 LLM 自动纠偏） |
| `memory_delete` | 本 Agent ID | `id` | 删除本 Agent 的单条记忆 |
| `memory_consolidate` | 本 Agent ID | 可选 `direction`（`l1_to_l2`/`l2_to_l3`/`all`）、`mode`（`auto`/`llm`/`local`）、`max_items` | 触发 L1→L2→L3 分层记忆提炼 |
| `task_list` | 本 Agent ID | 可选 `limit`、`offset` | 列出本 Agent 跟踪的任务与摘要 |
| `task_summarize` | 本 Agent ID | `task_id`，可选 `mode`、`promote_to_l2`、`mark_completed` | 从 L1 轨迹生成结构化任务摘要并可选晋升为 L2 |
| `skill_crystallize` | 本 Agent ID | 可选 `mode`（`auto`/`llm`/`local`）、`max_sources` | 从 L2/L3 提炼固化技能并导出到 `agents/<id>/skills/*.md` |
| `skill_list` / `skill_get` / `skill_delete` | 本 Agent ID | `slug` / 分页参数 | 浏览、查看与删除本 Agent 的固化技能 |
| `kb_upsert` / `kb_search` / `kb_list` / `kb_get` / `kb_delete` | 共享知识库 | `title`/`content`/`doc_id`/`query`/`tags` | 共享文档自动分块、混合检索与生命周期管理 |
