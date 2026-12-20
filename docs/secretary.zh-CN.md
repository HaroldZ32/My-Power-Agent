# 用秘书接入项目和交办任务

守护进程为每个状态目录分配一个稳定的非零秘书编号。它不占用项目席位，也没有普通邮箱凭据。0 号代表用户。总经理需要单独任命，任期和项目授权沿用 [director 接口](workflows.md#秘书总经理和设备)。

如需在网页或手机补读、确认和追问，请先了解[共享对话与设备配对](conversation.zh-CN.md)。本地 `chat` 和 `remember` 仅供本机秘书使用。项目交办、报告与跟踪事项可被该项目的获准设备查看。

## 从三句话开始

第一次使用时可以先运行 `mpa memory` 配置内部模型。项目团队还需要可用的[宿主与登录来源](harnesses.md)。没有总经理也能全程手选。在 `mpa` 的对话框中逐句输入，每步都能先查看范围，再决定是否继续。

1. **「帮我把 ~/projects/my-app 加进来。」** 终端在本机展开开头的 `~/`，用目录名预填项目名。不会执行 Shell、展开变量或解析 `~其他用户名`。核对文件清单，用 `w` 填可写范围，例如 `login.py`。按 `Y` 接入后按回车打开项目。
2. **「看看谁有空，给我安排一个负责人和两名工程成员。」** 缺人时按 `n`，编号留空即可生成，输入姓名后单独确认。按 `v` 重新比较人选和模型，按回车暂选，再按回车核对，最后按 `Y` 加入团队。按 `Esc` 回到对话。
3. **「先把登录功能做好，有问题再来问我。」** 在刚打开的接入草稿中补充验收方法与范围。按 `q` 预览、`Y` 排队。自动执行关闭时，按 `r` 单独授权当前目标，核对上限和截止时间后确认。执行结束后用 `/tasks` 查看子单、验证证据和负责人结论，决定验收或退回。验收快照不会改写源目录。

终端只把这几类直接请求作为本机操作入口。草稿按项目实例接续，目标不能越过接入时批准的写入范围。其他设备改过草稿时按 `F5` 重新核对。重开终端后用 `/drafts` 选回已接入的草稿，按回车打开项目。也可以随时使用以下表单。

## 先核对本机目录

在 `mpa` 输入 `/new`，也可以直接粘贴绝对路径，或输入 `接入 app /work/app，补齐登录测试`。秘书先在本机单独保存草稿。只给项目名或路径时会继续询问。用 `n` 改项目名、`p` 改目录、`g` 补目标、`a` 补验收方法、`w` 填将来目标的写入上限。空白表示只读，多个相对路径用逗号分开，`.` 表示整个快照内的可用路径。核对时用方向键或翻页键查看清单。

- 已有 Git 仓库默认读取核对过的 HEAD 提交，列出未纳入的工作区差异。普通目录按[快照规则](snapshots.zh-CN.md)采集列出的文件，排除 `.env` 等敏感项，不运行 `git add`，不初始化 Git 或提交。
- 新目录的父目录须已存在。确认后，在父目录内暂存私有空目录，记录其身份后以不覆盖现有目录的方式移到目标位置，只创建最后一级并建立空快照。中断时通过接入草稿继续原请求，若目标已被替换会停止办理。空目录沿用同一套快照流程。源目录、密钥和聊天记录不会被拼进工单。
- 大写 `Y` 仅批准这一次接入。不会套用全局团队、启动模型或改变项目调度。按 Esc 稍后处理，使用 `/drafts` 选择最近的本机草稿。`F5` 核对最新修订，`r` 重新读取来源，`F6` 重试原请求。`x` 后按 `Y` 放弃剩余步骤，已创建的目录与项目会保留。来源、策略或项目实例改变时，请重新核对。

本机 `POST /api/v1/secretary` 的 `status.capabilities` 包含 `secretary.intake.v1` 时可使用 `action=intake`。`preview` 只读，不存草稿。`start`、`edit` 保存用户输入。`approve` 绑定 `draft_id`、`revision`、`review_id`，同号同参可读原回执。`list` 返回最近 128 条摘要，`get` 返回单条草稿及步骤。`cancel` 只停止未完成的部分。每次修改用新 `request_id`，断线重试沿用原请求。草稿与路径只在本机管理套接字开放，不向配对设备或模型提供。

```sh
mpa_project secretary '{"action":"intake","step":"preview","project":"app","location":"/work/app"}'
mpa_project secretary '{"action":"intake","step":"start","request_id":"intake-01","project":"app","location":"/work/app","goal":"补齐登录测试","write_paths":["tests"]}'
mpa_project secretary '{"action":"intake","step":"list"}'
```

## 选择项目团队

接入完成后按 `t`，或从 `/drafts` 打开已接入的草稿再按 `t`。已有的按需项目可在对话中用 `/staff`。选人和建单只影响本次核对的项目实例，不修改全局团队。终端会先列出当前团队和人员状态。按 `PgDn` 查看任职冲突、缺员原因和可用操作。

| 想做的事 | 操作和结果 |
|---|---|
| 指定负责人和成员 | 用 `/` 按姓名或 `@数字ID` 筛选，方向键选人，`l` 指定 Leader，`m` 选成员。也可以在对话中输入「让 Ethan 带队」。同名时按编号区分，每个人都要明确选择宿主或模型实例。已有 Leader 保持不变 |
| 核对名单 | `Backspace` 移除待加入的人，回车预览整份名单。已有秘书模板时 `p` 预览沿用模板。核对人名、编号、负载、来源与模型修订后按大写 `Y`。名单或负载变化请刷新重选 |
| 新建成员 | `n` 输入新编号和姓名，编号留空可自动生成，确认后建立独立身份和私有凭据。加入项目需要另行核对。`i` 查看本项目最近 100 条步骤回执，`F6` 重试当前请求，`Esc` 稍后再办 |
| 请总经理推荐 | 先用 `g` 填写目标。有效任期尚未覆盖新实例时，`o` 单独核对调整范围，旧建议失效。已任命、获准并配置可用宿主时，`r` 输入所缺人数和职位默认设置采用的宿主。核对发给模型的资料与费用提示。收到建议后按 `t` 再次核对名单，或自行选择。没有回复时查原回执，不会自动发起第二次调用 |
| 交给 Leader | `g` 填目标、`a` 填验收、快照项目用 `w` 选择写入范围，`b` 切换先开会。草稿续办不得超出接入时批准的范围。`d` 仅登记不可领取的工单，`q` 排队，核对后按 `Y`。没有合格执行成员不能排队。项目自动执行已打开时，排队或解除阻塞可能立即产生费用 |

本机 `POST /api/v1/secretary` 声明 `secretary.staffing.v1`。使用 `action=staffing` 和 `step=list|preview|apply|receipt`，带 `project`、`expected_instance`。从接入草稿续办还需 `draft_id` 与 `revision`。预览时 `plan.kind` 取 `person`、`team`、`goal`、`manager_scope` 或 `advice`。提交使用相同计划、`review_id` 和新的 `request_id`，技术重试保留原号。`receipt` 用项目实例和请求号回查。身份、团队、任期调整、模型调用和目标各有独立回执。取消剩余步骤不会移除已创建的人和席位。

### 比较人选和模型

在项目对话中说「看看谁有空，给我安排一个负责人和两名工程成员。」或在 `/staff` 按 `v`。本机比较不会发起推理。已有负责人、成员和本次手选的人会保留。`c` 可修改计划中的执行成员总数，处理缺员申请时只补申请中的空缺。

- 上下键滚动，左右键比较宿主、配置修订、私有来源、最近核验与报价。先检查安装状态、来源和快照兼容性，排除无法任职或已有在途工作的人。优先空闲人员，其次可兼任者和已有排期者，再比较负载、任职数和本人核验记录。模型优先沿用该角色的项目默认和全局默认，再比较已核验的提交。
- 仅统计本项目实例近 30 天内最近 256 条成功提交记录，并要求宿主报告的模型与请求一致。相同模型名的不同来源和配置修订分开统计。提交后仍需验收。未配置明确模型的宿主默认无法提供这种证据。工具不推断专长、工期或价格。
- `b` 输入单次调用上限，例如 `CNY 0.25`。选中一个实例后，`p` 输入该修订在同一币种下的单次报价，最多六位小数。设有上限时，缺报价和超额实例均不可选用。切换币种会清除旧报价，`Delete` 移除上限。报价只供组队筛选，执行次数需要单独授权。
- 回车将建议加入待选名单。可再用 `l`、`m` 改选或退格移除。再次回车核对，按 `Y` 确认。没有合格人员时可按 `n` 建立身份、按 `M` 进入当前项目的模型批量预览、按 `F5` 重新比较，或先按 `Esc` 等待。已有席位的模型变更按原预览单独确认。

本机能力 `staffing.recommend.v1` 使用 `action=staffing`、`step=recommend`，其余实例字段与组队相同。返回的 `suggestion` 只可作为 `team` 计划重新预览。下例中的金额单位为百万分之一元，配置修订变化后需要重新报价。

```json
{"kind":"recommend","members":2,"harness":"pi","budget":{"currency":"CNY","max_per_call_micros":250000,"quotes":[{"profile_id":"team","revision":2,"micros_per_call":120000}]}}
```

### 处理 Leader 的缺员申请

成员先用工单的等待理由向 Leader 说明人手不足。只有当前目标的 Leader 能在本次执行结果里返回 `staffing.request`。申请写明职位、缺额（1 至 16）、原因、优先级和受影响的直属子单。根目标与这些子单进入缺员等待，其他工单保留原调度。申请不能创建身份、替换 Leader 或直接任命成员。

打开通知或在项目里输入 `/staff`。用方向键核对目标、原因与剩余缺额，回车后按 `m` 选成员和模型，再按回车预览。项目还有执行中的 Run 时显示「待收尾」。收尾事件只触发重新核对。断线后用 `F5` 刷新。核对通过后按 `Y` 才加入，之前已在项目的人员不计入增补。只补一部分可稍后继续。补齐之前有人离开，会重新计算缺额。选人时按 `h` 回到申请，按 `Esc` 可改办普通组队。

在申请列表按 `x` 预览拒绝，按 `Y` 确认后由 Leader 调整计划。同一需求反复申请相同缺口会停下等待人工处理。补齐或拒绝都只解除该笔缺员等待，会议、审批、依赖和手动暂停仍然有效。界面显示的申请理由是 Leader 提供的说明。

服务声明 `staffing.requests.v1`。本机组队接口的 `list` 返回 `needs` 和 `closing`。计划使用 `{"kind":"team","need_id":"SR-…","add":[{"agent":"3","harness":"pi"}]}` 或 `{"kind":"decline","need_id":"SR-…"}`。处于 `closing` 的预览没有 `review_id`。重试已提交的请求沿用原号，补足剩余缺额使用新的预览与请求号。团队、工单与回执按实例核对。历史通知不会指向同名项目或下一笔申请。

### 委托总经理补员

补员委托默认关闭。总经理的常规巡查、咨询和技术会议权限均不会开启补员。只有本机用户可签发。先确认项目已经有 Leader，已任命的总经理在本实例具有顾问或更高权限，并设置了可用的服务模型。

1. 在目标项目输入 `/delegate`。按 `n` 创建新委托，按 `m` 从空闲人员中逐人选择模型，退格可移除。只允许新增执行成员。已有任何项目任职的人都不在候选中。
2. 用 `1` 至 `5` 选定允许的申请职位，依次为通用成员、开发、测试、评审和文档。用 `p` 填可增补总人数，`c` 填总经理调用总次数，`t` 填有效分钟数。截止时间不得晚于当前任期。
3. 回车核对实例、任期、人数、职位、截止时间、人员与实际模型绑定。确认费用和调度影响后按大写 `Y`。授权只覆盖随后产生的合格申请，不能替用户批准旧申请。已获准的工作可能在补齐后恢复。
4. 随时用 `/delegate` 查看授权、每笔申请、调用序号、结果和已补入人员。上下键查看，左右键翻页，`F5` 刷新。用 `x` 核对撤销并按 `Y` 确认。撤销阻止迟到的回复生效，保留已加入的成员和历史。任期变化会终止原委托，包括同一人的重新任命。

申请时先核对范围。项目的在途 Run 收尾后才可调用总经理，发送前及采纳回复时再次检查。模型只可返回清单内恰好填满空缺的人员编号。所有人仍须空闲，且身份、角色和获准模型来源仍有效。超额、跨项目、配置变化、人员变化或不合规回复均保留人工处理入口。模型无权替换 Leader、调走已有成员、新建身份、改模型或改变写入、交付及调度权限。

总经理调用与单目标执行分别计次。发起一次总经理尝试前先登记并扣一次。`unknown` 表示尚未确认结果，服务停机或中断后不会自动补发。按 `/staff` 人工处理剩余缺额。`manual` 表示需要用户决定，`added` 表示已增补。

本机 `staffing.delegation.v1` 复用 `action=staffing` 和 `step=preview|apply|receipt`。查询用 `step=delegations`，`offset` 默认为 0，每页各返回至多 20 项授权和处理记录。签发和撤销的 `plan` 形例如下，示例截止时间请换成当前任期内的 Unix 毫秒时间。

```json
{"kind":"delegate","agent":"3","epoch":1,"roles":["tester"],"pool":[{"agent":"4","harness":"pi","profile_id":"tests","revision":1}],"max_people":1,"max_calls":2,"deadline_ms":1799000000000}
```

```json
{"kind":"delegate.stop","delegation_id":"SD-…"}
```

## 只运行一个目标

在按需项目中输入 `/run` 或「只运行这个目标」，也可以从工单详情进入。在新目标回执按 `r` 会定位该目标。授权仅由本机用户签发。老服务没有单目标能力时，先升级服务。配对设备的聊天、建单、确认和项目自动执行权限都不能签发单目标授权。

1. 用方向键选中根目标。按 `n` 设定调用上限，`t` 设置从本次预览开始计算的有效分钟。初始值是 12 次、60 分钟。按 `c` 轮换同范围现有和后续子单、仅现有子单当前修订、仅根单。按 `m` 允许或排除该目标范围内的需求会议，默认排除。
2. 按回车核对实例、需求、负责人、子单规则、写入范围、会议、绝对截止时间和调用上限。若项目自动执行已开启，先查看受影响的其他目标并单独确认关闭。等待既有执行、合成和对外交付收尾，再重新核对。项目只保留一份生效中的单目标授权。
3. 按 `Y` 才生效。选择草稿时，发布与授权同时提交。项目自动执行保持关闭。签发回执只表明已获准，进度和会议回执显示实际领取、执行和阻塞。人工暂停、审批、依赖、缺员、会议等待、项目暂停和按人互斥继续有效。
4. 在 `/run` 查看生效中的授权，或按 `h` 查看历史、剩余额度和 Run 记录。按 `x` 核对停止，`Y` 确认。停止阻止新领取，在途工作仍能完成。按 `F5` 刷新。请求超时用 `F6` 重发原请求。续批要重新选择目标、核对范围并确认。要开启整个项目，请先停止单目标授权并等在途工作结束，另行核对 `/start` 的全队列影响。

每个实际领取的 Leader、执行成员、验证者或会议 Run 占一次额度。这里按 Run 计，宿主在该次会话内可能有多次计费请求。等待和本地快照合成不扣模型次数。合成按步复核成员与输入，记录授权编号。快照项目仍受相对写入路径限制。托管 Git 项目沿用原工作区边界。正式晋升、发布、导出、推送、创建 PR 和跨项目调配均需各自的授权，队列中已有交付也不会被本次授权启动。

到期、耗尽、停止、执行失败、需求或正式输入改变、负责人变更和提交待验收会停止新领取。退回、重启、同名重建和换机不会恢复旧额度。已验收的单一依赖沿用原输入检查。需要混合其他根目标产出的合成必须另行审查。

### 本机调用契约

`execution.grants.v1` 由 `POST /api/v1/projects/{name}/work` 的 `list` 声明。以下操作只接受本机管理套接字，均需 `expected_instance`。

| 操作 | 参数与结果 |
|---|---|
| `grant.list` | 列出目标、在途工作和最近 20 笔授权。支持用 `offset` 翻页，或用 `grant_id` 查一笔。`claims` 可追溯 Run 和合成，`in_flight` 列出仍在收尾的编号 |
| `grant.preview` | 传 `goal`、`deadline_ms`、`max_calls`（1 至 1024）、`children`（`scope`、`current`、`none`）和布尔 `meetings`。返回 `step`、授权范围及影响。`closing` 表示等待收尾，`stop` 表示已有生效授权 |
| `grant.pause`、`grant.apply` | 仅对应 `pause`、`authorize` 两种预览，使用同一组参数，加 `review_id` 和 `request_id`。关闭全项目调度后再单独预览授权。视图过期时重新核对 |
| `grant.stop` | 使用 `grant_id` 和新 `request_id` 停止。技术重试保留原请求号和参数，同号同参返回原始回执，当前状态请查询 `grant.list` |

## 在终端核对行动和进度

打开 `mpa`，用 `Ctrl+P` 选项目，输入「给登录补测试」。服务端按当前项目核对目标、验收标准、席位、写入范围和队列状态。按 `Y` 后才共享原话并交办，`Esc` 保留输入。缺权限时在配置页核对「允许本项目直办」，按 `Tab` 回到原草稿。需求不明确时会先请你补充。

| 入口 | 结果 |
|---|---|
| `进度`、`登录做到哪了？`、`谁在做登录页面？` | 只读当前工单，多个匹配时用 `status WO-…` 指定编号 |
| `谁有空？` | 本机查看人员任职和负载摘要，选人时需要复核 |
| `先做 目标`、`答复 WO-…：答复内容`、`退回 WO-…：修改要求` | 核对唯一符合条件的工单和修订 |
| `开工`、`暂停领取新任务` | 核对当前项目的整个队列和费用。暂停保留已领取的工作 |
| `把工程成员换到 Pi 的 Flash，负责人不动`、`给 June 换模型` | 打开模型设置，按明确编号选中目标。重名时请指定编号，模型来源及批次另行核对 |
| `/tasks`、`/meeting`、`/delivery` | 在详细记录中核对证据、答复、重试、验收、退回或处理有独立权限的决定 |

`/private` 仅在本机秘书历史中记录，`/chat` 在项目中共享，两者都不会调用模型。`/ask` 会把问题和获准的共享上下文发给已配置的模型，可能计费。模型答复、历史消息和报告不能触发授权。

`POST /api/v1/conversation` 在本机 Unix 套接字上声明 `secretary.cards.v1`。传 `action=preview`、`project`、`expected_instance`、`expected_policy_version`、`request_id` 和 `text` 只读预览。返回 `status=review` 后，保持原字段，改为 `action=send` 并附 `review_id`。消息、项目、策略、工单、成员和队列影响均参与核对。提交不确定时用相同请求号查 `receipt`。若出现 `action_review_changed`，核对差异后重新预览。`progress` 和 `private` 均要求项目名和实例，后者另需请求号和原话。普通 HTTP 令牌和配对设备均不能调用这些本机入口。旧脚本的 `send` 和专门确认流程继续可用。

状态卡按工单编号更新。只有领取记录时显示启动中，宿主报告会话后显示执行中，暂存结果后显示收尾中。自动执行开关、执行器关闭、负责人占用、项目暂停、依赖和会议等待分别显示。成员提交由负责人审核，根目标提交等用户验收。正式交付仍需另行批准。

## 从一句话开始

使用本机 Unix 套接字上的 `POST /api/v1/secretary`。脚本可调用 `mpa_project secretary JSON`。下例假设已有一个干净且有提交的 Git 仓库 `/work/app`，状态目录是新建的。使用已有团队时跳过创建人员的命令。已有配置时先读当前 `version`，修改时提交新配置的完整内容。

```sh
mpa_agent spawn --id 11 --name lead
mpa_agent spawn --id 12 --name test
mpa_project secretary '{"action":"status"}'
mpa_project secretary '{"action":"configure","version":0,"policy":{"roots":{"app":"/work/app"},"team":[{"agent":"11","harness":"codex"},{"agent":"12","harness":"pi"}],"allow":["import","team","create","answer","move","rework","automatic"]}}'
mpa_project secretary '{"action":"send","request_id":"login-1","text":"接管 app，用已配置的团队补登录测试"}'
mpa_project secretary '{"action":"send","request_id":"progress-1","text":"app 进度怎么样？"}'
mpa_project secretary '{"action":"receipt","request_id":"login-1"}'
```

`roots` 把项目名绑定到绝对目录。未登记快照输入的新项目要求干净且有提交的仓库，秘书不能在源目录初始化或提交。第一次登记后授权跟随该项目实例。同名重建需重新配置。已有 Leader 的项目保留原团队。新团队使用按需工单，数组第一人为 Leader。可配置未在常驻项目任职且没有总经理任期的 Agent。

默认只开放查询。按需在 `allow` 中分别列出导入、组队和工单动作。下单后可以先核对工单，费用和自动执行范围由用户决定。已有自动调度的项目接单后可能立即开始工作。若需开启调度，发送「开启 app 自动执行」，核实项目、费用提示和版本后，提交服务端给出的操作 ID 与版本。拒绝时将 `approve` 设为 `false`。

```json
{"action":"confirm","operation_id":"从待确认结果读取","version":1,"approve":true}
```

| 用户原话 | 行为 |
|---|---|
| app 证据 | 返回工单、验证结果和等待原因 |
| app 交办 补接口测试 | 给项目的现任 Leader 增加目标 |
| app 先做补接口测试 | 将唯一匹配的就绪工单移至第一位 |
| app 答复 选哪种方案：选择方案一 | 向待答复工单或常驻成员的请示发送文字 |
| app 退回 补登录测试：增加过期会话用例 | 退回已提交的工单并附上意见 |

本地解析器识别明确句式。可用 `project` 限定项目。目标不唯一时返回 `clarify` 和候选，用明确的工单标题或 ID 发起新请求。报告、个人记忆、模型生成的操作和引用内容都不能替用户扩大授权。删除、外部仓库操作和总经理提案审批不在直办工具中。原 `ask` 仍只产生报告或待决提案。

## 按预览接管快照项目

本机 `status.capabilities` 包含 `secretary.snapshots.v1` 时，可以在 `policy.snapshots` 中为指定项目登记一次核对过的[快照输入](snapshots.zh-CN.md#从目录或提交新建项目)。以下示例使用新的状态目录、已有的 11 和 12 号成员、普通目录 `/work/app` 及 `jq`。先预览，再核对路径、排除项和敏感文件。

```sh
preview=$(mpa_project snapshots '{"action":"preview_import","project":"app","location":"/work/app"}')
printf '%s\n' "$preview" | jq '{source,paths,excluded,issues,digest}'
```

确认后登记摘要及允许写入的相对路径。只登记授权不会创建项目。已有配置时合并完整策略并使用当前版本。

```sh
digest=$(printf '%s\n' "$preview" | jq -er 'select(.issues==[]) | .digest')
mpa_project secretary "$(jq -nc --arg digest "$digest" '{
  action:"configure",version:0,policy:{
    roots:{app:"/work/app"},snapshots:{app:{digest:$digest,write_paths:["tests","src/login"]}},
    team:[{agent:"11",harness:"codex"},{agent:"12",harness:"pi"}],
    allow:["import","team","create"]
  }
}')"
mpa_project secretary '{"action":"send","request_id":"intake-1","text":"接管这个项目，让团队补齐登录测试。"}'
mpa_project secretary '{"action":"receipt","request_id":"intake-1"}'
```

- 指定 Git 提交时，在预览参数和 `snapshots.app` 中填入同一完整 `commit`。未指定时采集目录中实际存在的文件。重读的输入与摘要不符时暂停。普通目录不会被初始化为 Git 仓库。
- `write_paths` 是该授权下每张新目标单的写入上限。省略表示只读。仅在允许修改整个工程时使用 `["."]`。撤销项目访问后，重新打开普通访问不会恢复原路径授权。快照授权不包括自动执行、外部写入或合并。
- 首次接管按导入、组队、建单顺序办理。`steps` 中的导入回执包含 `import_id` 和预览摘要，建单回执的 `intake` 记录当时的正式修订、快照和路径。通过 `operation_id`、项目实例和 `order_id` 可追溯原话。每次运行的实际输入另查 [Run 记录](workflows.md#查看和更换运行环境)。
- 已绑定项目沿用内部版本，原目录后续修改不会自动进入工单。如果同名项目由其他操作抢先创建，旧交办不会接管它。核对实例和原始导入后，重新配置并以新请求交办。

## 交付要求和次日进度

在支持 `secretary.followups.v1` 的服务上，可以把交付要求和汇报时间放在目标后面。使用上一节的快照设置，按需在 `policy` 中加入 `"timezone":"UTC+08:00"`。下例可以作为该项目的第一条交办。已经下过同一张单的用户不要再换 ID 重发。

```sh
mpa_project secretary '{"action":"send","requires":"secretary.followups.v1","project":"app","request_id":"login-full","text":"接管这个项目，让团队补齐登录测试。通过后给我一个源码包，再向 develop 提一个 PR，先别合并。明天早上告诉我进度。"}'
mpa_project secretary '{"action":"receipt","request_id":"login-full"}'
mpa_project secretary '{"action":"matters","project":"app"}'
```

| 核对位置 | 示例中的结果 |
|---|---|
| 用户原话 | 在 `messages` 用 `message_id` 找到完整交办。重试使用同一请求 ID 和原话 |
| 目标工单 | `outcome` 只写“补齐登录测试”。验收时检查具体成果、验证方法和遗留风险 |
| 交付要求 | 回执的 `follow_up.deliveries` 和 Leader 工单的 `delivery_requests` 列出源码包及以 `refs/heads/develop` 为基线分支的 GitHub PR，`merge` 为 `false` |
| 汇报时间 | `follow_up.local_time` 是收件日期的次日 09:00，`due_ms` 是同一时刻的 Unix 毫秒值。默认使用 UTC，可配置 `UTC±HH:MM` 固定偏移。改期后的实际时间以最新事项为准 |

目标与后续要求之间用句号或换行分隔。可以单独说“通过后给我一个源码包”“通过后向 develop 提一个 PR，先别合并”或“明天早上告诉我进度”。服务端拒绝把自动合并、授权或不明确的分支要求当成上述交付要求。已有快照项目可以用“app 交办 补齐登录测试”开头。设备需要 `create` 和 `track`，不能接管项目。

- 登记交付要求不会创建交付单或授予写权限。项目需要先[晋升正式版本](snapshots.zh-CN.md#联合验证和正式版本)，再[让 Leader 处理已登记的交付要求](delivery.zh-CN.md#让-leader-处理已登记的交付要求)。本机可先指定源码包路径，稍后补充 PR 的仓库和基线。每张交付单单独授权。
- 到期时秘书按项目实例读取目标、成员任务和当前版本。汇报进入对话，不会调用模型。开发提前验收仍会按时汇报。只有汇报要求的已验收事项在汇报后结束，有交付要求的事项保留待核对状态。
- 按[跟踪事项的修订规则](#长期交办与提醒)改期或撤销。取消提醒用 `clear_due:true`，停止跟踪用 `cancel`，核对交付后可用 `finish` 办结。停止跟踪不会撤销既有工单或交付授权。离线到期时重启后只补发一次。
- 当前 CLI 会为此类请求添加 `requires`。直接调用 API 时先查能力并带上该字段，防止旧服务把整段话作为普通目标。旧请求的重放仍返回原始回执。

## 重试、中断和撤权

- 同一 `request_id` 须保持原话、项目与参数一致。技术重试使用相同请求，主动再下一单使用新 ID。
- 每步有独立的 `operation_id`、目标版本和回执。完成返回 `done` 与 `steps`，涉及工单时还提供 `order_id` 和 `link`。可用 `mpa_project work --name app '{"action":"list"}'` 核对。
- `waiting` 表示上一步之后暂停，查 `reason` 并保留原请求。中断宿主生成用 `{"action":"interrupt","request_id":"login-1"}`。已办步骤不会撤销。确认或写入时发现实例、授权或版本变化，先核对当前状态。
- 本机用户可用当前配置版本提交空 `policy` 关闭直办。原回执仍可查。先前已开启的工单调度另用项目的 `automatic` 关闭。

## 需求未定时先讨论

可以交办「先开会，确定登录连续失败五次后的锁定时长」，或在已有根目标打开[需求会议](meetings.zh-CN.md)。相关工单显示会议等待，独立工作可继续。没有有效总经理时，秘书在建会时发出一次邀请。成员可以先报到和发言，答复前可补充条件。已有总经理仍需按任期、项目和明确授权核对权限。

秘书根据本轮材料标明事实、依据、分歧、假设和会影响验收的追问。模型不可用时，汇总草稿标有「需核对原文」。可按来源序号回查成员发言。Leader 在单独的只读会话中复核。需要你决定时，在终端或获准的网页设备查看当前问题并明确选择。普通答复、结束跟踪或转述无法替代该回执。

完成后，查阅秘书纪要可核对决定人、依据和实施条件。仅关联工单获得决议摘录。完整记录不作为日常聊天的自动上下文。改题要使用会议修订入口，原记录保留。

## 可选的模型宿主

普通交办支持离线解析。若要通过已选宿主办理，可在配置里加上 `"secretary":{"harness":"pi","model":"提供商/模型"}`，发送时显式使用 `"use_host":true`。这可能产生模型费用。可用 `manager` 单独配置总经理。已配置宿主也用于对应的旧版提案请求。未配置时旧提案接口保留原有临时 Codex 调用。新交办缺少可用宿主时返回原因，不会自动切换提供商。

宿主在独立的空目录中工作。管理会话仅能以短期令牌调用 `whoami` 和 `secretary_context`。秘书另有 `secretary_step`，只接收当前请求下一步的 `step_id`，不得自选路径、目标或命令。管理员令牌和用户身份不会传给模型。会话结束或中断立即收回令牌。工单结果以服务端回执为准。

隔离验证使用回环模型服务。Codex 0.179.0、DSH 0.2.2-rc.5、Pi 1.10.0 和 AGY 1.6.0 已通过工具发现、身份调用、执行、主动中断和冷启动重放。AGY 使用[显式 Gemini API 登录](harnesses.md#守护进程中的-gemini-api-登录)，秘书和总经理的提案以各自身份重放，不产生新工单。在没有登录的隔离环境中，请求停在 `waiting`，原因是 `secretary_agy_host_unavailable`。

## 长期交办与提醒

仍用 `mpa_project secretary JSON`。每条新请求分配一个新的 `request_id`，超时重试保留原 ID 和完整参数。只想说句话用 `chat`，需要办理工单用 `send`。要跟踪已经说过的事情或提醒自己用 `track`。普通对话不会下单。以下示例假定本机已经有项目 app。

```sh
mpa_project secretary '{"action":"chat","request_id":"c1","text":"今天只讨论登录。","project":"app"}'
mpa_project secretary '{"action":"track","request_id":"t1","text":"跟进登录用例","project":"app","waiting_for":"12","next":"核对测试报告","due_ms":1893456000000,"timezone":"UTC+08:00"}'
mpa_project secretary '{"action":"matters","project":"app","state":"waiting_member"}'
mpa_project secretary '{"action":"messages","after":0,"project":"app"}'
```

`track` 不向成员发消息。可指定当前实例已有的 `order_id` 来跟踪该工单。`waiting_for` 使用成员 ID，等用户时填 `0`。等待特定成员的独立事项在该成员向用户汇报后转为待核对。报告正文保留来源，不能触发授权。待办有 `waiting_user`、`waiting_member`、`review`、`done` 和 `cancelled` 五种状态。办理步骤的 `done` 只表示对应指令已办妥，新建工单后仍会跟踪到验收或撤销。

以回执的 `matter_id` 和最新 `revision` 修订交办。改期使用 Unix 毫秒时间戳，时区支持 `UTC` 或 `UTC±HH:MM` 固定偏移，不跟随夏令时变化。清除时间用 `clear_due:true`。同一时刻已提醒过时，只改说明不会再次提醒。

```json
{"action":"revise","request_id":"t2","matter_id":"替换为事项编号","revision":1,"due_ms":1893542400000}
```

- `cancel` 撤销跟踪，`finish` 标记办结。两者都要提交新请求 ID、事项编号和当前修订号。修改、撤销或办结会使旧指令未执行的步骤和确认失效。已经完成的导入、团队和工单保留。要停止工单，需另行处理该工单。
- `interrupt` 只中断当前生成。服务意外中断后先查原始请求的 `receipt`，核对已完成的步骤。使用新的 `chat` 继续讨论。恢复时不自动重发模型请求。
- `messages` 按消息 ID 递增返回一页消息。用上一次的 `cursor` 作为 `after` 补读，`more` 为真时继续。可用 `message_id` 回查原文，或用 `matter_id` 查看一件事的历史。`matters` 支持按项目、状态和事项编号查询，每页最多 50 条，用 `offset` 翻页。

### 主动汇报

```sh
mpa_project secretary '{"action":"subscribe","request_id":"s1","project":"app","kind":"blocked","enabled":true}'
mpa_project secretary '{"action":"subscribe","request_id":"s2","project":"app","kind":"daily","enabled":true,"minute":540,"timezone":"UTC+08:00"}'
mpa_project secretary '{"action":"subscriptions","project":"app"}'
```

分别订阅 `blocked`、`accepted`、`failed` 和 `daily`。前三种从订阅后的状态变化开始通知。每日简报按本地午夜过后的分钟数调度，例中为上午九点。禁用时用新请求 ID 提交 `enabled:false`。离线多天只补一份最新简报，同一修订的提醒只发一次。没有待处理事件时无需启动宿主。更换同名项目后需要重新订阅。

### 重建上下文

```sh
mpa_project secretary '{"action":"remember","request_id":"n1","project":"app","kind":"preference","text":"先汇报失败的用例。"}'
mpa_project secretary '{"action":"context","project":"app","budget":8192}'
```

偏好 `preference` 和经验 `experience` 存入秘书的本地 MemOS。可按来源消息核对，读取无需向量服务。重建时只加载当前项目实例的近期消息、未结事项、工单和本地记录。未指定项目时只加载独立话题。预算按序列化的 UTF-8 字节数计算，范围 2048 到 49152。完整历史可用消息 ID 补读。

已配置宿主时，在 `chat` 上设置 `use_host:true` 会把本轮上下文发送给所选模型，可能产生费用。每次使用新的受限会话。可加 `matter_id` 优先讨论未结事项。换模型、宿主或重启后仍从服务端原始记录恢复。聊天回复没有办事权限，自动汇报和提醒独立运行。
