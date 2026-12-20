# 项目需求会议

当一个答案会改变实现或验收，先在[按需工单](workflows.md)的目标上开会。例如，登录连续失败五次后必须锁定，时长还没定。把登录目标及相关子单加入等待，帮助页和其他项目仍可排队。会议只提供依据和结论，不能验收工单、批准交付或替用户改目标。

## 建会前核对

先在项目中启用按需工单，设好 Leader 和参会席位。用户和秘书不占参会名额。有效总经理按项目实例和任期加入。包括 Leader 在内需有 2 到 256 人。没有总经理时，秘书在建会事务中向 0 号发出一次邀请，成员可以先行报到。只设置总经理的模型不会任命总经理。

- 首次交办可写“先开会，再处理跨设备登录限制”，或在创建目标时设置 `meeting_first=true`。Leader 必须在拆单前发起讨论。成员可通过原来的 `wait` 请示建议开会。
- 对已有目标，先看 `mpa_project work --name demo '{"action":"list"}'`。确认 `capabilities` 含 `meetings.v1`，记下当前 `instance` 和目标编号。旧版本继续使用原请示，无法代替需求会议的决定回执。
- 下文的工作请求通过本机 Unix 套接字发送。替换示例中的实例、目标和成员编号。原有常驻会议继续使用原通道，不能用来查阅 `RM-` 开头的项目会议。

```sh
mpa_project work --name demo '{"action":"meeting.preview","expected_instance":"实例","goal":"WO-目标","participants":["71","72","73"],"topic":"登录限制","question":"第五次失败后锁定多久？","impact":"影响解锁边界测试和客服提示","options":["十分钟","三十分钟"]}'
```

核对名单、任职、选项、影响、`targets` 和运行设置。省略 `participants` 将邀请全部当前席位。用 `affected` 数组加入该目标下受影响的子单。遇到 `unavailable`，先检查本机宿主、登录来源和启用状态。可在[模型设置](workflows.md#模型实例和团队批次)更换实例。预览不能保证远端服务会接受下一次调用。

确认后原样保留输入，将动作改为 `meeting.open`，补上预览返回的 `version`、`preview` 及新的 `request_id`。版本或预览已过期时重新预览。网络中断后按原参数和请求 ID 重试可取回原回执。手动项目不会自动执行。自动项目在当前的关联 Run 退出后逐人报到，全员到齐才开始发言。

Leader 在当前根目标的工程 Run 可直接返回一条 `meeting.open`，由守护进程绑定当前目标。也可在 `wait` 的 `actions` 中单独放这一条。不得混入派单、交付、其他目标或代签动作。

## 查看材料和参与

```sh
mpa_project work --name demo '{"action":"meeting.list","expected_instance":"实例","goal":"WO-目标","after":0}'
mpa_project work --name demo '{"action":"meeting.get","expected_instance":"实例","meeting_id":"RM-会议"}'
mpa_project work --name demo '{"action":"meeting.events","expected_instance":"实例","meeting_id":"RM-会议","after":0}'
mpa_project work --name demo '{"action":"meeting.minutes","expected_instance":"实例","meeting_id":"RM-会议","revision":1}'
```

列表支持按会议、目标、问题、原始消息或创建时间范围查找，字段分别为 `meeting_id`、`goal`、`question_id`、`message_id`、`from_ms` 与 `to_ms`。将返回的 `after` 传给下一页。事件用 `source` 定位来源序号，用 `message_id` 定位项目对话原文。纪要不传修订号时读最新版。每轮汇总和最终归档分别追加版本。

| 当前阶段 | 可见进度与下一步 |
|---|---|
| PREPARING | 查看已报到人数、缺席者和失败尝试。不允许越过他人报到 |
| EXCHANGE | 每人提交一次意见，补充材料可带入下一轮 |
| REVIEW | 核对事实、依据、异议、假设、追问和来源。秘书不可用时显示标有 `needs_verification` 的草稿。Leader 独立复核 |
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

## 权限与异常

- 默认保留用户决定。只有已任命、在有效期内且明确授权相应项目的总经理，任命参数包含 `meeting_technical=true` 且 `level` 至少为 1，才支持技术范围内的复核。用户在开会时指定 `kind="technical"`，或在目标上明确 `technical_meeting=true` 后由 Leader 选择技术会议。需求变更、超出授权或重大风险仍提交 0 号。
- 每个参会 Run 使用新建的受限会话，仅开放身份核验 `whoami`，不挂载项目目录。AGY 仍可能列出原生工具，会议权限与钩子会拒绝执行。单个 Agent 在所有项目中最多有一个活动 Run。守护进程环境变量 `MPA_WORK_CONCURRENCY` 可将工单并发设为 1 到 16，默认 16。
- 用 `meeting.policy.get` 查看新会策略。用 `meeting.policy`、当前看板 `version`、`request_id`、`expected_instance` 及完整的 `policy` 更新。默认启用，最多 3 轮，每轮 1800 秒，每次尝试 120 秒，最多 128 次调用。调用预算按领取的尝试计，报到、发言、模型汇总和复核均计入。将 `enabled` 设为 `false` 可停止新建，保留在途会议的处理入口。
- 以下本机操作使用 `meeting_id`、`expected_instance`、`request_id` 和会议外层 `revision` 作为 `meeting_revision`。对失败尝试用 `meeting.retry` 并带 `cells[].failed` 中的 `run`。整轮超时可在关闭在途 Run 后重试。已耗尽的调用预算不会自动增加。用 `meeting.takeover` 附 `conclusion`、`basis`、`conditions` 明确接手。用 `meeting.cancel` 取消但保留未解决的等待。用 `meeting.reopen` 和可选新名单建立关联会议。
- 人员离任、任期失效或实际需求改变会使旧会失效。可组建有效名单时创建关联会议，不能组建则将未决事项交还主持人或用户。目标撤销会结束对应等待。普通收尾、无关子单唤醒不会更改需求修订。
- 最终归档只向关联工单提供决议摘录。项目暂停、人工锁、依赖、审批、问题锁及其他会议依旧有效。完整讨论不进入自动记忆、共享知识库或默认向量请求。机器迁移请按[恢复指南](recovery.zh-CN.md)保留授权隔离。
