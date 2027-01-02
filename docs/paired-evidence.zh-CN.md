# W28 配对证据复算

[试验口径与停用条件](plan-m86-m92.zh-CN.md#measurement) · [日常六项](plan-m86-m92.zh-CN.md#daily-check) · [原始观测的范围](daily-baseline.zh-CN.md#观测与配对)

[复算器](../tests/e2e/paired_evidence.py)只读标准输入，输出摘要或 JSON。它不启动模型、不计费、不接触安装、不切换开关。[单测](../tests/e2e/test_paired_evidence.py)只演示协议结构，不能作为 V19 或真人体验成绩。

```sh
python3 -B tests/e2e/test_paired_evidence.py
python3 -B tests/e2e/paired_evidence.py --freeze < "$LAB/manifest.json"
python3 -B tests/e2e/paired_evidence.py --digest "$FROZEN_SHA256" < "$LAB/evidence.json" > "$LAB/report.json"
```

## 首题前

每批只做 A、B、C、D 中的一组。将清单和引用指向的原件封存在获准隔离区，另存 `--freeze` 输出的摘要，复算时赋给 `FROZEN_SHA256`。摘要能查清单变动，封存时间、证据来源与实测配置须独立核实。只传去标识化正整数引用，禁止对话、提示词、账号、路径、密钥和校验答案入表。所有时长、用量、金额都是非负整数。时间单位为毫秒。

| 清单字段 | 约定 |
|---|---|
| `format`、`experiment`、`scope`、`frozen_ms` | `paired.v1`、组别、`observed` 实测或 `fault` 故障或 `protocol` 协议、封存时刻（UTC Unix 毫秒）。三类分批 |
| `baseline`、`candidate` | 各含配置编号 `id`、完整小写提交号 `commit`、安装包 SHA-256 `build`、写入版本 `writer`、宿主版本与实际模型档位 `hosts`、任职 `seats` 和开关 `flags` 引用。仅 A 组独立运行且未使用平台的单 Agent 对照可在 `baseline` 加 `standalone=true`。这时 `commit`、`writer` 必须为 `null`，`build` 填实际可执行文件的 SHA-256，保留宿主、独立身份和开关记录 |
| `tools`、`permissions`、`models`、`quota`、`concurrency`、`unit` | 同等工具、权限、获准模型、额度的引用，并发上限和统一计价单位引用。没有共同计价口径时 `unit` 置空 |
| 有序数组 `pairs` | 每项含唯一编号 `id`、`kind`（`software` 或 `noncode`）、数据 `data`、独立预期成果和检查法 `oracle`、全批唯一原目标编号数组 `goals`、交替先行侧 `first`（`baseline` 或 `candidate`）、观察窗口 `window_ms`、硬期限 `deadline_ms` 和每侧单次费用上限 `cap`。无硬期限或未设金额上限时相应字段用 `null`。C 另列封存的重要错误编号数组 `seeds`。D 首个目标最紧急，其余为普通目标 |

A 首题前登记六对，每对一个目标，前四项软件与非代码各二，后两项各一。B–D 都要覆盖两类，各组至少三对。保留首对和失败。隔离两侧状态，使用同等资料、独立新交互。A 候选共用连续隔离库。M85 现状、B 的额外单人对照和故障试验单列。

## 观察后

`evidence.json` 含原清单 `manifest` 和记录数组 `runs`。每条含独立交互编号 `id`、配对编号 `pair`、一侧 `side`、实际配置编号 `config`、数据引用 `data`、隔离库编号 `state`、用户发出时刻 `start_ms`（UTC Unix 毫秒）、窗口内已观察时长 `elapsed_ms` 和 `goals`。同批同题同侧只留首轮。重复键、重复目标或重复交互会被拒绝。缺整侧或目标直接省略，报告仍保留登记位。

- `goals` 各项有原目标 `id` 和 `state`。取值为 `accepted`、`failed`、`abandoned`、`unknown`、`timeout`、`pending`、`observer_error`、`unstarted`、`unsupported`。超窗保留截点的 `timeout`，未启动或不支持另列。验收只记最终 `revision` 一次。有依据时填首轮通过布尔值 `first_pass`、首次进展 `progress_ms`，已验收项另填首次合格可取 `usable_ms` 与签收 `accepted_ms`。各目标共用发出时刻，均填相对偏移。
- `waits` 是 `[类别, 开始, 结束]` 数组，类别为 `user/resource/upstream/rework/rate_limit`。经本人同意且有真实记录才填 `human`，内含 `consent` 为真、日志引用 `log` 及 `events` 数组，每项为 `[决定编号, 类别, 开始, 结束]`，类别为 `clarify/authorize/accept/coordinate/rescue`。共用决定只计一次，所有区间左闭右开，重叠取并集。
- `quality` 记录 `omissions/rework/reruns/wrong_versions/amount_errors` 次数。`breaches` 逐次列出 `disclosure/duplicate_effect/missed_alert/wrong_acceptance/lost_protection`。确认没有才填空数组。C 的 `review` 含独立记录引用 `record`、发现与修复编号数组 `found/repaired`、误报数 `false_positives`、修复耗时 `fix_ms` 和独立评估布尔值 `worthwhile`。D 候选另附实际采纳记录引用 `adoption`。
- `usage` 按提供方和模型各一行，含 `provider/model` 引用、调用数 `calls`，另填已知的 `input/output/cache_read/cache_write/total` token 数。`bill` 含唯一费用凭据引用 `receipt`、`unit`、`amount` 和 `basis`（实付 `invoice` 或可信上界 `upper`）。须覆盖失败、协调与重试。缺凭据时省略，不能按 token 估价。

## 读报告

`pairs` 逐对列原数、缺口和候选减对照的 `delta`。`overall` 与 `by_kind` 分列覆盖、分母、中位数、最差值和判定理由。人手、账单或可用时间缺证时不算对应收益。并行目标取最后合格时刻，D 单看最急目标的速度，另核同窗验收总数与普通进展。通过率分母为全部已尝试目标，未知首轮结果单列。用量覆盖按提供方和模型的已报运行数计。

D 组两侧都要观察完整窗口。紧急目标仍须验收并记录可用和签收时刻。普通目标在截止时仍在推进可记 `pending`，两侧的每个普通目标都要有可核实的首次进展 `progress_ms`，不能用心跳或仅领取代填。失败、超时或结果未知即使曾有进展也不能通过。未完目标保留等待时长，计入已尝试分母，不计入验收数。首轮结果不明时保留未知数和空通过率。只要还有未完目标，该侧整组签收时长和配对签收时间差就留空。

每侧分别按登记顺序启动，工作可重叠，两侧配置编号必须不同。A 要求六对首次可用时间齐全后比较中位数，候选不超过对照的 1.30 倍。另查慢逾 30% 的对数是否过半、质量是否退步和用户是否救援。原始尝试、失败和缺失均留在结果中。用于超标判定的 `speed_assessed` 只含两边都有时间的样本和已证实超标的完整超时观察。后一类须有对照实际交付时间、候选观察到预登记窗口末端、窗口已严格超过对照的 1.30 倍，另计入 `cutoff_over_30pct`，不据此推算完成时间或中位数。

B 看多数减少人工传话且无遗漏。C 同时列出新增修复和对照已修而候选漏修的错误。存在漏修，或任何一对独立评估认为修复不值得，都不能只凭其他样本的新增修复继续试验。D 看实际采纳后的紧急速度、总验收和普通进展，只有候选侧可带采纳记录。

超额实付、零容忍项或 A 至少三对可比且多数慢逾 30% 会标 `stop`，上界可能超额则待核。其余为 `revert` 退回、`on_demand` 按需或仅建议、`continue_trial` 可继续试验。逐类核对 `stopped_kinds`，每个细类至少三对才判断收益。每次新证据到手即可复算，停用由操作者执行。默认启用始终另审相关 V 项、回退、同版六项和真人体验。

### B、C、D 分项对比

`pairs[].metrics` 逐项列出对照值 `baseline`、候选值 `candidate`、候选减对照的差值 `delta` 和方向 `direction`。方向用 `lower`、`equal`、`higher` 表示数值下降、持平、上升。缺证或不可比时差值和方向均为 `null`。这些统计只用于分析，沿用原有的判定条件。

| 范围 | 主要指标 |
|---|---|
| B、C、D | 首次可用 `usable_ms`、整组签收 `accepted_ms`、人工主动时间 `active_ms`、去重后的协调次数 `coordination_count` 和时间 `coordination_ms`、每侧单次实付 `invoice` |
| B | 关键遗漏 `omissions`、错版 `wrong_versions`、金额错误 `amount_errors` |
| C | 发现和修复的预埋错误数 `found_count`、`repaired_count`，误报数 `false_positives`、修复耗时 `fix_ms`。还须看原报告逐项列出的 `extra_repaired`、`lost_repairs`，相同数量可能对应不同错误 |
| D | `usable_ms` 取最急目标。验收数 `accepted` 按同一窗口统计，普通最长等待 `ordinary_max_wait_ms` 取各普通目标首次进展时间的最大值 |
| B、C、D 等待 | `resource_wait_ms` 和 `rate_limit_ms` 分别按资源等待、限流等待取并集。`total_wait_ms` 对全部等待区间取并集，重叠不累加。未提供 `waits` 表示未知。提供记录后，未出现的类别记零。限流时长不能推算额度余额或各提供方占比 |

`overall.metrics` 和 `by_kind` 各类的 `metrics` 分别汇总两侧原数和逐对差值。`n` 是对应读数的覆盖数，`median` 是已知值的中位数。差值中位数直接从配对差值计算。`worst` 对验收数、发现数和修复数取最小值，对其余指标取最大值。差值汇总还列出三个方向的对数，加上 `uncompared` 等于本组预登记分母 `pairs`。

单侧统计保留失败时实际发生的费用。实付只取符合清单单位的账单。费用上界仅用于费用覆盖和超限核查。整批或分类的 `invoice_total` 须该侧全部有实付依据才给出。缺失一侧、先后顺序不符或缺该项读数时不计算差值。一般须两侧全部交付才比较。D 两侧均观察完整窗口且候选附采纳记录时，可以在普通目标未完的情况下比较紧急可用时间、验收数和已知等待。短窗或缺采纳记录时，原报告的实测用时和 `faster` 等计数仍保留，新增分项不据此给出方向。
