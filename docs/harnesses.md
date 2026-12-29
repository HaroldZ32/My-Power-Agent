# DSH、Codex、AGY 与 Pi 插件

四个插件调用同一个本地 `agent-channel mcp` 服务进程入口，访问同一个 Unix 套接字。每个 harness 进程绑定一个固定 Agent ID。为同一次协作启动两个实例时，分配不同编号即可互通。

## 安装与可选插件

第一次使用请看[安装与试用](../README.zh-CN.md)。`mpa init` 启动的团队使用随包提供的运行文件。只有要在普通客户端会话里手动调用通道时，才需要配置下面的日常插件。它们会写入所选客户端的个人配置，使用通道前还需按下文提供身份。

```sh
# 在发布包解压目录中选择日常插件，回车跳过
./mpa install --interactive

# 只配置本机已经安装的 Codex 和 Pi 客户端
./mpa install --harnesses codex,pi

# 只检查 PATH 和指定的客户端路径
./install.sh --check-only

# 开发者在源码仓库中构建，需要 Rust 和 C 编译器。已有编译产物可用 --skip-build
./install.sh --from-source --no-plugins
```

`./install.sh` 从源码目录运行时默认下载预编译包。在解压目录中直接使用同目录下的二进制文件。安装器不再调用 Python、Node 或 jq 编辑配置。Linux 完整包把托管项目使用的 Git 和 Node 放到 `~/.local/share/my-power-agent/tools/base`，不会在全局路径安装这些命令。用 `mpa git` 调用本地 Git。包中仅提供各客户端的适配插件，客户端本身由用户安装和登录。

常用 CLI 参数与环境变量覆盖：

- **CLI 参数**：`--prefix <DIR>`（默认 `${PREFIX:-$HOME/.local}`）、`--bin-dir <DIR>`（默认 `${BIN_DIR:-<prefix>/bin}`）、`--harnesses <list|all|none>`（别名 `--plugins` / `--plugin`）、`--no-plugins`（别名 `--skip-plugins`）、`-y` / `--yes` / `--non-interactive`、`--skip-build`、`--check-only`（别名 `--check` / `--env-check`）、`-h` / `--help`。
- **环境变量**：`HOME`、`PREFIX`、`BIN_DIR`、`DSH_HOME`（默认 `$HOME/.dsh`）、`CODEX_HOME`（默认 `$HOME/.codex`）、`PI_CODING_AGENT_DIR`（默认 `$HOME/.pi/agent`）、`MPA_{DSH,CODEX,AGY,PI}_BIN`、`CARGO_TARGET_DIR`。
- **安装产物**：5 个 Rust 二进制（`mpa`、`agent-channel`、`agent-memory-tui`、`mpa_project`、`mpa_agent`，权限 `0755`）、`$HOME/.local/share/my-power-agent/plugins/` 运行时插件资产，以及所选 Harness 的日常模式幂等配置。

## 项目分工与原子任务

直接运行 `dsh`、`codex`、`agy` 或 `pi` 时，插件只挂载通道。通过 `mpa_agent hire` 启动的每个项目成员默认只有一个宿主。普通成员可直接使用 Harness 的读写、Shell 和原生委派工具，在 `workspaces/<project>/agents/<id>` 的 `mpa/agent-<id>` 分支工作，推送到项目的 `hub.git`。禁止访问原始仓库 `project_info.location`。

项目权限以 `--leader` 和 `mpa_project set-leader` 为准，`--role` 只是说明。Leader 负责规划、派单、审查和申请合并，不能编写源码、脚本、测试或补丁。Leader 宿主禁用原生文件工具和命令执行，守护进程拒绝以 Leader 身份发起执行任务或启动 worker。交接时会先停止新 Leader 的旧宿主，再按新身份重新启动相关在线会话。未读消息、工作区和项目 PLAN 保留。

### 编写 PLAN 和派单

PLAN 由守护进程保存在项目的 SQLite 记录中，成员通过 `project_plan` 读取。Leader 无需仓库写权限。先用 `project_peers` 核实人选，用 `project_plan` 的 `read` 操作取得当前版本，初始版本为 0。

参考 MPD cellwork，每项任务只有一个可独立验收的结果。能分别验收、重试或回滚的内容继续拆分。下面是一个把实现与回归测试分开的 `project_plan` 调用。

```json
{
  "action": "save",
  "revision": 0,
  "tasks": [
    {
      "id": "parse-empty",
      "owner": "2",
      "outcome": "拒绝空输入",
      "scope": "src/lib.rs#parse",
      "depends_on": [],
      "acceptance": "空输入返回规定的解析错误"
    },
    {
      "id": "test-empty",
      "owner": "2",
      "outcome": "补充空输入回归测试",
      "scope": "tests/parse.rs#empty",
      "depends_on": ["parse-empty"],
      "acceptance": "该测试在修复前失败，在修复后通过"
    }
  ]
}
```

