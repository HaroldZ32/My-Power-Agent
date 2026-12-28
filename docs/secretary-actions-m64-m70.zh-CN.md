# M64–M70 附表 · 首页秘书与 0 号用户操作对照

[修复主计划](plan-m64-m70.zh-CN.md) · [权限边界](plan-m64-m70.zh-CN.md#access) · [验收矩阵](plan-m64-m70.zh-CN.md#verification)

[O01–13 工单](#orders) · [O14–19 调度](#scheduling) · [O20–30 项目与人员](#project) · [O31–34 配置](#config) · [O35–46 沟通与交付](#collaboration) · [O47–53 补充与排除](#catalog-audit) · [O34 字段分级](#o34-fields)

**基线**　`b2fdb5a` 对照默认开启对话工具与拟办的个人秘书。已接入 9 组、限范围 13 组、未接入 23 组、边界待定 1 组。分组粒度不同，不能换算成覆盖率。O01–O46 表中状态列保留该版本的现场记录。当前路由和限制见[类型化目录](../src/store/work/personal/catalog.rs)及[联合验收](acceptance-m64-m70.zh-CN.md)。

**使用方法**　从同一初态复制两份一次性工程，分别用 0 号手工入口和首页自然语言办理。每行含多个动词时拆开验证。对照目标身份、实例、业务版本、参数、实际写入、费用、外发受众、通知与回执。每项保留成功、拒绝、过期、重放以及无资格的结果。首页主用例不得切到原入口，旧命令单独保留作对照。

**当前实现**　O13、O40–O41 由 `chat_governance` 处理，O38 用 `chat_briefing`，O42–O43 共用 `chat_delivery`。O39 继续使用 `chat_coordination`。下方 O47–O53 与 O34 字段表列出补充操作和排除范围。接口接入与每个子操作的独立实测分开记录。

<a id="orders"></a>
## 一、旧指挥台全部 13 种提案

依据[旧提案校验](../src/store/work/director.rs#L190)、[工单状态机](../src/store/work.rs#L1063)、[首页目标](../src/store/work/personal/requests/plans/goal.rs)和[资源协调](../src/store/work/personal/requests/plans/coordination.rs)。四种同名根目标操作、一个受限调序、八种缺少等价提案。只对照用户原本有权办理的对象。

| 编号 | 操作 | 基线 | 任务 | 首页应能完成的验收 |
|---|---|---|---|---|
| O01 | `create` 创建 | 限范围 | C4、C5 | 现有目标登记、排队与申请运行分别核实。补齐允许 0 号创建的子单，保留父级限制、范围、验收和依赖 |
| O02 | `publish` 发布 | 限范围 | C5 | 指定可发布的草稿进入准备状态，非草稿不能重复发布。明确与对外交付的区别 |
| O03 | `accept` 验收 | 限范围 | C5 | 按可审核对象和成果版本验收，需要集成验证时执行完整晋升流程，禁止自审 |
| O04 | `rework` 返工 | 限范围 | C5 | 展示成果版本和退回原因。内容被替换后拒绝旧审查决定 |
| O05 | `move` 调序 | 限范围 | C5 | 除共享成员冲突外能按允许的目标位置调序，给出前后顺序。顺序变化后重审 |
| O06 | `hold` 暂挂 | 未接入 | C5 | 暂挂指定 READY 工单，保留原内容和负责人，核对其子单的调度阻塞 |
| O07 | `release` 解挂 | 未接入 | C5 | 只解除指定暂挂，不放行其他审批、不启用自动执行 |
| O08 | `answer` 回答等待工单 | 未接入 | C5、E4 | 对应当前 WAITING 工单和未决问题。旧答复不能唤醒新问题 |
| O09 | `answer_question` 回答项目问题 | 未接入 | C5、E4 | 核对项目实例、问题与原文，重复提交不重复答复，不能以私信送达代替 |
| O10 | `approve` 工单放行 | 未接入 | C5 | 展示并解除该单的待放行标记。批准个人方案、批准运行和放行工单分别核对 |
| O11 | `retry` 失败重试 | 未接入 | C5 | 只将符合条件的 FAILED 单重新排队，保留上次失败证据，说明是否可能再收费 |
| O12 | `cancel` 取消工单 | 未接入 | C2、C3 | 单单和批量各自可核对，确认后目标变为 CANCELLED。误选、关待办、拒绝读取和活动运行不得被报为取消成功 |
| O13 | `issue.authorize` 跨项目问题授权 | 未接入 | E6 | 指定问题、来源、目标、授权范围及当前版本，失效关系和不具授权资格的设备不能批准 |

<a id="scheduling"></a>
## 二、执行、授权与调度

依据[项目控制](../src/store/work.rs#L965)、[目标授权](../src/store/work/grants/api.rs#L240)与[范围裁决和重试](../src/store/work.rs#L1686)。

| 编号 | 操作 | 基线 | 任务 | 首页应能完成的验收 |
|---|---|---|---|---|
| O14 | 开工、单目标授权 | 已接入 | C4、C6 | 保留时长、调用次数、子单和会议约束。区分已授权、排队、实际领取与运行 |
| O15 | 授权列表、暂停、停止 | 未接入 | C6 | 能定位正确授权，列余量、在途和后续影响。撤权后不得靠旧方案恢复 |
| O16 | 启用工作队列 | 未接入 | C6 | 检查空闲项目、常驻成员和运行限制，启用前列明模式变化 |
| O17 | 项目优先级、自动执行 | 未接入 | C6 | 预览作用工程、前后值和可能自动领取的任务，费用未知时明示。与一次性运行独立 |
| O18 | 修改工单、改派子单 | 未接入 | C5 | 处理原负责人、移交内容、验收条件与在途限制。不可改派的验证任务解释原因 |
| O19 | 范围裁决、集成重试 | 未接入 | C6 | 核对未决范围请求或集成编号和来源版本，拒绝错误对象与过期决定 |

<a id="project"></a>
## 三、项目、人员和小组

依据[项目与常驻控制](../src/admin.rs#L392)、[组队](../src/store/work/personal/requests/plans/staffing.rs)、[任命](../src/store/work/personal/requests/plans/assignment.rs)、[人员改名](../src/store/people.rs#L232)与[小组操作](../src/store/work/groups/write.rs)。

| 编号 | 操作 | 基线 | 任务 | 首页应能完成的验收 |
|---|---|---|---|---|
| O20 | 目录接入 | 已接入 | E1、D5 | 只用本机核准来源，导入不默认开工或写回源目录。接续原组队目标不丢条件 |
| O21 | 普通创建、删除 | 未接入 | E1 | 支持无导入来源的合法创建。删除前明确实例、未结业务和恢复边界。同名重建不得沿用旧批准 |
| O22 | 暂停、恢复、中止项目 | 未接入 | E1 | 三种状态转换分别验证。展示已运行和待领取任务影响，不能用停止某项授权冒充暂停项目 |
| O23 | 应用分支、项目 Git 操作 | 限范围 | E1 | 复用本机的合法操作与映射，核对目标分支、来源版本和差异。目标变化失效，禁止生成任意 Shell 命令 |
| O24 | 新建、调入、补足、混合组队 | 已接入 | D5 | 区分新人与现有成员，多岗位、多来源和超单批数量完整保留。分步恢复无重复身份与席位 |
| O25 | 总经理任免、续任 | 已接入 | E2 | 展示身份、范围、任期和委托等级。过期、换任或撤权后旧决定无效 |
| O26 | 指定项目负责人 | 已接入 | E2 | 有在手子单时展示移交和待分配情况，不能自审或留下无主阻塞 |
| O27 | 改名、退出工程 | 未接入 | E2 | 以不可变身份定位。区分改显示名、退出指定工程和全局解聘，保留其他任职 |
| O28 | 常驻人员、进程管理 | 未接入 | E2 | 分别核对创建、聘用、切换、解聘、终止、重启与状态查询。明确影响的会话和项目，不暴露凭据 |
| O29 | 查小组、向已有组加人 | 限范围 | E3、D5 | 分页能列全，按工程实例与组标识处理同名项，重验成员资格和负责人 |
| O30 | 建组、改名、归档、改成员、移动、工单归组 | 未接入 | E3 | 六种计划逐个预览、确认和拒绝。成员变更、联络人约束及重复归组冲突可见 |

<a id="config"></a>
## 四、用户可配置项

依据[共享实例与默认值](../src/store/work/models.rs)、[运行配置](../src/store/work/personal/requests/plans/assignment/runtime.rs)、[个人聊天绑定](../src/store/work/personal/profile.rs)与[服务角色](../src/control_plane/roles.rs)。

| 编号 | 操作 | 基线 | 任务 | 首页应能完成的验收 |
|---|---|---|---|---|
| O31 | 工程任职的型号、来源与强度 | 限范围 | D1、D2、D4 | 明示相同宿主和省略宿主等价。修改一项保留其余有效项，预览与实际启动一致 |
| O32 | 清理运行配置 | 未接入 | D6 | 解释清理对象、继承来源和下次运行影响，不误删共享实例或其他任职 |
| O33 | 共享实例新建、编辑、启停、删除 | 限范围 | D6 | 支持独立维护与查询引用。共享变更列出全部影响，被引用的对象按原规则拦截或要求迁移 |
| O34 | 组织默认、既有个人聊天绑定、服务角色 | 边界待定 | A2、D6 | 分别列出可见字段、可改字段、本机输入及隐藏项。可改部分能拟办与恢复默认，未裁定部分保留原权限，秘密不得出现在模型上下文 |

<a id="collaboration"></a>
## 五、沟通、协作、交付和会话

依据[代问](../src/store/work/personal/requests/plans/inquiry.rs)、[会议](../src/store/work/meetings/api.rs)、[简报](../src/store/work/secretary/briefing.rs)、[关系](../src/store/work/relation.rs)、[问题](../src/store/work/issue.rs)、[项目知识](../src/store/work/knowledge.rs)、[交付](../src/store/work/delivery.rs)和[个人事项](../src/store/work/personal/matters.rs)。

| 编号 | 操作 | 基线 | 任务 | 首页应能完成的验收 |
|---|---|---|---|---|
| O35 | 代问、指定收件人消息 | 限范围 | E4 | 保留负责人代问所需事实核实。用户指定的其他合法收件人走明确代拟发送，分别说明回执和是否收到回复 |
| O36 | 需求会议 | 已接入 | E4 | 发起、修改、决定和取消分别复核当前问题及版本，原冻结名单保持一致 |
| O37 | 会议重试、恢复、重开、接管 | 未接入 | E4 | 四种处理分别注明可用状态和后续责任人，过期提议不能覆盖新问题 |
| O38 | 简报查看、跟踪与规则 | 限范围 | E5 | 区分查简报、标记已读、设规则、跟踪及取消。个人待办不自动共享 |
| O39 | 跨工程用人冲突 | 已接入 | E6 | 等待、调序、补人分别验证。无有效总经理时按用户原有权限办理，不借用过期委托 |
| O40 | 项目关系和跨项目问题 | 未接入 | E6 | 授予、收回、处理问题时核对两侧身份和版本。撤权后不再传递旧范围信息 |
| O41 | 项目知识审核 | 未接入 | E6 | 按审阅资格核对具体文档、证据和版本，项目权限不能扩展到个人记忆 |
| O42 | 交付准备、发布、取消、修订、核对 | 已接入 | E7 | 逐种确认验收版本和目的地。区分准备与已发布，模拟远端已收但响应丢失时先核对 |
| O43 | 交付失败重试、改派 | 未接入 | E7 | 复核状态、责任人、成果与旧回执，不能重复发布或复用旧责任人授权 |
| O44 | 提问、选择、读取许可 | 已接入 | B5、D3 | 复用有效证据，单次授权不跨轮。主动选择、批准写入、同意付费分别可辨 |
| O45 | 跟进、继续、撤回、关闭未批事项 | 限范围 | B1、B2、B6 | 列全事项，支持重启找回、按来源续办和精确关闭。不能把关闭未批事项当作取消已执行工单 |
| O46 | 讨论、改口、否定 | 限范围 | B4、G1、G4 | 对讨论与转述无业务副作用。改口只替换目标草案，暂停后不继续办理。核对最终回答与真实状态 |

<a id="catalog-audit"></a>
## 六、A2 全表面盘点补充（O47–O53）与非 0 号排除边界

由类型化动作目录 [`src/store/work/personal/catalog.rs`](../src/store/work/personal/catalog.rs) 与契约测试统一校验 `src/admin.rs`、`src/store/work.rs`、`src/store/work/director.rs`、`src/mcp.rs`、`src/store/work/personal/requests.rs` 和 `plans.rs`。任何新增 MCP 秘书工具、旧指挥台提案或 `actor == "0"` 工单写操作若缺少分发、`safe_args`、`preview/perform` 或首页路径/排除依据，`cargo test` 立即失败。

| 编号 | 补充核对的 0 号动作 | 原入口 | 首页路由 / 边界结论 | 核对依据与约束 |
|---|---|---|---|---|
| O47 | 快照正式版本查询与恢复（`version.list` / `version.get` / `version.restore`） | `/api/v1/projects/{name}/work`、`/api/v1/snapshots` | 已接入（M68 E1，`chat_lookup(view="versions")` / `chat_project(action="version_restore")`） | 追加带 `VersionProof` 的新头修订恢复指定正式版，要求看板空闲且无在途运行 |
| O48 | 项目常设增员委托与缺人裁决（`delegate` / `delegate.stop` / `delegations`） | `/api/v1/secretary`、TUI `/delegate` | 已接入（M68 E2，`chat_lookup(view="delegations")` / `chat_assignment`） | 需有效总经理覆盖该工程，绑定人选池、岗位、人数、调用数和截止期 |
| O49 | 私信收件箱与多轮自动回复策略（`/dm` `inbox` / `policy.set` / `policy.revoke`） | `/api/v1/direct`、TUI `/dm` | **权限排除**（外发单条归 O35） | 按[权限边界](plan-m64-m70.zh-CN.md#access)，他人一对一私信正文不进秘书上下文；用户明确指定收件人的外发与单次付费回复归 O35 |
| O50 | 个人对话轮次预算与即时撤权（`personal.budget` / `personal.revoke`） | `/api/v1/secretary`、首页 `/budget` 与 `/revoke` | **本机直控边界** | 属于对秘书模型自身的付费熔断与 15 分钟读许可即时吊销开关，在首页输入框直接本机执行，禁止秘书自批提额 |
| O51 | 配对设备令牌签发与解绑（`pair` / `unpair` / `conversation.devices`） | `/api/v1/director`、`/api/v1/secretary` | **凭据排除** | `pair` 签发一次性 Bearer 令牌秘密，按 `#access` 禁止令牌与凭据进入模型提示、工具返回或审批明文 |
| O52 | 席位私有技能挂载（`director` `share_skill` / `remove_skill`） | `/api/v1/director`（`work_skills`） | **Memory/Skill 排除** | 耦合单 Agent 私有 MemOS `skill_*` 存储，与通用 Memory 管理一并排除 |
| O53 | 底层快照存储切换与垃圾回收（`Op::Migration` / `Op::Pin` / `Op::Collect`） | `/api/v1/snapshots`（仅本机 UDS） | **存储运维排除** | 底层对象库格式迁移与保留期 GC 运维，不属于日常对话业务 |

**非 0 号主体排除表面（在 `EXCLUDED_NON_USER0_SURFACES` 机械登记）**
1. **守护进程内部调度与离线灾备**（主体：守护进程 Worker / 停机运维）：`/api/v1/health`、`/api/v1/maintenance/pause`、`/api/v1/orchestrator/sessions/verify`、`mpa doctor --storage|--backup|--restore`、`WorkCommand::{Next,Schedule,ObserveRun,Stage,Finish,Recover,RoleObserved}`。
2. **AI 成员与负责人运行态专属动作**（主体：`1..` 认证 Agent 席位）：`Board::apply(start, submit, wait)`、`scope.request`、`staffing.request`、`knowledge.submit`，以及运行期 MCP 工具 `project_work`、`project_question`、`project_candidate`、`project_snapshot`、`mpa_git_sync`、`bash_*`、`mpa-read`。0 号用户审查成果，不冒充成员身份提交运行。
3. **通用 MemOS 记忆与全局知识库管理**（主体：`agent-memory-tui` / 各 Agent 私有所有者）：`/api/v1/config*`、`/api/v1/embeddings/*`、`/api/v1/agents/{id}/{memories,messages,tasks,episodes,skills}*`、`/api/v1/kb/documents*`。
4. **本机凭据源目录导入**（主体：本机 CLI）：`mpa models source import`（读取 `0600` 私密认证文件；秘书仅可见脱敏账号别名）。

<a id="o34-fields"></a>
## 七、O34 用户配置项逐字段分级表

| 配置域 | 字段 | 分级 | 继承链、影响范围与生效时点 |
|---|---|---|---|
| 组织与工程默认（`model_defaults`） | `scope`（全局 / 工程 `uid`）、`role`（全局空 / `leader` / `member`）、`harness`、`profile_id`、`revision` | **可见 · 可拟改** | `显式席位` → `席位偏好`（非 `inherit`）→ `工程角色默认` → `全局宿主默认` → `宿主内置默认`。影响后续新入组与重置继承的席位，下次领取运行生效 |
| 共享模型实例（`model_profiles`） | `profile_id`、`revision`、`name`、`harness`、`model`、`effort`、`disabled`、`references`、`version` | **可见 · 可拟改** | 编辑生成 `revision+1`，固定旧修订的席位保持原修订；`disable` 阻断全部修订；`references` 非空时拦截删除 |
| 账号来源（`SourceInfo` / `SourceRef`） | `alias`（或 `host login`）、`harness`、`kind`、`available` | **仅脱敏可见 · 按别名可拟改** | 选择计费/登录来源，下次运行或新会话生效；底层 32 位 `source_id` 与目录不暴露给模型 |
| 私密凭据源文件（`model-sources/`） | 本地导入路径、`auth.json`、`config.toml`、`.credentials.yaml`、OAuth 令牌、API Key、私有 Base URL | **仅本机输入 / 不可见** | 仅通过本机 `mpa models source import` 离线导入（`0600`），永不进入提示词、候选、回执或备份包 |
| 个人聊天配置（`chat_profiles`） | 组织聊天默认（`scope="organization"`）、成员个人绑定（`scope=identity`）、`origin`、`binding`、`version` | **可见 · 可拟改** | `成员个人绑定` → `组织聊天默认`（**秘书显式排除**，不继承组织聊天默认，亦不影响工程运行）。下一轮个人对话生效并轮换 `chat_sessions` |
| 对话预算与会话（`chat_budgets` / `chat_sessions`） | `turns`、`started`、`remaining`；会话令牌与其他联系人对话原文 | 预算对本人**可见**（`/budget` `/revoke` 本机直控）；他人会话与原始令牌**不可见** | 秘书仅能检索自身 `identity` 的脱敏历史（受限回复保留 `reply_withheld` 引用），禁止跨联系人读取 |
| 服务角色（`secretary_service` / `role_observations`） | `role`（`secretary` / `manager`）、`harness`、`model`、`effort`、`profile_id`、`revision`、`timezone`；当前任期实测 `actual`、`effort_status`、`observed_ms` | 配置**可见 · 可拟改**；实测事实**只读可见** | 服务角色无默认继承链。修改服务模型设 `after_session=true`，**下一次服务会话**生效，不中断当前审批轮 |

## 每个动作的验收记录

每个子操作单独记录以下内容，可按具体领域拆分到后续验收文档。

| 动作与入口 | 目标和原版本 | 用户原话与期望 | 实际查询、拟办与审批 | 执行前后差异及回执 | 反例、限制、结论 |
|---|---|---|---|---|---|
| O 编号、子操作、首页或手工对照、提交 | 一次性工程实例、对象、状态、授权范围 | 验收者独立保存，模型不预见答案 | 参数和对象、可见字段、授权次数、费用、拒绝原因 | 从业务接口和事件独立核查，去掉敏感数据 | 正常、拒绝、陈旧、重放分开记录，标明是否实模 |

**完成判断**　已接入项需防止回退。限范围和未接入项需按原有用户权限补齐每个子操作。边界待定项必须给出明确字段表与理由。未知、未测、仅其他页面可办或只有工具声明都不能标为首页通过。
