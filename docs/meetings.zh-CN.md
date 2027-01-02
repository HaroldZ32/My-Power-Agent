# 项目需求会议

当一个答案会改变实现或验收，可在[工单](workflows.md)的目标上开会。会议只影响绑定的目标与子单。常驻项目通过持久信箱通知在任席位，使用 `requirement_meeting_get` 和 `requirement_meeting_submit` 读取与提交。按需项目沿用会议 Run。会议不授予验收或交付权限。

## 在终端开会

1. 运行 `mpa`，用 `/project` 选择项目，按 `/` 进入「工单和证据」。选中还没提交的根目标，按回车，选择「为此目标开会」。若没有其他可用操作，回车直接进入表单。
2. 填写议题、具体问题和影响。选项可写「十分钟 | 三十分钟」。相关子单和参会成员分别用空格分隔，子单留空只等待根目标，成员留空选全部项目席位。Leader 自动加入。最后一项留空由团队处理，填「我决定」保留决定权，填「协调」请有权经理协调资源。
3. 逐项按回车，↑ 返回上项。核对目标、人员、使用的模型实例和不可用原因。按 Y 创建，Esc 放弃。已暂停的项目仍然暂停。
4. 在空白输入框选择 `/meeting`，也可从历史邀请、会议中心或「此工单的会议」进入。↑↓ 切换，T 看原文，M 看最新或检索命中的纪要，/ 输入关键词后按回车，X 清空检索。Esc 退出检索或返回原项目，保留选中位置、滚动行和未发输入。回车可看进度、讨论原文和已有纪要。翻页可核对来源编号和问题修订。要回答，选择具体选项或「决定采用自定方案」，核对原文后按 Y。发言、追问、暂缓、要求再议均有独立入口。
5. 成员缺席时核对登录来源和失败记录。需要核实回执时，先查原请求是否生效。确需改变名单时选「重开关联会议」。需要亲自定案时选「人工接手并归档」，写明结论、依据和实施条件。取消会议保留尚未解决的等待。

用首页语言选择切换中英文，PgUp / PgDn 阅读长内容，R 刷新或重连。只读查询和预览不调用模型。发言或决定可能唤醒复核。

## 退出会议后核对进度

按 Esc 返回原项目。归档后从会议室查看决定人、结论、实施条件、来源编号和关联工单。内部讨论和归档不唤醒首页秘书做例行跟进。明确请用户决定时，邀请进入原项目对话。用户已回答但负责人尚未复核时，仍需等待归档。

按需项目的会议无法读取项目文件。会后，负责人按用户决定和原工单要求，用已获准查阅的当前材料核对技术建议。接口明确后，负责人将同一份可共享的约定写进各相关子单的工作范围和验收标准，成批派发互不依赖的工作，无需另派人重复查阅或私信转述。仍有实质分歧时先核验或澄清，必需的独立检查和上游依赖照常保留。

重新进入会议室查看当前状态。「已解除本会等待」只说明这次会议已归档。另一场会议、人工暂停、审批、上游依赖、人员忙碌、调度或执行器关闭都可能继续阻塞。可领取也不保证已开始。宿主加入前显示正在启动，收尾期间不会显示执行中。

带有 `meetings.receipts.v1` 能力的服务会在 `meeting.get` 返回 `return_receipt`，`source` 指向本会议的归档事件，`minutes` 是对应纪要修订，`decision_source` 在用户作出正式选择时指向决定事件。`targets` 逐单区分 `released`、`claimable`、`phase` 和 `blockers`。终态的 `meeting.list` 只附主目标和最多四个阻塞，打开详情可查看全部关联工单。原始讨论仍通过会议专用接口读取。

## 从浏览器参与