1. 只有 Leader 能保存整份计划。每版最多 128 项，整次请求需在 64 KiB 以内。每项都要显式列出依赖，只能引用前面的任务，且不能重复。相同 `scope` 的任务必须有依赖顺序。不同范围的就绪任务可并行。保存递增版本。仅调序保留验收。变更任务后，该任务和受影响的下游重新验收。
2. Leader 调用 `project_assign`，传入 `{"revision":1,"task_id":"parse-empty"}`。每次只发送一项，收件人和验收条件取自 PLAN。同一版本同一任务重试会复用消息，换任后的 Leader 也可沿用原派单并验收。受管项目保留 `project_assignment` 消息类型，普通 `send` 不能用它派单。没有可用成员时，先通过 `ask_human` 请求增派成员。
3. 收到派单的成员核对版本和范围，通过 `project_plan` 提交 `{"action":"submit","revision":1,"task_id":"parse-empty","submission_id":25,"request_id":"proof-1","evidence":"运行空输入测试，返回预期错误"}`。用队列里的实际 `submission_id`。本轮一份交付，同参重试取回同一回执。普通消息、已读和派单记录都无法代替提交。
4. Leader 在 `project_plan` 的 `queue` 中查看 `delivery`，独立核验后传入 `{"action":"accept","revision":1,"task_id":"parse-empty","delivery_id":"PD-替换","evidence":"已核对空输入的错误类型和输出"}`。完成后才可派发 `test-empty`。任务过大、范围变化或需重新提交时先核对并保存新版本。
5. 由成员集成和推送成果。Leader 使用 `mpa_git_request_merge` 显式指定已审查的成员分支，例如 `mpa/agent-2`，等待人工授权。

守护进程校验结构、身份、依赖、版本及相同范围的写入顺序。自然语言描述是否只含一个目标、两个范围是否实际重叠、证据是否充分，仍需 Leader 和成员审查。

### 查看工单队列

用户可以通过 CLI 或管理 API 查看项目当前版本的工单。以下命令假定项目名为 `demo`。

```sh
mpa_project queue --name demo
mpa_project --json queue --name demo
```

管理 API 的 `GET /api/v1/projects/{name}/work-queue` 与 CLI 的 JSON 输出都在 `queue` 下返回 `project_name`、`revision` 和按 PLAN 顺序排列的 `orders`。没有 PLAN 时版本为 0，PLAN 队列为空。另有 `workflow` 字段展示[外置工单与按需执行](workflows.md)。

受管 Agent 调用 MCP 工具 `project_plan`，传入 `{"action":"queue"}`。结果直接包含上述三个字段。Leader 查看整个项目，成员只看分配给自己的条目，位置沿用项目顺序。原有的 `read` 仍可读取共享 PLAN。

| 状态 | 说明 |
|---|---|
| `READY` | 具备派单条件，仍需 Leader 调用 `project_assign` |
| `LOCKED` | 查看 `blockers` 中的项目、负责人或依赖问题，`pending_dependencies` 列出未验收的前置任务 ID |
| `NEEDS_REVIEW` | 成员已提交，`delivery` 记录交付编号、成员、版本、证据和时间。独立核验后才可验收 |
| `ACCEPTED` | 已验收，`evidence` 保存验收证据 |

已派单但缺少交付时，队列为 `LOCKED`，`assigned_by` 和 `submission_id` 保留原派单。遇到 `awaiting_delivery` 由原成员执行第 3 步。旧派单出现 `confirm_assignment` 时，Leader 核实当前在任者后在原 `project_assign` 参数里加 `"confirm_owner":"2"`（换成实际成员 ID），再通知成员补交。该操作不重发旧邮件。遇到 `revise_assignment` 说明任职已变更，应保存新版本并重新派单。旧客户端看不到交付编号时要先升级，不能沿用旧版仅填写验收文字的操作。

守护进程升级时自动为现存 PLAN 补建工单记录，不派单、不确认邮件、不启动执行。相同项目中相同 `task_id` 的 `work_order_id` 跨版本保持稳定，全新任务请使用新 ID。历史快照保留各版任务和验收证据。当前版沿用未变化且前置验收仍有效的证据。查询队列不会自动执行任何工单。

### 可选的隔离子代理

指定 `--sub-model MODEL` 才会启动额外宿主并在受管会话中显示 `subagent_*` 工具。普通成员可选择 reader、reviewer 或 worker，Leader 仅可使用只读 reader 和 reviewer。额外宿主不携带通道凭据，worker 通过 `exec-mcp` 执行异步命令。已有项目若配置了子模型，可用 `mpa_agent switch --id 2 --clear-sub-model` 关闭。切换会重启该成员，请先处理进行中的工作。

## 手动准备

若不使用 `./install.sh`，也可先按 [通道说明](../README.zh-CN.md) 启动守护进程。将发布包中的二进制（`mpa`、`agent-channel`、`agent-memory-tui`、`mpa_project`、`mpa_agent`）加入 `PATH`，或从源码运行 `cargo build --release --locked` / `cargo install --path . --locked`。在手动启动单实例各 harness 前设置绝对路径：

```sh
export AGENT_CHANNEL_STATE_DIR=/absolute/path/to/.agent-channel
export AGENT_CHANNEL_CREDENTIALS_FILE=/absolute/path/to/agent-2.json
```

