# M86–M92 验收记录 · W30

**[第十七版](daily-trial-rc17.zh-CN.md) `fe30ce48`（写入 68，`dsh-preview`）前四项均取回并验收，未达到试用条件。** 仅一项在 15 分钟内合格，账务说明纠正后才合格，超过 30 分钟。四对均比强单人对照慢逾 30%。另测无经理交办时，系统误要求独立核验，办理停住。

第十二版验收 4/6，前四项只完成两项，实验 A 判定 `stop`。第十三版派错项目，第十四版会议暂停，均提前终止。第十五版前四项均已取回并验收，首轮耗时未达标，后两项暂停。[第十六版](#第十六版隔离实测)发出的前两项均未取回、未验收。各批独立记分，不跨版补验。日常交付、联合交付和资源争用尚未在同一候选和目标开关下合验。M87.3 缺真人独立体验记录，未代签。保留原安装，不据此扩大试用、切换默认、迁移在用数据或发布。

## 历史交付与耗时

| 样本 | 记录中的结果 | 结论边界 |
|---|---|---|
| [M86.1 基线](daily-baseline.zh-CN.md) · `a9b7898e`，写入 63 | 经理在任时两单都已签收，从原委托取回文件 0/2。Git 成果另行手取，快照根单缺表。另测无经理和明确例外直派，两次确认后各签发一单 | 四次交办覆盖三种派工路径。原对话进度停在领取，未证明首页交付 |
| [首页中断和恢复](daily-baseline.zh-CN.md#首页事项与中断恢复的开发实测) · #443，三个开发版本 | 执行宿主退出后原事项显示待核查，重启两次仍只有一条提醒，未重发。两次经理离线均先提醒，恢复后各签发一单。另留一项待验收 | 单项目设备在有效和失效时均无权读取本机事项。一次进度显示滞后。各版结果分记 |
| [第十版实测](daily-trial-rc10.zh-CN.md) · #483 记录的 `9ccf8901`，写入 64，全员 DSH | 离线棋类、双人接口、收支表、采购建议、修复和数据清理均从终端取回，外部独立核对并验收 6/6。另验原单返工、旧版再取、关窗切项、原库冷启动和设备撤权 | 团队内非作者实测最终候选 0/6，预登记目录交付 0/1。按键记录无法衡量真人主动时间。自然跨日和真实凭据续期未测 |
| [实验 A 六对](daily-trial-rc10.zh-CN.md#实物与时间) · 同批初始目标 | 团队首次可用中位数 113.78 秒，单人 34.32 秒，比值 3.32，超过上限 1.30。四对慢逾 30%，**速度未达标** | 单人使用 Codex，模型和工具也有差异，缺完整调用及账单。原记录仅保留该批全员 DSH 自愿隔离试用，无法外推至 Pi 或本版 |
| [第十二版实测](daily-trial-rc12.zh-CN.md) · #518 记录的 2027 年 1 月 2 日候选 `c6dc6cb1`，写入 67，全员 DSH，未启用成员单次提交和单成员候选复核 | 同一安装、原会话，秘书登记、L2 经理派工。收支表、采购、寄存计费修复、库房台账取回并验收。离线棋盘首版可运行，返工中断。双人接口停在纪要审议 | 可取回首版 5/6，团队内非作者核验 0/5。另核同日冷启动、提醒和两份文件摘要。以同一构建、独立库和临时设备验证重启、撤权与自然到期。未验跨日 |
| [实验 A 六对](daily-trial-rc12.zh-CN.md#从发出到取回) · 第十二版 | 五对有双方启动记录，四对可比较首次可用时间。四对均慢逾 30%，团队多用时间中位数 108.473 秒，最差 144.399 秒。首题单人完成记录缺失，现场磁盘无空间。第二题团队未交付 | 六对均保留。单人 Codex（`gpt-6.3-astra`，xhigh）与团队 DSH（`deepseek-v4-flash`，high）的模型、席位、流程不同，无法分离协作收益。可对应的 28 次项目执行中 25 次有完整用量计数，真人操作耗时和总费用仍缺 |

[第十二版两处中断](daily-trial-rc12.zh-CN.md#查到的两处中断)须用新样本复验。棋盘返工运行 601.354 秒后记录 `no_verified_progress`，结果未知，未自动重发。命令、改动和读取有成功回执，缺完整协议帧，无法把全部漏记归因于 DSH 分段上报。会议审议正文 1,463 个字符、2,718 字节，按字节计数触发 `invalid_meeting_text`。#509、#510、#515 的修正没有改变这批结果。

### 第十三、十四版隔离实测

两版均为写入 67、全员 DSH，首次配置选择 `dsh-fast`。下表分列构建、存储演练和实际交付。启用加速不代表已走单次提交或单成员复核，也不能证明提速。

| 候选 | 构建和隔离演练 | 业务结果与限制 |
|---|---|---|
| 第十三版 `f51483fc` | 格式检查、Clippy 和全套 release 测试共 18 分 56 秒，2,135 项通过、5 项忽略。V04、V12 另补测 3 项，用时 7.8 秒。安装、升级与回退共 48 秒 | 首题用户目标和秘书回复均指向 `studio` 的字幕任务，秘书登记却绑定了 `grove` 实例。经理按登记向错误项目派工，负责人等待，成员无交付。该批终止，保留首题失败。单人对照用时 875.3 秒，实物未评，不能计算有效配对 |
| 第十四版 `e89bee0e` | 格式检查、Clippy 和 release 构建共 5 分 14 秒。安装、从写入 65 和 66 升级及回退共 48 秒。未跑全套 release 测试 | 含 #520 的目标绑定修正。前两个目标首次登记均绑定正确，经理分别派工。首项初版已取回，未做用户主动改版和最终验收。第二项 `grove` 已收到三份与会意见和汇总，负责人定稿保留两条分歧时触发 `invalid_dissent`，会议暂停，未能按约分派双人开发。保留第二项失败 |

第十三版首次启动缺少宿主绝对路径，当时尚未发题，干净重装后重新启动。停机演练的 78 秒观察窗口结束时尚未确认停妥。随后才核实服务为 `paused`、3 个旧进程均退出、僵尸进程为 0、4 把锁均可用，并核对了 6 个项目。不能据此认定在窗口内停妥。

第十四版首项是单文件贴纸用纸计算器。自原话首次发送到根单可取为 1,786.452 秒，实际按键生成试用副本在 1,802.483 秒。单人对照运行 942.714 秒。两个副本各用离线浏览器核对 21 步和 9 份下载，包含 360 像素宽度、无解提示和恢复。初版均可用。团队内成员首次实现 593.733 秒，负责人指出未触碰的空字段不提示原因并在原单退回。成员返工 441.844 秒，由原作者执行候选复验 538.930 秒。两次实现先后走 `submit_once` 和 `confirm`，复验走 `submit_once`，负责人最终走 `standard`。不把作者复验计作独立检查。未启动其余四项或第二项单人对照，未做六对判定。

第十四版的[会议定稿](../src/store/work/meetings/archive.rs)允许省略 `dissent`，记录分歧时只接受一个非空字符串，按[正文规则](../src/store/work/meetings.rs)限 1,024 个 Unicode 码点。该次拒绝与第十二版的字节计数错误分开记录。#522 使分歧与未决事项各自支持单段文字或有序列表，按字段保留原字符预算。[协议回归](../tests/work_queue/meetings/unicode.rs)核对多条分歧的原文与顺序、未决阻断、重复恢复和单次续办。

### 第十五版隔离实测

2027 年 1 月 3 日，候选 `061a7eef` 与 `develop@dcc418d4`（#522）同树，写入 68。四项沿用同一隔离安装和原库，均由经理派工。团队为 `dsh-fast`（全员 DSH，`deepseek-v4-flash`，high），独立单人对照为 Codex（`gpt-6.3-astra`，xhigh）。双方前四项实物均合格。下表用时以秒计。团队从发送起算，取回核对合格后，按首版提交完成时刻确定首次可用时间。最终验收另含切项、人工等待、核对和主动改版。

| 目标 | 团队首次可用 | 单人首次可用 | 团队 / 单人 | 团队最终验收 |
|---|---:|---:|---:|---:|
| 离线应用 | 1,082.645 | 746.091 | 1.45 倍 | 3,798.355 |
| 双人接口协作 | 2,947.318 | 894.200 | 3.30 倍 | 3,694.824 |
| 收支表复算 | 172.366 | 80.815 | 2.13 倍 | 305.960 |
| 有来源的建议 | 155.498 | 76.545 | 2.03 倍 | 313.833 |

**未达到[四项试用时限](plan-m86-m92.zh-CN.md#daily-check)。** 仅第三、四项在 15 分钟内可用，少于要求的三项。第二项还超过 30 分钟上限。实验 A 的四对均慢逾 30%，团队多用时间中位数 214.053 秒，最差 2,053.118 秒。按[计划 11.3](plan-m86-m92.zh-CN.md#measurement)暂停额外编排，后两对未启动，保留六项分母。模型、席位和流程不同，无法单独归因于协作。32 次项目执行均有用量计数，缺完整费用和真人主动操作时间。

首项在原单退回，从发出修改意见到新版可取另用 1,001.216 秒，已取回并验收。离线浏览器对双方首版各核对 54 步，团队新版 130 步。第二项会议已定稿，因约定与实际资料不符，先后两轮校正用时 414.079 和 298.031 秒。两人按共同约定并行实现，启动相差 14 毫秒。双方成品各核对 91 步，团队另查 9 步边界情况。全批成员实际走 `submit_once` 6 次，负责人 5 次提交均走 `standard`。

关窗补看、切换项目后停写，从请求停机到原库冷启动复核完成用时 12.578 秒。重启前后提醒均为一条已读、一条未读。已复核四把锁，四份文件摘要和原提交记录均未变化。格式检查、Clippy 和 release 构建共 9 分 26 秒，全套 release 测试 33 分 24 秒，2,161 项通过、5 项忽略。另补测其中的必要输入自然到期，6.14 秒通过。未验自然跨日或真实凭据续期。

此后 #525 将[交付依据](work-interactive.zh-CN.md)上限改按 Unicode 码点计，#528 要求负责人据获准材料核实[会议接口约定](meetings.zh-CN.md)并写入并行子单，#527 要求随交办传递[成果格式](secretary.zh-CN.md)。三项修正均未纳入本批，须用新题复验。

### 第十六版隔离实测

2027 年 1 月 3 日（北京时间），整合提交 `e5809a13f7bbe106cf565e697db52dd5133103c8`，写入 68。五个程序的清单 SHA-256 为 `aa9fae1fae54ecd86292fc0f54298a1021d41c750d6ac9c66277b204356ca145`。本批使用独立合成样本，团队全员 DSH（high），单人对照为 Codex。启用 `MPA_MEMBER_SUBMIT_ONCE`、`MPA_SINGLE_REVIEW` 和 `MPA_CONFIRM_PREVIEW`。

按[日常验收](plan-m86-m92.zh-CN.md#daily-check)预登记六项。第一、二项各经经理派工一次。主动停止并排空后，两项均未取回、未验收。下表只列实际观察时长，两项均未触发超时。

| 目标 | 观察时长（秒） | 过程与停止时的状态 |
|---|---:|---|
| 在空项目中制作可直接打开的应用 | 581.024 | 交办误登记为只读。64 次附带合法 `request_id` 的 `preview` 均被 `invalid_work_preview` 拒绝。随后有未附编号的预览成功。根单为 `WAITING`，只读子单为 `READY`，无实物 |
| 双人协作制作网页 | 531.013 | 工单为 `WAITING`，未观察到可验证的进展。没有证据表明与首项原因相同 |

其余四项和返工均未启动。首项单人对照因磁盘空间不足中断输出，观察器报错，缺有效用时和结果。实验 A 保留六项分母，无有效配对，无法比较速度。

**无经理核算另测。** 用同一安装包另建隔离库，要求组员参与。确认后新增一张工单。需用 140 张，库存 134 张，缺 6 张，核算正确。负责人未安排组员参与，未验收。本项单列，不补入六题。

**隔离演练。** 临时安装、历史副本升级（写入 65、66、67 分别升至 68）与回退共用 67.101 秒。受控恢复用时 3.516 秒，V06 的 Pi 回环故障演练用时 2.407 秒。三项演练均通过，未在该整合提交上运行全量 `cargo test`，未安装到用户环境。本批失败保留，后续 #526、#535、#536 均待核，须用新题复验。

### 第十七版隔离实测

2027 年 1 月 3 日（北京时间），`fe30ce48`，写入 68，全员 DSH，`dsh-preview`。同一安装和原库中，经理签发四项，均经公开终端取回、实测并验收。详见[计时表](daily-trial-rc17.zh-CN.md#从发出到验收)和[实物核对](daily-trial-rc17.zh-CN.md#取回的实物与两次原单修改)。

棋盘、双人预约、账务和选址首次合格分别用时 1,553.564、1,250.893、2,234.266 和 161.882 秒。棋盘首版可用，主动修改从反馈到再次提交另用 1,334.626 秒。账务首版 183.298 秒提交，说明有误。原单反馈后 220.728 秒修订完成，从首次发送计入等候和纠错。四项仅一项在 15 分钟内合格，账务超过 30 分钟。按[逐对判据](plan-m86-m92.zh-CN.md#measurement)应暂停额外编排。实验 A 只有四对，后两项未启动，无法作六对收益判定。

关窗时返工继续，原库冷启动保留已读和未读状态。团队内非作者核验为 0/4，真人主动操作时间记录不全。V01 无经理分支停住。V02 离线经理恢复用时 482 秒，结果未知场景观察 199.39 秒，未重发。[分项结果](daily-trial-rc17.zh-CN.md#另测与缺口)不替代 V01、V02 完整验收。

## 实现与待验项

下文的实现清单、开关与回退说明以 `develop@015adc32`（#527）为准。该版最低写入版本为 68，尚未通过整版验收。第十六、十七版的隔离实测单独记录。

沿 `develop` 的第一父提交回溯，核对了从 #433 [计划](plan-m86-m92.zh-CN.md#start)到 #527（含两端）的 93 次合并。下表按[验收矩阵](plan-m86-m92.zh-CN.md#cases)列出主责角色和回归入口。**本版 V01–V21 均缺完整验收记录**，具名验收人待登记。本表汇总各提交各自的记录，未在同一构建中逐项重跑全部验收。

### M86–M87 · 从首页交办到取回成果

| 工作包与场景 | 主责 | 合并内容与适用范围 | 回归入口与缺口 |
|---|---|---|---|
| W01 · V01 | 存储、投递、终端 | #434、#437 [只读采样](../tests/e2e/daily_observation.py)串起受理、派工、验收和可见用量。#517 按运行记录区分成员实现、复验与负责人计划、整合、提交，分列确认前后耗时 | [采样测试](../tests/e2e/test_daily_observation.py)。无法归因的运行仍计入总数，缺时间端点的区间记未知。三种派工路径和多意图答复待本版再验 |
| W02 · V01、V02 | 存储 | #435 [原单进度](../src/store/work/assignment/execution.rs)按操作、分项、实例和实际运行核对领取、待核查、退回与签收。#509 [会议进度](../src/store/work/meetings/progress.rs)区分讨论、等用户决定和复核停止 | [执行回执](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/execution.rs)、[会议阻塞](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/execution/meeting.rs)。待核对旧回执晚到和子单结果未知时首页显示 |
| W03 · V02、V03 | 投递 | #436、#438、#444、#506 [发起人提醒](../src/store/work/assignment/inbox.rs)与[经理离线提醒](../src/store/work/assignment/planning/notice.rs)分开核权，显示与已读分记。可按窗口关闭首页主动提醒 | [提醒恢复](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/inbox.rs)、[无根单](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/attention.rs)、[静默窗口](../src/bin/mpa/console/personal/tray/destination.rs)。待验撤权、旧确认、复发和多窗口停用恢复 |
| W04 · V02、V03 | 终端 | #440、#446、#451、#455 [本机事项](../src/store/work/assignment/view/matters.rs)按可见范围分页，[F7](../src/bin/mpa/console/personal/tray.rs)可查待决定、在办、待验收和已结束 | [分页权限](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/matters.rs)、[输入回归](../tests/e2e/home_receipts.py)。待验持续输入、离线补看、设备和秘书模型隔离 |
| W05 · V04、V05 | 运行时 | #442、#445、#453、#475 [活动探测](../src/orchestrator/liveness.rs)区分心跳、生成、命令与进展。快照成员可[封存草稿](../src/store/work/checkpoint.rs)。#515 [DSH 工具进展](../src/orchestrator/dsh/outcomes.rs)按同一在途请求及完整调用编号关联起始与完成事件 | [进程探测](../tests/e2e/work_liveness.py)、[Pi](../tests/e2e/pi_model_activity.py)、[DSH](../tests/e2e/dsh_model_activity.py)、[文件检查点](../tests/e2e/work_checkpoint.py)。#512 [Linux 前台子进程](../src/orchestrator/liveness/live_probe.rs)增加短窗口下的续锁、写入互斥和无冲突领取用例。待本版实测跨窗口续锁和分段上报 |
| W06 · V05、V06 | 运行时 | #447 [重试账本](../src/store/work/retries.rs)只对确定未发的重试扣次。同法同输入连续两次未发即停，同一步同输入限追加三次，根单及子单跨版本共六次 | [预算竞争](../src/store/work/retries/tests.rs)。[费用上限](agent-liveness.zh-CN.md)可另设，设限后无可信费用上界就暂停可能计费的追加。待核真实费用和断电结算 |
| W07 · V04、V05、V06 | 运行时、交付 | #448、#452、#494 [原运行核对](../src/store/work/liveness.rs)、[草稿续做](../src/store/work/checkpoint/resume.rs)和[本机交付补回执](delivery.zh-CN.md)各查原证据。登记前核对[写入范围](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/write_limits.rs)。效果未知时保留待核查，禁止重发 | [尝试恢复](../tests/work_queue/liveness.rs)、[交付](../tests/delivery.rs)、[模拟 GitHub](../tests/delivery/github.rs)。待按宿主验证发送前后中断、推送成功后创建 PR 结果未知、停用后恢复 |
| W08 · V07 | 运行时 | #439、#454、#462、#466、#469、#474 [工作简报](../src/orchestrator/work/local/brief.rs)明确产出位置、依赖、讨论与复核职责，保留独立核验要求。#484 试行 DSH 成员一次提交。#496 [单成员候选复核](../src/store/work/composition/single_review.rs)允许负责人一次审查实现与只读复验，仍须分别打开两份交付并提交两条各带独立审查引用的 `accept`。核验者仍为原作者 | [简报](../src/orchestrator/work/local/brief/tests.rs)、[成员提交与复核](../tests/delivery/member_submit.rs)。待比较单人、并行和额外交接的实物与耗时 |
| W09 · V07 | 交付、终端 | #450、#456、#458、#459、#464 要求可写快照交办提交候选，支持[取回、退回和再取旧版](secretary.zh-CN.md)。#488、#497、#501 支持核对、复制和验收符合条件的文字成果。从首页进入后按 `Esc` 可回原秘书对话，保留草稿 | [取回旧版](../tests/e2e/home_accepted_trial.py)、[修改意见](../tests/e2e/work_dialog_focus.py)、[文字交接](../src/bin/mpa/console/text_acceptance/tests.rs)、[草稿中断](../tests/e2e/work_resume.py)。待验收支表中断续做、改输入重算和真实目录交付 |

#520 修正第十三版暴露的项目误绑。秘书模型在登记或修订交办时如要指定已有项目，须提交当轮目录中的 `project_name`，[模型入口](../src/secretary/service/progress.rs)拒绝直接填 `project_ref`。[登记事务](../src/store/work/assignment/command.rs)按当轮唯一条目绑定实例，再核现况与权限。登记、重放和[待经理决定的回执](../src/store/work/assignment/issuance.rs)列出对应项目名。除[目录倒序、重名、重建、撤权和整批回滚](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/coordinated.rs)外，仍须用新题逐项对照用户目标、回执和实际根单，核实模型选对了项目。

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
| W17 · V12 | 项目关系 | #491 [直接使用方查询](../src/control_plane/adoptions.rs)可接收撤权和到期提醒。#495 [必要输入](../src/store/work/relation/evidence/required.rs)限按需 Git 项目中范围明确的普通就绪根单，每单可指定一项已采用的有效知识修订。失效后拦截领取、受管操作和签收 | [撤权](../tests/work_queue/projects/adoption/revocation.rs)、[到期、换版与签收](../src/store/work/relation/evidence/required/tests.rs)。#513 [无通知自然到期](../tests/work_queue/projects/adoption/natural_expiry.rs)需显式运行，核对短授权、设备过期、主动撤权与重启。本版须另验该用例和延迟通知下的多级失效、逐方复核 |
| W18 · V12 | 项目关系、调度 | #493 增加[反向并发](../tests/control_plane/wait_race.rs)和[复用隔离](../tests/work_queue/projects/adoption/revocation.rs)用例，也可复查 V11 | 仍需在三项目链逐次清点字段、调用和重跑范围，包括重启及单方取消 |
| W19 · V13、V14、V15 | 验证 | #492 [预检](../src/store/work/assignment/view/matters/arrangement/journal/readiness.rs)核对签发、非作者人数和读取条件。#508 [本机材料对照](joint-material.zh-CN.md)先预览范围，获准后比对多个固定候选的指定内容摘要和独立预期。#511 [经理建议](manager-arrangements.zh-CN.md#选择联合核验职责)限原批次中另一项目的只读核验职责。#514 可将本机对照限定到所选核验组，复查步骤、任职和实际参与。#519 增加[成员比对许可表](../src/storage/database/joint_members.rs)，校验运行归属及观察、交付、复核的记录顺序 | [预检](../src/store/work/assignment/view/matters/arrangement/journal/readiness/tests.rs)、[职责复核](../src/store/work/personal/tests/secretary_progress/manager_queue_checks/assignments/coordinated/partial/verification.rs)、[对照授权](../src/store/work/relation/evidence/joint/access/tests.rs)、[归档比对](../src/snapshot/service/joint/tests/comparison.rs)。本机匹配时仍为 `reviewed=false`、`accepted=false`。许可表只覆盖存储，缺成员实际联调和负责人审查回执 |
| W20 · V13、V15 | 验证、交付 | #472 [计价样本](../tests/e2e/joint_price/README.md)离线解释配置，独立预期可检查一分之差、同错和只过样例 | [计价自测](../tests/e2e/joint_price/check_test.py)。待核真实两端和服务加载的候选、返工和复验 |
| W21 · V14、V15 | 验证、交付 | #471 [采购样本](../tests/e2e/joint_procurement/README.md)核对三份报价、字段交接、明细和预算，含错币、过期和共用错汇率 | [复算自测](../tests/e2e/joint_procurement/test_procurement.py)。待验真实隔离、报告可用、按影响返工、零外发与守护进程 Git 依赖 |
| W22 · V15 | 交付、终端 | #492 [本机详情](../src/bin/mpa/console/view/tray/arrangement/readiness.rs)展示核验条件，沿用[单项目整合](../src/store/work/composition.rs)和逐项验收 | [原整合回归](../tests/exec_git_mcp/composition.rs)。尚缺联合完成判定、部分签收重启、候选转正式证据复用及签收前撤权复查 |

### M91–M92 · 排期、对照与签收

| 工作包与场景 | 主责 | 合并内容与适用范围 | 回归入口与缺口 |
|---|---|---|---|
| W23 · V16 | 协作 | #482、#487 [负责人上提](../src/store/work/personal/reports/members.rs)和[本机原题答复](../src/store/work/personal/reports/answers.rs)绑定原问题，只解除对应等待。#510 [会议正文](meetings.zh-CN.md)改按 Unicode 码点限长，单条托管会议回复仍限 32 KiB | [乱序答复](../src/store/work/personal/tests/order_reports/answers.rs)、[成员提问](../src/store/work/personal/tests/order_reports/answers/members.rs)、[多语言纪要](../tests/work_queue/meetings/unicode.rs)。待验独立异议、试验收敛、续会和决定复用 |
| W24 · V17 | 调度 | #481 [尝试计量](../tests/e2e/attempt_usage.py)只读关联 Pi、DSH、Codex 的工单记录，缺失用量保留为未知 | [计量回归](../tests/e2e/test_attempt_usage.py)。额度池需独立依据，尚不能据此判断成员专长或全程开销 |
| W25 · V17、V18 | 调度 | #490 [记录普通工单队首](../src/store/work/replay.rs)，#499、#504 的[离线回放](../tests/e2e/schedule_replay.py)核对原队首、实际领取、连续让位、任职和共享池限流 | [回放用例](../tests/e2e/test_schedule_replay.py)。缺经理侧建议展示及采纳后效果 |
| W26 · V18 | 调度 | #499 [同项目单次调序](../src/store/work/director/coordination/once.rs)限不同人员负责的两项就绪新工作。#505 [跨项目调序](../src/store/work/director/coordination/priority.rs)限恰有两个普通项目队首争用同一人、均未领取且无就绪会议。本机委托与在任 L2 经理的选择均有效，实际换序并提交领取才消耗一次委托 | [同项目领取](../src/store/work/personal/tests/secretary_progress/manager_routing/direct/next_claim.rs)、[跨项目委托](../src/store/work/personal/tests/secretary_progress/manager_routing/direct/next_claim/cross.rs)、[原调序](../tests/work_queue/coordination.rs)。待实测争用、撤销和换任，核对 `applied`、`mode=automatic_cross_once` 和实际 `attempt`。尚缺限流后获授权的替代执行 |
| W27 · V18 | 协作、调度 | #504 [九轮争用样本](schedule-contention.zh-CN.md)使用合成领取记录，涵盖连续三次让位、共享池限流、未知容量和换任 | 待同时运行软件、采购和抢修，核对真实撤权、限流、最长普通等待、不同模型产出及人工干预 |
| W28 · V19 | 集成 | #502 [配对复算器](../tests/e2e/paired_evidence.py)按预登记清单保留失败和缺数，计算 A–D 的比较结果与停用条件 | [协议用例](../tests/e2e/test_paired_evidence.py)不计实测。依[配对方法](paired-evidence.zh-CN.md)补本版 A 六对，B 人工协调、C 独立核验、D 排期各至少三对，均含软件和非代码 |
| W29 · V20 | 集成、存储 | #441 修复[离线锁释放](../src/storage/assignments/tests.rs)。#447、#476、#486、#495、#519 的[迁移](../src/store/work/migration.rs)依次加入[重试 64](../tests/storage/dispatch_writer.rs)、[安排 65](../tests/storage/arrangement_writer.rs)、[采用 66](../tests/storage/evidence_writer.rs)、[必要输入 67](../tests/storage/required_input_writer.rs)和[成员比对许可 68](../tests/storage/joint_member_writer.rs) | #507 [升级与恢复演练](v25-writer-rehearsal.zh-CN.md)由 #519 补了[从 67 到 68 的检查](v25-writer-rehearsal.zh-CN.md#writer-68)。本版仍缺实机演练记录，须核对双进程拒写、分阶段停用及备份后效果 |
| W30 · V21 | 集成 | 本表按[交付与回退](plan-m86-m92.zh-CN.md#release)汇集历史结果、实现、开关与缺口 | 待同版同开关复核三阶段。另查 AGY 是否认可实际候选、讨论是否解决、必需 CI 是否通过 |

## 现行开关和退出路径

下表 `=on` 项均默认关闭。直接启动隔离守护进程时可分别设置，移除相应设置并重启可停用。[试用启动器](../scripts/trial/mpa-try.ready)（#460、#467、#516）清理继承环境，按[首次配置](isolated-trial.zh-CN.md)恢复选择。默认 `pi` 和全员 `dsh` 均关闭加速。只有全新安装显式选择 `dsh-fast` 才会在冷启动时同时传入 W08 的两个开关。切换或退出须先核对工作、停写、备份并保留原安装，再另建隔离环境。按 #473 的[配置要求](plan-m86-m92.zh-CN.md#trial-team)分开验收，另有[隔离安装回归](../tests/e2e/isolated_trial.py)。

`dsh-fast` 首配时核对 `team=dsh`、`fast_path=true`。`runtime_fast_path=null` 时运行设置未知。用 #517 的[只读采样](../tests/e2e/daily_observation.py)核对成员 `submission_mode`（`submit_once` 或 `confirm`）和回执状态。负责人 `review_path=requested` 只表示计划请求，须凭实际提交和审查回执区分 `single_review` 与 `standard`，另测完整交付耗时。第十三、十四版所含采样代码均早于 #517 合并版。

| 范围 | 当前行为与停用边界 |
|---|---|
| W02–W04 提醒 | 默认显示。`mpa --quiet-assignments` 只隐藏本窗口的[首页经理异常、交办未读数和验收提醒](secretary.zh-CN.md)。`F7` 查询、`F6` 核对仍可用，已读状态、派工和其他窗口不变。下次正常启动恢复。单独试用须核齐 V01–V03、停用实测和 V20 基础回退 |
| W05–W09 恢复与提交 | [个人交办恢复](../src/secretary/personal.rs)在相关服务可用时默认开启，`MPA_CHAT_RECOVERY=off` 只关闭这条恢复路径。工单重试与交付对账另核。[成员单次提交](snapshots.zh-CN.md#dsh-成员单次提交试验)需 `MPA_MEMBER_SUBMIT_ONCE=on`，限部分 DSH 快照成员。停用后沿用预览和确认，原回执可查。[单成员候选复核](snapshots.zh-CN.md#单成员候选复核试验)单独设置 `MPA_SINGLE_REVIEW=on`，限无独立复核或事先审查要求的单项目普通快照交办。停用后未完成的预订失效，保留回执和待核查运行 |
| W10–W13 共同安排 | [安排](shared-arrangements.zh-CN.md)与[经理决定](manager-arrangements.zh-CN.md)需 `MPA_SHARED_ARRANGEMENTS=on` 才能新建或修订。停用后按权限查原记录，已登记工作仍需逐项核对和处置 |
| W14–W18 发布、采用与等待 | [发布预览](project-knowledge.zh-CN.md)需 `MPA_PUBLICATION_PREVIEW=on`，采用另需 `MPA_VERSION_EVIDENCE=on`，设置[必要输入](project-knowledge.zh-CN.md#required-inputs)再加 `MPA_REQUIRED_INPUTS=on`。停用后既有限制仍生效，本机可查询和明确解除。[统一判环](work-overview.zh-CN.md)单独设置 `MPA_EFFECTIVE_WAITS=on`，停用不解除原等待 |
| W19–W22 联合核验 | 共同安排、发布预览和版本采用均开启后，另设 `MPA_JOINT_READINESS=on` 显示预检。再加 `MPA_JOINT_MATERIAL=on` 可在本机管理套接字对照材料。可单独停用对照，关闭预检也会停止对照。原联合要求继续保留 |
| W19 经理建议 | 共同安排加 `MPA_MANAGER_VERIFICATION=on` 可记录建议。仅在预览和对照都指定 `required_verifier` 时限定核验组，须重新取得预览和授权摘要。经理选择、任职、执行环境或步骤版本变化会使旧摘要失效。建议本身不授予读取、传递或执行权限。停用后不再推荐和采用建议，保留原回执和已签发工单 |
| W23–W27 提问与排期 | [原题答复](work-interactive.zh-CN.md)需 `MPA_QUESTION_RECEIPTS=on`，停用后未解问题交回负责人，保留已答回执。`MPA_SCHEDULE_REPLAY=on` 只采集内存记录。[同项目单次调序](workflows.md)单独设置 `MPA_MOVE_ONCE=on`。重启清空采样、作废未生效选择，已领取工作沿用原流程 |
| W26 跨项目单次调序 | [跨项目委托](manager-coordination.zh-CN.md#w26-跨项目优先领取一次)独立设置 `MPA_CROSS_PRIORITY=on`。本机可预览、确认和撤销。开关与原任命均不授予调序权。撤销会废止已绑定的建议和在途选择，重新授权不恢复旧选择。重启清空未用委托和选择，已领取工作继续。移除开关并重启可停用 |

**写入版本与回退。** [最低写入版本](../src/storage/database.rs)为 **68**。从 67 升级时，`joint_member_grants`、唯一索引和版本标记一并提交，新表应为空。原工单和采用不自动获权。本版尚无成员比对执行开关，关闭本机材料对照也不会撤销迁移。每个项目实例的每张工单最多保留一条未撤销许可，到期不自动释放名额。67 及更早程序不得写入升级后的库。

[多版本演练](../tests/e2e/writer_rehearsal.py)可用旧程序建库并隔离还原，[合成历史](../tests/e2e/assignment_upgrade.py)另查拒写。用新版备份旧库时按 `migration_counts_v68` 核对新表预期行数，恢复 68 库时核对实际行数和内容指纹。[离线断言](../tests/e2e/test_writer_rehearsal.py)和[恢复用例](../tests/storage/restore.rs)均须与实测分列。

按[停写与备份](storage-preflight.zh-CN.md)停止新领取和外发，分别核对已领取未发、已发未确认、已确认未展示的操作和资源占用。保全当前库，优先按功能停用。确需退旧版时只在独立目录[恢复匹配的旧备份](recovery.zh-CN.md)，逐项核对备份后的授权、必要输入、比对许可、撤权、交付和未知效果。未知不重发，核不清的项保持只读。

## 补录和放行条件

按 #449 调整后的[日常验收](plan-m86-m92.zh-CN.md#daily-check)和[对照判据](plan-m86-m92.zh-CN.md#measurement)逐项补证。

- 隔离合验先核 V01–V06、M87.1 软件与收支表实物、V20 基础回退。自愿试用另核 M87.2 前四项及连续性、安装和恢复说明。推荐默认再核 V07、全部六项、A 和 M87.3 真人独立体验。由未参与实现的志愿者自行取回、使用、提出修改并再次取回。
- M88–M91 各开关还须核对适用 V 项、依赖、停用和状态回退。联合交付须核齐 V08–V15、两类真实交付、同版日常六项、A/B/C 各至少三对、M90 状态回退及独立体验。协作与排期另核 V16–V18，自动调度默认启用前还需 D。收益未证实时维持建议模式。
- 每个 V 项附候选与包摘要、配置、样本、验收人、预期与实测、用时、回执索引和限制，分列协议、回环、真实进程、模型及人工证据。失败保留，原始材料留在获准隔离区。
