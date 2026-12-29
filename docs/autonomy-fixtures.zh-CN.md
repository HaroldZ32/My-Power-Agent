# M72–M78 联合验收夹具

在仓库根目录运行。Python 单测仅需本机回环端口。旧库生成另需 Pi 和对应版本的程序及插件。回环用例的工程、身份、编排器和登录源都放入临时目录，禁止传入个人状态库、真实密钥或在线模型地址。独立试用另按下文的 V28 流程操作。

## 单项复跑与首跑留证

[报告入口](../tests/e2e/autonomy_matrix.py)接受 V01–V28 中的一个编号。在 `--` 后传入该项原有命令。每次指定一个尚不存在的报告目录。以下示例中的 `OLD071` 和 `M71_BIN_DIR` 分别指向发行版和 M71 的程序目录。源码构建使用各自工作树的 `target/release`。

```bash
python3 -B -m unittest discover -s tests/e2e -p '*_test.py'
cargo test --locked --release --lib store::test_clock
out=$(mktemp -d)
python3 -B tests/e2e/autonomy_matrix.py --case V25 --kind baseline \
  --report "$out/release" --input "v0.7.1" --preconditions "writer 54" \
  --expected "7 roots, no runs, verified isolated restore" \
  --evidence tests/e2e/autonomy_legacy.py --uncovered "candidate upgrade" \
  -- python3 -B tests/e2e/autonomy_legacy.py --legacy-bin-dir "$OLD071"
python3 -B tests/e2e/autonomy_matrix.py --case V25 --kind baseline \
  --report "$out/m71" --input "M71" --preconditions "writer 55" \
  --expected "parked wait, no runs, verified isolated restore" \
  --evidence tests/e2e/autonomy_legacy.py --uncovered "candidate upgrade" \
  -- python3 -B tests/e2e/autonomy_legacy.py --legacy-bin-dir "$M71_BIN_DIR"
```

`--kind` 区分 `baseline`、`rust`、`offline`、`loopback`、`live`。说明字段仅填已脱敏描述或证据位置。报告保存基线、候选提交、工作树状态、责任分支、说明、测量值和退出码。先写 `started.json`，完成后另写 `Vxx.json`。仅有启动记录表示运行中或被打断。脚本失败或计数格式错误会返回非零并保留失败记录。单条命令成功时只记 `script_passed`，整项验收仍待核对。V28 需要未参与实现的人员独立试用真实模型。

每个场景可以在标准输出打印一行 `AUTONOMY ` 后接 JSON。以下字段都可省略，未知数值保留 `null`，实测零次写 `0`。禁止用终端显示行数推算业务结果。命令参数、原始输出和模型上下文不写入报告。

| 字段 | 取数依据 |
|---|---|
| `user_actions`、`approvals`、`denials` | 操作、批准与拒绝分列。排除准备环境的操作。批准一项拒绝补员的方案计为一项已经办理的决定 |
| `reviewed_joins`、`declined_needs`、`mandates` | 已核对加入、明确不补员和签发委托的明细。与已办决定重合，不得再次累加 |
| `model_requests`、`dispatches` | 宿主收到的 HTTP POST 总数与已核实的业务派发分别计数。一次 Manager 会话可先调用 whoami 再给出答复 |
| `roots`、`runs`、`notifications` | 已提交的根单、Run 及通知回执 |
| `intervals` | 同机单调时钟的 `[[start_ns,end_ns], ...]`，附实际尝试归属和事务记录供复核 |

## V09 首页和 V25 旧库

指定候选程序目录。保留每版程序对应的 `plugins/`。以下检查使用各自的临时目录，不能传入日常工程或个人数据库。

~~~bash
export MPA_E2E_BIN_DIR="$PWD/target/release"
python3 -B tests/e2e/manager_boundaries.py --case V05
python3 -B tests/e2e/coordination_chat.py --case V06
python3 -B tests/e2e/coordination_chat.py --case V26
python3 -B tests/e2e/meeting_entrypoints.py --case V13
python3 -B tests/e2e/meeting_entrypoints.py --case V15
python3 -B tests/e2e/autonomous_journey.py --case V09
for old in "$OLD071" "$M71_BIN_DIR"; do
  python3 -B tests/e2e/autonomous_journey.py --case V09 --legacy-bin-dir "$old"
  python3 -B tests/e2e/autonomous_upgrade.py --case V25 --legacy-bin-dir "$old"
  python3 -B tests/e2e/meeting_upgrade.py --case V25 --legacy-bin-dir "$old"
done
for result in submitted question plain parallel child; do
  python3 -B tests/e2e/legacy_order_result.py --case V25 --legacy-bin-dir "$M71_BIN_DIR" --result "$result"
done
~~~

