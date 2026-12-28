# V12 人员、组队和配置的双入口复验

2026-12-27，Linux x86_64，Pi 1.10.0，基于 `3c00363` 和本机停止接口 `fe48877`。[测试脚本](../tests/e2e/team_config_parity.py)按[动作目录](../src/store/work/personal/catalog.rs)的工具和动词计数。O24–O34 合计 34 项写入、1 项受限读取。O31 两个目录条目指向同一个 `runtime`，只计一次。[O48 补充脚本](../tests/e2e/staffing_delegation_parity.py)再验 3 项写入。两份脚本合计 38 个不同动作。

每组创建两个相互独立的临时工作区，分别用 0 号用户本机管理 API、默认首页和真实 Pi 传输办理。两份初始业务数据按同一配方创建。每一步开始和完成后都对照业务版本、对象、配置、受影响人及回执。对两边新建的人和小组，先分别核实本地身份和编号，再按夹具内唯一名称比对。运行时生成的编号、时间戳和配置指纹允许不同。

## 逐项核对

| 目录 | 工具和动作 | 对照内容 |
|---|---|---|
| O24 | `chat_staffing` 的 `hire`、`transfer`、`mixed`、`fill` | 新招 Orchid 和 Rose，调入 Seat9013，再调入 Seat9014 并新招 Moss，最后用 Seat9015 和新招的 Basil 补齐两人。手工分别建档、绑定个人聊天、批准入组。首页核对新增凭据数、身份、负责人、席位和聊天绑定。保留原有成员，未自动开工 |
| O25–26 | `chat_assignment` 的 `appoint`、`dismiss`、`leader` | 任命 Seat9013 只管理 atlas 至 2098-07-01 当日结束，建议级别，随后免职。核对任期、权限范围、任命版本，再把 atlas 负责人交给 Seat9012 |
| O27 | `chat_person` 的 `rename`、`leave` | Seat9012 改名 Rowan，只退出 side。身份保持，仍是 atlas 负责人 |
| O28 | `chat_person` 的 `resident_spawn`、`resident_hire`、`resident_switch`、`resident_stop`、`resident_restart`、`resident_fire`、`resident_kill` | 新建 Willow，用 Pi 担任 resbox 常驻负责人，更换子代理型号。停止保留任职，重启恢复进程，解聘保留凭据和记忆，最后在已解聘的临时人员上明确确认销毁。检查人员、成员和凭据均已移除 |
| O29 | `chat_lookup` 的 `groups` | 仅一次批准读取 Core。核对工程实例、调用编号、联络人 Seat9013、两名成员和 Audit 工单 |
| O30 | `chat_group` 的 `create`、`rename`、`move`、`members`、`assign`、`archive` | 新建 Review 后改名 Core，调动成员，指定新联络人，分配 Audit 并指定协作组，归档 Support。核对成员、联络人、主责和协作关系、小组版本及每张回执，工程看板保持原样 |
| O31–32 | `chat_assignment.runtime`、`chat_model_config.runtime_clean` | 只改 Seat9012 的思考强度至 high，保留型号、账号和其他席位。再用 `reset_inherit` 重置为宿主默认 |
| O33 | `chat_model_config` 的 `profile_create`、`profile_edit`、`profile_disable`、`profile_enable`、`profile_delete` | 新建 shared，升级型号，停用、启用、删除。核对目录版本、实例修订和引用数。改型号后已绑定的个人聊天仍使用第 1 版 |
| O34 | 同一工具的 `default_set`、`default_clear`、`chat_bind`、`chat_unbind`、`service_set` | 设定、清除 Pi 全局默认，绑定、解绑 Seat9012 的个人聊天，更换总经理服务型号。核对实际生效版本及下次会话生效边界 |
| O48 | `chat_assignment` 的 `staffing_delegate`、`staffing_delegate_stop`、`shortage_decline` | 授权总经理 Seat9013 只可调入候选 Seat9014，限测试岗、一人、两次调用，随后撤销。用实际缺员申请验证整单驳回、已补一人后仅驳回余下一人的申请 |

## O48 缺员申请回归

在 `cfd2764` 复现过首页无法驳回申请。看板显示 `open`，提交正确编号却得到 `no_open_staffing_shortage`。看板返回 `id`，首页错误地读取了 `need_id`，还二次过滤掉 `partial`。修复后使用工程内仍待处理的申请列表，保留工具对外参数 `need_id`。

