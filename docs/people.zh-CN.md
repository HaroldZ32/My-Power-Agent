# 人员目录与跨项目工作页

在本机运行 `mpa` 或 `mpa 0`，按 Tab 到「人员」。不必先打开工程。目录列出已登记的 Agent、秘书和在任总经理。姓名重复时用 `#编号` 区分。离任后仍能用原身份查工作记录。

| 目标 | 键盘操作 |
|---|---|
| 找人 | 按 `/` 输入姓名的一部分、数字或准确的 `#编号`，Enter 查询。按 P 选工程、F 选职位、B 选负载 |
| 查看个人页 | 选中人员按 Enter。用左右键或 1–5 在工作概况、工单列表、执行记录、任职和配置间切换 |
| 切换任职 | 按 4 选择一份任职，再按 Enter 限定到对应工程。P → 全部恢复跨工程视图。工程筛选同时作用于计数、工单、执行记录和配置 |
| 核对工作与执行记录 | 按 2 或 3。按 `/` 搜索、F 选状态、T 选最近一天、一周或三十天。按 Enter 打开所选工单。下一页位于列表末尾 |
| 修改一人的配置 | 按 5，明确选中对应工程的任职或服务角色，按 Enter 打开配置选择器。选择、预览和确认分开。已领取的 Run 保留原配置 |
| 查看[工程小组](groups.zh-CN.md) | 按 P 选择工程后按 G。任职和配置页也可选中工程任职后按 G，成员关系与联络人标记随该次任职展示 |
| 阅读或返回 | PgUp 与 PgDn 滚动详情，R 刷新，X 清除当前筛选，Esc 返回上一层。按 `?` 查看当前页帮助 |

**如何读计数。** 工作概况只按责任工单计数。多次执行同一张单只计一张。已转交给他人的工单在原负责人的列表中标为「历史参与」。未验收、未取消的工单优先显示。排队、等待、待审核、已验收和失败分开列出。已加入工程、暂时不能再次增员和有无运行中的宿主分别判定。

**如何读证据。** 执行记录按领取时的身份和工程实例关联，每次重试各有一条。宿主没有回报时显示「未核实」。未收到结束记录的执行不能当作已完成。提交证据的标记可以追到工单。工作页只展示可核实的摘要，不复制模型原始回复、工具参数、个人邮箱、私有记忆或登录凭据。历史汇报只列时间和编号。查看和筛选不会启动 Run 或调用模型。

**中止后的工单。** 项目中止后，仍能从人员页的工单或执行记录查看原工程的工单证据、依赖和执行历史。该视图只读，不能答复、审批或重试。删除工程或重建同名工程后，原链接失效。

**老记录与重用编号。** 新建工单、转交和变更负责人时记录原身份。对没有分派记录的旧子单，目录和个人页按最近一次工作 Run 核对工单、领取时的 `owner_identity` 和工程实例。执行中的单据还要匹配当前 Run。若最近一次领取无法核实，早期可核实的领取只证明历史参与。没有身份证据的记录保留在原工程中。查询不会按同名、同号回填旧工单。重建工程或重新使用编号后，过期链接需要回目录重新选择。

## 本机接口

使用 Unix 套接字上的 `POST /api/v1/secretary`。先检查 `status.capabilities` 中是否有 `people.workspace.v1`。HTTP 管理令牌和配对设备都不能调用这两个查询。未升级的服务可继续使用原有项目团队和 `run.history`。

```sh
mpa_project secretary '{"action":"people.list","q":"Alex","limit":20}'
mpa_project secretary '{"action":"people.workspace","agent_id":"17","identity":"目录返回的身份","section":"orders"}'
mpa_project secretary '{"action":"people.workspace","agent_id":"17","identity":"目录返回的身份","section":"runs","project":"app","instance":"工程实例编号"}'
```

`people.list` 返回 `items` 和可筛选的 `projects`。支持 `q`、`role` 和 `load`。负载值有 `idle`、`assigned`、`active`、`queued`、`waiting`、`review`、`failed`。个人页要求目录中的 `id` 和 `identity`。若指定工程，`project` 与 `instance` 必须成对提供。只传名称、伪造身份或引用旧工程实例都会失败。

`people.workspace` 返回 `person`、`counts`、`current`、`appointments`、`reports` 和当前页 `items`。可用 `section=summary|orders|runs|appointments|configuration`，在工单和执行记录中按 `state`、`q`、`from_ms`、`until_ms` 缩小范围。工单按最近一次已知更新时间筛选，执行记录按开始时间筛选。时间以 Unix 毫秒表示，两端均包含。每页默认 24 条，最多 50 条。翻页把上次返回的 `next_cursor` 放进相同请求的 `cursor`，更换对象或筛选条件时移除游标。

配置入口传递 `view=appointment`，并复制所选任职的 `project`、`instance`、`mode`、`role`、`agent_id`、`person_id`、`identity`、`appointment` 和 `version`。服务角色的 `agent_id` 是 `secretary` 或 `manager`，`person_id` 仍为人员编号。返回人员页时按稳定任职键恢复选择。任职、身份或修订变化后应刷新重选。

从人员页编辑前，向本机 `POST /api/v1/models` 发送 `{"action":"list"}`，检查 `capabilities` 中是否有 `models.appointment.v1`。旧服务可继续查看人员，按人修改前需升级。管理共享实例、职责默认值或其他席位，请从「配置」进入。

按人编辑时，将上面九个任职字段组成 `expected_appointment` 对象，随预览、确认、清除偏好及新建模型实例的请求发送。每次只选一个席位。服务在写入事务中复核人员身份、工程实例、任职与版本。总经理换届或任期到期也会使旧预览失效。若先保存了新模型实例，常驻任职的 `version` 随目录版本加一，再用新版本预览席位变更。重复确认时使用原请求编号和相同参数获取回执。