凭据文件采用 `{"agent_id":"2","token":"对应编号的令牌"}`，归当前用户所有，文件权限为 `0600`。每个实例只传自己的文件路径。Codex、AGY 与 Pi 也可在环境中同时提供 `AGENT_CHANNEL_ID` 和 `AGENT_CHANNEL_TOKEN`。守护进程使用完整 roster，插件只使用本 Agent 凭据。

## 管理会话

[秘书与总经理](secretary.zh-CN.md)共用受限的宿主传输，分别使用自己的身份和模型。它们不需要项目任职，不能使用普通通道、原生执行或文件工具。启用前核对服务配置和宿主是否可用。

## DSH

通过 MPD 使用的 `@deepseek-ai/dsh-mcp-client` 挂载 [Cordis overlay](../plugins/dsh/cordis.patch.yml)。在已含 MCP 客户端的 DSH profile 上执行：

```sh
dsh tui --patch /absolute/path/to/plugins/dsh/cordis.patch.yml
```

可设置 `AGENT_CHANNEL_BIN` 指向绝对二进制路径。若 profile 缺少 MCP 客户端，先通过 `dsh plugin --profile tui add @deepseek-ai/dsh-mcp-client` 安装与当前 DSH 兼容的版本。模型侧工具名以 `mcp__agent_channel__` 开头，例如 `mcp__agent_channel__whoami`。

托管 DSH 的 ACP 权限请求只在发起工具调用的活跃会话和当前轮次内有效。DSH 0.2.2-rc.5 先用 `tool_call` 报告工具名，再以 `toolCallId` 请求许可。守护进程按该会话的角色核对工具，仅能选择一次性授权。Leader 可用通道工具，Reader 和 Reviewer 只读，Worker 可写文件并通过 exec MCP 执行命令。普通项目成员沿用原生工具策略。会话未知、名称冲突、重复请求或只有永久选项时不授权。

## Codex

从仓库根目录注册本地 marketplace，再安装插件：

```sh
codex plugin marketplace add "$PWD"
codex plugin add agent-channel@my-power-agent
```

