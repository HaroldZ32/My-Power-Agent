# M86–M92 验收记录 · W30

**`develop@3270c651`（#508）尚未通过整版验收，最低写入版本为 67。** 第十版的六件成果都能从终端取回，速度未达标。日常交付、联合交付和资源争用尚未在同一候选和目标开关下合验。M87.3 缺真人独立体验记录，未代签。保留原安装，不据此扩大试用、切换默认、迁移在用数据或发布。

## 历史交付与耗时

| 样本 | 记录中的结果 | 结论边界 |
|---|---|---|
| [M86.1 基线](daily-baseline.zh-CN.md) · `a9b7898e`，写入 63 | 经理在任时两单都已签收，从原委托取回文件 0/2。Git 成果另行手取，快照根单缺表。另测无经理和明确例外直派，两次确认后各签发一单 | 四次交办覆盖三种派工路径。原对话进度停在领取，未证明首页交付 |
| [首页中断和恢复](daily-baseline.zh-CN.md#首页事项与中断恢复的开发实测) · #443，三个开发版本 | 执行宿主退出后原事项显示待核查，重启两次仍只有一条提醒，未重发。两次经理离线均先提醒，恢复后各签发一单。另留一项待验收 | 单项目设备在有效和失效时均无权读取本机事项。一次进度显示滞后。各版结果分记 |
| [第十版实测](daily-trial-rc10.zh-CN.md) · #483 记录的 `9ccf8901`，写入 64，全员 DSH | 离线棋类、双人接口、收支表、采购建议、修复和数据清理均从终端取回，外部独立核对并验收 6/6。另验原单返工、旧版再取、关窗切项、原库冷启动和设备撤权 | 团队内非作者实测最终候选 0/6，预登记目录交付 0/1。按键记录无法衡量真人主动时间。自然跨日和真实凭据续期未测 |
| [实验 A 六对](daily-trial-rc10.zh-CN.md#实物与时间) · 同批初始目标 | 团队首次可用中位数 113.78 秒，单人 34.32 秒，比值 3.32，超过上限 1.30。四对慢逾 30%，**速度未达标** | 单人使用 Codex，模型和工具也有差异，缺完整调用及账单。原记录仅保留该批全员 DSH 自愿隔离试用，无法外推至 Pi 或本版 |

## 实现与待验项

沿 `develop` 的第一父提交回溯，核对了从 #433 [计划](plan-m86-m92.zh-CN.md#start)到 #508 的 74 次合并。下表按[验收矩阵](plan-m86-m92.zh-CN.md#cases)列出主责角色和回归入口。**本版 V01–V21 的完整验收均记为未覆盖**，具名验收人待登记。本次仅核对历史、文档、源码和测试定义，未执行回归。

### M86–M87 · 从首页交办到取回成果

| 工作包与场景 | 主责 | 合并内容与适用范围 | 回归入口与缺口 |
|---|---|---|---|
| W01 · V01 | 存储、投递、终端 | #434、#437 [只读采样](../tests/e2e/daily_observation.py)串起受理、派工、验收和可见用量 | [采样测试](../tests/e2e/test_daily_observation.py)。三种派工路径和多意图答复待本版再验 |
| W02 · V01、V02 | 存储 | #435 [原单进度](../src/store/work/assignment/execution.rs)按操作、分项、实例和实际运行核对领取、待核查、退回与签收 | [执行回执](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/execution.rs)。待核对旧回执晚到和子单结果未知时首页显示 |
| W03 · V02、V03 | 投递 | #436、#438、#444、#506 [发起人提醒](../src/store/work/assignment/inbox.rs)与[经理离线提醒](../src/store/work/assignment/planning/notice.rs)分开核权，显示与已读分记。可按窗口关闭首页主动提醒 | [提醒恢复](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/inbox.rs)、[无根单](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/attention.rs)、[静默窗口](../src/bin/mpa/console/personal/tray/destination.rs)。待验撤权、旧确认、复发和多窗口停用恢复 |
| W04 · V02、V03 | 终端 | #440、#446、#451、#455 [本机事项](../src/store/work/assignment/view/matters.rs)按可见范围分页，[F7](../src/bin/mpa/console/personal/tray.rs)可查待决定、在办、待验收和已结束 | [分页权限](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/matters.rs)、[输入回归](../tests/e2e/home_receipts.py)。待验持续输入、离线补看、设备和秘书模型隔离 |
| W05 · V04、V05 | 运行时 | #442、#445、#453、#475 [活动探测](../src/orchestrator/liveness.rs)区分心跳、生成、命令与进展。快照成员可[封存草稿](../src/store/work/checkpoint.rs) | [进程探测](../tests/e2e/work_liveness.py)、[Pi](../tests/e2e/pi_model_activity.py)、[DSH](../tests/e2e/dsh_model_activity.py)、[文件检查点](../tests/e2e/work_checkpoint.py)。待验长命令跨过探测窗口时原锁有效、无冲突工单仍可领取 |
| W06 · V05、V06 | 运行时 | #447 [重试账本](../src/store/work/retries.rs)只对确定未发的重试扣次。同法同输入连续两次未发即停，同一步同输入限追加三次，根单及子单跨版本共六次 | [预算竞争](../src/store/work/retries/tests.rs)。[费用上限](agent-liveness.zh-CN.md)可另设，设限后无可信费用上界就暂停可能计费的追加。待核真实费用和断电结算 |
| W07 · V04、V05、V06 | 运行时、交付 | #448、#452、#494 [原运行核对](../src/store/work/liveness.rs)、[草稿续做](../src/store/work/checkpoint/resume.rs)和[本机交付补回执](delivery.zh-CN.md)各查原证据。登记前核对[写入范围](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/write_limits.rs)。效果未知时保留待核查，禁止重发 | [尝试恢复](../tests/work_queue/liveness.rs)、[交付](../tests/delivery.rs)、[模拟 GitHub](../tests/delivery/github.rs)。待按宿主验证发送前后中断、推送成功后创建 PR 结果未知、停用后恢复 |
| W08 · V07 | 运行时 | #439、#454、#462、#466、#469、#474 [工作简报](../src/orchestrator/work/local/brief.rs)明确产出位置、依赖、讨论与复核职责，保留独立核验要求。#484 试行 DSH 成员一次提交 | [简报](../src/orchestrator/work/local/brief/tests.rs)、[成员提交](../tests/delivery/member_submit.rs)。待比较单人、并行和额外交接的实物与耗时 |
| W09 · V07 | 交付、终端 | #450、#456、#458、#459、#464 要求可写快照交办提交候选，支持[取回、退回和再取旧版](secretary.zh-CN.md)。#488、#497、#501 支持核对、复制和验收符合条件的文字成果。从首页进入后按 `Esc` 可回原秘书对话，保留草稿 | [取回旧版](../tests/e2e/home_accepted_trial.py)、[修改意见](../tests/e2e/work_dialog_focus.py)、[文字交接](../src/bin/mpa/console/text_acceptance/tests.rs)、[草稿中断](../tests/e2e/work_resume.py)。待验收支表中断续做、改输入重算和真实目录交付 |

随 W08、W09 一并复验 #461 的[项目选择澄清](../src/secretary/personal/prompts.rs)、#463 的[技术计划后续办](../tests/work_queue/dispatch.rs)、#465、#468 的[负责人当轮纠错](../tests/e2e/leader_result.py)和 #470 的[核验后收尾](../src/store/work/composition.rs)。逐次核对原单、执行次数和实际候选。

### M88–M90 · 多个项目共同交付

| 工作包与场景 | 主责 | 合并内容与适用范围 | 回归入口与缺口 |
|---|---|---|---|
| W10 · V08 | 交办 | #457、#476 [安排记录](../src/store/work/assignment/view/matters/arrangement/journal.rs)保存必要项、产物和核验关系，单独保存提案不派工 | [修订与重放](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/matters/arrangement/journal.rs)。待验同轮无关项目与跨轮接续 |
| W11 · V08、V09 | 经理、交办 | #480、#489、#500、#503 允许 [L2 经理一次决定多个分项](../src/store/work/assignment/coordinated.rs)，限已有团队。秘书在同一会话中[查原单后接续](../src/store/work/assignment/coordinated/continuation.rs)，只登记新工作，原项保留回执 | [分项核权](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/coordinated.rs)、[一次性授权接续](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/coordinated/continuation/private.rs)。逐项签发须另查回执。派工时尚不能集中审查联调所缺的读取权限 |
| W12 · V09 | 交办 | #478 [修订对照](../src/store/work/assignment/view/matters/arrangement/journal/changes.rs)显示相邻版本差异及移出项现况。移出不取消原单 | [撤回与受限视图](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/matters/arrangement/journal/changes.rs)。待验换任、撤回后的未发动作和其他使用方 |
| W13 · V09 | 经理、交办 | #477 [单项补权](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/scope.rs)保留其他仍有效的派工。#498 [分项恢复用例](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/coordinated/partial.rs)核对部分已办、缺权、未知、换任及同名重建 | 待用真实终端和旧客户端合验重连、审批乱序与重启，逐笔核对无重复效果 |
| W14 · V10 | 项目关系 | #479 [发布目录和预览](../src/store/work/relation/adoption.rs)只在本机按一条关系核对允许字段与使用步骤 | [授权预览](../tests/work_queue/projects/adoption.rs)。关注、预览均不触发采用，缺三方真实使用验证 |
| W15 · V10、V12 | 项目关系 | #486 [版本采用](../src/store/work/relation/evidence.rs)区分有效知识、独立支持的正式版本和仅供联调的候选摘要 | [版本互斥](../tests/delivery/version_evidence.rs)。单独绑定仅建立引用。工单必要输入另见 W17，模型传输和正式晋升仍待核验 |
| W16 · V11、V12 | 调度 | #485 [事务内判环](../src/store/work/effective_waits.rs)覆盖父子、同级、交办顺序和故障复验等等待 | [等待边界](../src/store/work/effective_waits/tests.rs)。必要输入只查有效性。跨项目使用步骤和联合检查尚缺完整等待与混合环复验 |
| W17 · V12 | 项目关系 | #491 [直接使用方查询](../src/control_plane/adoptions.rs)可接收撤权和到期提醒。#495 [必要输入](../src/store/work/relation/evidence/required.rs)限按需 Git 项目中范围明确的普通就绪根单，每单可指定一项已采用的有效知识修订。失效后拦截领取、受管操作和签收 | [撤权](../tests/work_queue/projects/adoption/revocation.rs)、[到期、换版与签收](../src/store/work/relation/evidence/required/tests.rs)。待验无通知自然到期、延迟通知下的多级失效和逐方复核 |
| W18 · V12 | 项目关系、调度 | #493 增加[反向并发](../tests/control_plane/wait_race.rs)和[复用隔离](../tests/work_queue/projects/adoption/revocation.rs)用例，也可复查 V11 | 仍需在三项目链逐次清点字段、调用和重跑范围，包括重启及单方取消 |
| W19 · V13、V14、V15 | 验证 | #492 [预检](../src/store/work/assignment/view/matters/arrangement/journal/readiness.rs)核对签发、非作者人数和读取条件。#508 [本机材料对照](joint-material.zh-CN.md)先预览范围，获准后将多个固定候选的指定内容摘要与独立预期比对 | [预检边界](../src/store/work/assignment/view/matters/arrangement/journal/readiness/tests.rs)、[归档比对](../src/snapshot/service/joint/tests/comparison.rs)。匹配时仍为 `reviewed=false`、`accepted=false`，缺成员实际联调和负责人审查回执 |
| W20 · V13、V15 | 验证、交付 | #472 [计价样本](../tests/e2e/joint_price/README.md)离线解释配置，独立预期可检查一分之差、同错和只过样例 | [计价自测](../tests/e2e/joint_price/check_test.py)。待核真实两端和服务加载的候选、返工和复验 |
| W21 · V14、V15 | 验证、交付 | #471 [采购样本](../tests/e2e/joint_procurement/README.md)核对三份报价、字段交接、明细和预算，含错币、过期和共用错汇率 | [复算自测](../tests/e2e/joint_procurement/test_procurement.py)。待验真实隔离、报告可用、按影响返工、零外发与守护进程 Git 依赖 |
| W22 · V15 | 交付、终端 | #492 [本机详情](../src/bin/mpa/console/view/tray/arrangement/readiness.rs)展示核验条件，沿用[单项目整合](../src/store/work/composition.rs)和逐项验收 | [原整合回归](../tests/exec_git_mcp/composition.rs)。尚缺联合完成判定、部分签收重启、候选转正式证据复用及签收前撤权复查 |

### M91–M92 · 排期、对照与签收

| 工作包与场景 | 主责 | 合并内容与适用范围 | 回归入口与缺口 |
|---|---|---|---|
| W23 · V16 | 协作 | #482、#487 [负责人上提](../src/store/work/personal/reports/members.rs)和[本机原题答复](../src/store/work/personal/reports/answers.rs)绑定原问题，只解除对应等待 | [乱序答复](../src/store/work/personal/tests/order_reports/answers.rs)、[成员提问](../src/store/work/personal/tests/order_reports/answers/members.rs)。待验独立异议、试验收敛、续会和决定复用 |
| W24 · V17 | 调度 | #481 [尝试计量](../tests/e2e/attempt_usage.py)只读关联 Pi、DSH、Codex 的工单记录，缺失用量保留为未知 | [计量回归](../tests/e2e/test_attempt_usage.py)。额度池需独立依据，尚不能据此判断成员专长或全程开销 |
| W25 · V17、V18 | 调度 | #490 [记录普通工单队首](../src/store/work/replay.rs)，#499、#504 的[离线回放](../tests/e2e/schedule_replay.py)核对原队首、实际领取、连续让位、任职和共享池限流 | [回放用例](../tests/e2e/test_schedule_replay.py)。缺经理侧建议展示及采纳后效果 |
| W26 · V18 | 调度 | #499 [单次调序](../src/store/work/director/coordination/once.rs)仅限同一项目内由不同人员负责的两项就绪新工作。在任 L2 经理可指定下次优先领取哪一项。领取提交后凭 `applied` 和 `attempt` 核实 | [单次领取](../src/store/work/personal/tests/secretary_progress/manager_routing/direct/next_claim.rs)、[原调序](../tests/work_queue/coordination.rs)。尚缺可撤销的跨项目领取次序委托和限流后获授权的替代执行 |
| W27 · V18 | 协作、调度 | #504 [九轮争用样本](schedule-contention.zh-CN.md)使用合成领取记录，涵盖连续三次让位、共享池限流、未知容量和换任 | 待同时运行软件、采购和抢修，核对真实撤权、限流、最长普通等待、不同模型产出及人工干预 |
| W28 · V19 | 集成 | #502 [配对复算器](../tests/e2e/paired_evidence.py)按预登记清单保留失败和缺数，计算 A–D 的比较结果与停用条件 | [协议用例](../tests/e2e/test_paired_evidence.py)不计实测。依[配对方法](paired-evidence.zh-CN.md)补本版 A 六对，B 人工协调、C 独立核验、D 排期各至少三对，均含软件和非代码 |
| W29 · V20 | 集成、存储 | #441 修复[离线锁释放](../src/storage/assignments/tests.rs)。#447、#476、#486、#495 的[迁移](../src/store/work/migration.rs)依次加入[重试 64](../tests/storage/dispatch_writer.rs)、[安排 65](../tests/storage/arrangement_writer.rs)、[采用 66](../tests/storage/evidence_writer.rs)和[必要输入 67](../tests/storage/required_input_writer.rs) | #507 [升级与恢复演练](v25-writer-rehearsal.zh-CN.md)支持候选 67。本版仍缺实机演练记录，须核对双进程拒写、分阶段停用及备份后效果 |
| W30 · V21 | 集成 | 本表按[交付与回退](plan-m86-m92.zh-CN.md#release)汇集历史结果、实现、开关与缺口 | 待同版同开关复核三阶段。另查 AGY 是否认可实际候选、讨论是否解决、必需 CI 是否通过 |

## 现行开关和退出路径

下表 `=on` 项均默认关闭。仅在隔离守护进程启动时设置，移除相应设置并重启可停用。#460、#467 的[试用启动器](../scripts/trial/mpa-try.ready)清理继承环境，不透传这些试验开关。[首次配置](isolated-trial.zh-CN.md)默认用 Pi 执行，也可选全员 DSH。按 #473 的[配置要求](plan-m86-m92.zh-CN.md#trial-team)分开验收，另有[隔离安装回归](../tests/e2e/isolated_trial.py)。

| 范围 | 当前行为与停用边界 |
|---|---|
| W02–W04 提醒 | 默认显示。`mpa --quiet-assignments` 只隐藏本窗口的[首页经理异常、交办未读数和验收提醒](secretary.zh-CN.md)。`F7` 查询、`F6` 核对仍可用，已读状态、派工和其他窗口不变。下次正常启动恢复。单独试用须核齐 V01–V03、停用实测和 V20 基础回退 |
| W05–W09 恢复与提交 | [个人交办恢复](../src/secretary/personal.rs)在相关服务可用时默认开启，`MPA_CHAT_RECOVERY=off` 只关闭这条恢复路径。工单重试与交付对账另核。[成员单次提交](snapshots.zh-CN.md)需 `MPA_MEMBER_SUBMIT_ONCE=on`，限部分 DSH 快照成员。停用后沿用预览和确认，原回执可查 |
| W10–W13 共同安排 | [安排](shared-arrangements.zh-CN.md)与[经理决定](manager-arrangements.zh-CN.md)需 `MPA_SHARED_ARRANGEMENTS=on` 才能新建或修订。停用后按权限查原记录，已登记工作仍需逐项核对和处置 |
| W14–W18 发布、采用与等待 | [发布预览](project-knowledge.zh-CN.md)需 `MPA_PUBLICATION_PREVIEW=on`，采用另需 `MPA_VERSION_EVIDENCE=on`，设置[必要输入](project-knowledge.zh-CN.md#required-inputs)再加 `MPA_REQUIRED_INPUTS=on`。停用后既有限制仍生效，本机可查询和明确解除。[统一判环](work-overview.zh-CN.md)单独设置 `MPA_EFFECTIVE_WAITS=on`，停用不解除原等待 |
| W19–W22 联合核验 | 共同安排、发布预览和版本采用均开启后，另设 `MPA_JOINT_READINESS=on` 显示预检。另加 `MPA_JOINT_MATERIAL=on` 可在本机管理套接字对照材料。可单独停用对照，关闭预检也会停止对照。原联合要求继续保留 |
| W23–W27 提问与排期 | [原题答复](work-interactive.zh-CN.md)需 `MPA_QUESTION_RECEIPTS=on`，停用后未解问题交回负责人，保留已答回执。`MPA_SCHEDULE_REPLAY=on` 只采集内存记录。[同项目单次调序](workflows.md)单独设置 `MPA_MOVE_ONCE=on`。重启清空采样、作废未生效选择，已领取工作沿用原流程 |

**写入版本与回退。** [最低写入版本](../src/storage/database.rs)为 **67**。升级保留原采用的可选状态，66 及更早程序不得写入，关闭试验不降级。[多版本演练](../tests/e2e/writer_rehearsal.py)可用旧程序建库并隔离还原，[合成历史](../tests/e2e/assignment_upgrade.py)另查拒写。[离线断言](../tests/e2e/test_writer_rehearsal.py)和[恢复用例](../tests/storage/restore.rs)均须与实测分列。

按[停写与备份](storage-preflight.zh-CN.md)停止新领取和外发，分别核对已领取未发、已发未确认、已确认未展示的操作和资源占用。保全当前库，优先按功能停用。确需退旧版时只在独立目录[恢复匹配的旧备份](recovery.zh-CN.md)，逐项核对备份后的授权、必要输入、交付和未知效果。未知不重发，核不清的项保持只读。

## 补录和放行条件

按 #449 调整后的[日常验收](plan-m86-m92.zh-CN.md#daily-check)和[对照判据](plan-m86-m92.zh-CN.md#measurement)逐项补证。

- 隔离合验先核 V01–V06、M87.1 软件与收支表实物、V20 基础回退。自愿试用另核 M87.2 前四项及连续性、安装和恢复说明。推荐默认再核 V07、全部六项、A 和 M87.3 真人独立体验。由未参与实现的志愿者自行取回、使用、提出修改并再次取回。
- M88–M91 各开关还须核对适用 V 项、依赖、停用和状态回退。联合交付须核齐 V08–V15、两类真实交付、同版日常六项、A/B/C 各至少三对、M90 状态回退及独立体验。协作与排期另核 V16–V18，自动调度默认启用前还需 D。收益未证实时维持建议模式。
- 每个 V 项附候选与包摘要、配置、样本、验收人、预期与实测、用时、回执索引和限制，分列协议、回环、真实进程、模型及人工证据。失败保留，原始材料留在获准隔离区。
