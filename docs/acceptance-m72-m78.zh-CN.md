# M72–M78 联合验收记录

## 判定范围

依据[实施计划](plan-m72-m78.zh-CN.md#verification)和[用户旅程](roadmap-m72-m78.zh-CN.md#journey)。基线为 `9eea83d6adfa1e5710e3ef0aaa9cf7c97a3742a2`（M71，写入格式 55），另用发行版 `v0.7.1`（格式 54）建立旧库。真实旧程序各自生成数据和回退副本。新用户只在一次性 HOME、状态库、工作区和身份中活动。

**当前为分支实测记录。完整候选仍待验，不能据此切换发布默认值。** 每项下列出实测对象和缺口。保存旧版及失败输入，重复测试使用新报告目录。含 K 的候选即使没有 Rust 改动，提交变化后也重跑首个联合场景。

| 需求 | 范围 | 责任 |
|---|---|---|
| R1 | V01–03，原操作、同一事项、授权撤销 | A、B、D |
| R2 | V04–06，秘书、经理、负责人和真实人事差异 | D、E |
| R3 | V07–08、14、20、25–27，去除业务额度，保留读写边界 | E、F、G、H、I、J、K |
| R4 | V09–12，派发、真实执行、等待与恢复 | G、K |
| R5 | V13–15，无需用户参加的内部会议 | H |
| R6 | V16–19，提交事件与私有通知 | I |
| R7 | V20–22，真实长任务、健康探测和故障核对 | J |
| R8 | V06、10、23–24，终端状态与审批归属 | C、E、G、K |
| R9 | V25–28，兼容、独立操作与联合验收 | A、B、K |

### 版本与分支合入点

| 分支 | 已验证版本 | 合入 develop |
|---|---|---|
| B · 夹具 | [#273](https://github.com/HaroldZ32/My-Power-Agent/pull/273) | `2b4d5d8c` |
| C · 退出和语言 | [#274](https://github.com/HaroldZ32/My-Power-Agent/pull/274) | `dcabcafb` |
| A · 事务协议 | [#272](https://github.com/HaroldZ32/My-Power-Agent/pull/272) | `2c624fb1` |
| D · 可靠交办 | [#275](https://github.com/HaroldZ32/My-Power-Agent/pull/275) · `eff16eb0` | `2d79ee8f` |
| F · 私信和对话 | [#276](https://github.com/HaroldZ32/My-Power-Agent/pull/276) · `15bfd355`，合入 D 后 `e9df94c1` 远端通过 | 待验 |
| G · 按项派发 | [#277](https://github.com/HaroldZ32/My-Power-Agent/pull/277) · `b99b17b1`，合入 F 后 `9b9abe9a` 远端通过 | 待验 |
| E · 经理调度 | `bc7c90d9`，需在 D、G 上复测 | 待验 |
| H · 团队会议 | `0ec58988`，V13、V15 已重跑 | 待验 |
| I · 结果通知 | `3d8e5e67`，需与 G、J 联调 | 待验 |
| J · 工作进展 | `747fc596`，14 个目标回归通过 | 待验 |
| K · 联合候选 | `f50ca1cc`，含 E–J 上述快照 | 待验 |

### 证据读法

下列脚本路径相对 [tests/e2e](../tests/e2e)。除单独列出的参数外，每项按 `python3 -B tests/e2e/脚本.py --case V编号` 运行。可按[夹具说明](autonomy-fixtures.zh-CN.md)生成含 SHA、原始计数和区间的报告。独立目录保留终端逐帧检查。敏感会话、身份凭据和完整状态库不进入 Git。

数字顺序固定为 **用户操作 / 模型请求 / 调度 / 批准 / 根单 / Run / 通知**。破折号表示未采集或不适用。批准只计实际同意的操作，明确拒绝另记。真实 CLI 接入回环时，模型请求计发往回环端点的实际请求，包含必要的工具结果轮次。调度按脚本的观察点区分经理实发、根单派发和常驻领取。审批页翻页和等待不算新派发。产物由快照、提交、验证记录和工作区原文件交叉核对。

## 分项证据

| 项目 | 输入与前置条件 | 预期 | 首轮实测与未覆盖范围 | 证据 |
|---|---|---|---|---|
| V01 · D/I | 秘书转交 spawn，丢回执、换宿主、重放、迟批。另测续答修改范围 | 同一原号，仅一次转交，范围不变 | M71 为 3/7/2/2/2/0/—。I 普通路径 1/3/1/0/1/0/—，登记对照 1/6/1/0/1/0/—。登记保留续答，普通路径在落单后结束。待验 K | [manager_handoff.py](../tests/e2e/manager_handoff.py)，加 `--baseline` 或 `--registration` |
| V02 · D/I | 同名成果、实现并测试、再做一版与返工 | 独立项分开，返工沿用原号 | I 的 3 条指令及各一次重放，合计 5/27/4/0/4/5/5。返工时其他 3 项的版本及执行不变。待验 K | [manager_handoff.py](../tests/e2e/manager_handoff.py) 的 [dispatch_replay.py](../tests/e2e/dispatch_replay.py) 与 [重放用例](../src/store/work/personal/tests/secretary_progress/dispatch_replay.rs) |
| V03 · A/D | 两个已授权设备和本机相同请求号，交换撤任、提交和重建顺序 | 独立请求分开，撤权和新实例隔离 | D 3/0/0/0/3/0/—。手机三路首次提交只写一笔，六路重放只取原结果。另有事务顺序测试。待验 K | [manager_handoff.py](../tests/e2e/manager_handoff.py) |
| V04 · E | 首页、经理直聊、直达、无经理、旧 L0/L1、离线恢复及无技术细节 | 单调度者，缺少细节可交给负责人勘察 | E 16/26/4/0/10/—/—，4 为经理实发。未授权的经理未接单。待验联合领取 | [manager_routing.py](../tests/e2e/manager_routing.py) 与 [调度测试](../tests/work_queue/dispatch.rs) |
| V05 · E | 中英文引述、讨论、否定、简称歧义与只读 | 仅必要澄清，边界不得放大 | 英文讨论曾误转交，修复后 E 15/40/6/0/7/—/—，只读项无写入路径。待验 K | [manager_routing.py](../tests/e2e/manager_routing.py) |
| V06 · E/K | 指定、改派现有人员，增减任职后拒绝和重放 | 只核对真实岗位变化，拒绝后无新任职 | E 10/21/5/0/0/—/—，另有 4 次拒绝。待验 K 双语归属和长名单 | [manager_routing.py](../tests/e2e/manager_routing.py)、[models_staffing_chat.py](../tests/e2e/models_staffing_chat.py) |
| V07 · E/F | M71 任期用尽，原任期继续 65 项。独立对话及工作台越过原阈值 | 不续费、不降级，重复不执行 | E 65/260/65/0/65/—/—。F 成员 10/26/0/0/0/0/—，25 次工具、9 次决定。工作台 35/26/0/0/0/0/—，共 22 轮。待验 K | [manager_routing.py](../tests/e2e/manager_routing.py)、[chat_budget.py](../tests/e2e/chat_budget.py)、[secretary_dialogue.py](../tests/e2e/secretary_dialogue.py) |
| V08 · E/F/G/K | 无报价模型、补员、私信、代问、跨工程、助手和常驻子会话 | 越过旧次数，越界仍拒绝，资源释放自动领取 | F 私信 18/24/0/0/0/0/—，选型 5/0/0/1/0/0/—。E 三份推荐两拒一加入。待验 K 同一版本所有入口 | [retired_surfaces.py](../tests/e2e/retired_surfaces.py)、[direct_tool_profiles.py](../tests/e2e/direct_tool_profiles.py)、[staffing_recommendations.py](../tests/e2e/staffing_recommendations.py)、[助手](../tests/work_queue/continuation.rs) |
| V09 · G/K | 新库及旧库的 Git、快照、常驻，从首页交办 | 实际领取、证据、独立验证、唯一报告，原件不变 | G 模块入口 Git 1/13/1/0/1/5/—，快照 1/12/1/0/1/5/—，常驻 1/3/1/0/1/1/—。首轮快照建场顺序触发空闲保护，改为启用后再任命。待验默认首页联合流程 | [order_dispatch.py](../tests/e2e/order_dispatch.py)、[autonomous_journey.py](../tests/e2e/autonomous_journey.py) |
| V10 · G/K | 暂缓、草稿、暂停、取消、缺角色、宿主离线、依赖与验证冲突 | 看板和卡片给出同一原因，恢复只解除对应阻塞 | G 9/4/4/0/4/2/—，已取消任务不能再提交，单项暂缓保留。E 独立版收到「先排队别做」且模型省略时序时，误判为整项撤回，经理收件和工单均为 0。待验修复及联合展示 | [order_dispatch.py](../tests/e2e/order_dispatch.py)、[调度测试](../tests/work_queue/dispatch.rs) |
| V11 · G | 两个工程、同工程两人、交换顺序、等待用户及冲突写入 | 区间有重叠，同身份峰值 1，冲突结束后继续 | G 8/40/8/0/8/20/—。一组 A、B 相对起点分别为 0–2130、2–923 ms。交换顺序后为 0–2141、3–934 ms。待验 K | [order_dispatch.py](../tests/e2e/order_dispatch.py) 及 [身份、路径反例](../tests/work_queue/dispatch.rs) |
| V12 · G/K | 1,025 条已结历史，七个子单，失败、重试和返工 | 经历 12 次执行和 60 分钟后继续，核实所有子单才可提交 | K 短测 1/42/1/0/1/19/—。实测 20.980 秒，不能证明长时通过。待验真实一小时和可控时钟 | [long_order.py](../tests/e2e/long_order.py)、[时钟测试](../src/store/work/personal.rs) |
| V13 · H | 有、无经理各一次技术会。成员提议，负责人主持 | 不代替用户决定，结论入档、相关工作恢复 | H 两组共 2/44/2/0/2/22/—，无强制邀请。`0ec58988` 按新发送协议复测一致，待验 K | [team_meetings.py](../tests/e2e/team_meetings.py) |
| V14 · H | 八人跨轮发言，注入失联、重复与重启 | 超过 3 轮和 128 次操作、单次超过 120 秒、单轮超过 1,800 秒仍可收尾 | H 短测 2/278/1/0/1/139/—，8 轮 137 次会议操作。长测首轮 1,945.212 秒、最长发言 135.706 秒，环境中断未归档。待验长测完整重跑 | [team_meetings.py](../tests/e2e/team_meetings.py) 不加 `--short` |
| V15 · H | 技术、资源争用、真实方向冲突同时存在 | 仅方向冲突生成一次请示，其他工作继续 | H 6/38/5/0/5/18/—，仅一份用户问题。补测负责人复核期间用户保留决定的变更。待验 K | [team_meetings.py](../tests/e2e/team_meetings.py) |
| V16 · I | 首页交办后退出，推动内部工作并将控制时钟前移 72 小时 | 原会话无挂起宿主和追问，重开可发新指令 | I 3/6/1/1/1/1/1。独立分支仍有一次原策略审批。待验 E/K 接入后零普通审批 | [order_results.py](../tests/e2e/order_results.py)、[matter_silence.py](../tests/e2e/matter_silence.py) |
| V17 · I | 提交、投递、可见和确认阶段分别中断，两次重启 | 单版本只见一份结果，失败时读本地回执 | I 2/4/1/1/1/1/1。首轮报告丢失时由提交事实补取。待验组合中断与静默 | [order_results.py](../tests/e2e/order_results.py)、[matter_recovery.py](../tests/e2e/matter_recovery.py) |
| V18 · I | 先提交再验收、返工重交、换负责人、乱序与取消 | 不重复要求验收，过期事件不复活 | 换负责人曾出现重复投递。修复后 I 5/7/1/1/1/2/2，版本各一份。待验 K | [order_results.py](../tests/e2e/order_results.py) |
| V19 · I | 失败分类、同根两个首版问题、撤权、主动查询 | 需决策的事项分别去重，私有信息隔离 | I 4/6/1/1/1/1/1 为单问题回环。多问题和撤权走 Rust 反例，待验 K | [order_results.py](../tests/e2e/order_results.py)、[秘书测试](../src/store/work/personal/tests/secretary_progress.rs) |
| V20 · J | 单个真实 Run 持续超过一小时，阶段进展、静默和凭据更新 | 无并发替身，旧尝试不能提交 | M71 在 3,600.144 秒失败。J 初测 1/29/1/0/1/1/—，3,661.096 秒、25 次进展、一次提交。J `747fc596` 真实静默 376.359 秒，取消耗时 0.641 秒，助手 377.839 秒内三次只读核验。待验最新组合 | [work_liveness.py](../tests/e2e/work_liveness.py)，分别加 `--legacy`、`--native`、`--assistant` |
| V21 · J | 重复资料、仅心跳、宿主退出、限流、待依赖后恢复 | 有界探测，正常等待不反复重试 | J `747fc596` 8/40/7/0/7/7/—。重复与心跳分别在 300.701 和 300.709 秒判定停滞，退避 2.01、4.01、8.01 秒。依赖未验收时零执行、验收后一次。待验 K | [work_liveness.py](../tests/e2e/work_liveness.py) |
| V22 · A/I/J | 发送前、已发未知、事务写入失败、已提交未通知 | 未知不重发，无孤儿记录，缺失通知可补 | J 已发未知路径 1/2/1/0/1/1/—，重启两次零重发。待验组合补通知 | [work_liveness.py](../tests/e2e/work_liveness.py)、[事务协议](../src/storage/database/dispatch.rs) |
| V23 · C | 中英文 32×12、100×28 下精确退出、菜单、前缀、粘贴、Ctrl+C、Q | 终端恢复，不调用模型或取消后台 | C 共 12 次正常退出、59 帧。退出触发请求 0、取消 0，另有一条后台 Pi 对照请求和一条回复。待验 K | [home_exit_language.py](../tests/e2e/home_exit_language.py) 加 `--report` 新目录 |
| V24 · C | 三种退出、无参数重开、显式参数、环境、只读、损坏及隔离目录 | 参数、环境、偏好、系统语言依次生效 | C 共 17 次正常退出、64 帧，两会话隔离、脚本不改偏好。待验 K | [home_exit_language.py](../tests/e2e/home_exit_language.py) 加 `--report` 新目录 |
| V25 · A/B/K | 两个实际旧版本生成备份，含暂停、疑似重复、用尽、未决与通知 | 预检与迁移一致，旧写入器拒写，回退不重放 | 各自建立 7 张旧根单。早期 K 两次预检前后分类吻合。待验最终联合升级、故障回滚和新委托 | [autonomous_upgrade.py](../tests/e2e/autonomous_upgrade.py)、[matter_upgrade.py](../tests/e2e/matter_upgrade.py)，各传两次 `--legacy-bin-dir` 指定不同版本 |
| V26 · G/K | 旧端写新服务、新端连旧服务，逐操作重放、拒绝及过期 | 全部原动作都有断言，歧义写入为 0 | M71 实抓 22 组共 108 项。K 的 13 项旧参数请求 13/0/0/0/0/0/0，全部拒绝。待验完整操作映射 | [对照表](../tests/e2e/m71_operations.json)、[矩阵](../tests/e2e/action_matrix.py)、[快照核验](../src/store/work/personal/tests/action_matrix.rs) |
| V27 · K | 四宿主发现工具并认证，随后撤权、切换身份、跨工程、重启和发布反例 | 旧身份和作者不能越权，私有记忆隔离 | I 四宿主回环 116/173/3/4/9/5/1。等待联合版完整 release 日志与真实宿主交叉核对 | [v27_harnesses.py](../tests/e2e/v27_harnesses.py) |
| V28 · K | 未参与实现的独立操作者从首页对两个新命名工程自由交办 | 并行、讨论、暂停、返工、退出重开，复验产物和报告 | Codex CLI 0.180.0 预检发现秘书退出后用量记录随临时目录清理。改由测试端在回合内计数，翻译请求 1 次得到 1 次用量增长。待验独立首页试用，预检不计入 | [live_home.py](../tests/e2e/live_home.py) 的 `--live --report` 新目录 |

## 旧入口与保留边界

| 责任 | 退出的活动行为 | 保留的约束、达到边界后的处理和证据 |
|---|---|---|
| E | 经理任期扣次、按事项次数、跨项目配额、推荐调用和补员名额 | 任期、项目实例和成员真实任职仍须匹配。失联后复核原身份，撤权后不转交。V03–08 检查原任期和原接收人 |
| E/F | 模型价格筛选、仅因无报价拒选、单价与币种设置 | 按已安装宿主、登录来源、模型版本与可用性核实。候选分页，修复配置后重新预览。V08 无报价选型及过期版本拒绝 |
| F | 对话次数、收费开关、固定问答轮数、私信与代问扣次 | 收信、代问、外发分别授权，撤回后不能重放。只读目录仍须限定范围，遇到真正重复无进展时停止。V07–08 的个人、私信、工作台和负例 |
| G | 单目标执行许可、次数和时长、历史累计拒单、助手计数与常驻子会话队列上限 | 独立工作区、相互冲突的路径和同一身份必须排队。释放后唤醒，历史按版本分页，变更时从首页重读。V09–12 跨项目屏障、长历史、助手与验证人约束 |
| H | 会议按轮、次数和时长中止及技术会二次执行许可 | 冻结参会身份、就绪、议题新材料和显式停止。未齐不汇总，故障后沿用已签署记录。V13–15 的重入、撤任和新议题 |
| I | 普通工单定时跟进、任意变化触发秘书回答 | 提交、最终失败与真正要问用户的问题按受众、对象和版本投递。主动查询与订阅分开处理。V16–19 检查重放与离线补读 |
| J | 单次工作硬停、排队过期和单纯按重建次数判失败 | 连接、健康探测及清场受资源约束。进展续行，未知回执先核对，依赖和限流解除后再尝试。V20–22 的长任务、等待、重复和中断 |
| K | 旧客户端费用型写入、把排队请求默认为新交办 | 先核对能力版本。缺少能力时提示升级，匹配的历史请求只读回执。内存模型的输入窗口、分批和传输大小只保护请求本身。未知批次须先核对原请求，V25–27 及 [批次重试](../tests/memory/budgets.rs) 验证无隐式重发 |

## 回退与隐私

按[预检与恢复说明](storage-preflight.zh-CN.md)停写。备份当前库和原工作区，列出升级后已提交、未确认及已发送的操作，逐项核对原执行方。在隔离目录用原程序和原备份复核写入版本、项目实例及接收权限，确认产物与撤权记录后再决定切换。旧程序不得直接改写新库。诊断输出只留聚合指标、合成数据、版本和验证结论。
