# 工程小组

同一个工程可以按职责分成多个小组。一个人可以同时参与几组。联络人必须是当下的组员，任命联络人不会授予工程负责人的派单或验收权限。一个人跨组时，原有的执行并发限制仍然生效。

## 在终端查看与维护

运行 `mpa` 或 `mpa 0`，按 Tab 进入[工作看板](work-overview.zh-CN.md)。打开工程或团队后按 G 查看小组。工单详情中的 G 会定位该单的主责组。在[人员目录](people.zh-CN.md)也可以先按 P 选定工程，再按 G。正常和暂停的工程都能维护小组。工程中止后，小组记录只读。

| 目的 | 键盘操作 |
|---|---|
| 查找小组 | 在小组列表按 `/`，输入组名、组号、组员姓名或 `#人员编号`。F 在在用、归档和全部之间切换，X 清除筛选。工程名和组号可区分同名小组 |
| 查看范围 | 选一组按 Enter。概况列出联络人、成员数、主责工单数、阻塞数与需要用户决定的工单数。成员、主责工单、协作和历史分开列出 |
| 新建 | 按 N 输入名称，Enter 进入成员选择。空格勾选或移除。按 C 指定联络人时会同时勾选该成员，再按 C 清除联络人。允许先建空组 |
| 修改 | 在用小组内按 E 改名，按 M 增减组员或换联络人。选中组员按 T 移到尚未加入的在用小组。希望同时参加两组时，到目标组按 M 添加 |
| 分配工单 | 在主责组或「未分组」选中尚未验收、未取消的主责工单，按 G。协作和历史行不能分配。用空格勾选协作组，将光标移到主责组按 Enter。选择「未分组」可解除主责归属 |
| 归档 | 在用小组内按 X 核对归档。归档结束当前组员关系，清空联络人。已有工单保留原归属，未验收且未取消的主责工单可以单独转出。再次分配时只能选在用小组或「未分组」，已归档的协作组会从新分配中移除 |
| 核对与提交 | Enter 打开核对页。上下键逐项查看影响的成员与未完成工单。Y 确认保存，Esc 取消。人员、版本或工单变化时，按 Esc 退出核对，按 R 刷新后重选 |
| 跨页定位 | 选中成员或工单按 Enter，查看对应工程的个人页或工单。跨组依赖可从工单详情继续打开。正常或暂停的工程支持[对象追问](work-overview.zh-CN.md#向秘书追问)时，在组内按 A 询问当前小组。要问成员或工单，先按 Enter 打开对应页面再按 A。Esc 逐级返回，D 从组内回小组列表 |

每张工单只能有一个主责组。按组汇总时，每张工单仅计入主责组或「未分组」，协作单独列出。阻塞与待决定的判定来自[工作看板](work-overview.zh-CN.md)。一张工单同时等待多项条件时只算一次阻塞。仅因自动派单关闭、执行器关闭或负责人忙而排队的工单也算阻塞，但不会仅因此进入看板的「需关注」筛选。等待子单完成的根目标不会额外计作待用户决定。

分配「未分组」的工单时，若能核实责任人身份且此人只参加一个在用小组，分配页会先选中该组。保存仍须核对。调组、离任、改名或重新任职均不会自动转移存量工单。重新加入工程需要重新选组。组内可查原成员关系和历史主责归属。完整的历史协作组号见 `groups.detail` 返回的 `order_history[].collaborators`。旧工单没有可靠的创建时间时，历史起点显示未知。

## 本机接口

仅本机管理员可通过 Unix 套接字上的 `POST /api/v1/secretary` 调用。HTTP 管理令牌和已配对设备都不能调用。查阅小组、预览和保存不会启动宿主、发送消息或调用模型。先从 `status` 返回的 `capabilities` 检查 `work.groups.v1`。

```sh
mpa_project secretary '{"action":"status"}'
mpa_project secretary '{"action":"groups.list","project":"app","instance":"从工作看板取得的实例编号"}'
mpa_project secretary '{"action":"groups.detail","project":"app","instance":"实例编号","group_id":"ungrouped"}'
```

所有 `groups.*` 请求都需要 `project` 和 `instance`。服务会核对实例。删除工程再用同名重建后，旧链接和回执均不能使用。列表返回当前 `version`、各组 `groups`、未分组 `ungrouped` 和在任名册 `roster`。附带 `order_id` 时，`owner_group_id` 指明当前主责组。详情包含 `group`、`members`、`orders`、`collaborating`、`membership_history` 和 `order_history`。

修改时从名册逐项复制 `agent_id`、`identity`、`appointment` 组成任职引用。下表中的组号均使用列表返回的完整 `group_id`。

| `plan.kind` | 同一 `plan` 内的字段 |
|---|---|
| `create` | `name`、任职引用数组 `members`、可选的联络人编号 `contact` |
| `members` | `group_id`、修改后的完整 `members`、`contact`。省略联络人时清除 |
| `move` | 原组号 `from`、目标组号 `group_id`、单个任职引用 `member` |
| `rename` | `group_id` 和 `name`。保存后组号不变 |
| `archive` | `group_id` |
| `assign` | `order_id`、主责组号 `group_id` 和修改后的完整协作组号数组 `collaborators`。主责可用 `ungrouped`。省略 `collaborators` 会清空协作组 |

先用 `groups.preview` 提交工程范围、列表版本 `version` 和 `plan`。核对响应中的 `groups`、`affected` 和 `unfinished`。确认后保持原请求内容，将 `action` 改成 `groups.apply` 并附上返回的 `review_id` 和本次操作唯一的 `request_id`。中断后用相同实例和请求号查询 `groups.receipt`，或完整重放同一条确认请求。重复确认只返回原回执。复用请求号提交不同内容、伪造预览或提交旧版本会被拒绝。

小组、成员历史、分配记录和回执随邮箱数据库一起备份。升级到写入版本 38 时，小组表和约束在同一事务中建立。升级前请保留已核验的备份。

## 本机复查

先构建发布模式二进制。下列脚本在临时目录创建两个工程，使用一次性身份，关闭宿主。它们会验证本机套接字权限、并发确认、跨页返回和重启恢复。完整界面检查使用 tmux。没有 tmux 时可单独运行 `python3 -B tests/e2e/work_groups.py --api-only`。最后一个脚本创建 128 个同名小组和 80 张协作工单，转移其中 40 张的主责，核对去重计数并记录 16 次列表请求的耗时。

```sh
cargo build --locked --release --bins
python3 -B tests/e2e/people_workspace.py
python3 -B tests/e2e/work_groups.py
python3 -B tests/e2e/group_scale.py
```

要复跑[联合验收 H3](plan-m36-m42.zh-CN.md#joint)，请在 `PATH` 中准备好 tmux、Node.js 和能加载本地 SDK 的 Pi。脚本使用临时 HOME、一次性凭据和回环模型，让 Pi 提交一张工单。随后从看板沿跨组依赖查到责任人和执行证据，在人员目录区分同名者并切换工程，向秘书追问阻塞后返回原稿。浏览期间模型调用数应保持不变。

```sh
python3 -B tests/e2e/workspace_journey.py
```
