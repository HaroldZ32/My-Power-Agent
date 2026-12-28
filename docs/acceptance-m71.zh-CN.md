# M71 联合验收记录

2026-12-28，Linux x86_64。按[实施计划](plan-m71.zh-CN.md#verification)验证默认首页秘书。交付顺序为[记录进展 #266](https://github.com/HaroldZ32/My-Power-Agent/pull/266)、[服务期限与纠偏 #267](https://github.com/HaroldZ32/My-Power-Agent/pull/267)、[任期授权 #268](https://github.com/HaroldZ32/My-Power-Agent/pull/268)、[原单核对 #269](https://github.com/HaroldZ32/My-Power-Agent/pull/269)、[按工单等待 #270](https://github.com/HaroldZ32/My-Power-Agent/pull/270)，最后在 `develop` 的 `0891d29` 上联调首页并默认启用恢复。

每个场景使用独立状态、一次性身份、测试登录和本机回环端点。以下咨询次数来自平台用量和回环请求计数。没有调用真实付费模型，也没有验证供应方实际收费。模型输出由测试脚本安排，不能据此推断模型自行选择工具的成功率。

## 首页演示

在关闭自动开工的工程里，用户只交办一次「让 Agent 能看到当前日期，以后好做计划任务」。[Pi 故障注入脚本](../tests/e2e/matter_recovery.py)先放入 1,000 条测试历史，再由真实客户端按返回的游标逐页调用 `chat_lookup`。每页 10 条，逐条检查没有重叠，最后一页无后续游标。第 100 页后使用 `chat_goal` 登记目标。

| 观察项 | 秘书直办 | 已获授权的 L2 总经理 |
|---|---:|---:|
| 有效页数 | 100 | 100 |
| 秘书宿主启动次数 | 2 | 2 |
| 本次实测秘书端 HTTP 请求数，含工具后续请求及上下文整理 | 104 | 104 |
| 用户项目审批次数 | 1 | 0 |
| 总经理咨询次数及平台计数 | 0 | 1 |
| 目标草稿数 | 1 | 1 |
| 工程开工、补发原单、要求用户回复「继续」次数 | 0 | 0 |

- **直办**　审批前重启，核对同一请求和审阅编号。用户批准后确认草稿已写入，最终汇报返回前强制结束临时守护进程。重启后本机显示原回执。再次提交同一批准只返回已有结果。
- **总经理**　回环端收到原委托后强制结束临时守护进程。重启后等原答复。测试向隔离库的原请求写入匹配的模拟迟到回执，故意省略通知，到期核对时自动推进一次。再次重启不重做。
- **缺回执对照**　不注入总经理回执，反复重启不改变核对期限。到期只显示待核对，咨询计数 1，补发 0，目标 0。单独测试秘书请求已送达但答复丢失，重启两次共 1 次供应端请求。现有宿主没有通用的远端历史回执查询接口。

## 分项证据

| 场景 | 存储层与可控时钟 | 实际客户端与回环供应端 |
|---|---|---|
| V1 长查询 | [进展测试](../src/store/work/personal/tests/secretary_progress.rs)逐页检查进展版本、停滞计数和接续的审批版本 | 上述两条 Pi 路径均通过，另测 25 次不同读取后直办 |
| V2 慢响应 | [服务时钟](../src/secretary/service/deadline.rs)推进 121 秒后连续 5 次间隔 99 秒续期，旧凭据失效后无法恢复 | AGY 1.6.4 延迟首个工具 121 秒，五份工程资料分别在第 123、199、275、351、427 秒核实。单个宿主持续进展 304 秒。另一轮核对首份资料后撤权，后续工具调用 0 次 |
| V3 循环 | [周期检测](../src/secretary/service/progress.rs)和进展测试覆盖同页、跨工具、变化的查询参数和错误、取得新事实后提交、跨重启的重建次数 | Pi 变参空查询，第一件事重建后完成，第二件事重建后停止。两件事各启动 2 次，共 20 次供应端请求。重启无新增请求 |
| V4 静默与停止 | 心跳不能续期，120 秒探测，300 秒无进展超时。探测持续无响应在两次各 3 秒后收尾，迟到结果不能推进已取消的事项 | [Pi 真实计时](../tests/e2e/matter_silence.py)分别验证完全静默和每 12 秒发送一段文本。两者均在约 120 秒提示慢响应，约 300 秒结束，重启后补发 0 次。AGY 在原生许可被取消或拒绝后返回空答复时保留决定且不重发。Pi 终止运行中的经理咨询，新增项目写入 0 次。停止工单等待后发布工单并重启，新增模型请求 0 次 |
| V5 业务等待 | 提前到达、宿主退出中、订阅中、重启、重复及丢失通知。工单期限优先于变化，处理截止时刻也不启动模型 | 等审批或回执期间、写入无关工单后均无额外模型调用。指定工单发布后新增 1 次请求，自动开工仍关闭 |
| V6 发送边界 | 发送前保留、已发送、已保存答复、已写入、重复或冲突回执分别验证。自动咨询在发送前校验及记账，未知结果保留用量 | 两条演示和缺回执对照均通过。迟到回执的注入只存在于测试脚本 |
| V7 权限 | 审批变更、同名工程重建、任期撤销、一次性读取和旧尝试均复核。[记忆隔离](../tests/memory.rs)验证身份隔离与拒绝在 MCP 参数指定他人身份，秘书业务查询也拒绝底层记忆视图 | [总经理交接](../tests/e2e/manager_handoff.py)验证授权内调配空闲人员、增员审批、显式执行人和撤任。四个客户端的秘书工具发现与认证调用均通过 |
| V8 费用 | 旧任期缺省、零次和用尽保持原义。按事项授权须核对明确选择，同一指令只自动咨询一次 | 一个已批准任期中，5 条独立指令产生 5 次咨询及 5 张草稿。秘书预算耗尽时只在本机显示新工单状态，新增请求 0 次 |
| V9 首页 | [首页状态](../src/bin/mpa/console/view/matter_progress.rs)验证秒数、重建和待核对。旧尝试的文本不能混进新答复 | 58×22 中英文终端重开等待、审批、恢复和本地回执。Ctrl+O 打开原决定，Esc 能停止当前等待，重复打开仍只有一份待批 |

[操作矩阵](../tests/e2e/action_matrix.py)逐项核对 22 组场景的审批前快照和原请求重放。按工具名与操作去重，覆盖 108 项操作。任命总经理时，已选择按事项咨询的原审批须带上原审阅编号和费用选择，缺少确认或使用过期编号均拒绝，重放已确认的决定不重复写入。

## 升级与回退

[0.7.1 升级演练](../tests/e2e/matter_upgrade.py)用旧程序建立真实的已用尽任期、已办草稿、已取消事项、待批方案和秘书预算。备份还原和原库升级将写入版本从 54 升为 55。连续两次启动后，审批编号、取消状态、咨询用量 1/1、秘书用量 4/6 均未变，旧记录未伪造进展，旧程序无法写入升级库。在 [0.5.0 对话升级](../tests/e2e/dialogue_journey.py)中，秘书在一次宿主执行中读取已核实的报告并提交方案，个人成员按次审批读取，工程变更单独审批。备份还原后，原进展索引、待答问题与对话预算一致。另用 [0.7.0](../tests/e2e/team_070_upgrade.py) 和 [0.6.0](../tests/e2e/team_060_upgrade.py) 检查已有备份、分页选择、历史和权限。关闭恢复再重启，未结工单等待停止，重新启用后也不复活。

升级与降级前先[停写检查](storage-preflight.zh-CN.md)，再按[操作说明](continuity.zh-CN.md#秘书如何接续对话与事务)核对所有在途操作。保留原版备份。

## 复验入口

从仓库根目录运行。依赖 Rust、Python 3、tmux 和相应的本机客户端。旧程序参数指向含程序和插件的独立版本目录。操作矩阵每次须指定新的报告目录。实测客户端为 Pi 1.10.0、AGY 1.6.4、Codex CLI 0.180.0、DSH 0.3.0-rc.5。

```bash
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
RUST_TEST_THREADS=4 cargo test --locked --release
cargo build --locked --release --bins
python3 -B tests/e2e/home_chat.py
python3 -B tests/e2e/action_matrix.py --full --jobs 4 --report target/m71-action-review
python3 -B tests/e2e/matter_recovery.py
python3 -B tests/e2e/matter_silence.py
python3 -B tests/e2e/native_acp.py agy
python3 -B tests/e2e/chat_receipts.py
python3 -B tests/e2e/manager_handoff.py
python3 -B tests/e2e/repeat_read_chat.py
python3 -B tests/e2e/personal_hosts.py agy --slow
python3 -B tests/e2e/personal_hosts.py agy --sustained
for host in pi codex dsh
do
    python3 -B tests/e2e/personal_hosts.py "$host"
done
python3 -B tests/e2e/matter_upgrade.py --legacy-bin-dir "$OLD071"
python3 -B tests/e2e/team_070_upgrade.py --legacy-bin-dir "$OLD070"
python3 -B tests/e2e/team_060_upgrade.py --legacy-bin-dir "$OLD060"
python3 -B tests/e2e/dialogue_journey.py --legacy-bin-dir "$OLD050"
```
