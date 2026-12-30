# MPA 优化方案 · 按人配队、修改审批与秘书续办

**第三稿，2026-12-30，P0 已进入[联调与实机验收](verification-staffing-recovery.zh-CN.md)。** 对照 `develop@a8381691` 和它的直接子提交 `ecdf3395`。本稿补充 [M72–M78 逐项办理与授权设计](plan-m72-m78-agent-tools.zh-CN.md)，保留[联合验收未完成的结论](verification-m78-reaudit.zh-CN.md)。

**交付标准**是用户在首页改一次配队要求，就能核对每个人的实际配置。缺一项只补一项。最终方案只批准一次，任职记录和实际启动参数都与卡片一致。等待人决定时秘书可继续接收其他消息。

| 开工决定 | 本轮执行方式 |
|---|---|
| 范围 | P0 处理本机秘书的 v2 配队、单项续办、队列控制及真实看板状态。建队后如何办理尚未落单的目标见[独立设计 D](design-staffing-goal-dependency.zh-CN.md)，不纳入 P0 |
| 基线 | 先把 `ecdf3395` 的宿主选择改动合入 `develop`，再合共享接口和存储迁移，A、B、C 从该合入点并行开发 |
| 存储 | 邮箱 `min_writer` 从 59 升到 **60**。保留原派发表、历史映射及批准记录。个人记忆和共享知识库版本不变 |
| 漂移 | 逐席方案失效时记录差异并置为 `obsolete`。不自动造替代卡。用户选择重新核对才生成新版本，绝不继承旧批准 |
| 旧客户端 | 新卡需显式确认展示格式，缺确认字段不能批准、修改或回答新格式问题。旧卡仍按旧协议处理 |

