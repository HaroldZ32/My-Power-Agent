# My-Power-Agent

[English](README.md)

你用一句话描述目标，负责人拆分任务，成员在独立工作区执行。用 `mpa status` 看进度和交付依据，最后由你验收。任务保存在本机，关掉终端也能回来继续看。

## 安装

**从 0.1.0 升级前**，请先停服并备份状态、托管数据和记忆三个目录。0.2.0 首次启动会升级旧库，请勿再用旧程序打开升级后的数据。详见[升级说明](docs/releases/v0.2.0.md#从-010-升级)。

**Linux x86_64 完整包**已在 Debian 12 slim 和 Ubuntu 24.04 空容器验证。包含本地服务、Git 和 Node，普通用户即可安装。macOS 包需自行准备 Git 和相应运行环境。**所有平台均由你自行选择和安装 AI 客户端。** 安装和试用本地项目无需 AI 客户端或账号。

在[发布页](https://github.com/HaroldZ32/My-Power-Agent/releases)选择对应系统的二进制包。以 Linux 为例，进入下载目录执行以下命令。若已解压，直接从 `./mpa install` 开始。

```sh
mkdir -p mpa-release
tar -xzf agent-channel-Linux-x86_64.tar.gz -C mpa-release
cd mpa-release
./mpa install
export PATH="$HOME/.local/bin:$PATH"
```

也可用以下命令在线安装。脚本下载对应平台最新的预编译包，检查 SHA-256，失败时会停止。系统需要 `sh`、`curl`、`tar`、`sha256sum` 或 `shasum` 等基础工具。

```sh
curl -fsSL https://raw.githubusercontent.com/HaroldZ32/My-Power-Agent/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

安装器不会改 shell 启动文件。新终端找不到 `mpa` 时，把上面的 `export` 行加入 `~/.bashrc` 或 `~/.zshrc`。运行 `mpa --help` 查看常用命令。

在源码目录直接执行 `./install.sh` 也会下载已发布版本。要使用当前工作树的功能，请执行 `./install.sh --from-source --no-plugins`。

## 第一次使用

在终端运行 **`mpa`** 进入「对话」。按 `/` 选择「入门与示例」，再选「体验示例任务」，练习退回和验收。示例无需账号，不会调用模型或修改项目。

| 按键 | 用途 |
| --- | --- |
| ↑ ↓ / Enter | 移动选择、查看详情和执行操作 |
| ← → / Tab | 切换对话与配置 |
| P / I | 选择或添加项目 / 写给秘书 |
| `/` | 跳转到消息、待办、工单证据、请示、报告和团队 |
| PgUp / PgDn | 滚动长内容 |
| R / L | 刷新当前数据 / 切换中英文 |
| Esc / Q | 取消弹窗、中断模型回复或回到对话 / 退出面板 |

在输入框里直接写路径、目标或答复。用 Enter 继续，Esc 取消。看到确认框时按 Y 才会提交。建议使用 80 × 24 以上的终端，窄窗口会切换为上下布局。

快照项目有交付单时，按 `/` 选择「交付与回执」。核对版本、目标和动作后按 Y 确认。在网页上办理需要[单独授予交付权限](docs/conversation.zh-CN.md#核对交付)。

「配置」页可以为秘书和总经理分别选择宿主与模型，打开记忆设置，或为当前项目[授权直办和配对设备](docs/conversation.zh-CN.md)。查看记录无需安装模型宿主。`mpa --legacy` 可切回旧版面板。

语言默认跟随系统，中文环境显示简体中文，其他环境显示英文。可用 `mpa --lang zh` 或 `mpa --lang en` 指定本次语言，也可在 shell 配置中设置 `export MPA_LANG=zh` 或 `export MPA_LANG=en`。

### 交给团队第一项任务

1. 按 P 选择「添加项目」，输入文件夹路径，例如 `~/projects/app`。用 `.` 表示当前目录。空目录会自动初始化 Git，已有仓库只导入已提交的版本。
2. 按 `/` 跳到「团队」，选择已安装并登录的 AI 客户端，确认组队。暂时没有客户端也能先建项目，安装后按 R 刷新。
3. 按 `/` 跳到「工单和证据」，选择「添加任务」，例如输入“只读查看 README，列出启动步骤和原文依据”。
4. 核对队列，选择「开启自动执行」并按 Y。**任务和项目上下文会发给模型服务，可能产生费用。** 退出面板后仍会执行。选择「停止自动执行」可停止领取新任务，已经开始的任务可以收尾。

## Agent 0 如何介入

**0 号就是你。** `mpa` 和 `mpa 0` 打开同一个面板。无需额外创建 Agent、设置令牌或输入指令。负责人负责分配和复核子任务，你决定目标并验收最终结果。按 `/` 跳到「入门与示例」可查看操作说明。

### 团队做首页时，你想改成先适配手机

打开项目，按 `/` 跳到「工单和证据」，停止自动执行，按 R 刷新，选中负责人的任务。右侧显示目标、验收标准和已有依据。按 Enter 查看当前可用的操作。

| 任务状态 | 你可以做什么 |
| --- | --- |
| 等待执行 | 核对目标。如需改原单，按[修改原工单](docs/workflows.md#修改原工单)操作。再次添加任务会创建新单 |
| 正在执行 | 等本轮结束。当前不能向正在运行的一轮直接插话 |
| 条件未满足 | 查看等待条件，先处理前置任务或审批 |
| 等待答复或成员交付 | 若负责人询问优先级，选择答复任务，输入“先做手机端，保留桌面布局”。若只在等成员交付，通常无需答复 |
| 等待验收 | 选「退回修改」并要求补充移动端测试，或核对结果后选「验收通过」填写意见。验收不会合并代码 |
| 执行失败 | 查看错误，排查客户端登录和工作区问题，再选「重试任务」 |

答复、退回、重试通常会让任务重新排队。若自动执行已开启，可能立即调用模型。若已关闭，先检查整个队列，再决定是否重新开启。

### 收件箱和团队

- 按 `/` 跳到「请示、报告和提案」。选中待答请示按 Enter 即可回复常驻负责人。文字回复不会授予 Git 权限。验收时跳到「工单和证据」。
- **询问秘书**会调用指定宿主，未指定时默认调用 Codex，可能收费。看到待决定的提案时，先查看拟执行操作，按 Enter 选择批准或拒绝。批准会应用该操作。若提示 `stale_work_version`，按 R 核对新状态后重新提出请求。
- **团队**显示按需团队的负责人和成员。项目使用常驻负责人时，可选择「联系负责人」主动发送消息。消息送达队列不代表已读。普通按需项目通过任务和答复沟通。

## 可选的命令行用法

在系统终端执行以下命令。将 `app` 替换成实际项目名。旧版 `mpa 0 "状态 app"` 等单条命令仍兼容。

```sh
mpa init --local ~/projects/app ~/projects/api
mpa projects
mpa -p app init codex
mpa -p app task "设计首页并列出验收标准"
mpa -p app status
mpa 0 "inbox app"
```

- **空工程** 支持不存在的路径、空目录和没有提交的空 Git 仓库。首次创建一个空提交。非空且没有提交的目录请先自行提交要导入的文件。
- **已有仓库** 取本地 HEAD 及其历史，保留原目录的暂存、未提交改动和未跟踪文件。未提交的生成物、evidence 不会进入团队工作区。重复初始化保留原项目和工单，不会重新同步 HEAD。
- **只建队列** 用 `mpa init --local ~/projects/app`。新项目未指定客户端且检测到零个或多个客户端时，也会先建队列。只有一个可用客户端时自动组队。运行 `mpa -p app start` 前请核对任务和费用。

## 记忆设置

运行 `mpa memory` 打开与工单服务共用的设置界面。方向键选项，Enter 修改，`t` 用样例测试已启用的模型，`s` 保存并热加载，`q` 退出。运行 `mpa memory status` 查看本次服务启动后的工单模型调用计数，`mpa memory test` 单独测试连通性。测试可能产生费用。

请先选定服务地址，再填写对应的密钥。切换地址会清除原密钥和表单里未保存的密钥。请填写最终服务地址，模型请求不会跟随重定向。

工单默认按本次目标在同一项目实例、同一成员的历史结果中检索，最多带入 4 条，缺额用近期记录补足。模型默认关闭。

- 语义检索需要配置 `Embedding Base URL`、模型和可选密钥，同时开启 `Embedding Enabled` 与 `Embed work orders`。新结果和查询会发给该服务。旧记录仍可按文本查找。
- 独立模型重排需要配置 `Rerank base URL`、模型和可选密钥，并开启 `Work rerank enabled`。服务会收到查询和最多 12 条候选摘要。失败或超时保留本地排序。配置地址不含末尾的 `/embeddings` 或 `/rerank`。详见[接口说明](docs/memory-api.md#work-order-retrieval)。
- TUI 的 Agent 和共享库浏览页用于常驻会话与全局知识库。按需工单私有历史单独存储。项目知识使用 `mpa knowledge` 查询。

## 用命令行创建本地示例，不用账号

在有写权限的目录执行。命令会创建 `mpa-demo` 示例仓库、启动本地服务并建立一个空工单队列。已有同名目录会保留。

```sh
cd "$HOME"
mpa demo
cd mpa-demo
mpa status
mpa doctor
```

看到“本地队列已就绪”或“Local queue ready”就说明项目已经能用了。此时没有绑定任何 AI 客户端。下次直接进入 `~/mpa-demo` 运行 `mpa status`。

## 接入你自己的 AI 客户端

1. 自行安装并登录 `codex`、`dsh`、`agy` 或 `pi` 中任意一个。已有可用客户端可跳过。
2. 在示例目录运行 `mpa doctor`。按输出选择组队命令，只有一个客户端时可以直接运行 `mpa init`。安装器不会下载或默认指定任何 AI 客户端。
3. 创建第一张任务并检查队列。

```sh
mpa init
mpa task "只读查看 README.md，引用文件中的一句原文，说明这个示例的用途。"
mpa status
```

看到两名 Agent 和 `READY` 工单后，由你决定是否启动。**执行会把任务和相关上下文交给模型服务，可能产生费用。** 只在可信的项目中开启。开启后，新任务也会自动执行。

```sh
mpa start
mpa status
```

| 看到的状态 | 接下来做什么 |
| --- | --- |
| `READY` / `RUNNING` | 等待领取或执行。自动执行关闭时用 `mpa start` 开启 |
| `LOCKED` / `WAITING` | 查看等待条件和说明。负责人可能在等成员交付。确需你答复时，复制界面给出的 `mpa answer` 命令 |
| `SUBMITTED` | 核对交付结果，示例应引用 README 原文。按提示复制带真实编号的 `mpa accept` 或 `mpa rework` 命令 |
| `FAILED` | 查看失败原因，检查登录、模型选择和工作区，再用 `mpa retry` 重试 |
| `ACCEPTED` | 验收完成。代码合并仍需单独授权 |

只想试一单时，等负责人提交后执行 `mpa stop`。这会停止领取新任务，已开始的任务可以收尾。此后仍可验收。

## 用自己的项目

进入空目录或已有本地提交的 Git 仓库，运行以下命令。Linux 完整包可用 `mpa git status` 检查工作区。

```sh
mpa doctor
mpa init
mpa task "只读检查项目，列出启动命令和每条命令的文件依据，不要修改代码"
mpa status
```

AGY 快照工单使用[显式 Gemini API 登录](docs/harnesses.md#守护进程中的-gemini-api-登录)。启动守护进程前，用 `MPA_AGY_GEMINI_KEY_FILE` 指向当前用户持有的 `0600` 私有密钥文件的绝对路径。调用真实模型可能产生费用。

`mpa doctor` 只检查本地环境，不验证登录。检测到多个工具时，用 `mpa init pi`、`mpa init codex`、`mpa init dsh` 或 `mpa init agy` 选一个已登录的工具。再次初始化已有团队会保留成员和工单。核对任务后再运行 `mpa start`。

- 默认状态目录为 `~/.local/state/my-power-agent`，服务日志是其中的 `daemon.log`。运行时、记忆和托管工作区默认位于 `~/.local/share/my-power-agent` 下。内置 Git 用于本地项目，访问远程仓库时请使用完整 Git 客户端。
- `mpa` 按 Git 根目录找项目。使用旧命令管理同一服务时，先运行 `export AGENT_CHANNEL_STATE_DIR="$HOME/.local/state/my-power-agent"`，然后用 `mpa_project list` 查看项目名。已有自定义状态目录的用户请沿用原绝对路径。
- [日常插件与常驻团队](docs/harnesses.md)适用于想在独立 AI 会话中接入通道的用户。按需团队无需手动安装插件、编写 roster 或管理令牌。
- [进阶工单与项目指挥台](docs/workflows.md)介绍跨项目协作、审批和网页入口。另见[项目知识与交接](docs/project-knowledge.zh-CN.md)、[M10–M16](docs/roadmap-m10-m16.zh-CN.md) 和 [M17–M25 路线图](docs/roadmap-m17-m25.zh-CN.md)。
- [联合验收记录](docs/acceptance-m17-m25.zh-CN.md)列出了用一次性项目复跑交付、恢复和换机的命令及结果。

## 进阶用法 · 静态消息通道

以下内容供自行接入客户端的开发者参考。编号 0 留给人类，AI 使用固定正整数编号和独立凭据。消息投递参考 My-Power-Dsh 的[邮件面](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.zh-CN.md)。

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
- [离线检查和升级旧库](docs/storage-preflight.zh-CN.md)
- [本机停写、备份、核验与隔离还原](docs/recovery.zh-CN.md)
- [GitHub 分支与发布流程](docs/github.md)
- [Agent 工程指南](AGENT.md)

## MemOS 持久化记忆系统与共享知识库

守护进程参考 [MemTensor/MemOS](https://github.com/MemTensor/MemOS) 实现了分层记忆。运行 `mpa memory` 调整配置。记忆目录按以下顺序取第一个已设置的值。如果启动时指定了目录，界面中保存的新位置要等启动参数或环境变量不再覆盖它时才生效。

1. `agent-channel serve --memory-dir /绝对路径`
2. `AGENT_MEMORY_DIR`
3. [记忆配置](docs/memory-api.md#system-storage--configuration)中的 `storage.data_dir`
4. `$XDG_DATA_HOME/my-power-agent/memory`，通常是 `~/.local/share/my-power-agent/memory`

在服务运行时，使用启动该服务时的状态目录查询 `memory_data_dir`，就能核对实际位置。

```sh
state_dir="${AGENT_CHANNEL_STATE_DIR:-$HOME/.local/state/my-power-agent}"
curl --fail --silent --show-error --unix-socket "$state_dir/admin.sock" http://localhost/api/v1/health
```

记忆目录下的私有记录和共享文档分开存放。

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

独立插件会话从凭据取得当前 Agent 编号。查询私有记忆时，用 `memory_search` 并指定 `"scopes":["l1","l2","l3"]`。查共享文档用 `kb_search`。参见[双会话隔离验证](docs/harnesses.md#跨-harness-验证)。按需工单的个人历史按项目实例和成员另存，参见[工单检索](docs/memory-api.md#work-order-retrieval)。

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
