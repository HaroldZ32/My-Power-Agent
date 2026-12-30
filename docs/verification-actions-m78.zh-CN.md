# V26 多端操作对照

[逐项清单](../tests/e2e/m71_actions.tsv)来自 [M71 联合验收](acceptance-m71.zh-CN.md)通过的 `d-action-report-approved/summary.json`。原报告的 SHA-256 为 `8043ec699e7129e37070b96ee3a65233f8aa861b2972566fdebba54073867d87`。清单只收录同一请求完成核对和重放的 `both` 记录，按工具与选择值去重，保留各项原来的场景和目录编号。两个 O31 编号共用同一路由。

原 20 组覆盖 105 项，另 2 组覆盖 25 项，合计 22 组、108 个操作、157 组场景与操作的对应关系。其他治理操作与查询沿用 [V12 的单独对照](verification-actions-m70.zh-CN.md)。

| 当前去向 | 操作数 | 原场景对应数 | 要求 |
|---|---:|---:|---|
| `review` | 100 | 143 | 保留原工具及选择值。核对、回执、重放须为同一请求，禁止绕过原审批 |
| `direct` | 5 | 8 | `chat_goal.create` 和 `chat_order.create / move / priority / reassign` 仅在实际有权时可直办。触及人事、外部正文或保留事项仍须核对。按原操作核对落单和重放 |
| `retired` | 3 | 6 | `chat_goal.run` 与 `chat_order.grant_pause / grant_stop` 不可发现，旧授权写入被拒。只允许符合原权限的历史回执补读 |

## 自动核验

```sh
cargo test --locked --release --lib --test work_queue -- v26_
python3 -B tests/e2e/v26_matrix_test.py
python3 -B tests/e2e/v26_matrix.py --baseline "$M71_APPROVED/summary.json"
python3 -B tests/e2e/v26_matrix.py --candidate "$CURRENT/summary.json"
```

[结构测试](../src/store/work/personal/tests/action_matrix/v26.rs)逐项检查当前目录、秘书和在任调度者的工具范围、关闭工具或拟办时的禁用效果、真实调度入口和越权调用。每项另用错误主体和错误尝试号进入邮箱，要求零写入。旧授权协议由 [工单测试](../tests/work_queue/dispatch.rs)验证新写拒绝和旧回执补读。无模型多端另核对旧文本拒写、原设备回放、表单办理、实例和策略、审批与队列领取。

### 结构化调用逐项记录

[协议测试](../src/store/work/personal/tests/action_matrix/v26/protocol.rs)从原始清单读取每一项，在独立内存库中登记 v2 会话，以同一份结构化参数分别尝试错误主体、错误尝试号和有效身份。参数里的自由文本为随机值。预置任职、项目、问题、提交等前置条件均走存储命令，不用数据库修改制造成功结果。每次测试核对[逐项结构结果](../tests/e2e/v26_protocol.tsv)中的操作顺序、实际停点和失败原因，原场景映射仍以 M71 清单为准。一个操作的结果只算一次，不能外推到所属的多组对话。

| 结构结果 | 项数 | 已检查的边界 |
|---|---:|---|
| `direct_replay` | 5 | 根单、子单、改派、队列移动和项目优先级均按原操作重放。核对会话和业务日志，确认未重复写入或改变任职 |
| `review_replay` | 64 | 到达核对卡，批准并得到 `done`，重放核对同一回执和操作数 |
| `handoff` | 12 | 核对后到项目、人员或签发任务交接，未执行外部进程或核实最终结果 |
| `inspection` | 2 | 需本机检查新项目目录或 Git 目标，未返回检查结果 |
| `unavailable` 或 `rejected` | 22 | 检查真实前置条件不满足时的拒绝，包括无可用交付记录、快照、争用、问题或来源。未验证正向执行 |
| `retired` | 3 | 当前主体调用退役动作也被拒，没有提交来源或办理项 |

所有核对卡另用可回滚事务验证过期、撤权、旧版本、核对号不符、拒绝后重放和拒绝后再批准。外部动作只观察存储端交接。权限拒绝、目录检查、结构调用和旧报告均不能充当对话验收。现役 105 项对应的 151 个场景关系仍需独立生成的真实对话记录。退役 3 项的 6 处原对应关系单列拒写。

### 报告与核对

[快照检查](../src/store/work/personal/tests/action_matrix.rs)和[采集器](../tests/e2e/action_matrix.py)保留原审批检查。采集包含 `pending` 和 `item_pending`，核对使用对应协议的审批路径。直办回执 `direct_replay` 须能在快照中找到对应工单或业务日志，重放不得新增写入。拒绝重放 `denied_replay` 单列，不计作成功办理。观察到更多场景或相同工具的其他操作，不抵扣遗漏。M71 的原报告仅用于核对历史基线。

[离线对照器](../tests/e2e/v26_matrix.py)只读报告。候选报告须保留 `receipts`，与 `cases` 逐组对应，每项依次为目录编号、工具、选择值、检查类型和请求或操作号。对照器按原编号重建核对和回执配对，再与汇总核对。只有汇总的旧候选不能作为新证据。候选报告须逐组匹配 105 个现役操作的 151 组对应关系，并且没有退役入口的新增执行。退出码非零表示存在缺项或错误。退役入口的实际拒写仍需上面的 Rust 测试。历史场景中的固定对话和预设模型响应不用于本轮本机对话验收。

## 已核实的范围

M71 原报告逐项复核为 108 项、157 组对应关系。曾有一份旧候选报告覆盖 22 组，记录了 100 项、143 组对应关系。当时的对照器检出上表 5 个直办操作的 8 处缺项，包括下单在 `order_scheduling_chat`、`goal_chat`、`project_lifecycle_chat`、`delivery_chat` 四组里的证据和四种工单调度动作。这个旧报告没有记录拒绝重放。结构测试和历史报告都不能证明当前版本已通过 22 组新的真实对话验收。