[现场](#incident) · [共用接口](#contract) · [A 续办](#resume) · [B 终端](#console) · [C 配队](#seats) · [升级与合入](#rollout) · [验收](#acceptance)

<a id="incident"></a>
## 1. 现场与原因

本机秘书收到对两人草案的修改，目标变为一位负责人、两位成员。下表按**岗位要求**对照第二版审批记录。两位成员没有指定姓名，验收按配置组合核对，不依赖列表顺序。

| 岗位 | 修改要求 | 第二版实际提案 |
|---|---|---|
| 负责人 | AGY Carbon High 可保留 | AGY Carbon High |
| 成员一 | Codex · GPT-6.3 Astra · high | AGY Carbon High |
| 成员二 | Pi · GLM 5.3 Flash · high | AGY Carbon High |

**从提交修改到停止生成**

| 北京时间 | 现场证据 |
|---|---|
| 10:33:28 | 修改入队。旧版失效，修改内容已送达秘书宿主 |
| 10:34:24、10:36:08 | 两条追问分别排队约 65 秒和 97 秒后中断，启动次数均为零 |
| 10:42:50 | 历时 **562.65 秒**出现第二版。出卡前有 31 次成功查询，含 9 次查历史。7 次配队调用被拒，第 8 次得到待审卡 |
| 10:43:59 | 出卡后 **68.63 秒**才因 `secretary_no_progress_loop` 中断，期间改运行配置和关闭事项的尝试均遭拒绝。错误提案仍待审，工程没有负责人、成员或工单 |

以上来自审批记录、工具结果、宿主事件和工程状态，原话、身份及原始日志只留本机。时间取自同一台机器，整次续办耗时 631.28 秒。

**出卡前丢了配置。** [配队输入](../src/store/work/personal/requests/plans/staffing.rs)只有一组显式宿主、模型、账号和档位。`mixed` 代表调入与新招并存。`ecdf3395` 增加可选宿主，仍按整批选择模型。首次修改把混合增员改成只招一人，后来又传入不同项号。[操作类型冲突](../src/store/work/personal/requests/v2/operations.rs)与[续办禁止项号](../src/store/work/personal/requests/v2.rs)都可能返回 `resume_requires_bound_item`。最终人数正确，两名成员的配置仍然错误。

**出卡后没有结束本次续办。** [items::ask](../src/store/work/personal/requests/items.rs) 写入 `item_pending`，返回 `needs_review` 或 `needs_input`。[service.rs](../src/secretary/service.rs) 的收尾分支只看 `handoff_finished`、`waiting`、`hard_stop_loop`。[progress.rs](../src/store/work/personal/progress.rs) 没将这两种新卡认作推进。v2 办公操作还绕过了 [tool_with_capacity](../src/store/work/personal/requests.rs) 汇出 `_monitor` 的路径。只补进度计数仍会让宿主继续运行。

**队列看不到占用者。** [个人对话列表](../src/store/work/personal.rs)与联系人活动统计排除内部续办，而 `ready_round` 会等同身份的生成结束。[终端](../src/bin/mpa/console/personal.rs)从可见回合选停止对象，无法准确停止隐藏的续办。

<a id="contract"></a>
## 2. P0 A、B、C 共用的最小契约

以下为拟议接口。沿用 `/api/v1/secretary`、原邮箱事务和事件总线。**业务卡、生成任务、宿主进程分别记状态。** 同一时刻可以是卡片待审、续办已完成、宿主正在退出。用户看见的是一个事项及其当前进度。

| 生产方 → 消费方 | 字段及所有权 | 必须满足 |
|---|---|---|
| 存储 → A、C | `parent_turn, root_question_id, operation_id, trigger_kind, decision_id, resume_id, round, attempt, runner, queue_seq`。`decision_id` 对应固定的 `resume_decision_id`，按 `trigger_kind=leaf / repreview` 分别指向叶子卡号或服务端签发的 `control_id`。`attempt` 取自 `starts` | `runner=host / platform` 区分模型续办和平台执行。服务端从认证会话和持久关联解析，读许可不能替换触发决定。模型和终端不能自填内部绑定 |
| C → A、B | `draft_ref, draft_revision, format, phase, seats[], missing[]`。逐席格式名固定为 `staffing.seats.v1`。草案阶段为 `editing / collecting / needs_input / needs_review / blocked / obsolete / applied / cancelled` | 草案修订、卡片修订和宿主尝试独立递增。`missing` 在尚无结构化依据时为 `null`，已校验无缺项时为 `[]` |
| C → A → 宿主 | 对外 `state, request, revision, root_question_id, operation_id`，按需附 `reason, field, seat_ref, allowed_actions`。内部另传 `_monitor.{advanced,stage,write_rejections}` 和 `_resume_done.{request,revision,attempt}` | `request` 为本次实际生成的卡号。内部信号在服务边界消费，不进入审批摘要或模型证据。只凭状态字符串不能结单 |
| A → B | `personal.list` 增加 `activity[]`。每项含 `activity_ref, version, parent_turn, phase, since_ms, actions`，可选 `runner, stage, draft_ref, draft_revision, card_ref, reason, blocked_by` | `phase` 为 `queued / running / stopping / stopped / finished / reconcile`。`activity_ref` 是限当前受众的不可猜引用。失效卡没有续办行时，由原事项与草案版本提供活动引用及 `repreview` 动作 |
| B → A | `personal.control` 接收 `activity_ref, version, action_kind, request_id`。动作限 `stop / withdraw / resume_draft / repreview`。恢复或重建另带 `draft_ref, draft_revision`，重建还须带 `card_ref` | 认证后先按 `(identity, request_id)` 查控制回执，未命中才校验 `version`。旧 `personal.interrupt` 缺少预期状态，新版终端改走此接口。旧调用不得定位隐藏续办 |
| B → A、C | `personal.decide` 沿用 `id, revision, decision`。新格式批准和修改须带 `review_id, presented_format`。逐席列表选择和翻页均须带 `presented_format, seat_ref, field, list_version, choices` | 格式由客户端成功渲染后显式声明。第 5.4 节定义页内索引。无列表的自由回答用 `text` 替代 `list_version, choices`。格式确认不提供任何新权限 |

Agent 负责理解用户原话和多轮指代。平台校验结构化参数、身份、权限和版本化引用。所有入口均禁止按关键词、句式、显示顺序或相似度选择对象、补参数、触发或否决业务动作。保留已读外部材料的来源、受众和核对要求，不因重试、恢复或交接丢失。

<a id="resume"></a>
## 3. A · 续办在提交卡片时正常结束

### 3.1 限制续办能用的工具和上下文

1. [items.rs](../src/store/work/personal/requests/items.rs) 读取父轮、根问题、叶子决定与原调用，确认是本机秘书 v2 的单项配队续办。由服务端生成 `staffing_resume` 标识，保存在服务令牌的上下文。未绑定操作的首次澄清、原始多事项回合、直聊经理及其他业务不套用此规则。
2. [personal.rs](../src/secretary/personal.rs) 组装输入时，新增 [context.rs](../src/secretary/personal/context.rs) 的专用白名单投影，替换配队分支直传的 `turn["continuation"]`。仅传当前用户有权交付给该模型的修改原文、原操作的项目引用与显示名、草案版本、席位引用、可见人员名和候选引用、来源类型、角色、职位、宿主、完整型号、档位、脱敏账号别名、有效选择和公开阻塞码。大名册按草案版本分段读取。禁止透传 `effect`、`prior_input`、`envelope`、原始 `source_ref`、凭据、本地路径、内部签发步骤及其他项目名册。历史和外部材料另核用途与来源。
3. [service.rs](../src/secretary/service.rs) 在 `HostConfig.channel_env` 保留 `MPA_CHAT_PROTOCOL=2`，额外传 `MPA_CHAT_SCOPE=staffing_resume`。在 [mcp.rs](../src/mcp.rs) 的 `configure_personal_v2` **完成通用字段注入后**再裁剪。仅保留身份核验、该草案的 `chat_staffing`、必要的只读 `chat_lookup`、`chat_follow(status)` 和 `chat_question`。从 Schema 删除 `item / items`、新建其他项目及跨操作参数，移除 `dismiss` 等写动作。环境变量仅决定展示。服务入口先按令牌限权，存储端按原决定和当前尝试复查，伪造或旧宿主调用也不能越界。
4. 保留明确的纠正路径。显式项号返回 `resume_item_forbidden` 和禁止字段，换业务返回 `resume_operation_mismatch`，改动未获允许的已选项返回 `choice_conflict`。错误中仅提供可见字段与可用动作，不泄露内部项号。工具失败不消耗首次有效修改的资格。

### 3.2 同一事务提交卡片和续办结果

在 [Store::secretary](../src/store/work/secretary.rs) 增加共用的事务收尾函数。宿主从 `personal.tool` 的 `tool_tx` 返回后调用，平台执行从第 5.4 节的内部提交入口调用。两条路径都在提交前检查 `items::ask`、`chat_calls`、事项关联及 `operations::propose` 的映射。让内部调用结果携带本次插卡标记，不在 `ask` 里提前结束，不依赖模型再说一句话。

| 已验证结果 | 存储与宿主行为 |
|---|---|
| 已绑定的单项续办新建 `needs_input / needs_review` | 核对 `chat_requests` 的父轮、会话、受众、根问题、操作、`call_turn=resume_id`、调用号、种类和修订。更新进度并执行下述正常结单。包含该操作上的通用澄清问题 |
| 原始多事项回合出卡 | 每张新卡记为推进，留给原回合处理其他项。不得设置整轮 `waiting` 或停止其余操作 |
| `Preview::Unavailable`、校验拒绝、发现或本机检查中间结果 | 没有新卡就不触发出卡结单。允许模型纠正、提问或解释。解释完成仍无卡时，保留草案及具体阻塞。已有读许可 `waiting` 和原生宿主提问继续走各自协议 |
| 重放、旧尝试、并发停止 | 重放返回既有卡或结果。过期尝试拒绝。停止与插卡用同一事务条件竞争，只有一方成功，另一方读取最新状态 |

**正常结单顺序**

1. 新卡在 [progress::observe](../src/store/work/personal/progress.rs) 记为已提交，递增进度版本。待决定的是卡片，不把内部续办改成整轮等待。所有成功路径统一从事务结果构造 `_monitor`，覆盖 v2 办公操作的提前返回。
2. 仅在 `status=generating`、尝试相同、未标记停止时，将内部行置为 `done`，清除等待与失败原因，写入结构化卡片引用。有宿主时将第 4.3 节的占位转为 `stopping`。参照 [v2 交接](../src/store/work/personal/requests/v2.rs) 的原子提交，增加专用成功分支，避开空回答被判 `empty_service_reply`。通过 `items::project` 按触发决定幂等更新父消息 `followups`，内容为卡片引用和待选或待审状态，`reason=null`。不覆盖父轮状态或其他决定。任一落库步骤失败则整体回滚。平台执行时只提交内部回执和父消息更新，无宿主退出标记。
3. 宿主路径提交后返回真实工具回执。服务消费 `_resume_done`，关闭后续工具资格，投递父消息更新并用独立的正常完成信号收尾。保证当前回执先交给传输层，不能先撤销令牌导致本次回复变成拒绝。`start_personal` 的迟到 `personal.finish`、宿主退出或断线均仅读已存结果。禁止靠 `service_interrupted` 生成父消息内容。宿主退出期间的队列见 B。

### 3.3 写入拒绝与读取进度分开记录

首次有效结构化调用之前，平台只知道用户提交了修改。不得从自由文本推测未决字段。进度界面显示“正在处理修改”，直到校验器返回具体缺项。

- 在 [service.rs](../src/secretary/service.rs) 依据工具和结构化动作分类。配队提案、草案补丁、跨操作写尝试及 `chat_follow(dismiss)` 的拒绝记入独立计数。只读查询和状态查询既不增加也不清零它。服务层提前拒绝、事务回滚后的 `personal.activity` 和已记录的不可用结果按调用只记一次，按尝试防止迟到写入。可重试的宿主故障和首次出现的可解释缺项单独报告。
- 按原操作和叶子决定累计 `write_rejections`，没有草案时同样计数，另存最近的结构化错误类别。变换非法项号、工具或错误码不重置。读到新目录可更新读取进度，不能通过 `advance` 或清空[宿主短期记录](../src/secretary/service/progress.rs)抹掉写入失败。只有实际改变合法草案、提交有效卡片或业务办结才清零。返回 `discovery_pending` 仅记录已完成的唯一探测目标，不算写拒绝。空补丁、重放和翻页无此效果。
- 第一次拒绝即给字段级纠正信息，沿用现有 3、5、8 次无进展的提醒、纠正、结束生成分级。达到末级时保留可恢复草案及原因。范围限本次停滞，不能转为任务轮数、耗时或查询总量限制。单次 `unavailable` 不能直接结束本轮。

### 3.4 重启时先查卡，再判断是否中断

[items::recover](../src/store/work/personal/requests/items.rs) 目前会把部分已发送且未 finish 的内部行统一记成 `service_restarted`。在这条更新和未发送重排之前，按 3.2 的关联查找实际写入的业务卡及后续决定。包括升级前已出卡、未 finish 的 59 版数据。

- 唯一匹配时，补齐成功收尾和父消息引用。翻页会产生共用 `call_turn, call_id` 的多行，先按同一调用及已存 `state=paged → next_id` 链核对到唯一有效末页。卡已回答、被替代或关闭时展示其当前状态，不复活旧卡、不重发宿主、不增加第二条通知。已成功结单但尚未确认宿主退出的记录只处理退出占位。
- 多重、断裂或跨身份关联进入只读对账，不猜最新一条。无卡时先按 `runner` 分流。`platform` 走第 5.4 节的检查点恢复，排除在宿主的未发送重排和批量中断 SQL 之外。`host` 可证明未发送时按原序恢复。已发送无卡或外部效果未知时先查步骤与回执，无法确认则保留待核实状态，不盲重试。两种 `items::recover` 入口使用相同顺序。

<a id="console"></a>
## 4. B · 终端按真实活动控制队列

**先存可恢复的版本。** `items::enqueue` 受理配队修改时，在旧卡置为 `superseded` 和续办入队的同一事务中，从原卡固定的效果建立或续写草案，关联新决定，写入 `phase=editing, missing=null`，保留原修改的受控引用。任一步失败则旧卡仍有效。这样即使在首次工具调用之前停止，原消息仍有可恢复的 `draft_ref`。升级前已中断的旧编辑，仅在决定、原卡与效果唯一对应时按同一规则补齐，否则展示待核实。

**用户看到的流程。** 提交修改后旧卡立即失效。原消息显示正在修改、当前已核实的配置及新卡入口。任务离开当前页时，顶部仍显示正在处理的事项和排在它后面的消息。卡片、联系人、事件补读和重开后的列表读取同一投影。内部行不成为新发言，不重复计未读。多份独立草案按版本化引用分别列出，不凭同名工程、最近时间或相似文字合并。

### 4.1 控制请求与幂等回执

所有动作共用 `personal_control_receipts`，主键 `(identity, request_id)`。`identity` 取认证身份，控制请求的 `request_id` 由客户端在一次点击时生成，重试时沿用，与执行行的 `request_id` 分开。另存唯一的 `control_id`、会话与受众、规范化请求摘要、动作、目标绑定、不可变结果及时间。摘要含动作、活动引用、预期版本及随附的草案和卡片引用。目标可直接指向原事项和失效卡，`resume_id` 可空，无需已有续办行。

1. 验证调用身份、设备、会话和回执可见范围，在写事务内**先查回执，再校验活动版本**。同键同摘要返回原回执，即使当前版本已推进也不重做。不同摘要返回 `request_id_conflict`。撤权后不得读出旧数据。
2. 未命中才解析活动引用、验证授权与 `version`，按下表条件写入。版本失配返回 `activity_changed` 和可见新状态。首次确定的业务结果与控制回执同事务提交，存储错误整体回滚。并发争用同键时重读胜方。新的操作意图使用新编号。
3. 异步动作的回执只确认已受理并关联执行记录。提交后发布事件。进展从 `activity[]` 读取，重放不重复排队、发停止信号或创建草案。无活动续办的失效卡以原事项和最新草案的版本为条件，`repreview` 的具体流转见第 5.5 节。

| 用户动作 | 事务内条件及结果 |
|---|---|
| 撤回尚未开始的普通消息 | 校验身份、会话、活动版本、原消息及轮次。条件更新要求 `status='queued'`、`starts=0`（含未设置）、无已发送标记、无续办或执行步骤。更新成功才标为已撤回。与 `personal.acquire` 竞争失败返回 `activity_changed`，绝不改为停止已运行的宿主 |
| 停止运行中的续办 | 由引用还原操作、触发决定、内部行及尝试。仅 `generating`、同版本且未收尾时标为 `cancelling`，提交后取消相应宿主或平台任务。当前卡已提交则返回待审或待选现状，不代为拒绝 |
| 停止尚未启动的内部续办 | 单独校验 `queued`、同一决定和轮次、无已发尝试，无副作用后转为已停止草案。不得走撤回普通消息的入口 |
| 恢复无卡草案 | 在原消息和待办的“修改未完成”区显示原因、最后有效差异及“继续修改”。即使旧卡为 `superseded`、新卡尚未生成，也可由 `personal.list` 读到。允许用自然语言补充，或直接通过控件恢复，无需重述原要求 |

### 4.2 排队顺序与历史顺序分开

[ready_round 和 personal_queue](../src/store/work/personal.rs) 目前按 `personal_turns.seq` 排队。保留 `seq` 和 `personal_history(identity,seq)` 供消息历史及授权上下文使用。新增 `personal_turns.queue_seq INTEGER` 和单行计数表 `personal_queue_clock(slot=1, last_seq)`。迁移与索引见第 6 节。

- 首次入队，包括普通发送、[结果报告](../src/store/work/personal/reports/delivery.rs)、宿主续办和平台执行，在同一写事务执行 `UPDATE personal_queue_clock SET last_seq=last_seq+1 WHERE slot=1 RETURNING last_seq`，把新号写到该行。同一行仅在本人显式 `resume_draft` 时重新取号。未派发重启、技术重试、同一执行的发现批次和幂等重放保持原号。
- `ready_round` 按 `request_id` 从库内读取当前 `queue_seq`。同身份有更小排号的 `queued`、任一 `generating` 或未释放的宿主占位时均不可领取。保留现有工单、直聊、看板互斥检查。`personal.acquire` 在写事务内复查队首、轮次、排号和执行类型，条件更新成功才启动。调用方不得指定排序。
- [恢复队列](../src/store/work/personal/recovery.rs) 的排队唤醒、`items::unsent`、平台执行及 `activity[]` 队列展示统一按 `queue_seq` 排序。处理到期的等待事项仍遵守自己的截止时间。若旧草案原号 10，现有消息为 11 和 12，则本人恢复时取 13，重启后仍按 11、12、13 领取。

### 4.3 停止与退出核实

**独立占位。** 新增 `personal_host_slots(identity PRIMARY KEY, request_id, round, attempt, phase, host_ref, process_ref, next_check_ms)`。仅宿主任务在领取事务中按身份占位，启动前记录唯一 `host_ref`，启动后补登可复核的进程身份。阶段为 `starting / running / stopping / reconcile`。`teardown_pending=1` 由后两种阶段投影。出卡结单和占位转为 `stopping` 同事务提交。主动停止也保留占位，界面显示“正在停止，后续消息已排队”。队首按身份主键查占位，无需扫描 `status='done'` 的历史行。保留 `personal_active` 唯一索引。

**负责释放的进程。** 在守护进程 [ControlPlaneHandle::secretary_watch](../src/secretary/continuity.rs) 中新增常驻的 `watch_personal_teardown`，与 `watch_recovery` 独立，关闭自动重试时仍运行。[guarded_turn](../src/secretary/service.rs) 将宿主句柄和停止任务按 `host_ref` 登记给该循环。沿用取消会话 3 秒、停止宿主 10 秒的技术超时。停止任务由循环持有，调用端等待超时不丢弃任务。超时或退出结果不明时撤销旧能力，转入 `reconcile` 并显示原因。

- 先订阅退出与个人事件，再检查启动遗留占位。进程内等待停止任务回执及退出事件。重启后凭启动时登记的进程身份核实退出，须能识别 PID 复用。单独的 PID、超时、令牌撤销均不足以证明退出。缺少可靠证据则保留占位和人工核实入口。仅对未决占位按持久化截止时间退避复查，无任务时不轮询 SQLite。
- 核实未启动或确已退出后，按 `identity + request_id + round + attempt + host_ref` 条件释放。主动停止的运行行在同一事务收尾，已正常结单的 `done` 不改写。提交后投递 `personal_event` 唤醒队首。迟到的旧回调不能释放新占位。

### 4.4 无卡草案恢复及客户端兼容

**恢复资格。** 只在最后一版无活动卡、无执行中或结果未知步骤、没有新决定、已释放宿主且原授权仍有效时恢复。重新检查权限、会话、项目实例、有效期和已读资料来源。恢复同一草案和决定，保留 `resume_id`，归档旧尝试及其派发记录。

- 清除旧的 `cancelling` 和当前派发标记，递增 `round`，写入 `resume_rearmed=round` 并按第 4.2 节分配新 `queue_seq` 排到队尾，以上变更同事务提交。两种 `items::recover` 入口都要识别本轮已授权但尚未派发的标记，即使历史 `starts>0` 也按未发送处理。领取时原子消费标记，递增 `starts`。宿主尝试写入 `reserved`，平台任务按第 5.4 节恢复检查点。
- 恢复准备、读许可、停止等技术变化不重置当前叶子的写拒绝计数。原尝试已发给宿主时先对账，只有明确的本人恢复操作才可继续未完成的提案。既有父消息按决定更新展示，历史停止原因保留在尝试记录。双击只排一次。拒绝、撤权或已执行的操作不得借恢复重办。
- 若从未出卡的首轮暂存中断，不存在续办决定，禁止伪造 `resume_id`。保留草案供新的本人请求显式引用，再按当前权限预览。

**卡片和客户端兼容。** [当前终端](../src/bin/mpa/console/requests/plans.rs)已逐人显示 `runtime`，[决定发送](../src/bin/mpa/console/requests.rs)已回传 `review_id`。新增逐席差异、账号别名、档位、配置创建、个人聊天继承及对现有调度的影响。展示格式由新客户端本地识别，不能原样复制服务端字段冒充已支持。新问题展示人员或拟议岗位、当前缺项、剩余缺项数和选项版本。

- [requests::decide](../src/store/work/personal/requests.rs) 及 v2 批准分支先读原卡格式，更新允许字段，对逐席批准、修改、回答及翻页，在重放及写入前校验 `presented_format=staffing.seats.v1`。缺失、不符或只回传旧 `review_id` 时返回 `upgrade_client_to_review_plan`，不改变当前卡。该字段只证明客户端声明兼容，不能证明人已阅读，不能替代实际批准。
- 旧客户端可查看状态、拒绝、暂缓或取消其原本有权处理的项。旧格式审批、修改、问题及历史决定重放沿用原字段，不追加必填项。新旧协议均要核对叶子编号、修订、当前主体和真实效果。禁止客户端自行指定卡片格式来降级校验。

<a id="seats"></a>
## 5. C · 一张配队卡支持多种模型

### 5.1 增量修改，逐席决策

[工具定义](../src/store/work/personal/catalog.rs) 与 [staffing::Input](../src/store/work/personal/requests/plans/staffing.rs) 新增 `mode=seats`。同步更新参数白名单、类型枚举和条件校验，保留旧模式。新建统一配置仍可用旧批量字段。进入逐席编辑后，平台从已核对的原效果初始化草案。原卡没有席位引用时，按冻结的人员身份分配并持久化，不能按姓名或数组下标绑定。新分支与顶层人数、人员、模型及选模字段互斥。

| `seats[].op` | 输入与效果 |
|---|---|
| `keep` | 只带 `seat_ref`，保留整席。已有席位未提及时也保留。空操作不产生新版本 |
| `update` | 必填 `seat_ref`，仅改显式提供的角色、职位或配置。其他字段继承。换人要明确移除旧拟议席位并新增，不能把原人的选择套给另一人 |
| `add` | 不接收外部席位号。`source=hire` 预留新身份，`source=transfer` 必须带经核验的 `person_ref`。同时给出 `role` 和配置策略。服务端返回稳定的 `seat_ref` |
| `remove` | 仅移除该 `seat_ref` 的拟议任职。不得解聘、清理已签发人员或删除现任席位 |

`runtime.policy` 取 `keep / default / set / choose`。`keep` 锁定原配置及版本，新增调入者仅在有可核实的原绑定时适用。`default` 显式重新按本项目和角色解析默认值，预览时固定结果。`set` 指定版本化配置、带列表版本的候选或明确的宿主、型号、账号和档位约束，三种来源互斥。`choose` 要求用户选择。`update` 未传 `runtime` 等于保留，`add` 必须给出策略。保留与默认不接受额外覆盖字段，`null` 不清除限制。区分型号自带的 High 和独立的推理档位。候选多解或不支持某档位时只澄清受影响席位，不静默换账号或降档。

本次试用的正确变化是保留负责人的原配置、更新原成员的配置、增加另一种配置的成员。具体人选未指定时，只按已核实的可用范围拟议。若人数和角色符合但两名成员都变成同一型号，真实会话仍判失败，不能靠平台扫描用户原话纠错。

人数和来源组合由完整草案推导。同一补丁重复引用、未知席位、跨草案引用、重复人员均拒绝。最终名单核对唯一负责人，已有负责人时允许只增成员。显示职位不授予权限。已有任免、人员排除、组别、个人聊天与其他项目任职按原权限边界复核。

### 5.2 兼容历史操作及大团队

- **映射。** 存量 `op_kind` 的 `chat_staffing:hire`、`chat_staffing:transfer`、`chat_staffing:fill`、`chat_staffing:mixed` 原值与 `(source_id,op_kind,item)` 主键不变。新逐席首项使用 `chat_staffing:seats`。首次原始请求仍按类型和项号判重。续办从根问题和 `operation_id` 反查唯一封存来源，复核原工具、受众、会话及最后决定。仅对已核实的配队编辑允许来源组合变化，不重写 `op_kind`、不插第二个映射。普通回答只能补指定缺项，跨工具或切换实例仍拒绝。
- **传输。** 保留单次序列化 `args ≤ 8192 B`。`chat_staffing` 支持 `draft_ref, base_revision, seats[], final`。首次新建省略引用，`base_revision=0`。首次编辑由上下文给出引用和版本。小团队默认 `final=true`。大团队分段传增量，`final=false` 只保存草案并返回新修订及本段席位引用，无审批、配置创建、人员签发或任职。最后一段才校验完整名单并提出一张卡。`requests.rs` 与 `v2.rs` 两处超限均返回字节上限和分段方式，不截断名单、不要求缩小团队。
- **重放。** 首段按认证来源、配队类型和项号取得唯一草案，编辑按原操作取草案。以草案、基准修订与规范化结构参数摘要识别重放。同版同内容返回原段回执，同版异内容冲突。暂存与发现阶段不得伪造业务卡。首次实际出卡才由 `map_call` 关联最终提交调用，已绑定的编辑沿用原映射。重放先查本段回执，不能拿最终提交参数与暂存首段比较。工具回执遵守 `MAX_TOOL_RESULT_BYTES`，大草案可按修订分页读，卡片保存完整快照及摘要，展示分页不得分拆批准。最终审查超出真实传输帧且不能完整展示时阻止批准，已保存草案可继续编辑。

### 5.3 一次调用聚合发现，按席位判定完整性

[personal_tool_call](../src/secretary/personal.rs) 只容许一次发现往返，第二次要求发现会返回 `discovery_changed`。[目录构建器](../src/store/work/personal/requests/lookup/models_view.rs) 有 `MAX_TARGETS=8`，执行端也有 `take(8)`。[宿主发现](../src/orchestrator/discovery.rs) 最多保留 256 项，`truncated=true` 后没有宿主续页。目录展示游标只能翻已取得的结果。

1. 在应用最后一段后先遍历所有席位，区分已固定配置和须实时发现的配置。将目标收集从截断逻辑中拆出，按工程实例、场景、角色、宿主、账号来源和影响探测的选项去重，保存每个目标关联的 `seat_ref` 集合。汇总完成后统一应用 8 个目标的限制，禁止每席各自截断再合并。
2. 一次工具调用只返回一个 `model_discovery` 计划。事务外并行查询最多 8 个目标，结果带内部 `target_ref`，不能只按宿主和账号合并不同角色。回库时重查尝试、权限、实例、草案修订和目录版本。发现前后两次进入存储必须共用同一段快照，不能二次应用 `add`。
3. 超过 8 个目标时记录剩余目标和已验证结果，返回 `discovery_pending` 及绑定草案版本的游标。由下一次同操作的 `chat_staffing(draft_ref,base_revision,discovery_cursor)` 取下批，禁止捎带补丁或项号。每批仍只往返一次。按游标幂等，失效时只重查相关席位。未完成时不得生成部分审批。游标仅推进平台待查目标，不承诺第 257 个型号可翻页取得。
4. 每席只汇总自己依赖的目标。超时、截断、遗漏或来源变化影响该席的完整性，不抹掉其他席位已确认的结果。资料不全不能推断唯一匹配或不存在。可选用已核验的明确候选、固定版本的已保存配置，或缩小宿主及来源范围。仍无法核验时保留缺项并解释限制。禁止用相同参数无限重探。

### 5.4 多席缺项、翻页与无宿主执行

[choices.rs](../src/store/work/personal/requests/plans/choices.rs) 当前按字段或特定选择器路径回填，[operations.rs](../src/store/work/personal/requests/v2/operations.rs) 还会冻结顶层输入。两处都要改，不能只给问题加席位名称。

**一张卡问一个缺项。** 一次校验保存全部 `missing[]`，每项含 `seat_ref, field, reason` 和可用候选引用。按稳定席位次序逐一提问，同席先确认来源或宿主，再选型号和档位。只为当前要展示的页面签发 `list_version`。顺序不决定人选。

**列表契约。** [requests.rs](../src/store/work/personal/requests.rs) 目前只在 `attach_paged_choice_options` 中为模型页生成版本。逐席问题统一在页内容组装完成后签发版本，覆盖 `office_options` 和 `choice_options`，包括只有一页的人员、宿主、账号、配置及档位。两个列表共存时对同一页签一次。版本绑定会话、卡号与修订、草案与修订、席位、字段、分页偏移、规范化候选引用与导航目标。服务端保留完整映射，终端只见当前可见页和签发版本。每次翻页重签，返回上一页也不复用旧版本。

| 操作 | `personal.decide` 请求及结果 |
|---|---|
| 选中或翻页 | 均发送 `id, revision, decision="answer", presented_format="staffing.seats.v1", seat_ref, field, list_version, choices=[n]`。`n` 为当前页从 1 开始的单项序号。禁止混传 `text` 或自填目标偏移。先校验当前叶子、格式、版本和范围，再读取 `paged_nav[n-1]` |
| 导航项 | 仅按存储的导航偏移生成新页。沿用现有 `state=paged, next_id, next_request`，旧页 `superseded`，新页换 `id` 和 `list_version`。保留卡片修订、截止时间、原 `call_turn`、根问题、操作、格式、草案版本、席位与字段。不消费业务决定，不建续办，不调用 `items::ask` |
| 业务项 | `office_options` 用 `coalesce(paged_offset,0)+n-1` 取全量映射，`choice_options` 用 `n-1` 取当前页。`staffing_pin`、`selected / resolve / check` 和历史复核绑定席位及版本。旧页不得再选，完全相同的已受理请求只能重放原回执 |

**每个需要续办的决定对应一条内部行。** 在 [items::enqueue](../src/store/work/personal/requests/items.rs) 的决定事务中消费叶子，按 `seat_ref` 回填唯一字段及直接依赖项，保存新草案修订。只让 `prior_input` 带引用、版本及本次选择。`operations::propose` 和 `plans::perform` 从固定版本重建完整输入，核查摘要、原调用及冻结字段。自由回答需解释时用 `runner=host`。明确控件选择与第 5.5 节的重建均用 `runner=platform`，按下表执行。

| 阶段 | 内部执行记录与事务边界 |
|---|---|
| 入队 | 决定、草案、回执和 `personal_turns` 新行一起提交。为每个新的触发决定签发唯一 `request_id=resume_id`，记录 `parent_turn, session, root_question_id, operation_id, resume_decision_id, runner, round, queue_seq` 及草案版本。重复决定读同一回执。沿用操作映射，禁止复用上一张卡的执行行 |
| 领取 | [personal.rs](../src/secretary/personal.rs) 在调用 `start_personal` 前按持久化的 `runner` 分流。新增平台执行入口，订阅后检查队首，按第 4.2 节领取为 `generating` 并递增 `starts`。复查来源、功能开关和权限，不启动模型会话、不签发 MCP 令牌、不占宿主槽。`activity[]` 显示排队、核对、发现和停止 |
| 直接出卡 | 无需发现时直接运行结构化校验。新建内部 `Call`，签发新 `call_id`，`chat_calls.turn = chat_requests.body.call_turn = 本行 resume_id`，`chat_requests.turn = parent_turn`。保持 `items::ask` 对同根同 `call_turn` 的 `resume_already_consumed` 防线。新问题或最终审批与第 3.2 节正常结单同事务提交。答下一题再创建下一条内部行 |
| 需要发现 | 在同一行持久化 `stage, draft_revision, discovery_cursor, pending_targets, verified_targets`，草案转 `collecting`。由本行持有的任务在事务外按第 5.3 节执行只读发现。每批回写先核对 `resume_id, round, attempt`、取消标志、游标及草案版本。各批使用独立调用号。停止时取消探测、拒绝迟到结果，保留已核对部分。有缺项则生成问题卡，全部核验通过才出审批卡，无法推进则记录 `blocked` 及原因，结束本次执行并释放队首 |
| 重启 | `items::recover` 先按第 3.4 节查卡。平台行无卡时复核触发回执和草案。已取消则停止，未完成的确定性校验或只读发现按原 `queue_seq` 重排，递增 `round` 隔离旧回调，重新领取后仅补缺失或失效目标。回执不明先对账。自动恢复开启时走 [recovery::tick](../src/store/work/personal/recovery.rs)，关闭时走 [recover_secretary](../src/secretary/continuity.rs) 的未发任务入口。两路均在宿主启动前按 `runner` 分流，平台行不依赖 `progress.dispatch.phase=sent`，不进入 `personal_answer` 或宿主重试 |

### 5.5 执行时逐席重验，漂移后由人发起重建

[现有执行分支](../src/store/work/personal/requests/plans/staffing.rs) 在 `executing_with_new_profiles` 时重验新建配置列表，随后对整批人员复制旧 `runtime`。同批混用已有实例时，已有绑定会绕过另一分支的逐人检查。取消这一整批捷径。

| 配置来源 | 每次预览重入、签发前和最终任职提交前的核对 |
|---|---|
| 已有实例 | 按批准的 `profile_id + revision` 解析，不漂到最新版本。核对启用状态、宿主、账号来源、完整型号、档位、项目及角色兼容性 |
| 拟创建、尚未落库 | 在可回滚的保存点验证完整规格、来源和创建顺序。只有相同来源、宿主、型号、档位且适用范围兼容时才能复用配置 |
| 已创建或已签发 | 对照 `chat_plan_steps`、实际配置版本、人员不可变身份和聊天绑定。已完成的操作返回原结果，未知结果先对账，不重复创建或签发 |

每席独立形成 `effect.people[].runtime`。卡片、审批摘要、执行和回执绑定同一份名单、工程实例、权限版本、新增配置及既有调度影响。仅展示脱敏账号。新人的聊天配置单列，现有人员的个人聊天及其他任职保持不变。最终团队任职、负责人和适用的组变更在同一事务提交。跨进程步骤可能已完成，逐项显示真实状态。

**旧卡和已办步骤。** [plans::perform](../src/store/work/personal/requests/plans.rs) 的 v2 效果或摘要变化分支当前只标 `obsolete`，部分不可用路径直接返回冲突。逐席方案确认漂移时，在同一事务中记录 `drift_diff[] = {seat_ref, field, before, after, reason}`、已完成步骤、失效回执及事项状态，旧批准永久停止执行。结果未知时只开放对账。

采用**同一操作的历史卡联合核验**。保留 `chat_plan_steps` 的 `PRIMARY KEY(request, step)`，不向该表添加 `operation_id`。在 `chat_requests` 增加第 6 节的操作索引。逐席预览、执行、签发确认及回执汇总统一调用同一个查询，替换只按当前卡查 `step(db, id, key)` 的路径。

1. 从封存的 `dispatch_call_items` 和认证来源解析操作。限定 `q.identity, q.session, q.turn, q.body->>'operation_id'`、根问题、`kind='plan'` 及已核验的配队来源，按 `chat_plan_steps.request = q.id` 取本卡和前序卡的步骤。逐卡核对项目实例、原效果与调用链。失效卡也保留已发生的事实。
2. 使用真实步骤键 `profile:{profile_id}` 或人员 ID。联合核对席位、不可变人员身份、配置版本和该步实际效果。已办且相符则引用原 `(request, step)` 并复查现状，展示原卡来源。不同操作的同名键不复用。只有确认该步从未发生且新卡获批后才可执行，新增结果只写当前卡。
3. 步骤检测与登记受同一写事务保护。跨进程签发前核对未决尝试，返回后先对账再继续。多个相冲突的回执、签发不明或身份无法对应时停止并核实。禁止按时间挑一条、复制旧步骤、重复签发或把已建配置改写成新规格。

**由本人重新核对。** 仅最近的 `obsolete` 卡且没有更新的决定、活动卡或在途执行时允许 `repreview`。按第 4.1 节校验旧卡、草案、原主体与当前权限。受理事务创建新草案修订、独立控制回执及第 5.4 节的 `platform` 行。`trigger_kind=repreview` 时使用 `resume_decision_id=control_id`。原 `approve` 和旧卡回执保持原样，沿用根问题与操作。首次直接出审批卡导致原映射的 `question_id` 为空时，先核验根归属再条件补入，已有不同根则拒绝。

- [items::hydrate / recover / ask](../src/store/work/personal/requests/items.rs) 和 [operations::propose](../src/store/work/personal/requests/v2/operations.rs) 共用重建来源校验。第一步从控制回执核验 `control_id → 旧卡、操作、草案版本、新 resume_id`，不要求旧批准回执变成已答问题。后续问答仍查本次叶子回执，并沿草案版本追溯重建来源。`items::ask` 的历史计划检查只对这条已核实链中的 `obsolete` 前序卡放行，其他有效计划、冲突映射及已消费的 `call_turn` 仍拒绝。
- 丢弃受影响席位过期的候选和列表版本，保留原限制及可复核的选择。历史选项只约束仍有效的字段。不得静默换账号、换模型、降档或继承旧批准。拒绝、撤权、换工程或删除实例不能借此恢复。

| 新版本核对结果 | 进入的阶段及用户操作 |
|---|---|
| 账号、宿主或型号需要刷新 | `collecting`。按第 5.3 节分批发现并保存进度，完成后重新分流 |
| 有替代项待选，或缺少用户能补充的条件 | `needs_input`。只问受影响的席位和字段。答后再校验，必要时继续发现 |
| 来源不可用、没有合法候选且当前无法补齐 | `blocked`。结束平台行并展示原因与已办事实。条件恢复后本人可点“继续修改”恢复该无卡草案，按第 4.2 节重新排队 |
| 全席有效且已办步骤对账清楚 | `needs_review`。展示变更差异、已办步骤及仍将执行的部分，用户重新批准后才能继续 |

### 5.6 边界明确到入口

- **嵌入式配队。** P0 的逐席写入口限本机秘书对已有工程的 `chat_staffing`。[chat_import](../src/store/work/personal/requests/plans/intake.rs) 和 [chat_project(create)](../src/store/work/personal/requests/plans/project.rs) 的嵌套 `staffing` 仍只接收旧字段并传递 `pending_staffing`。同步更新工具说明和校验，嵌套逐席参数明确拒绝，禁止丢字段或压成统一配置。先核对导入或创建效果，凭已办回执、新实例和原有权请求另起独立配队操作。原创建续办不得越界建项。没有有效的新项来源时只显示待办理入口。
- **经理。** v2 的 `plans::preview` 经 `native_args` 后直达普通预览，`secretary_selection` 只校验类型并移除，不会据此触发经理委托。同步修正 [catalog.rs](../src/store/work/personal/catalog.rs) 的描述。P0 不新增经理选人权限。[直聊经理](../src/store/work/personal/requests/v2/direct/proposals.rs) 仍限授权候选池内推荐，后台经理委托不增加招聘、改模型或批准能力。明确要求经理办理而当前不能办理时报告限制，不能静默改由秘书代办。
- **看板。** 核对卡保留 `automatic`、`active_dispatch` 及可能恢复执行的已派发目标。已建队、已派发、已领取分别取真实回执。不得自行开启自动执行、放行暂停项、改写旧任职快照或从历史草案创建新根单。保留已有合法调度行为，详见[设计 D](design-staffing-goal-dependency.zh-CN.md)。

<a id="rollout"></a>
## 6. 升级、合入顺序和回退

**邮箱升级到 60。** 旧写入器不认识逐席草案、格式确认和正常出卡后的退出占位，可能错误恢复或批准。[database.rs](../src/storage/database.rs) 已将 `STAFFING_WRITER=32` 用于早期 `staffing_steps`。保留该常量和 `AUTONOMY_WRITER=59`，新增 `STAFFING_SEATS_WRITER=60`，令 `MAILBOX_WRITER=STAFFING_SEATS_WRITER`。`dispatch_protocol` 仍为 2。`min_reader` 不变，旧版读不到的新增语义由新版服务解释。

1. 共用存储变更增加 `staffing_drafts`。按 `draft_ref + draft_revision` 保存版本化快照，含认证来源、父轮、会话、受众、实例、原操作、根问题、格式、阶段、席位、缺项、已选版本、发现游标及补丁摘要。首次出卡前允许根问题为空。以来源、初始类型和项号唯一定位草案首版。对同一基准修订的更新须在写事务内比较当前版本并防止分叉。卡片引用确切草案版本，不依赖可变的最新行。已过期草案不得重放外部动作。
2. `personal_turns.body` 保存执行类型、触发来源、停止状态、检查点和写拒绝计数，历史行缺省 `runner=host`，旧续办缺省 `trigger_kind=leaf`。`chat_requests.body` 保存格式、目标席位、列表和草案版本。保留 [dispatch_call_items](../src/storage/database/dispatch.rs) 定义、历史外键和原映射。迁移不从聊天内容推导事项，不改原批准效果，不生成新授权。其余存储变更如下。

| 60 版对象 | 迁移和检查 |
|---|---|
| `personal_turns.queue_seq` 与 `personal_queue_clock` | 在原列末尾加 `queue_seq INTEGER`，旧行按 `queue_seq=seq` 回填。计数器从回填后的最大值起步，空库为 0。校验单行计数器不小于现有最大号，所有在队或运行行排号非空且为正。预检按写入版本区分新旧列清单 |
| `personal_queue` | 在迁移事务中替换旧索引为 `CREATE UNIQUE INDEX personal_queue ON personal_turns(identity,queue_seq) WHERE status='queued'`。运行中互斥仍由 `personal_active` 保证。校验列顺序、唯一性和部分索引谓词，不能只检查同名索引存在 |
| `personal_control_receipts` | 按第 4.1 节落表，主键 `(identity,request_id)`，`control_id` 唯一。校验重建回执与原卡、草案及新执行行关联，允许无原续办行 |
| `personal_host_slots` | 按第 4.3 节落表，`identity` 主键，`host_ref` 唯一，按 `(phase,next_check_ms)` 索引待核实占位。迁移前停写并核实旧宿主已退出。恢复时不能将遗留占位当成空闲 |
| `chat_staffing_plan_history` | `CREATE INDEX chat_staffing_plan_history ON chat_requests(identity,session,turn,body->>'operation_id') WHERE kind='plan'`。第 5.5 节查询使用同一表达式及谓词，按 `chat_plan_steps` 现有主键关联 |

3. 同步改 [数据库预检](../src/storage/database.rs)、[邮箱初始化](../src/store/work/migration.rs)、[还原迁移](../src/storage/restore/migration.rs)和[还原验证](../src/storage/restore/verify.rs)。59 库在单一写事务内建表、回填、换索引、核对定义及关联，最后条件更新到 60。60 重开只校验，严禁重新用 `seq` 覆盖排号。57 及更早先沿已有步骤升到 59，再升 60，不能重复清点旧单。58 仍拒写。空库与升级库使用同一建表定义。完整性检查覆盖草案与卡片关联、篡改及缺表。
4. 先在隔离副本按[停写预检](storage-preflight.zh-CN.md)和[备份还原](recovery.zh-CN.md)演练。验证升级事务中断回滚、59 二进制拒写 60、当前版重复启动及还原后无重复签发。回退先停写，保全升级后已办结果，逐项对账，再还原与旧程序匹配的备份。不下调版本标记，不把新卡压成单一模型。

| 合入次序 | 责任与退出条件 |
|---|---|
| ① 宿主选项 | 先合 `ecdf3395`，保留已存配置与未配置宿主并列、账号与档位过滤、旧式统一配置回归。记录合入点 |
| ② 共用接口 | 先合第 2 节的 Rust 类型、白名单、错误枚举、存储 60 及兼容测试。此时不开放逐席写入口 |
| ③ A / B / C | 从 ② 同一提交分支。A 负责续办事务、服务和恢复。B 负责活动控制、终端与格式确认。C 负责草案、发现、选项和逐席执行。A 维护共用的事务收尾入口，B、C 调用共用类型，避免三方各定义一套结果 |
| ④ 联调 | 先接 A 的完成信号和 B 的活动展示，再接 C 的逐席入口。新格式只能在服务端校验及终端展示齐备后开放。合并结果复验后方可交付。D 单独评审，不阻塞 P0 |

<a id="acceptance"></a>
## 7. 开工前写入回归清单

| 场景 | 必须观察到的结果 |
|---|---|
| 单项改卡、提问、工具不可用、原始多项请求 | 前两者同事务正常结单，父消息恰有一条有效引用、零中断原因。出卡后该尝试新增获准工具调用为零。不可用仍能纠错或解释，多项回合不被提前关闭 |
| 插卡提交前断电、提交后未 finish 崩溃、59 旧现场升级、迟到回调 | 回滚无半张卡。已提交时恢复原卡，不误报 `service_restarted`，不重发、不重复通知 |
| 写拒绝与历史、目录查询交错，错误项号变化 | 只读查询不清零写拒绝，停滞可结束。首次有效结构调用前不推测缺项。真实新增选择可推进 |
| 停止与出卡竞争、撤回与领取竞争、停止超时、首次调用前停止、无卡恢复双击及重排后重启 | 每次只有一个条件更新获胜。下一条不误停、不提前启动。停止中可见，退出确认后按序继续。旧卡不复活，恢复只排一次，已重排的未发尝试仍可领取 |
| 59 升级、旧行排到新消息后、进程重启、技术重试 | 历史 `seq` 不变。原号 10 的草案显式恢复后排在 11、12 后，只有一次取号。再次开库不回填。检查队首和占位查询使用索引 |
| 控制请求已提交但回复丢失，随后版本推进 | 同身份同编号同参数返回原回执，改参数报冲突，新编号旧版本报 `activity_changed`。无原续办行的 `repreview` 也只创建一次 |
| 已 `done` 但宿主停止超时、自动重试关闭、守护进程重启、旧回调晚到 | 仍显示占用。凭可靠退出证据只释放对应占位一次，不能靠超时或旧 PID 放行。无证据时保持 `reconcile` |
| 三席跨宿主、统一配置、仅改一席、换序、重名、同项目两份独立草案 | 对照第 1 节逐席验收。旧操作号不变，旧版不可批。同配仍可用，精确修改不串人、不误关另一项。讨论与查状态零提案 |
| 8192 B 边界、多段重放、9 个发现目标、宿主返回超过 256 项或部分超时 | 草案不丢人，最终只出一张完整审批卡。每次至多一份发现计划、8 个目标。仅受影响席位标为不完整，无虚构分页、唯一匹配或二次发现 |
| 两席同时缺项、单页 `office_options`、跨页模型、跨席误选、第二题中途重启 | 逐页验证格式与版本。翻页不建行，实际回答各有唯一新 `call_turn`。旧页拒绝、选择不串席。全部确定后整队一次审批 |
| 无宿主直出问题、异步发现中停止或崩溃、末批回执迟到 | `activity[]` 可见。两种恢复入口均从相同检查点接续。零模型会话，零重复出卡，已取消任务不能写回 |
| 混用新建与旧配置，账号或型号失效，同一操作跨卡部分签发、他项步骤同名 | 联查只认本操作和已验证步骤。重建覆盖 `collecting / needs_input / blocked / needs_review`。原卡一直失效，未知结果先对账，零重复创建或签发 |
| 旧终端回传正确 `review_id` 却没有新格式确认，或伪造工具、跨会话引用、撤权 | 新卡不能被旧协议批准。旧卡按原约定重放。上下文、错误、游标和通知不泄露越权数据 |
| 导入、创建工程、直聊经理、原目标缺负责人、已派发及暂停任务 | 内嵌请求不丢字段、不顺带任职。经理不能越权。未落单目标零新增工单，暂停保持，合法既有调度按原规则运行 |

**验证分三层。** 协议层扩展[修订](../src/store/work/personal/tests/dispatch_v2/office/edit.rs)、[决定队列](../src/store/work/personal/tests/item_queue.rs)和[进度测试](../src/store/work/personal/tests/secretary_progress.rs)。用不透明数据、受控时钟、故障点和事件屏障，分别覆盖存储提交、取消、宿主停止和唤醒。进程退出与凭据另做真实核验。按 [AGENT.md](../AGENT.md#verification) 完成集成检查和受影响宿主的工具发现、认证调用，记录实际版本。

真实对话使用隔离目录、一次性身份和获授权宿主。仅向独立出题 Agent 提供语义场景、可见事实、语言和约束。每次新生成不同表达和词汇相近但意图不同的请求，按实际可见回复生成追问。操作员先核对意图再看行为。保留首次失败，历史原话只用于诊断。缺真实 Agent 时标待验。

业务验收记录修改至首个有效问题或正确卡的耗时、出卡至退出确认耗时、队列等待、拒绝原因、审批数和实际变更。对比审批快照、真实任职和隔离任务启动的宿主、型号、档位及脱敏来源。任一席位错误即失败。按[独立试用记录单](independent-trial-m78.zh-CN.md)分开报告结构、会话和启动结果。