- V05 的双项目样本从首页交办。先暂停领取，以便同时核对两张单的派发意图。检查双方经理和负责人的实际交接内容，本地操作和禁止发布适用于两项，保留原有函数仅约束对应项目。
- 同一 V05 入口还会创建独立的快照工程，从首页要求团队只在本地修改并验证。另一位成员实际运行测试，核对默认调用、只指定宿主、只指定模型及同时指定两者。确认只收到一份报告、原目录未改、没有推送或发布，再用纯讨论核对没有额外调度。末行汇总两个样本。
- V06 在有、无调度经理时都验证现有成员可直接调序，并核对共享成员的另一项目变更、原排期保留和跨项目限制。V26 在同一入口核对先审、拒绝和版本失效。完整的 108 项旧操作对照仍需执行 [PLAN 中的完整矩阵](plan-m72-m78.zh-CN.md#release)。
- V13 和 V15 分别检查团队自决和用户保留决定。三个入口都跑避免误开会的反例。两个脚本不带参数时各自执行全部场景。
- V09 可用 `--mode` 逐项复跑。`record` 要求先记下来，模型省略时序仍应暂缓。`investigate` 明确不能写文件，模型省略工作类型时也只能读取。
- V25 分别核对历史工单隔离、订阅补读和会议。会议用例按升级后的新增活动计数，旧程序建立会议的 Run 和模型请求单列。
- 旧工单跟进仅格式 55 具备。用 M71 在根单事务提交后、中断写回等待结果时生成现场。检查提交、显式提问、省略选项的提问、提问同时分配子单和纯内部等待。前四种只补本地回执，最后一种保持安静。此用例包含旧程序的派发、手动启动、审批和请求，升级后不得新增 Run 或模型请求。

## V28 独立首页试用

此项会调用真实模型。使用获准的独立环境、已正常登录的 Codex CLI、tmux 和候选程序，遵循[联调条件](plan-m72-m78.zh-CN.md#release)。不要把账号文件、终端转录或原始会话提交到 Git。

~~~bash
umask 077
out=$(mktemp -d)
python3 -B tests/e2e/live_home.py --case V28 --live --report "$out/trial"
~~~

观察端只负责建立两个临时工程、配置团队和记录事实。将随机工程名、初始功能、试用范围和首页 tmux 入口交给未参与实现的试用者。由试用者自行编写原话并操作，逐次记录用户操作、批准、拒绝与异常。不得在后台补单、选择工具或代替模型作答。

- 在交接、并行、暂停和返工时用 `record` 保存状态。整项工程的暂停看 `pauses`，单张工单的暂缓看 `orders[].hold`，待规划看 `orders[].planning`。工单为 `READY` 时仍可能处于暂缓状态。试用者正常退出后，用 `open` 重开同一首页。
- 每次提交后用 `inspect` 还原只读快照，对照原需求核验文件和测试。提交版本被替换前记录当版证据。核对完毕后用 `finish` 关闭临时环境。保存的检查结果含文件摘要，不含源码。
- 按提交版本核对事件和会话投递。业务尝试和模型请求分开计数。使用量累计值的增长能证明模型返回了回复，无法反推供应方收到的 HTTP 请求及网络重试总数。未观测的计数保留为空。记录试用者类型、宿主版本、失败和重跑结果。

## 复用故障点

- [HostTrace](../tests/e2e/autonomy_lab.py) 在配置好回环服务后用 `with HostTrace(manager) as trace` 挂接。使用 `trace.posts` 核对实发数，`trace.accepted` 统计已认证的回调。`drop_reply=1` 让第一个业务回调完成后断开回复。用 `trace.events()` 按单调时间核对顺序。多工具会话另按实际业务标识统计派发。
- `Gate.hold()` 在真实任务内发出 `entered` 信号并等待 `release.set()`。测试方应在 `finally` 释放，结束后取 `interval()`。超时使测试失败。不要让屏障替任务执行。
- `with abort_write(control, "receipts")` 在临时 SQLite 库的独立空闲连接上装入触发器，令目标写事务整体回滚，退出后卸载。另可指定 `UPDATE` 或 `DELETE`。用原请求重试并复查孤儿记录。
- [测试时钟](../src/store/test_clock.rs) 在同步 Rust 单测内用 `crate::store::test_clock::at(ms, || { ... })` 固定当前线程的存储时间，`advance(Duration::from_secs(72 * 3600))` 可精确推进。离开作用域自动还原。宿主、其他线程和异步定时器仍走真实时间。真实长任务需另行实测。

[旧库生成](../tests/e2e/autonomy_legacy.py)通过旧程序创建重复 READY、草稿、手工挂起、待放行、已取消、项目暂停、有限单目标授权、额度耗尽、已拒与未决决定。M71 额外保留旧工单等待。调用 `capture(lab, old, stack)` 获取停写现场、已校验备份和对照编号。保留临时目录及 `ExitStack` 到候选升级检查结束。回退使用原程序配合原备份，`verify_restore` 仅在隔离目录核对，禁止拿旧程序直接写升级库。候选迁移中断、重复升级、拒绝旧写入及副作用对账仍须分别记录。
