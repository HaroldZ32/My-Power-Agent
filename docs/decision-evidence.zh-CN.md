# 实验 D · 核对一次调序是否被采纳

[离线核对工具](../tests/e2e/decision_evidence.py)把事前经理建议、事后回执、原队首与实际领取逐项核对，再调用[原配对复算器](paired-evidence.zh-CN.md)。适用同项目 `move_once` 和跨项目 `cross_once`。本机只读标准输入，结果写到标准输出。它不会连接守护进程、读取安装目录、授权、执行调序或更改默认设置。

## 留存原件

1. 按[配对方法](paired-evidence.zh-CN.md#首题前)在首题前冻结 D 组 `paired.v1` 清单，另存摘要。候选的隔离守护进程需开启[普通领取留样](daily-baseline.zh-CN.md#w25-普通工单离线排期)。实际调序仍须按[同项目](workflows.md)或[跨项目](manager-coordination.zh-CN.md#w26-跨项目优先领取一次)条件核权。
2. 在候选当次独立交互下给采纳记录分配全批唯一的正整数 `adoption`。领取前单独封存该次 `coordination.review` 返回的 `suggestion` 完整对象与配对、交互、隔离库编号。保留原 `problem` 供本机查回执。跨项目还要保存当时 `coordination.priority.grant` 的 `active` 响应或领取前 `coordination.priority.list` 中对应的有效项。可以先建议后委托。仅预览不算授权。
3. 用同一 `problem` 读取 `coordination.receipt`。从同一隔离库和守护进程分别取得[W24 按尝试计量](daily-baseline.zh-CN.md#w24-工单尝试用量)和 `coordination.replay` 完整响应。重启会清空留样，超过 64 轮可能丢失目标。保留缺项，不能拼接或用相邻领取替代。用量缺少 token 数仍可核实领取。

原件可能含项目名、任职、来源关联键和委托编号。仅在获准的本机隔离目录保管，用私有权限建文件，勿提交到 Git 或发送给设备、模型。核对输入无需访问令牌、账号、对话、会话日志、文件路径或答案。

## 输入与复算

在原 `evidence.json` 的 `manifest` 和 `runs` 同级增加 `before`、`after` 数组。每个编号在每个数组中最多出现一次。缺项可以省略。仅在对应候选 `run` 的 `adoption` 有记录编号时附加材料，基线不填。三个位置的 `adoption` 用同一个正整数。

| 数组 | 每个对象保留的字段 |
|---|---|
| `before` | `pair`、`run`、`state` 分别为候选的 `pair`、`id`、`state`。`origin` 取 `observed`、`fault`、`protocol` 或 `loopback_fixture`。另有 `adoption` 和领取前原样保存的 `suggestion` |
| `after` | `adoption`、事后回执 `receipt`、完整留样 `page`（`order_turns.v1`）、完整 `--attempt-usage` 输出 `usage`。跨项目再附领取前保存的有效委托 `grant`，同项目省略该字段 |

将上述对象保存为隔离目录里的 `decision.json`。在仓库根目录运行以下命令，`LAB` 指向该批隔离目录，`FROZEN_SHA256` 使用首题前另存的原清单摘要。

```sh
umask 077
python3 -B tests/e2e/decision_evidence.py --digest "$FROZEN_SHA256" \
  < "$LAB/decision.json" > "$LAB/checked.json"
```

核对工具拒绝重复 JSON 键。旧配对文件缺少两个数组时仍能复算，已有编号只标 `missing_link`。

## 阅读结果

- `checks` 按预登记顺序列配对编号、来源、核对状态和是否计入实测。仅当清单与来源均为 `observed` 且状态为 `matched` 才保留采纳编号。`paired` 是扣除无依据编号后的原格式报告，保留失败、未完成、费用与停用条件。回环、协议和故障分批登记，不能替代实测。误附此类材料的实测项仍留在分母中，采纳未获证实。
- `matched` 要求建议、任期、候选与 `applied` 回执一致，时间在候选观察期内且未过期。同项目须由另一人办理的工单实际替换原队首。跨项目须由同一人的第二队首取代第一队首，且委托范围、任职与两个项目实例均对应。回执 `version` 对应[领取事务](../src/store/work.rs)后的看板版本。W24 `claim_key` 另核实际工单版本、实例、执行人和来源。两处各自增加一版。
- `not_applied` 表示仍在建议阶段或已失效。`missing_*`、`incomplete`、`claim_*` 表示证据不足或无法关联，含旧计量缺 `claim_key`。`conflict` 表示记录矛盾。这些状态均不计采纳。跨对错绑、重复使用编号、提案、尝试或委托时整批拒绝，保留原件查因。
- 清单摘要只覆盖预登记字段。须另核原件来源和领取前封存时间。当前回执未包含所消耗的委托编号，离线能核对有效委托的范围和期限，无法仅凭该回执区分两份同范围委托。实际核权由领取事务完成。采纳只证明领取顺序发生变化，不能证明产物通过、模型互补或调度获益。

[结构化回归](../tests/e2e/test_decision_evidence.py)可用 `python3 -B tests/e2e/test_decision_evidence.py` 检查。[Pi 回环演练](manager-coordination.zh-CN.md#隔离复跑单次领取)使用同一个单次核对函数。
