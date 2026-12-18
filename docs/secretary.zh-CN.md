# 用秘书接入项目和交办任务

守护进程为每个状态目录分配一个稳定的非零秘书编号。它不占用项目席位，也没有普通邮箱凭据。0 号代表用户。总经理需要单独任命，任期和项目授权沿用 [director 接口](workflows.md#秘书总经理和设备)。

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

`roots` 把项目名绑定到绝对目录。新建时要求干净且有提交的仓库，秘书不能在源目录初始化或提交。第一次登记后授权跟随该项目实例。同名重建需重新配置。已有 Leader 的项目保留原团队。新团队使用按需工单，数组第一人为 Leader。可配置未在常驻项目任职且没有总经理任期的 Agent。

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

## 重试、中断和撤权

- 同一 `request_id` 须保持原话、项目与参数一致。技术重试使用相同请求，主动再下一单使用新 ID。
- 每步有独立的 `operation_id`、目标版本和回执。完成返回 `done` 与 `steps`，涉及工单时还提供 `order_id` 和 `link`。可用 `mpa_project work --name app '{"action":"list"}'` 核对。
- `waiting` 表示上一步之后暂停，查 `reason` 并保留原请求。中断宿主生成用 `{"action":"interrupt","request_id":"login-1"}`。已办步骤不会撤销。确认或写入时发现实例、授权或版本变化，先核对当前状态。
- 本机用户可用当前配置版本提交空 `policy` 关闭直办。原回执仍可查。先前已开启的工单调度另用项目的 `automatic` 关闭。

## 可选的模型宿主

普通交办支持离线解析。若要通过已选宿主办理，可在配置里加上 `"secretary":{"harness":"pi","model":"提供商/模型"}`，发送时显式使用 `"use_host":true`。这可能产生模型费用。可用 `manager` 单独配置总经理。已配置宿主也用于对应的旧版提案请求。未配置时旧提案接口保留原有临时 Codex 调用。新交办缺少可用宿主时返回原因，不会自动切换提供商。

宿主在独立的空目录中工作。管理会话仅能以短期令牌调用 `whoami` 和 `secretary_context`。秘书另有 `secretary_step`，只接收当前请求下一步的 `step_id`，不得自选路径、目标或命令。管理员令牌和用户身份不会传给模型。会话结束或中断立即收回令牌。工单结果以服务端回执为准。

隔离验证使用回环模型服务。Codex 0.179.0、DSH 0.2.2-rc.5 和 Pi 1.10.0 已通过工具发现、身份调用、执行、主动中断和冷启动重放。AGY 1.6.0 的原生 ACP 会话需要登录，未验证该组合的实际办理。在没有登录的隔离环境中，请求停在 `waiting`，原因是 `secretary_agy_host_unavailable`。