按[配对说明](conversation.zh-CN.md#配对和撤权)生成专用设备令牌。在 `/desk` 使用「项目对话」连接同一项目。「需求会议」按待决定、进行中、历史会议分组排序。搜索议题、目标、问题、成员编号、姓名或历版纪要，点击卡片查看缺席成员、讨论进度和下一步。「讨论原文与纪要」可逐页加载原始消息，按纪要版本回查。邀请只打开当前记录，历史消息没有决定按钮。

有发言权时可填写新材料、追问、暂缓原因或下一轮问题。有决定权时选择一个选项，可附补充原文，也可输入自定方案。第二步核对问题和原文，点「确认决定」后查看带消息编号的回执。遇到其他设备先决定、改题或断线，先「重新核对」。新建、换人、改题、取消和人工接手保留在本机管理端。

## 建会前核对

项目须设好 Leader 和参会席位。至少两人，用户和秘书均不占参会席位。名单在建会时冻结，之后加入工程的成员不会自动收到原会议内容。未任命经理或经理服务暂时离线都不影响普通技术会议。

- 开会时机与决定权分别选择。新版交办的 `meeting_when` 可为 `none`、`before_work` 或 `after_work`，分别表示没有额外要求、开工前讨论、提交成果后讨论。仅设置 `reserve_decision=true` 时在相关决策点等用户拍板。原工单字段 `meeting_first` 和 `meeting_decision` 也彼此独立。建会时可用 `kind="reserved"` 保留决定权。
- 对已有目标，先看 `mpa_project work --name demo '{"action":"list"}'`。确认 `capabilities` 含 `meetings.v1`，记下当前 `instance` 和目标编号。旧版本继续使用原请示，无法代替需求会议的决定回执。
- 下文的工作请求通过本机 Unix 套接字发送。替换示例中的实例、目标和成员编号。原有常驻会议继续使用原通道，不能用来查阅 `RM-` 开头的项目会议。

```sh
mpa_project work --name demo '{"action":"meeting.preview","kind":"reserved","expected_instance":"实例","goal":"WO-目标","participants":["71","72","73"],"topic":"登录限制","question":"第五次失败后锁定多久？","impact":"影响解锁边界测试和客服提示","options":["十分钟","三十分钟"]}'
```

核对名单、任职、选项、影响、`targets` 和运行设置。省略 `participants` 将邀请全部当前席位。用 `affected` 数组加入该目标下受影响的子单。遇到 `unavailable`，先检查本机宿主、登录来源和启用状态。可在[模型设置](workflows.md#模型实例和团队批次)更换实例。预览不能保证远端服务会接受下一次调用。

确认后保留原输入，将动作改为 `meeting.open`，补上预览返回的 `version`、`preview` 及新的 `request_id`。版本过期先重新预览。断线后原请求重放返回原回执。满足执行条件时，调度器在关联 Run 退出后组织报到。全员就绪后才能发言，所有意见齐备后才能汇总。

成员在自己的子单中以工作结果提出议题。提交者、子单和需求修订由服务端绑定。Leader 可直接答复，或在当前根目标的工程 Run 里引用原 `proposal_id` 开会，自动纳入提议者和对应子单。示例中的两个对象分别由两人提交。

```json
{"action":"meeting.propose","topic":"跨设备计数","question":"如何避免并发遗漏？","impact":"影响并发测试","options":["行锁","原子更新"]}
```

```json
{"action":"meeting.open","proposal_id":"成员提议的原 Run","kind":"technical"}
```

Leader 也可直接在 `meeting.open` 中写 `topic`、`question` 和 `impact`，或将这一条放入 `wait.actions`。会议和其他派单、交付操作分开提交。原需求和证据均未变时，重复议题复用原结论。希望再议时提交新的事实、测试结果或用户材料。重复提交同一议题且没有新材料时，原单的 `meeting_review` 指向待负责人复核的决议。此时没有用户问题。用户若有新材料，可在该工单以 `answer` 提供具体依据，团队仍受原授权范围约束。

## 查看材料和参与

会议正文按 Unicode 码点计数。结论、依据和执行条件分别最多 2,048 个字符，意见中的立场与依据分别最多 1,536 个字符，秘书摘要最多 3,072 个字符。单条托管会议回复的完整 JSON 仍受 32 KiB 上限约束，检索词仍限 256 字节。超限时不截断正文。若复核已停止，先在会议室核对失败原因和原讨论，再按当前可用操作重试。重启不会自动重发已送达的回复。

```sh
mpa_project work --name demo '{"action":"meeting.list","expected_instance":"实例","goal":"WO-目标","after":0}'
mpa_project work --name demo '{"action":"meeting.get","expected_instance":"实例","meeting_id":"RM-会议"}'
mpa_project work --name demo '{"action":"meeting.events","expected_instance":"实例","meeting_id":"RM-会议","after":0}'
mpa_project work --name demo '{"action":"meeting.minutes","expected_instance":"实例","meeting_id":"RM-会议","revision":1}'
```

列表支持按会议、目标、问题、原始消息或创建时间范围查找，字段分别为 `meeting_id`、`goal`、`question_id`、`message_id`、`from_ms` 与 `to_ms`。服务声明 `meetings.search.v1` 时，可加 `search`（最多 256 字节）。按实例和显式条件过滤后，对议题、目标、问题、冻结人员和纪要作字面匹配。返回命中的最新纪要版本 `matched_minutes`，原文仍需按版本读取。将返回的 `after` 传给下一页。事件用 `source` 定位来源序号，用 `message_id` 定位项目对话原文。纪要不传修订号时读最新版。每轮汇总和最终归档分别追加版本。

| 当前阶段 | 可见进度与下一步 |
|---|---|
| PREPARING | 查看已报到人数、缺席者和失败尝试。不允许越过他人报到 |
| EXCHANGE | 每人提交一次意见，补充材料可带入下一轮 |
| REVIEW | 核对事实、依据、异议、假设和来源。秘书服务不可用时使用标有 `needs_verification` 的本机草稿。技术问题由 Leader 复核，资源协调由获授权的经理复核 |
| WAITING_USER | 必答项未定。可发言、追问、暂缓、要求再议或正式决定 |
| FINALIZING | 在同一事务中核对目标输入、写入纪要、更新秘书事项并移除对应等待 |
| CLOSED / CANCELLED | 查阅纪要或取消原因。若有 `redirect`，改用新会的名单和问题 |

用 `meeting.get` 返回的 **question.question_id** 和 **question.revision** 参与。以下两个请求分别是发言和决定。

```sh
mpa_project work --name demo '{"action":"meeting.speak","expected_instance":"实例","meeting_id":"RM-会议","question_id":"Q-问题","revision":1,"request_id":"note-1","kind":"comment","text":"按同一账号跨设备累计"}'
mpa_project work --name demo '{"action":"meeting.decide","expected_instance":"实例","meeting_id":"RM-会议","question_id":"Q-问题","revision":1,"request_id":"choice-1","choice":"B"}'
```

发言的 `kind` 可选 `comment`、`clarify`、`defer`、`round`。决定用选项字母，或 `choice="custom"` 并提供 `text` 原文。同一修订只有一个有效决定。两端相同选择和补充原文返回同一回执，冲突时请重新读取问题。要替换决定，在本机用 `meeting.amend` 带原问题标识和修订、新 `question`、`impact`、`options`。旧决定保留在来源记录，旧按钮失效。普通聊天、转述和模型回复不能决定。

在[共享对话](conversation.zh-CN.md)使用 `POST /api/v1/conversation` 时加上 `project`。设备只能使用上述四种查询和两种参与动作。配对时在基础 `read` 上分别授予 `meeting_read`、`meeting_speak` 和 `meeting_decide`。发言和决定都要求可读，两者独立。旧权限、普通确认权限和网页登录本身均不授予这些能力。撤销后重放也需重新授权。

## 只凭有效改题自动续轮

在隔离守护进程设置 `MPA_MEETING_REVISION_ROUNDS=on` 后，同一场会议只允许主持人依据本轮生效的本机改题发起自动续轮。这个试验默认关闭。移除设置并重启可恢复原策略。切换时保留原有轮次、纪要和等待，已经暂停的会议不会自行恢复。

- 按需和常驻主持人的审议材料都列出 `allowed_actions`。只有其中含 `round` 时才能自动续轮。`sources` 必须同时引用本轮意见和 `round_requires.amendment_source` 指明的改题事件。该事件须属于当前项目实例、会议、轮次、问题及生效修订。成功进入下一轮后不能再使用这次改题。名单保持冻结。
- 本机用户通过原入口改题，旧决定随原记录保留。意见齐备后主持人可以先组织讨论，最终仍须等用户决定。普通发言、暂缓、讨论意见和换一种说法都不能作为自动续轮的依据。缺少有效引用仍请求续轮时，会议保留在审议阶段，`stopped` 为 `no_new_material`。用户可按原入口要求再议，无须改题。待核查的发送和已到期的期限仍须先处理。
- 这个开关只约束同一场会议的轮次。尚不支持用新增成果或试验结果触发续轮，也不改变另开一场会议或跨会议复用决定的规则。

## 权限与异常

建会预览的 `can_open` 为 false 时，`missing_runtime` 会列出缺少运行配置的参会人、角色和原因。本次未加会议锁。总经理已有任期也需要独立的总经理服务模型。配置完成后重新预览。可选的秘书归纳服务不可用时仍沿用本机整理。

运行环境恢复后，可用 `meeting.resume` 唤醒原会。保留名单、已收意见和用户指定期限。每项管理操作都带上当前 `meeting_revision`、`meeting_id`、`expected_instance` 和新 `request_id`。

- 实现、测试、接口、项目内排期由 Leader 按原范围决定。可通过 `include_manager=true` 单独邀请任期有效的顾问。`kind="coordination"` 需要有对应项目调度权的 L2 经理。会议只记录协调结论，跨项目调序仍需对实际争用的双方、任职、权限和版本分别核验。真正改变目标或验收时，负责人列出备选方案及影响，由用户决定。
- 每个参会 Run 使用新建的受限会话，仅开放身份核验 `whoami`，不挂载项目目录。AGY 仍可能列出原生工具，会议权限与钩子会拒绝执行。单个 Agent 在所有项目中最多有一个活动 Run。守护进程环境变量 `MPA_WORK_CONCURRENCY` 可将工单并发设为 1 到 16，默认 16。
- `meeting.policy.get` 返回新会策略。使用 `meeting.policy`、看板 `version`、`request_id`、`expected_instance` 和 `policy={"enabled":false}` 停止新建会议，改为 `true` 恢复。会议随有效证据推进，无固定轮次、发言次数或单轮期限。用户可在预览和建会时给出 `deadline_ms`（UTC 毫秒）。到期后若仍需继续，用户在 `meeting.retry` 中给出新的明确期限。
- 发送前中断时，原席位和阶段退避后恢复。反复遇到同一离线依赖时，等配置恢复后再针对失败 Run 执行 `meeting.retry`。已落库的意见只在本机补记一次。若 `reconciliation` 包含待查 Run，先查原回执和效果，不确定时禁止重发。仅在用户查证未生效后，使用 `meeting.retry` 携带原 `run`、`no_effect=true` 和说明依据的 `note`。普通发言或重启不能解除待核对。
- `meeting.cancel` 取消会议并保留原单等待。用 `meeting.takeover` 写入用户的明确结论、依据和实施条件。升级保留旧会议的冻结名单、用户决定、明确暂停及待处理状态。离线迁移和备份恢复会先校验原始记录。首次启动服务时，原自动计数和截止记录移入只读历史。同一场会议只记一次。
- 旧版有时在开会时自动邀请用户。若没有明确请示、主动保留决定、目标变化、改题、暂缓或决定的记录，原邀请显示「待核对」。可用 `question.legacy_review=true` 识别。进入等待用户阶段后，下一步为 `review_legacy_invitation`。请先查看原讨论再决定。升级保留原问题、等待和回执，不重发邀请，也不会代你选择。
- 旧版客户端提交已退役的会议参数时会收到 `retired_meeting_settings_upgrade_client`。升级客户端后再发起新请求。旧版调用方可凭原身份、工程实例、操作号和完整原请求只读查回已完成的回执。没有已完成回执的旧请求不会自动补发。
- 用户新增本人决定的要求时，较早的内部结论不能替用户表态。对同一份需求和同一议题已有明确决定后，重复的团队请求可以直接复用。确有新证据时，负责人可重新组织讨论。
- 人员离任、任期失效或实际需求改变会使旧会失效。可组建有效名单时创建关联会议，不能组建则将未决事项交还主持人或用户。换机后尚未重绑登录、原总经理任期失效时，旧会显示 `CANCELLED`、`next=reopen_or_resolve`，原等待仍保留。重绑后由 0 号用 `meeting.reopen` 建立关联会议，再按原会的 `redirect` 转入新会。重新配置模型不会恢复总经理委托。目标撤销会结束对应等待。普通收尾、无关子单唤醒不会更改需求修订。
- 最终归档只向关联工单提供决议摘录。项目暂停、人工锁、依赖、审批、问题锁及其他会议依旧有效。完整讨论不进入自动记忆、共享知识库或默认向量请求。机器迁移请按[恢复指南](recovery.zh-CN.md)保留授权隔离。

## 本机复测

在已有 Node.js、Python 3、tmux 和 Playwright Chromium 的测试环境中，可复跑窄屏终端与网页测试。测试只启动隔离项目和回环守护进程，不需要线上账号。只测终端可加 `--no-browser`，此时无需 Node.js 和 Playwright。

```sh
cargo build --locked --release --bins
python3 -B tests/e2e/meeting_clients.py
```

测试从终端选择目标，预览后取消，再确认一次。检查两种语言下的进度、四种配对范围、改题时的旧按钮、用户原文、补读后的唯一回执、撤销设备和最终纪要。浏览器测试使用本机安装的 Playwright。如果装在独立前缀，用 `NODE_PATH` 指向其 `node_modules`，用 `PLAYWRIGHT_BROWSERS_PATH` 指向浏览器缓存。

### 团队自主会议验证

使用真实 Pi 和隔离的环回模型。前两条对照命令用 `M71_BIN` 指向另行构建的 M71 目录。V13 分别在有、无经理时演练成员提议、Leader 开会和复工。V14 默认需要半小时以上，使用八个席位、一条执行通道、八轮讨论和一次断电恢复。`--short` 只检查协议和恢复。V15 让两场复核和跨项目争用在同一个守护进程中重叠，检查技术结论、经理调序回执和唯一用户决定。

```sh
cargo test --locked --release --test work_queue meetings::
MPA_E2E_BIN_DIR="$M71_BIN" python3 -B tests/e2e/team_meetings.py --case V13 --legacy
MPA_E2E_BIN_DIR="$M71_BIN" python3 -B tests/e2e/team_meetings.py --case V14 --legacy
python3 -B tests/e2e/team_meetings.py --case V13
python3 -B tests/e2e/team_meetings.py --case V14
python3 -B tests/e2e/team_meetings.py --case V15
```

用原版 v0.7.1 和 M71 的程序及其各自的 Pi 插件生成旧会议，检查跨版本备份恢复、两次离线迁移和启动失败后重试，确认原邀请及决定仍然有效，且只有来源不明的邀请提示核对。

```sh
python3 -B tests/e2e/meeting_upgrade.py --legacy-bin-dir "$V071_BIN"
python3 -B tests/e2e/meeting_upgrade.py --legacy-bin-dir "$M71_BIN"
```