在有上述环境变量的终端启动新会话，用 `/mcp` 检查 `agent_channel`。[插件清单](../plugins/codex/.codex-plugin/plugin.json)随源码提供。也可直接使用 [MCP 配置示例](../plugins/codex/config.toml.example)，将对应表加入本地 Codex 配置。选择其中一种安装方式即可。参见 [Codex MCP 配置](https://learn.chatgpt.com/docs/extend/mcp?surface=cli)和[插件打包文档](https://developers.openai.com/plugins/build/plugins)。

## AGY

从仓库根目录安装本地插件（或传入 `plugins/agy` 的绝对路径）：

```sh
agy plugin install ./plugins/agy
agy plugin list
```

如需在安装前校验插件结构，可运行 `agy plugin validate --strict ./plugins/agy`（要求 `agent-channel` 已在 `PATH` 中）。[插件清单](../plugins/agy/plugin.json)、[MCP 配置](../plugins/agy/mcp_config.json)以及三态生命周期钩子（[hooks.json](../plugins/agy/hooks.json) / [mpa-hook.mjs](../plugins/agy/mpa-hook.mjs)）随源码提供。

在有上述环境变量的终端启动 `agy` 新会话即可自动继承 `AGENT_CHANNEL_STATE_DIR` 与本 Agent 凭据；插件加载的 MCP 服务名为 `agent-channel_agent_channel`，可通过 `tools/list` 核对该会话可用的通道、记忆与编排工具（`whoami`、`inbox`、`send`、`receive`、`ack`、`meeting_*`、`memory_*`、`task_*`、`skill_*`、`kb_*`、`project_*`、`ask_human`、`question_status`、`mpa_git_*`、`subagent_*` 与 `repo_*`）。也可不安装插件，直接使用 `agy mcp add agent_channel agent-channel mcp` 或将 [MCP 配置](../plugins/agy/mcp_config.json) 合并到本地 `~/.gemini/config/mcp_config.json` 或工作区 `.agents/mcp_config.json`（二选一，避免重复挂载）。在 IDE 或桌面端未从终端继承环境变量时，可在本地 `mcp_config.json` 的 `env` 中填写 `AGENT_CHANNEL_STATE_DIR` 和 `AGENT_CHANNEL_CREDENTIALS_FILE`（勿提交到 Git，也不要把变量设为空字符串 `""`）。参见 [Antigravity 插件文档](https://antigravity.google/docs/plugins)和 [Antigravity MCP 文档](https://antigravity.google/docs/mcp)。

### 守护进程中的 Gemini API 登录

AGY 1.6.0 使用 ACP 协议时，可在启动守护进程前显式指定 API 密钥文件。生成或存放密钥时，选用工程和 Git 仓库之外的私有目录。文件须由当前用户持有，权限为 `0600`，只含一行密钥，使用绝对路径，不得使用链接。

```sh
export MPA_AGY_GEMINI_KEY_FILE="$HOME/.config/mpa/agy.key"
```

此设置影响该守护进程启动的所有 AGY 宿主，调用真实模型可能产生费用。切换前等在途任务结束，核对已开启的调度。重启服务后生效。MPA 使用独立的 `runtime/agy-gemini` 目录，不复制日常登录资料。只有启动 AGY 时才读取文件并向该进程设置 `GEMINI_API_KEY`。ACP 的 `authenticate` 请求只带 `gemini-api-key` 方法名。宿主及其子进程所在环境须可信，宿主缓存和日志也要按私密数据保护。

密钥无效、CLI 没有声明所需方法、认证失败或强制使用打印模式时会停止。撤下设置并重启可恢复原登录流程。未指定文件时，MPA 不主动选择 API 账户。只在启动环境中设置 `GEMINI_API_KEY` 不会启用这套登录流程。

在装有 AGY、Node.js、Git 和 Python 3 的机器上，从仓库根目录运行下面的[独立演练](../tests/e2e/agy_loopback.py)。它使用真实 AGY 1.6.1、临时 HOME、一次性测试值与本地回环模型。检查无 Git 工作区、秘书和工单身份、原生文件操作、快照验收、重启、重放与中断。没有使用服务商账户。

```sh
cargo build --locked --release --bins
python3 -B tests/e2e/agy_loopback.py
```

## Pi Agent

从仓库根目录安装本地 Pi 包（或单次用 `-e` 加载调试，零额外 npm 依赖）：

```sh
pi install ./plugins/pi
pi list
# 或单次临时加载，不写入 settings.json：
pi -e ./plugins/pi
```

[Pi 包清单](../plugins/pi/package.json)和[扩展入口](../plugins/pi/extensions/agent-channel.js)随源码提供，自动兼容两种 Pi 运行时：

- **Pi 1.x（原生 MCP）：** 自动调用 `pi.registerMcpServer("agent_channel", ...)` 注册本地 `agent-channel mcp` 服务，可在会话内通过 `/mcp` 管理连接与暴露方式（默认遵循 Pi 的 MCP 暴露策略，或通过 `AGENT_CHANNEL_PI_EXPOSURE=direct|codemode|deferred|hidden` 指定；工具规范名为 `mcp__agent_channel__<tool>`）。
- **Pi 0.x（旧版无原生 MCP）：** 自动回退为单个常驻 `agent-channel mcp` stdio 桥接进程，启动时通过 `tools/list` 动态注册可用的 `mcp__agent_channel__*` 工具，并在 `session_shutdown` 时清理子进程。

支持通过 `AGENT_CHANNEL_BIN` 指定 `agent-channel` 绝对路径。若仅使用 Pi 1.x 原生 MCP 配置而不安装 Pi 包，也可运行：

```sh
pi mcp add agent_channel -- agent-channel mcp
pi mcp list
```

（若需把等待类调用的单次超时从默认 60 秒提高到 75 秒，可直接合并 [Pi MCP 配置](../plugins/pi/mcp.json) 到全局 `~/.pi/agent/mcp.json` 或项目 `.pi/mcp.json`，或在对应条目的 JSON 中补充 `"timeout": 75`；与 `pi install ./plugins/pi` 二选一，避免重复注册。）在有上述环境变量的终端启动 `pi` 新会话即可继承 `AGENT_CHANNEL_STATE_DIR` 与本 Agent 凭据；若需在本地 `mcp.json` 中显式配置，仅使用 `${VAR}` 或私密本地路径，勿将凭据提交到 Git。参见 [Pi 文档](https://pi.dev) 与 [earendil-works/pi](https://github.com/earendil-works/pi)。

## 按需执行的宿主与模型

每次 Run 都启动新宿主，重新核验执行身份和实际启动模式。[运行环境记录](workflows.md#查看和更换运行环境)保存下表中可取得的字段。宿主握手与任务结果分开记录。版本号不能证明调用权限，仍由守护进程按当前 Run 和身份检查每个操作。

| 宿主 | 版本和模型的来源 |
|---|---|
| Codex | app-server 初始化返回的版本号与 `thread/start` 报告的模型。不会保存整个 User-Agent |
| DSH | 从实际启动的 `@deepseek-ai/dsh` 安装包核对版本，单独保留 ACP 代理版本。无法核实安装包时采用代理报告值。按需任务指定模型时检查候选和选择结果 |
| AGY | ACP 初始化返回的代理版本和协议，读取当前模型或使用成功设置的模型。应答明确报告其他模型时停止发送提示。显式 Gemini 登录继续核对认证能力 |
| Pi | 当前 host 脚本加载的 SDK 版本和新会话实际选择的模型。旧脚本未返回这些字段时为未知 |

通过 MCP 列工具时，工具服务器使用本次 Run 的受限凭据登记协商版本。旧程序缺少诊断接口时仍可完成工具发现。会话标识、私密环境变量和原始握手内容不进入版本记录。按需任务遇到不兼容的 ACP 协议时停止派发本次提示，查看工单诊断后再决定是否重试。

## 个人对话中的宿主请求

**验证条件**　Linux 上的正式客户端、一次性登录来源、真实终端和回环模型。四种宿主均能发现下表列出的个人工具，以秘书身份完成认证的 `whoami`。这些测试验证发现、权限和传输。模型自主判断的结果单列在[本轮验收记录](acceptance-m64-m70.zh-CN.md)。配对设备看不到个人请求。

| 宿主和模式 | 发现与认证 | 可转交的问题 | 可转交的许可和实际选项 | 取消、超时与限制 |
|---|---|---|---|---|
| Codex 0.180.0 app-server | 20 项，`whoami` 通过 | 实测 `message_user.request_user_input`。一次 1 至 3 题，按原选项或允许的自填回答。仅本机服务的单字段普通 MCP 表单有协议验证 | 个人会话为只读，命令和文件审批拒绝，权限请求不授予能力 | X 取消并中断本轮，避免空答案继续计费。超时或断线终止。关闭转交后本版仍列出该命名空间，调用返回不可用 |
| DSH 0.3.0-rc.5 ACP | 20 项，`whoami` 通过 | 平台提问 | 原装策略使用平台许可。组织与人事目录（`people`/`projects`/`models`/`staff_config`/`team_*`/`candidates`/`history`）由本机秘书直查免弹窗；仍受限的 `coordination` 等跨项目视图实测原生读取许可，关联工具通知与调用号，按宿主给出的 ID 选择允许一次、拒绝一次或取消 | X 取消。缺通知、会话已换、过期或无安全选项时不允许。没有启用永久许可 |
| Pi 1.10.0 SDK | 20 项，`whoami` 通过 | 临时扩展实测 `select`、`confirm` 和 `input`。返回原选项、布尔值或自填文字 | SDK 的确认题只答题，业务和读取由平台另行核对 | X 取消。SDK 主动结束、撤权和过期后拒绝迟到答复。CLI RPC 另验三种取消，当前命令行降级模式不转交个人请求 |
| AGY 1.6.4 ACP | 20 项，`whoami` 通过 | 平台提问 | 绑定的个人会话中组织与人事目录直查免弹窗；仍受限的 `coordination` 等视图实测原生读取许可，按当次选项允许一次、拒绝或取消。关闭原生转交时走平台许可 | 此版本在拒绝或取消后可能直接结束生成，终端显示中断。过期和断线后不能补批。会议和受限角色保持工具过滤及钩子限制 |

**时限与身份**　每个原生请求最多 75 秒，同时受当前轮剩余时间约束。Esc 暂缓不会延长期限。只有仍在线的原宿主、原调用、原身份和会话可以使用回传。平台待办另行持久化。原生调用消失后，重新打开终端也不会重发旧答案。每轮最多 8 个原生请求。公开的通知不带问题和回答正文。

**一次读取与直查边界**　平台与 ACP 原生请求共用同一份权限清单。本机秘书调用 `chat_lookup` 查询组织人事目录、任职配置、宿主可发现模型与本人脱敏历史索引时直接返回、零次读取弹窗；跨项目冲突（`coordination`）及项目正文视图仍受权限门禁保护，ACP 原生许可仅转交仍受限的 `coordination` 视图，其余项目正文走平台许可。平台仍校验实际调用，已有同范围的会话许可会复用，用户拒绝的范围在该会话内不再询问。原生许可不能放开沙箱、工作区或其他角色的限制。

| 个人工具 | 使用范围 |
|---|---|
| `whoami`、`chat_lookup`、`chat_question` | 核对身份、按需查询、提问。本机秘书可直查组织目录（`people`/`projects`/`models`/`staff_config`/`team_*`/`candidates`/`history`），项目正文仍需许可；成员只可在任职和个人资料边界内查询 |
| `chat_staffing`、`chat_assignment`、`chat_import` | 秘书拟办人员、任职和本机项目接入。`chat_staffing` 支持空实例目录只读发现、常用模型名匹配、显式 `choose_model` 版本化选型与合并审批（批准时幂等建实例） |
| `chat_person`、`chat_group`、`chat_project`、`chat_model_config` | 人员、小组、项目与模型配置。敏感登录材料只由本机用户输入 |
| `chat_order`、`chat_message` | 单张工单、排队工单批量操作和指定对象的消息 |
| `chat_briefing`、`chat_governance` | 简报和共享跟踪、关系、问题与项目知识。授权与写入各自审阅 |
| `chat_goal`、`chat_inquiry`、`chat_meeting`、`chat_coordination`、`chat_delivery` | 秘书拟办目标、验收、代问、会议、协调和交付 |
| `chat_follow` | 秘书跨重启与换模型核对未结事项（`matters`）、已办回执（`status`）、撤销未批事项（`dismiss`）或找回在办方案（`withdraw`/`continue`），不能用文字替用户批准 |

AGY 1.6.4 的 Gemini 档位复测中，回环端能区分两档请求，但 ACP 未回报实际选择。界面仍显示未核实。其他版本不据此推断。

在守护进程启动环境设置 `MPA_NATIVE_REQUESTS=off` 可关闭原生转交。其余[分项开关和恢复步骤](recovery.zh-CN.md#个人会话与办理中断)可按需要分别使用。

## 按会话核对工具

四种宿主共用本机服务。命名可以带宿主前缀，先查看本会话实际公布的工具，用 `whoami` 核对身份。可发现的工具仍按当前身份和任职逐次检查权限。

| 使用场景 | 入口与边界 |
| --- | --- |
| 与指定的人联系 | 用 [`contacts`](contacts.zh-CN.md) 确认返回的身份或本次任职，原样传给 [`direct`](direct-messages.zh-CN.md)。同名先消歧。原有 `send` 和 `receive` 保留旧语义 |
| 秘书查询 | [`secretary_team`](secretary.zh-CN.md) 按本轮许可返回在任团队和指定项目事实。仅解释原话时不发送项目资料 |
| 按需工单 | [`project_candidate`](candidate-inspection.zh-CN.md) 查看固定输入或子单候选。Leader 可以查看文件、差异和证据。要求独立复验时，另派非作者验证整合结果 |
| 工单会话收尾 | [`project_work`](work-interactive.zh-CN.md) 读取进度、预检、确认、查结果。收到 `accepted` 就停止写入，凭票据查询最终回执。同一轮只选一种提交途径 |
| 工作接续 | [`project_context`](work-interactive.zh-CN.md) 返回可见的检查点、决定和反馈。只读助手还要有单独限额，只能阅读选中的摘录 |
| 常驻 PLAN | 成员用 `project_plan` 交付，Leader 核实 `delivery_id` 后验收。旧的派单编号只能表明已经派过 |

M43–M49 验证了四种 CLI 的隔离登录、工具发现、允许和拒绝调用。上一轮实模自主项目单列在[联合演练记录](acceptance-m43-m49.zh-CN.md#j5)。使用其他宿主版本时重新核对原生工具、模型参数和实际读写隔离能力。写入范围和交付前的差异检查无法限制宿主进程的网络和文件访问。

## 跨 harness 验证

只核对本机 CLI 的工具发现和身份时，可按 [V27 独立检查](verification-harness-m78.zh-CN.md) 使用临时身份和独立配置。该检查不发送对话，逐个宿主报告结果和未覆盖项。

用一次性状态、记忆目录和两个测试编号启动同一服务。在测试用的 MPA 记忆配置中关闭 LLM 和 Embedding，使用本地检索。两个独立插件会话分别使用自己的凭据。先通过 `tools/list` 核对可用工具，再分别调用 `whoami` 确认编号不同。以下示例使用 MCP 工具名和参数，省略宿主添加的前缀。

**消息和会议**

用 `send` 从 A 发消息给 B。B 用 `receive` 读取，处理后用 `ack` 确认。用 `meeting_create` 建立双方参加的会议。分别调用 `meeting_ready`，用 `meeting_status` 确认阶段变化后提交 `meeting_summary`，最后用 `meeting_summaries` 核对结果。参见[会议协议](../README.zh-CN.md#meeting-模式)。

**私有记忆和共享知识库**

在空白测试库按顺序操作。实际使用时只把允许全员读取的材料写入共享知识库。

| 会话 | 工具 | 参数 | 预期结果 |
| --- | --- | --- | --- |
| A | `memory_add` | `{"tier":"l1","content":"privatecheck812"}` | 写入 A 的私有记忆 |
| A | `memory_search` | `{"query":"privatecheck812","scopes":["l1","l2","l3"]}` | 命中刚写入的记录 |
| B | `memory_search` | `{"query":"privatecheck812","scopes":["l1","l2","l3"]}` | `hits` 为空 |
| A | `kb_upsert` | `{"doc_id":"shared-demo","title":"Demo","content":"sharedcheck812"}` | 保存共享文档 |
| B | `kb_search` | `{"query":"sharedcheck812"}` | 命中 `shared-demo` |
| B | `memory_search` | `{"query":"sharedcheck812","scopes":["kb"]}` | 命中的 `scope` 为 `kb` |

保持目录和编号不变，重启服务并重新连接两个会话，重复三类搜索。身份来自会话凭据，在私有工具的参数中加入 `agent_id` 会被拒绝。若共享文档也查不到，先核对双方的 `AGENT_CHANNEL_STATE_DIR` 和[服务实际使用的记忆目录](memory-api.md#storage-layout-outside-project-workspace)。

## 为模型实例导入私有来源

同一台机器上可为同名模型准备多份登录材料。为每份登录准备一个独立的私有目录，只放你信任的文件。每个文件必须由当前用户独占，权限为 `0600`，大小不超过 2 MiB。不接受符号链接、硬链接和空凭据。用与守护进程相同的状态目录执行以下命令。命令行上只填类型、显示别名和目录，不填密钥。

```sh
mpa models source import pi team-a "$HOME/private-logins/team-a"
mpa models source list
```

| 类型 | 必需文件 | 可选文件与用法 |
|---|---|---|
| `codex` | `auth.json` | 从 `config.toml` 读取允许的提供方配置。不会沿用日常会话的 MCP 和 hooks |
| `dsh` | `.credentials.yaml` | `dsh-base-url` 保存服务地址。尽量用 `provider/model` 区分同名候选 |
| `pi` | `auth.json` | `models.json` 配置提供方，`settings.json` 只继承默认提供方和模型。推荐写完整的 `provider/model` |
| `agy-oauth` | `antigravity-oauth-token` | 可带 `settings.json`。此登录方式不能用于快照运行 |
| `agy-gemini` | `gemini.key` | 单行 Gemini 密钥。可用 `gemini-base-url` 指定服务。快照资格按各席位的来源判断 |

DSH 和 Gemini 的单独地址文件只支持 HTTPS 或本机回环 HTTP，无嵌入凭据、查询参数或片段。其他宿主的提供方设置由各客户端解析。导入前核对地址、模型目录和登录内容，特别是自定义提供方。别名会显示在本机界面，勿填私密内容。

导入会复制白名单文件到状态目录的 `model-sources`。原目录的后续修改不会影响已保存修订。轮换时在导入命令末尾加上原 `source_id` 和原修订号，编辑实例选择新修订，再预览并确认要切换的席位。旧来源仍供旧修订使用。请妥善保管来源目录和运行数据目录中的登录副本。项目库、工单、项目备份均不保存登录材料。换机恢复需要单独安全迁移该私有目录，或重新导入并明确改绑。

在[实例与批量配置](conversation.zh-CN.md#实例与批量配置)里选择来源。启动时复查文件权限和内容摘要，分开使用登录目录、缓存与会话。私有登录仅支持托管会话，不接受强制无头模式或跨来源续接。缺失、损坏或被停用时请修复来源或明确切换。旧的宿主登录方式（包括进程级 `MPA_AGY_GEMINI_KEY_FILE`）仍供未指定来源的配置使用。

### 本机只读发现

`mpa models` 的 `capabilities` 包含 `models.discover.v1` 时，本机可单独读取候选。也可进入[实例与批量配置](conversation.zh-CN.md#实例与批量配置)，在登录或实例上按 `d`，或在秘书一对一对话中通过 `chat_lookup(view="models", discover=true)` 与空目录 `chat_staffing` 复用同一只读发现服务（不试调模型、不自动保存实例）。服务角色的「指定模型」会定位到该角色的登录，常驻子模型用 `b`。

    mpa models '{"action":"discover","harness":"pi","role":"leader","scene":"work"}'

通过本机 UDS 的 `POST /api/v1/models` 调用同一动作。缺省使用宿主原登录，私有来源传入导入时得到的完整 `source_ref`。可同时传 `project` 和 `instance` 核对项目。执行场景有 `work`、`snapshot`、`resident`、`service`、`meeting`、`default`。只有常驻场景可选 `subagent`。AGY 快照执行需要 Gemini 来源。

| 返回范围 | 含义 |
| --- | --- |
| `complete` | 此次宿主枚举到的可选项。DSH 读取嵌套 ACP 选项，Pi 读取隔离 SDK 离线登记表，AGY 读取 ACP 模型选项 |
| `partial` | 候选有限。Codex 的 `model/list` 来自宿主内置目录，私有网关的配置值另以 `current` 标出。网关可能拒绝某些内置项 |
| `current_only` | 只取得当前选项，可手填 |
| `unsupported` | 无只读枚举入口，或额外插件和命令配置不适合只读探测 |
| `unavailable` | 检查 `reason` 提示的来源、安装、超时或登录问题后重试 |

明确选中后把 `selection` 与原 `harness`、`source_ref` 一起用于模型实例。显示名只供阅读。`observed_ms` 是取列表的时间，`verified_ms` 为空表示未验证推理。查看列表不会切换实例，也不会发送提示词、绑定身份或领取 Run。每次使用临时目录，子进程探测限时 15 秒，最多 4 个并发、256 个候选。列表截断为 `partial` 时，DSH 和 AGY 会保留已识别的当前型号。AGY 只报告当前值却未在 `availableModels` 中列出的原生 ID 可继续显示，不作为显式选档的依据。同源并发共享结果，私有登录按二进制版本、来源修订、角色及场景隔离缓存 60 秒。默认登录不复用已完成的结果。`refresh: true` 强制刷新。切换来源后应重新选择。

若本机声明 `models.effort.v1`，每条候选另含 `effort`。其中 `levels` 只列出当前来源和版本可识别的档位，`default` 为空表示默认值未知。当前选中值、目录能力和真实请求是否成功分别记录。换账号、宿主、场景或模型时请重新发现。也可在发现请求中附上候选的完整 `selection`，让 DSH 在临时会话中先选模型，再读取该模型的 ACP 档位。

| `effort.kind` | 使用方法 |
| --- | --- |
| `parameter` | Codex 参考 `model/list`，私有网关仍需单独核实。DSH 使用当前模型的 `configOptions`。Pi 使用已安装 SDK 的 `getSupportedThinkingLevels` |
| `variant` | AGY Gemini 1.6.1 / 1.6.3 / 1.6.4 按受测系列和实际候选取交集。选择 `variants` 中的完整原生 ID。只有列出了 `default_selection` 才能选未附档位的原生 ID |
| `unsupported` | 宿主明确报告无独立档位，如 Pi 的非推理模型 |
| `unknown` | 没有可靠依据。保留原生模型值，不按名称拆分或猜测档位 |

本机回环验证使用 Codex CLI 0.180.0、DSH 0.3.0-rc.5、Pi 1.10.0 和 AGY 1.6.4（Gemini）。运行 `python3 -B tests/e2e/harness_profiles.py codex`，或将最后一项换为 `dsh`、`pi`、`agy`，可复测双来源并发、认证的 `whoami`、切换、重启和来源丢失。加 `--legacy` 验证原有登录路径。AGY OAuth 使用脚本宿主测试，未登录真实账号。

同一脚本加 `--roles` 可验证常驻 Leader 从原登录切到私有实例、重启后维持登录、离任、秘书与 Manager 分别使用两个来源。测试向本机服务发送工具调用并核对身份、请求模型和会话报告。常驻子模型使用同一来源，切换主模型前也要确认新来源提供该子模型。测试不会修改个人客户端配置。

`python3 -B tests/e2e/model_selection.py` 用真实 Pi 和两个仅连接回环端点的临时来源，演练取消、刷新、实例保存、席位选择、服务角色预览以及一次带身份核对的工单。验证时比对 `claim.requested_model`、`claim.source_ref`、`session.model` 和实际收到请求的端点。宿主未报告时显示未知。明确冲突会中止正文派发。

### 会话中的推理强度

每次启动先读取已冻结的模型和档位。常驻主会话使用 `effort`，子代理独立使用 `sub_effort`。恢复已有会话时优先使用会话保存的显式值。清除覆盖后，新会话继续使用原来的客户端配置或 SDK 默认值。更改个人档位不会改写宿主的日常配置文件，也不会修改守护进程的环境变量。

| 宿主 | 显式选择的下发和核对 |
| --- | --- |
| Codex | 写入该角色的隔离 `config.toml`。app-server 按当前 `model/list` 检查档位，在新建和恢复线程时传入 `model_reasoning_effort`，逐轮传入 `effort`。核对线程回报的 `reasoningEffort`。手动选择无头模式时用单次 `-c` 参数，无法取得线程回报 |
| DSH | 先通过 ACP 选定模型，按新模型返回的 `configOptions` 核对可选值及选项 ID。当前值相同时无需再次设置。未显式选择时保留原有 `MPA_DSH_REASONING_EFFORT` 行为 |
| Pi | SDK 解析原生模型规格和旧的 `:level` 简写。独立档位与简写须一致。桥接只向 SDK 传一份 `thinkingLevel`，再核对会话实际值 |
| AGY | 仅对 Gemini 1.6.1 / 1.6.3 / 1.6.4 当前登录列出的、已验证的完整原生 ID 接受显式档位。通过 ACP 的 `session/set_model` 传递完整 ID。未知型号和旧绑定仍可按原生 ID 使用 |

DSH、Pi 和 AGY 的无头模式无法完成相同的会话核对，显式设置档位时要求使用托管会话。宿主明确拒绝档位或回报冲突时不会发送工作正文。请重新发现并选择当前模型可用的档位，或清除显式覆盖后新建会话。

Run 的 `session.sent_effort` 表示下发的档位，`session.effort` 和 `session.model` 记录宿主报告。ACP 已处于请求档位且未发送设置时，`sent_effort` 可以为空。空回执只代表请求得到响应，`effort_status` 为 `unverified`（未核实）。明确报告、明确拒绝和回报冲突分别记为 `verified`、`rejected` 和 `mismatch`。旧历史缺失的字段保持未知。宿主报告也不能代替对实际网关支持情况的核验。

#### 复测档位与会话恢复

先构建发布模式的命令行程序。以下示例使用 Codex，将 `codex` 换成 `dsh`、`pi` 或 `agy` 即可验证其他已安装的客户端。测试使用临时身份、独立登录和本机回环服务，无需真实模型凭据。

```bash
cargo build --locked --release --bins
python3 -B tests/e2e/harness_profiles.py codex --effort
python3 -B tests/e2e/harness_profiles.py codex --effort --legacy
python3 -B tests/e2e/harness_profiles.py codex --effort --roles
python3 -B tests/e2e/harness_profiles.py codex --effort --meeting
MPA_TEST_HOST=codex cargo test --locked --release --test host_effort real_subagent_effort -- --ignored --nocapture
```

工单测试对照 `claim.requested_effort`、会话回报、回环请求和 `whoami` 身份，默认并发使用两个来源。首个工单等待模型回复时，把席位从低档切到高档，检查首个工单保留原登录和低档，下一单再改用新登录和高档。`--legacy` 验证单一旧登录。角色测试还会给常驻主会话和子代理分别指定 `high` 和 `low`。会议测试会实际验证可见的 Codex `apply_patch` 与 AGY 写入和命令工具受阻，再中断一次会议并检查宿主退出。

最后一条命令单独验证真实子代理。两个子进程分别在独立登录中启动，宿主重启前交换默认档位，再恢复原会话并核对两轮请求。Pi 额外覆盖旧的 `model:level` 规格。AGY 的回环预算断言仅适用于测试指定的两个 Gemini 原生 ID。
