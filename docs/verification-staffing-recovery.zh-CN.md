# 逐席配队与续办验收记录

2026-12-30。范围见[配队方案第 7 节](plan-staffing-recovery.zh-CN.md#acceptance)。本轮覆盖本机秘书 v2、邮箱写入版本 60、活动控制和逐席审批。建队后处理未落单目标的[设计 D](design-staffing-goal-dependency.zh-CN.md)单独评审。

## 结构验证

宿主选项从 `ecdf3395` 合入，公共协议和迁移基线为 `develop@b2a06597`。续办、逐席草案与活动控制分别见 [#355](https://github.com/HaroldZ32/My-Power-Agent/pull/355)、[#356](https://github.com/HaroldZ32/My-Power-Agent/pull/356) 和 [#357](https://github.com/HaroldZ32/My-Power-Agent/pull/357)。

下表记录使用一次性身份、隔离数据库和结构化参数复核的行为。发现和签发测试在存储接口提交受控数据。真实账号、进程退出及实际任务启动仍待验收。

| 测试入口 | 核对结果 |
|---|---|
| [单项续办](../src/store/work/personal/tests/dispatch_v2/office/staffing.rs) | 出卡和结单一起提交。验证迟到回调、回滚、翻页链、无卡待对账、读写交错及多次澄清后保留 17 人约束 |
| [队列控制](../src/store/work/personal/tests/dispatch_v2/office/control.rs)和[占位](../src/store/work/personal/tests/item_queue/activity.rs) | 停止后恢复排到新请求后面。两种重启入口按同一决定恢复，完成时更新父消息，旧停止原因保留在尝试记录。无可靠退出证据时继续占位 |
| [逐席草案](../src/store/work/personal/tests/dispatch_v2/office/staffing/seats.rs) | 旧批量卡修改保留身份和操作。17 席分页绑定草案版本，中断后新请求只读旧草案且需重新核对。分段重放、分批发现、混合配置失效、三人逐个签发后一次任职及历史中断编辑恢复均有独立断言 |
| [平台执行](../src/store/work/personal/tests/dispatch_v2/office/platform.rs) | 双席缺项、单页与跨页、返回旧页、版本或席位不符、发现期间停止与重启、旧客户端缺格式确认、部分签发后重新核对。复用原卡已办步骤，无重复签发 |

## 实机验收单

1. 记录构建提交、终端与守护进程版本、操作系统和各宿主版本。按[预检](storage-preflight.zh-CN.md)及[备份还原](recovery.zh-CN.md)只在隔离副本演练升级。先停写，确认旧进程退出。使用一次性身份和获授权账号，保持原权限和自动执行设置。
2. 分别核对 AGY、Codex、Pi 及可用的 DSH 工具发现、身份认证和授权调用。配队续办只应看到当前业务所需工具。另测主动停止、停止超时、重启及进程标识变化。重启后无可靠退出证据时应保留待核实状态，不得按超时自动放行。
3. 按[独立试用记录单](independent-trial-m78.zh-CN.md)采集真实交互。自动化会话须由独立出题 Agent 根据当前可见事实现场生成原话和追问。先独立核对意图，再查看工具与结果。保留首次失败，登录材料和原话留在隔离环境。
4. 从两人原卡修改到三席。按[原现场](plan-staffing-recovery.zh-CN.md#incident)核对负责人 AGY Carbon High、成员 Codex GPT-6.3 Astra high 和成员 Pi GLM 5.3 Flash high。分别记录完整型号、独立推理档位和脱敏账号。缺配置时保留缺项或报告阻塞。核对单次批准、实际任职与三席隔离任务启动参数，逐一比对。
5. 加入并行追问、同工程两份草案、讨论或查状态、主动停止后继续、账号失效后重新核对等场景。检查其他草案、现有个人聊天、暂停项与既有调度不被改写。未落单目标不能凭历史草案新增工单。

| 记录项 | 实测 |
|---|---|
| 构建与宿主版本、身份认证、工具集合 | 待验 |
| 修改至首个正确问题或审批卡、出卡至确认退出、下一条消息等待时间 | 待验 |
| 失败或拒绝原因、审批数、实际变更与已办步骤来源 | 待验 |
| 三席审批快照、任职与实际启动逐项比对 | 待验 |
| 重启及恢复、停止竞争、权限撤回、回退演练 | 待验 |
