# 离线检查和升级旧库

升级前可先用[本机停写命令](#等待在途任务完成)停止领取任务，等待正在运行的任务和记忆写入收尾，关闭守护进程、独立管理服务和独立记忆 TUI。仅设置 `MPA_HOST_MODE=off` 仍会打开数据库并执行恢复。

## 从 0.3.0 升级

v0.4.0 的状态库最低写入版本从 35 升至 38。版本 36 加入秘书草案和回执，37 保护显式模型强度，38 加入项目小组、人员关系与工单归属。个人和工作记忆的最低写入版本仍为 3，共享知识库仍为 2。

升级前先停写并[核验三处存储的备份](recovery.zh-CN.md)，另行保护私有登录与身份凭据。升级后核对待生效的切换、模型来源和修订、已办步骤、旧工单报告及未结会议。未设置强度的旧席位继续沿用原行为，AGY 的完整原生型号保留。旧程序会拒绝写入版本 38 的状态库。需要回退时，用原版本在隔离目录恢复升级前的兼容备份。

**检查待派的旧子单。** 若工单缺少分派记录，系统用原工程最近一次工作 Run 的领取身份核对。没有可靠证据的子单仍在原工程，不会派给同号新人。看板显示「核对责任人」时，先检查原报告、工作区和在途执行。确需继续的子单由用户或项目负责人[明确改派](workflows.md#工单操作)。改派会把子单转为就绪，原有执行授权可能使它立即启动。仅重试不会补回身份。

## 从 0.2.2 升级

**请先停写，核验状态、托管数据和记忆的备份，再启动 0.3.0。** 同时更新守护进程、独立记忆服务和终端。升级不会自动授予单目标执行或总经理补员权限。完整步骤见[发布说明](releases/v0.3.0.md#从-022-升级)。

| 数据库 | 0.2.2 最低写版本 | 0.3.0 最低写版本 | 核对重点 |
|---|---|---|---|
| 状态库 | 29 | 35 | 人员资料、接入草稿、组队、缺员、执行授权与补员委托 |
| 个人与工作记忆 | 2 | 3 | 分批任务来源、覆盖范围和重试回执 |
| 共享知识库 | 2 | 2 | 原有知识库与向量来源 |

迁移中断后，先排除占用或空间问题，再用同一组路径执行新版迁移。旧程序不能写入升级后的库。回退时保留升级后新增记录，在隔离目录使用兼容备份。实测步骤见[升级与换机](acceptance-m29-m35.zh-CN.md#joint)。

## 升级演练

用已核验的同平台发行包分别准备 v0.3.0、v0.2.2 两个目录。分别保留完整解压目录。每个目录顶层应有 `mpa`、`mpa_agent`、`mpa_project`、`agent-channel`、`agent-memory-tui` 和 `plugins/`。Linux 包还需保留原有的 `runtime/`。在仓库根目录构建当前程序，确保 `PATH` 能找到 Pi，v0.2.2 用例还需 tmux。演练会自行建立临时 HOME、三处存储目录、测试身份及私有登录。Pi 只访问本机回环服务，AGY 仅核对保存的原生 ID。

```sh
cargo build --locked --release --bins
python3 -B tests/e2e/workbench_040_upgrade.py --legacy-bin-dir /path/to/v0.3.0
python3 -B tests/e2e/workbench_upgrade.py --legacy-bin-dir /path/to/v0.2.2
```

如程序不在默认构建目录，可用 `MPA_E2E_BIN_DIR` 指向当前程序目录。临时目录路径过长会导致 Unix 套接字无法启动。可把 `TMPDIR` 设为有足够空间的短路径。

[v0.3.0 演练](../tests/e2e/workbench_040_upgrade.py) 从最低写版本 35 起步。先让旧服务提交一份工单报告，在会议进行中登记同名登录之间的切换，再用一次性副本验证中断重试、旧程序拒写和重启后的步骤回执。新客户端在旧服务上提交显式强度会被拒绝。旧客户端在新服务上改名会保留强度，换来源需重新选择强度。脚本还会检查空白状态的默认行为，分别用对应版本核验和隔离恢复两份备份。

[v0.2.2 演练](../tests/e2e/workbench_upgrade.py) 另建旧状态，覆盖个人记忆升级中断、换机、私有来源重绑和 Linux 托管服务替换。实际回退时请保留升级后新增的记录，按照[隔离恢复说明](recovery.zh-CN.md)操作。

## 安装时更新托管服务

从 0.2.2 起，Linux 安装器会检查当前状态目录下的本机服务。若服务由 MPA 自动拉起，安装路径、启动参数和存储目录匹配，且程序内容已改变，安装器会自动停写、等待在途工单完成、制作并核验私有备份，再解除本次停写并启动新程序。启动后会核对运行版本和程序内容。同一版本重新编译也会比较文件内容。重复安装相同程序会保留现有进程。离线安装时若没有运行中的服务，安装器不会启动它。

安装器在替换程序前检查托管服务。新版守护进程会在停写时检查常驻宿主、秘书和 Manager 活动、待处理子会话和执行作业。通过 `exec.sock` 启动且未指定 `owner_agent_id` 的作业也会推迟升级。检查期间，已连接的客户端也无法启动新作业。出现 `upgrade_busy` 时保留原服务和安装文件，等相关会话和作业结束后重试安装。

对于不支持升级停写检查的旧版服务，安装器会检查可见的子进程和常驻进程记录。旧版无法在停写事务中检查并发启动的会话，升级期间请避免发起新操作。

切换会短暂断开连接，请先关闭独立写入者，预留足够的备份空间。备份在状态目录旁的 `mpa-before-upgrade-<停写 ID>`，请按[备份说明](recovery.zh-CN.md#覆盖范围)保管。安装器不会自动删除已有备份或解除其他维护操作。备份或复制失败时，若磁盘上的守护程序仍与原进程内容相同，安装器会在迁移前尝试恢复该服务。新程序打开数据库后，安装器不会让旧程序回写。若停写后发生错误，请用 `mpa doctor --storage` 核对维护阶段和 ID，再按下文恢复，勿手工移除标记。

使用 `mpa install --no-restart` 或 `./install.sh --from-source --no-restart` 可保留原进程。手动启动、使用其他套接字、无法确认归属的服务和非 Linux 主机需按下方流程单独升级。

## 手动升级前检查

先确认状态目录、托管数据目录和记忆目录。使用实际启动参数替换下例路径，若记忆目录来自 `memory-config.json`，可不设置 `AGENT_MEMORY_DIR`。

```sh
export AGENT_CHANNEL_STATE_DIR=/path/to/state
export MPA_DATA_DIR=/path/to/data
export AGENT_MEMORY_DIR=/path/to/memory
mpa doctor --storage
```

也可运行 `agent-channel --state-dir /path/to/state storage-check --data-dir /path/to/data --memory-dir /path/to/memory`。两种检查都不启动服务或模型。请显式指定状态目录，因为 `mpa` 默认使用用户状态目录，`agent-channel` 默认使用当前目录下的 `.agent-channel`。

| 检查结果 | 处理方法 |
|---|---|
| `state`、`data`、`memory` | 核对真实路径。检查 `missing` 中的缺失项。新安装或仅使用记忆功能时，部分目录可以尚未创建 |
| `databases` | 核对每个文件的用途、格式、最低读写版本。格式 0 表示识别出的旧库。格式 1 使用 SQLite 的 application_id、user_version 和 mpa_format 记录 |
| `counts` | 保存项目、工单、待决提案、未完成 Run 和未结问题的数量。旧库中尚不存在的表没有相应计数 |
| `writable: false` | 兼容读取但不能迁移。检查 `maintenance`、`protected_roots`、最低写入版本和 `workspace_errors`。后者列出路径与项目记录不符或缺少 HEAD 的 Hub，以及数据目录或身份标记不符的快照项目。私有库或标记缺失见 `missing` |
| `storage_busy` | 已有进程占用状态、托管工作区或记忆目录。核实服务状态，不要删除锁文件 |
| `unsupported_storage_format` | 用兼容版本核查。不要手改版本号、删除数据库或忽略错误继续启动 |
| `pending_rollback_journal` | 保留现场及日志，在隔离副本上核查未完成的 SQLite 事务 |

离线命令会锁定已有的 `workspaces` 目录。含项目的守护进程会在启动预检时取得同一把锁，空实例在第一次建项时取得并持有到退出。即使状态和记忆目录不同，多个实例也不能同时接管同一个工作区目录。隔离演练要给 `MPA_DATA_DIR` 另配副本。目录锁由本机进程协作执行，不能阻止无预检的旧程序访问文件。

## 等待在途任务完成

使用支持写入版本 20 或更高版本的本机守护进程，先在与上面相同的环境中运行 `mpa doctor --pause`。若启动时另传了 `--data-dir` 或 `--memory-dir`，在这里用环境变量指定同一位置。命令只连接本机状态目录内的管理套接字。HTTP 管理令牌、配对设备和独立记忆服务不能发起停写。旧程序或独立服务须按原流程停服。

守护进程在领取工单、组合与交付的同一条数据库队列中登记停写，阻止新领取和配置切换，等已领取的 Run、管理请求和记忆队列完成后退出。期间保留在途 Run 的限定身份。普通终止信号会中断执行，维护时应等待命令完成。请另外停止不受守护进程管理的进程，包括会直接编辑文件或操作外部仓库的程序。

成功时输出与 `mpa doctor --storage` 一致的 JSON。核对 `maintenance.phase` 为 `paused`，保存 `maintenance.id`。记录包含原宿主开关、记忆调度开关和各项目实例的状态、启用与自动执行设置。在途操作若改变了项目设置，`at_stop` 单独列出停服时的值。核对 `protected_roots` 中的状态目录、数据目录下的 `workspaces` 及记忆目录。三处私有标记和状态库共同阻止新版程序启动、自动拉起、迁移或换个状态目录接管相同数据。不要手动移除标记。

- 若客户端掉线，重试 `mpa doctor --pause` 可读取同一次停写。客户端等待守护进程释放目录锁最多 65 分钟。超时不会替用户解除停写。
- 若停服后只读检查为 `draining`，停写中途发生了中断。保留现场，检查未完成的 Run、外部回执、记忆写入和可能仍在运行的进程。此时不能当作备份就绪。决定放弃这次停写时才执行 `mpa doctor --abort-pause ID`，下次启动按正常恢复流程核对未决工作。
- 完成核对和备份、确定仍由本机继续工作后，用保存的 ID 执行 `mpa doctor --resume ID`。它检查原目录及标记后解除停写。服务仍保持离线，按原宿主开关另行启动，项目开关不变。
- 需要换机时使用支持写入版本 21 的守护进程停写，按[换机交接](recovery.zh-CN.md#换机交接)操作。`retired`、`isolated`、`installing` 和 `abandoned` 均不能用普通 `--resume` 或 `--abort-pause` 解除。
- 解除时中断会留下 `releasing` 或 `aborting`。用相同命令和 ID 重试。路径或标记不符时先核对目录和备份，禁止凭猜测清除记录。

## 数据库写入版本

个人记忆、工作记忆与共享知识库使用格式 1，最低读版本为 1。共享知识库最低写版本为 2，个人和工作记忆最低写版本为 3。版本 3 在同一事务中加入私有 LLM 分批记录和重试确认回执。备份和还原核对两张表。中断可重新迁移，已登记后缺表将停写。请求结果未知时按[批次记录](memory-api.md#token-budgets-and-recoverable-batches)核对，迁移本身不会重试。回退使用升级前的完整副本。

版本 2 记录向量来源。升级时在同一事务中添加向量来源字段并登记写入版本。旧向量保留，来源未知时只使用原文和关键词检索。离线升级不会向模型服务发送数据。需要恢复语义检索时先[核对服务和重建范围](memory-api.md#embedding-maintenance)。

状态库使用格式 1，最低读版本为 1。加入 Git 回执后最低写版本为 2，加入建项回执后升至 3，加入秘书身份及交办回执后升至 4，加入对话、长期事务、订阅与通知游标后升至 5，加入[对话设备](conversation.zh-CN.md)及本机私人消息过滤规则后升至 6，加入[本机快照](snapshots.zh-CN.md)后升至 7，加入快照项目及[导入回执](snapshots.zh-CN.md#从目录或提交新建项目)后升至 8，加入[旧 Hub 迁移与回退](snapshots.zh-CN.md#从旧-hub-迁移)记录后升至 9，加入[一次性工作区](snapshots.zh-CN.md#一次性工作区)的输入、采集与清理记录后升至 10，加入[组合候选](snapshots.zh-CN.md#组合候选)的来源与进度后升至 11，加入[冲突处理](snapshots.zh-CN.md#处理冲突)记录后升至 12，加入[正式版本和恢复回执](snapshots.zh-CN.md#联合验证和正式版本)后升至 13，加入[交付工单、授权和回执](delivery.zh-CN.md)后升至 14，独立记录[每个交付动作](delivery.zh-CN.md#创建本机-git-交付分支)后升至 15，加入[外部输入和集成目标的绑定](delivery.zh-CN.md#外部基线变化后重新集成)后升至 16，加入[托管平台分步回执](delivery.zh-CN.md#分步核对)后升至 17，加入[交付回执与修复轮次的关联](delivery.zh-CN.md#用交付回执发布修复)后升至 18，加入[跨端交付确认](conversation.zh-CN.md#核对交付)后升至 19，加入停写记录后升至 20，加入[换机与退回回执](recovery.zh-CN.md#中断与回退)后升至 21，加入[运行环境记录和待生效的席位配置](workflows.md#查看和更换运行环境)后升至 22，加入[秘书接管快照项目](secretary.zh-CN.md#按预览接管快照项目)的工单关联后升至 23，加入[交付要求和次日汇报](secretary.zh-CN.md#交付要求和次日进度)后升至 24，加入[交付准备单](delivery.zh-CN.md#让-leader-处理已登记的交付要求)后升至 25，加入[模型实例和团队批次](workflows.md#模型实例和团队批次)后升至 26，加入[私有来源引用](harnesses.md#为模型实例导入私有来源)和来源索引后升至 27，加入[常驻和服务角色](workflows.md#常驻和服务角色)的偏好、宿主报告与重启回执后升至 28，加入需求会议的名单、执行记录、消息来源、决定回执和纪要后升至 29。`counts.requirement_meetings` 统计会议，`counts.meeting_runs` 统计尝试，`counts.meeting_minutes` 包含草稿和正式纪要。新版不会将旧设备自动升级为可读、可发言或可决定的会议设备。`counts.role_preferences` 统计各宿主的选择，`counts.role_receipts` 统计切换与清除回执，`counts.resident_restarts_pending` 统计尚未确认的重启。旧程序会忽略账号选择，因此不得直接写入新版状态库。换机时需要单独准备登录来源。`counts.model_profiles` 统计创建过的实例 ID（含删除记录），`counts.model_receipts` 统计目录和默认配置的写回执。旧席位的显式模型与空值不变，不会自动绑定新实例。`counts.delivery_plans` 统计准备单。升级不会自动建单或授权。`counts.secretary_followups` 统计带后续要求的新目标。升级不会重解读旧消息或补排提醒。`counts.secretary_snapshot_goals` 统计保存了下单时版本的秘书目标单。旧单保留原回执，升级不补写推测的快照或路径授权。`counts.run_environments` 统计实际保存了环境信息的 Run，升级时保留旧 Run 的未知字段。`counts.delivery_reviews` 统计核对过的交付修订，含已决定和待决定的记录。升级时为现存项目的每张交付单补一张当前状态卡。不会新增设备权限或代替用户批准。`counts.issue_deliveries` 统计引用交付单的问题轮次，旧问题和旧回执维持原样。`counts.delivery_publications` 统计已核对的推送和 PR。`counts.external_inputs` 统计外部快照，`counts.delivery_integrations` 统计交付关联的集成目标。升级不会替旧的暂停单采集外部数据或恢复写入。`counts.delivery_steps` 统计动作数，版本 14 的每张本机交付单对应一个动作。`counts.delivery_drift` 统计因外部基线变化暂停的单。`counts.deliveries` 统计全部交付单，`counts.deliveries_pending` 统计排队、准备、已发出和待核对的单，`counts.delivery_receipts` 统计已确认的单。`counts.version_receipts` 统计晋升及恢复次数。`counts.conflict_orders` 统计历史和当前冲突单。`counts.pending_compositions` 统计排队、生成中、冲突及失败的组合。`counts.pending_snapshot_runs` 统计正在执行或待收尾的快照工单，`counts.retained_snapshot_runs` 统计需检查现场的记录。`counts.paused_migrations` 统计暂停领取及已准备的待切换项目。`counts.snapshot_projects` 统计快照模式项目，`counts.pending_baselines` 统计待核对的基线导入。`counts.snapshots` 统计已登记的可用快照，`counts.snapshot_attention` 统计写入中、回收中和隔离记录。对象完整性需另行使用 `verify` 核对。原提案设备继续使用独立授权。版本 4 的原话与回执在同一笔事务中转入消息记录，旧请求仍按原始参数去重。`counts.git_operations` 统计全部操作，`counts.git_in_flight` 统计已预占和结果待核对的写入。升级不会消耗授权或重新执行。若后者非零，保留原仓库和引用日志，在原实例上按[回写工作流](workflows.md#把已核对的提交交到一个新分支)核对。不能靠恢复旧备份撤销已写入的分支。

`counts.project_imports` 是已登记的建项请求总数，`counts.imports_in_flight` 是未完成数量。恢复前用 `mpa_project imports` 和[建项回执](workflows.md#可重试的建项)核对。离线升级不会替用户执行初始化或提交。

停写期间先[制作并核对三目录备份](recovery.zh-CN.md)，再单独保护外部引用和凭据。检查命令遇到非空 WAL 时会将主库和 WAL 复制到临时私有目录读取，需留出相应空间。不要把副本指回生产记忆库或工作区。旧版程序无法识别新格式，必须使用独立的程序目录和数据副本。

确认路径和备份、解除当前实例的停写保护后，在相同环境中执行以下命令。

```sh
agent-channel storage-migrate
agent-channel storage-check
```

迁移先检查所有已发现的库，再逐库执行已有的建表、补列和索引初始化。每个库成功后在事务中写入格式标记。中断后保留现场，排除问题再用同一组参数执行，已标记完成的库会跳过。离线迁移不会启动调度器或对未完成 Run 做收尾。对照迁移前后的计数和项目状态，确认无误后再恢复服务。正常启动也会预检，并在打开旧库时自动升级。

本工具检查存储格式、项目 Hub 路径、快照项目目录与身份标记和部分业务计数。[隔离还原](recovery.zh-CN.md#还原隔离副本)会重映射目录，核对 Git 提交和快照内容。外部操作仍需对账。恢复时不要用旧备份覆盖已经接受新写入的目录。

### 人员显示名

状态库最低写版本 30 增加人员资料、署名与本机改名回执。检查 `counts.person_profiles`（含秘书）、`counts.person_signatures` 和 `counts.person_receipts`。升级在同一事务中为原 Agent 和秘书补齐资料并安装署名触发器。中断后重新执行迁移。备份清单和还原核对涵盖三张表。升级后旧程序不得写入，回退请用停写前的完整副本。历史记录未保存姓名时只显示编号。

## 在临时目录验证跨版本兼容

[离线演练脚本](../tests/e2e/m17_compat.py)使用 Python 3.9 或更高版本、本机 Git 和两个版本的程序。以下命令在当前检出目录构建新版，并在临时目录中从 M16 源码构建旧版。已备好旧版二进制时，可直接把含有 `agent-channel` 和 `mpa_project` 的目录传给 `--legacy-bin-dir`。

```sh
cargo build --locked --release --bins
legacy=$(mktemp -d)
git archive c07918c | tar -x -C "$legacy"
cargo build --locked --release --manifest-path "$legacy/Cargo.toml" \
  --target-dir "$legacy/target" --bin agent-channel --bin mpa_project
python3 tests/e2e/m17_compat.py --legacy-bin-dir "$legacy/target/release" \
  --bin-dir "${CARGO_TARGET_DIR:-target}/release"
```

脚本会创建和清理临时 HOME、项目、身份与三个数据目录，安装两次并验证升级前后的文件摘要。可按先后顺序重复添加 `--earlier-writer /path/to/agent-channel`，分别验证中间版本能升级旧库，能只读检查新库，且被拒绝回写。该参数仅用于具备格式预检的程序。添加 `--migrate-hub` 可在完成一次真实的本地 Git 分支交付后，两轮导入旧 Hub，重启、切换、逐文件还原核对并回退。上例中的源码和构建目录 `$legacy` 由调用者保留。

演练还会交叉使用新旧客户端与服务，核对拒绝请求没有修改原仓库，重发已完成的操作只得到同一回执。输出包含耗时、原仓库新增的对象文件字节数、一次性样本执行 Git 回收前后的大小、二进制摘要、操作 ID 和提交。测试使用 256 个小文件、8 MiB 二进制和一个可执行文件，核对分支、暂存区与未提交修改后才在样本仓库运行回收。耗时受本机环境影响。

## 内部 LLM 协议配置

旧版私有配置缺少协议字段时沿用 Chat、温度和原输出值。保存协议会在同一份
`memory-config.json` 写入协议、输出字段与是否发送温度，文件保持 0600。协议字段本身不改变数据库。升级到 0.3.0 时，分批记录与状态库仍按上表迁移。
这部分新设置需要声明 `llm_protocols_v1` 的读写端。切换前保留原配置副本，停掉旧的独立管理进程。
换机时便携备份保留协议选择，需重新绑定凭据、复核地址与附加参数。回退先停写，再使用切换前的兼容副本，
旧版可能忽略新字段并发出 Chat 请求。

## 接入与组队

状态库最低写版本 31 新增本机接入草稿与请求回执。检查 `counts.intake_drafts` 和 `counts.intake_receipts`。两张表和格式号在同一事务升级，备份与还原计数涵盖二者。发布快照后中断可通过 `/drafts` 读取原始基线回执。取消未发布的接入只隔离对应预留，已落地的目录不删除。备份包含本机路径，请按私人数据保管。

最低写版本 32 新增 `staffing_steps` 以及按项目实例查询的索引。`counts.staffing_steps` 计入备份与还原检查。迁移原子更新表和版本，旧项目不会自动增员或发起模型调用。创建身份时先在私有凭据目录暂存 0600 文件，身份与回执一并入库。启动时核对已登记的令牌摘要，完成被中断的凭据发布，保留已有凭据。任期建议结果未知时回查步骤或改为自行选人。回执和草稿按本机隐私数据保管。

最低写版本 33 新增 `staffing_needs`。预检与备份还原对照 `counts.staffing_needs`，旧库缺表按零处理。缺员等待与申请同时写入。增补席位、剩余人数、工单解除和秘书回执同一事务提交，恢复后按实例和原请求号查询，避免多加人员。申请原因与人员编号随本机备份保存。

## 单目标授权

最低写版本 34 新增 `goal_grants` 和按实例生效、到期、历史查询的索引。预检、备份、还原检查对照 `counts.goal_grants`。旧库缺表按零处理，升级不生成授权。事务同时保存领取、对应 Run 和额度变化，恢复已提交请求不会补充次数。迁移中断后原表和最低写版本一起回滚。换机激活废止原机器上的生效授权，保留范围与消耗记录。需要继续时，从 `/run` 重新核对。

## 补员委托

最低写版本 35 增加 `staffing_delegations` 和 `staffing_decisions`。两张表、唯一约束、索引与版本在一个事务中升级。预检、备份和还原对照两项同名计数。升级不会自动授权，也不会追溯处理委托之前的申请。调用尝试和额度先落库，加入席位、解除对应缺员等待和实际增补记录一起提交。更换机器激活时，原授权变为 `transferred`，待办和结果不明的派遣退回人工处理。旧回复不再生效。