- 授权和撤销都按本工程的委托编号核对历史、负责人、候选身份、模型版本、期限、额度与用量，确认未调用总经理或自动补人。
- 两端由 Pi 负责人各自提出两名测试人员的需求。第一组指定本地申请编号驳回，第二组预先补一人后驳回唯一的剩余申请。两组先试另一份临时工程的真实编号，确认不会误选。核对申请版本、成员和凭据、工单从 `LOCKED` 变为 `READY`，以及未触碰其他工程。重新启动调度后负责人收到 `declined`，只再调用一次即进入 `SUBMITTED`。
- 新申请和部分补齐的申请并存时，首页必须显示两个真实编号供人选择。撤销会话后两份申请都保留。此项是首页歧义验证，未另计为写入。

## 权限与重复提交

- 每项写入都先在管理端工程用相同原话验证关闭拟办后的工具声明。小组场景还关闭全部对话工具，覆盖受限读取。确认没有业务调用、待批或写入。随后才使用独立的手工参数完成对照。
- 首页每项写入分别拒绝一次、撤销会话一次，在第三份提案上提交旧会话的审核编号及错误修订。旧决定均被拒绝，原待办和业务数据保持，最终只批准当前版本一次。重复提交同一决定，核实原结果且无新增模型请求、无二次业务变化。
- 小组读取另验拒绝、撤权、过期修订与一次读取的重放。没有业务审批。真实 Pi 和常驻进程的模型请求全部使用临时回环账户。

### 本机停止接口

`POST /api/v1/orchestrator/agents/{id}/stop` 仅接受本机运行中的管理 Unix 套接字。提交 `confirm_id`，并从当前状态核实 `expected_identity`、`expected_project`、`expected_instance`、`expected_host_session_id`、`expected_pid` 和 `expected_status`。进程号取自状态页的 `captain_pid`，工程实例取自本机工程看板。停止范围含常驻进程、子代理和执行任务，保留任职、凭据与历史。成功仅返回 `ok`、`agent`、`project`、`status`。

无效令牌和持有管理令牌的 HTTP 请求均不能停止进程。逐一替换以上七个字段后确认目标仍运行。成功停止后重复提交、重启后重放旧请求均被拒绝。

并发恢复回归用 `cargo test --locked --release --lib reviewed_stop` 复测。看门狗恢复期间拒绝停止。读取看板前记录宿主对象，读取后在同一把注册表写锁内核对宿主、子宿主、工程、会话和进程号，再移除目标。测试在读取看板期间更换会话或让新宿主复用原进程号和会话编号，确认停机请求返回冲突、未撤销凭据、未写入停机状态。另验恢复已开始、子宿主已更换和旧进程清理期间新宿主不受影响。

## 结果与限制

开发中先后修正了夹具对人员角色的筛选和停用后的实例修订。首批完整的组队和配置对照通过 15/16。服务配置的手工回执顶层 `version` 是提交前的条件，实际生效值在 `effects[].policy_version`。两边读取服务状态都得到版本 2。改为比对生效值后 16/16 通过。任命与人员 5/5、小组 7/7、常驻 7/7 分组通过。

首次合跑通过 35/35。加入缺工具声明核查后重跑通过 33/35，解聘时两条自动整理的记忆返回顺序不同，最后的销毁未运行。两侧三条记忆的内容和数量均相同，现按内容排序后逐项比较，保留重复条目并单独检查原始历史。最终并行复测通过 35/35。

O48 授权、停止、指定编号驳回、部分补齐后驳回 4/4 双轨通过，多申请澄清 1/1 通过。首次观察部分补齐时，夹具误把候选人的角色固定为未入组。修正后明确核对只有 Seat9014 从 `agent` 变为 `member`。

本项使用脚本安排模型动作，缺工具时的文字也由回环服务给出。未评估实模自主选择或陌生用户独立完成率。各动词选取具体业务路径，未穷举选项组合，例如 O32 只测重置继承，O34 只改总经理服务。手工对照使用本机管理 API，未逐项操作兼容界面的表单。

复测需要 Linux、Pi、tmux、Git、Python 3 和 Rust。脚本使用至多三组并行，单组内保持操作顺序。此次独立构建使用 release 配置、优化级别 0。

```bash
cargo build --locked --release --bins
export MPA_E2E_BIN_DIR="$PWD/target/release"
export AGENT_CHANNEL_BIN="$MPA_E2E_BIN_DIR/agent-channel"
python3 -B tests/e2e/team_config_parity.py
python3 -B tests/e2e/staffing_delegation_parity.py
```
