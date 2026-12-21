# 跨设备接续项目对话

同一守护进程提供 Unix 套接字和 HTTP。终端、网页与手机都按项目实例补读原话、待确认项和办理回执。项目删除后，即使再次使用同名项目，也需要重新配对。

## 终端操作

交互终端中运行 `mpa` 或 `mpa 0`。仅有一个项目时直接打开它，有多个项目时先显示全部共享对话。每条消息标明所属项目。直接输入文字，按 Ctrl+N 换行，上下键找回当前项目实例的输入。整段粘贴保留换行，不会自动提交。按 Esc 浏览，按 I 或 Esc 回到原草稿。草稿与输入历史只在当前终端会话内保留，同名项目重建后不会继承原草稿。选择具体项目后才能直接操作该项目的团队、设备与工单。

| 操作 | 方法 |
|---|---|
| 帮助与进度 | 在空输入框或浏览页按 `?` 看当前操作。正文中的问号照常输入。Ctrl+G 展开目标进度 |
| 预览主题 | 在配置中选「主题」或用 `/theme`。方向键预览自动、深色、浅色和高对比，Y 保存，Esc 恢复原样 |
| 切换或添加项目 | 按 Ctrl+P，上下选择，回车打开。列表中也能切回「全部项目」 |
| 交办或查询 | 直接输入「进度怎么样？」或「交办 补齐登录测试」。核对内容，按 Y 提交 |
| 聊天或添加待办 | 按 / 搜索命令，选择/chat、/ask 或 /track。只有选择模型回复并确认才会把对话发给模型。按 Esc 中断这次生成 |
| 追问或决定 | 按 Esc 浏览，选消息按回车。待确认项置顶，选择确认或拒绝后复核原文并按 Y。引用回复、模型追问和查看原始记录分别提供 |
| 验收正式版本 | 按 `/` 选「工单和证据」，打开等待验收的目标，选「验收为正式版本」。核对[候选快照与联合验证](snapshots.zh-CN.md#联合验证和正式版本)，填入意见，按 Y 确认 |
| 补充交付目标 | 按 Ctrl+P 选项目，在「交付与回执」打开[已验收的交付要求](delivery.zh-CN.md#从终端补充目标)。回车前进，↑ 返回上一项。核对后按 Y 登记准备单 |
| 查看交付 | 按 `/` 选「交付与回执」。用 PgUp 和 PgDn 查看每张单的授权记录、当前步骤和回执。按回车核对待办，或查看原始记录 |
| 需求会议 | 在根目标按回车开会。按 `/` 跳到「需求会议」核对进度、发言和正式决定，详情见[会议指南](meetings.zh-CN.md) |
| 查看其他工作 | 按 `/` 跳到跟踪事项、工单和证据、请示、报告、提案、团队或示例。选中条目后回车。可以直接答复、重试、验收或要求修改 |
| [工作看板](work-overview.zh-CN.md) | 按 Tab 切到工作看板。按 B 查阻塞和失败，D 看待我处理，Esc 逐级返回原稿。选中工单后从「在工程中核对」进入办理 |
| 配置 | 从对话按 Shift+Tab 切换。为秘书和总经理分别选择宿主，再选「指定模型」。可预选未安装的宿主，实际调用前需要安装并登录。独立记忆设置按 Q 返回 |
| 刷新与退出 | 按 Ctrl+R 刷新或重连，Ctrl+C 退出。浏览时按 L 切换中英文，PgUp 和 PgDn 滚动，Esc 取消弹窗，Q 退出 |

主题保存在本机 `$XDG_CONFIG_HOME/mpa/theme`，未设置时使用 `~/.config/mpa/theme`。自动模式参考终端的真彩色支持和 `COLORFGBG`。无法判断底色或设置了 `NO_COLOR` 时，自动模式使用终端默认前景与背景，靠行首符号、加粗和反显区分光标。选择固定主题前可先在当前终端预览效果。

按 @ 按姓名或编号搜索，回车插入准确编号。输入中按 Ctrl+K 也能打开命令菜单。要按字面输入开头的 / 或 @，连按两次该字符。多项目视图提交前先选具体项目，有同项目草稿时保留原草稿，未定位的文本留在全部项目。重连后从游标补读，生成中的片段只临时显示，最终以服务端回执为准。

项目直办需要授权。若尚未配置授权，在配置页选「允许本项目直办」，核对显示的动作再确认。空白策略首次开启时授予建单、答复、调序、返工和申请自动执行。已有策略沿用它允许的动作。不会自动启用调度或创建团队。组队可从对话页的「团队」办理。只想在本机下单，也可选「工单和证据」下的「添加任务」。

配置页可为当前项目配对只读、聊天与跟踪、查看与确认或办理工单的设备。支持交付的快照项目另有「查看交付与回执」和「查看并授权交付」两种选择。原「查看与确认」只办理普通确认。核对动作后按 Y 生成一次性显示的令牌。复制后关闭弹窗，按 R 刷新设备列表。选中设备后可撤销。需要自定义授权时使用下方请求。

本机 `secretary` 提供 `profile` 和 `access`，均要求最近读取的策略版本。修改服务只替换所选角色的宿主与模型，既有项目和人员身份绑定保留。对话请求可带 `expected_instance`，`send` 和 `chat` 还可带 `expected_policy_version`。如果用户核对后目标实例或策略发生变化，服务端会拒绝过期请求。请按 R 复核后再操作。

`mpa --legacy` 或 `mpa 0 --legacy` 进入旧版面板。若服务端尚不支持新接口，先使用此入口。重定向时无参数 `mpa` 仍显示帮助，`mpa 0` 沿用原交互脚本。上述切换均保留已有记录。

## 配对和撤权

先在本机建立项目。要交办工单，还需按[秘书直办](secretary.zh-CN.md)配置项目根目录、团队和允许的操作。普通聊天和查看记录不要求配置模型。下列命令为已有项目 app 添加一个可读、聊天、跟踪、撤销和确认的设备。只读设备只给 `read`。

```sh
mpa_project conversation '{"action":"pair","project":"app","label":"phone","permissions":["read","chat","track","cancel","confirm"]}'
mpa_project conversation '{"action":"devices","project":"app"}'
```

`token` 仅在配对响应中出现一次。通过私密渠道发送给设备，保存到操作系统的安全存储中。服务端只保留摘要。默认 24 小时到期，也可在配对时指定时间戳 `expires_ms`。撤权使用返回的 `device_id`。重新配对时先撤销同名设备。

```sh
mpa_project conversation '{"action":"unpair","project":"app","device_id":"替换为设备编号"}'
```

HTTP 仅监听本机回环地址，远程使用受保护的隧道。监听端口为 8790 时可执行 `ssh -N -L 8790:127.0.0.1:8790 user@server`。打开 `http://127.0.0.1:8790/desk`，选择「项目对话」，输入项目名和设备令牌。网页仅在当前页面持有令牌。配对、撤权和查看设备清单限管理端。不要向设备分发管理令牌。

### 设备参与会议

在启用按需工单的项目中，终端「配置」提供查看会议、查看和发言、查看并决定、查看发言和决定四种配对选择。设备原有的 `read`、`chat`、`confirm` 权限均不会授予会议权限。仅向有权代表你选择方案的设备开放 `meeting_decide`。

```sh
mpa_project conversation '{"action":"pair","project":"app","label":"reader","permissions":["read","meeting_read"]}'
mpa_project conversation '{"action":"pair","project":"app","label":"phone","permissions":["read","meeting_read","meeting_speak","meeting_decide"]}'
```

连接网页后，设备可在「需求会议」查看获准材料。普通对话和通用「确认办理」不能提交会议决定。点击历史邀请跳转到当前问题，核对项目、修订、选项及其对验收的影响，再提交。旧设备如需使用，请重新配对。

## 客户端请求

在本机用 `mpa_project conversation JSON`，在手机上将同一 JSON 发往 `POST /api/v1/conversation`。HTTP 请求头带 `Content-Type: application/json` 和 `Authorization: Bearer <设备令牌>`。令牌不进 URL、命令历史、诊断记录或消息。设备的每次请求都要给出 `project`。本机管理端省略项目可读取全部共享历史。下例是客户端首次连接的请求和部分结果。

```json
{"action":"capabilities","project":"app"}
```

```json
{"ok":true,"project":"app","instance":"项目实例编号","device":true,
 "capabilities":["conversation.v1","conversation.sse.v1","secretary.continuity.v1","secretary.followups.v1"],
 "permissions":["cancel","chat","confirm","read","track"],"delivery_confirmation":false}
```

按能力与动作权限的交集显示控件。[交办后续要求](secretary.zh-CN.md#交付要求和次日进度)需要 `secretary.followups.v1`。设备同时需要 `create` 和 `track`，可用 `send` 把源码包、PR 要求或次日汇报与已有项目中的新目标关联起来。请求附带 `"requires":"secretary.followups.v1"`，避免旧服务把后续要求当成普通目标。登记以后仍需另外授权外部动作。管理端还会报告 `director.proposals`。旧版提案使用独立的 [director 端点和令牌](workflows.md#秘书总经理和设备)，在网页选择「旧版提案」。两种令牌不互通。未声明交付确认能力时，不能用普通确认办理对外操作。

| 权限 | 请求及边界 |
|---|---|
| `read` | 必选。查看能力、共享消息、事项、订阅与上下文，按本设备的请求号查回执。允许用 `send` 记录明确的进度查询 |
| `chat`、`model` | `chat` 或 `follow_up` 只记录对话。调用已配置模型需另有 `model` 并显式提交 `use_host:true`，可能产生费用 |
| `create`、`answer`、`move`、`rework` | 通过 `send` 交办、答复、调整优先级或退回，须同时满足项目授权。设备不能导入、接管或更改授权 |
| `automatic`、`confirm` | 前者可请求开启自动执行，后者可以确认或拒绝本项目的待确认操作。确认自动执行后可能产生团队模型费用 |
| `delivery_read`、`delivery_confirm` | 前者查看交付卡片及回执，后者还允许核对和决定交付，必须同时授予前者。普通 `confirm` 无此权限。设备通过独立交付卡片读取交付状态。进度查询、回执和补读的工单板不含交付单列表及准备单的交付关联 |
| `track`、`revise`、`finish`、`cancel` | 建立、修改、办结或撤销跟踪。修改、办结与撤销须提交当前 `matter_id` 和 `revision` |
| `interrupt`、`subscribe` | 中断当前设备的一次生成，或调整项目的通知订阅 |

常规对话的每次新写入分配一个唯一的 `request_id`，建议用随机 UUID，最长 128 字节。超时后用本设备原号查 `receipt` 或原样重发。新的设备会得到独立的请求号空间。跨设备对照消息中的 `operation_id`，不使用他人的请求号重放。发起请求返回的 `message_id` 指向原话，`cursor` 可从这条原话接着补读。处理消息时只保存已经消费到的游标。

```json
{"action":"messages","project":"app","after":0}
{"action":"chat","project":"app","request_id":"talk-1","text":"今天讨论登录重试。"}
{"action":"follow_up","project":"app","request_id":"talk-2","reply_to":15,"text":"上次的结论呢？","use_host":true}
{"action":"interrupt","project":"app","request_id":"talk-2"}
{"action":"receipt","project":"app","request_id":"talk-2"}
{"action":"send","project":"app","request_id":"check-1","text":"进度怎么样？"}
{"action":"track","project":"app","request_id":"item-1","text":"核对重试证据"}
{"action":"matters","project":"app","offset":0}
{"action":"cancel","project":"app","request_id":"item-2","matter_id":"替换为事项编号","revision":1}
```

以上每行是单独请求。模型追问另需给设备授权 `model`，中断另需 `interrupt`。用同一项目的真实消息编号替换 15。追问按编号加载原话摘录，即使它已经离开近期对话窗口。共享上下文排除本机私人聊天和 `remember` 笔记。项目交办、报告、跟踪与项目内共享聊天对获准阅读的设备可见。中断保留原话和已有工单。撤销跟踪会停止该事项的后续提醒和未执行步骤，已完成操作仍有回执。

### 跨端确认

终端发出 `{"action":"send","project":"app","request_id":"auto-1","text":"开启 app 自动执行"}` 后可断开。网页补读 `kind=confirmation`，显示服务端的 `body.summary`。用户选择后只传原消息的 `operation_id`、`body.version` 和决定。以下为拒绝示例。

```json
{"action":"confirm","project":"app","operation_id":"替换为服务端操作编号","version":1,"approve":false}
```

两端做出相同决定时只生效一次。相反决定返回冲突。终端用 `messages` 或原请求的 `receipt` 核对结果。客户端不能把报告文字或模型输出拼成授权操作。

### 核对交付

[正式版本交付](delivery.zh-CN.md)会写入本机路径或外部仓库。只向用户本人控制的设备开放授权。配对时显式选择权限。以下设备能看到本项目的全部交付目标和历史回执，还能代表用户 0 批准或拒绝交付。只看状态与回执时去掉 `delivery_confirm`。

```sh
mpa_project conversation '{"action":"pair","project":"app","label":"personal","permissions":["read","delivery_read","delivery_confirm"]}'
```

终端按 `/` 选「交付与回执」，待核准的单排在交付列表前面。按回车选择「核对后授权」或「核对后拒绝」。上下键或 PgUp、PgDn 阅读服务端生成的计划，按 Y 提交所选决定。按 Esc 或 N 返回，交付单保持原状。弹窗打开时保留当时的内容，其他设备的更新不会把按钮换成新的决定。若另一端先处理了该单，相同决定返回原记录，相反决定会提示冲突。网络中断时按 R 补读，再核对最新状态。

网页按交付单显示最新状态，展开「交付记录」可查过程。选「核对交付」，检查项目、版本、快照、目标、交付要求、执行人、动作与期限。Git 还需核对仓库、基线提交、新分支、候选提交、变更范围及 PR 标题。预览提示路径被截断时，可回管理端用 [`delivery.changes`](delivery.zh-CN.md#创建本机-git-交付分支) 翻页核对。选择「稍后处理」不会作出决定。「拒绝此单」会取消剩余步骤。已推送的分支不会被删除。

客户端在快照项目上检查 `delivery.cards.v1`。显示确认入口还要求 `delivery.confirm.v1`、`delivery_confirmation:true` 及两项交付权限。仅对最新的 `WAITING_APPROVAL`、`FAILED` 或 `REVOKED` 卡片请求预览。使用消息的 `instance`、`operation_id` 和 `body.version`。这里的版本指交付单修订，正式版本在 `body.revision`。下例两行分别展示预览和批准，实际批准前务必核对预览并替换返回的 `review_id`。

```json
{"action":"delivery_preview","project":"app","expected_instance":"项目实例编号","operation_id":"交付操作编号","version":1}
{"action":"delivery_decide","project":"app","expected_instance":"项目实例编号","operation_id":"交付操作编号","version":1,"review_id":"本次核对编号","approve":true}
```

- 预览会读取当前目标。服务端生成 `plan`、`actions`、`digest` 和 `expires_ms`。客户端只提交决定，不回传或修改计划。相同修订、工单板版本和摘要共享核对编号。首次核对起一小时内有效，重复预览不会延长期限。过期、工单板或目标变化时重新核对，禁止自动批准新预览。
- 选择「授权并排队」后，已启用自动调度的项目可以立即执行。手动项目在管理端按[交付指南](delivery.zh-CN.md#建单与核准)执行。授权最晚到预览的截止时间。设备撤权或过期均阻止该设备授权的后续写入。其他设备再次提交相同决定会得到首次的决定回执，授权仍绑定最先批准的设备。相反决定返回 409。超时后原样重放，并按消息游标补读当前结果。
- 交付消息的 `body.grant` 记录当时批准的动作和期限。`body.receipt` 可先给出分支提交，确认建 PR 后补上链接。分支已推送时再次授权仅含 `open_pr`，不含合并或部署。`UNCERTAIN` 需[核对已发出的动作](delivery.zh-CN.md#分步核对)，`DRIFTED` 需重新集成和验收。两种情况都没有直接重试按钮。
- 原有配对不会新增权限。交付消息不进入模型上下文，不能用 `follow_up` 引用。不向未获交付权限的设备转发目标路径、授权记录或回执。

### 会议参与接口

项目能力包含 `meetings.v1` 时，可向对话端点提交[查询、发言与决定](meetings.zh-CN.md#查看材料和参与)。请求带 `project` 和当前 `expected_instance`，问题的标识和修订从 `meeting.get` 读取。会议卡的 `revision` 用于本机管理操作，答复需用 `question.revision`。对同一条请求重试时保持 `request_id` 和全部参数不变。

当能力包含 `meetings.events.v1` 时，客户端可在下方 SSE 地址追加 `&meeting_updates=true`。项目工作变化会触发 `meeting_update` 提示，用现有权限重读列表或详情即可。提示中没有讨论内容或 SSE 消息 ID，不能用它推进持久消息游标。收到改题、撤销或决定后使旧按钮失效。断线后从原游标补读并重新检查当前问题。没有实时更新能力时手动刷新。

### 断线补读

`messages` 按升序返回 `messages`、`more` 和 `cursor`，每页最多 50 项，通常以 512 KiB 分页，单条大消息独立成页。使用上页的 `cursor` 作为下次 `after`，直到 `more=false`。事项按 `offset` 每页取 50 项。

`GET /api/v1/conversation/events?project=app&after=27` 使用同一认证头及 `Accept: text/event-stream`。浏览器可用带请求头的 `fetch` 读取响应流。若有 `Last-Event-ID`，优先按它续传。忽略冒号开头的注释。每个事件的 JSON 包含 `seq`、`timestamp_ms`、`project_name`、`kind`、`payload`。持久消息的 SSE `id`、`seq`、`payload.message_id` 相同，按实例和消息编号去重。重连可补读已提交的消息。

| 事件 | 处理 |
|---|---|
| `user`、`decision` | 显示用户原话或决定 |
| `progress`、`confirmation`、`clarification` | 显示办理进度、确认或追问。后续回执和事项修订使旧按钮失效 |
| `delivery` | 按操作编号合并展示，保留各次修订。用最新修订查看授权、剩余动作与回执 |
| `delta` | 按 `payload.operation_id` 拼接临时的 `payload.text`。没有 SSE 编号，不推进游标 |
| `reply`、`waiting`、`receipt` | 用最终回复、中断原因或操作回执替换临时文字 |
| `report`、`reminder`、`blocked`、`accepted`、`failed`、`daily` | 显示项目报告和按订阅产生的通知 |

### 恢复

应用错误响应带 `ok:false`、`error` 和 `message`。

| HTTP | 客户端操作 |
|---|---|
| 400 | 校验字段、动作及项目授权。未支持的动作保持关闭 |
| 401 | 清除令牌和本地显示，停止自动重连。设备已撤权或到期时重新配对 |
| 403 | 检查项目、实例和动作权限。禁止扩大权限重试 |
| 404 | 确认服务版本、项目或原请求是否存在。旧守护进程可继续用原提案入口 |
| 409 `cursor_expired` | 丢弃旧页和游标，核对实例，从 0 重新补读 |
| 409 版本或决定冲突 | 补读并显示最新事项和结果，交用户核对。禁止静默换成新版本批准 |
| 409 `request_id_conflict` | 用原参数核对回执。只有独立的新意图才分配新的请求号 |

关闭网页或切回旧版提案不会删除对话。交付确认将状态库最低写版本提高到 19，升级后旧守护进程应继续使用升级前保留的副本。详情见[存储预检](storage-preflight.zh-CN.md)。


## 实例与批量配置

用 P 选项目，从配置页打开「实例与批量配置」。团队页也可从席位进入。先核对当前项目、角色、模型、最近的宿主报告和待收尾 Run。组建按需团队时，确认框会显示负责人和成员各自的默认值来源。

在人员行按 Enter 打开该任职的设置。选「修改模型」保留当前宿主和登录，选「切换登录来源」或「切换 Harness」才会更改上层选择。失效来源需要显式重选。Esc 逐层返回。多人使用不同环境时，先按原宿主和来源分组选择，全部选好后进入「核对全部已选人员」，一次确认整批。取消分配仍保留已单独保存的模型实例。

在实例页选定登录来源或实例后按 `d`，可查询[宿主提供的候选](harnesses.md#本机只读发现)。键入即搜索，方向键选择，`F5` 重新发现，`Ctrl+E` 手填，Esc 可取消加载。新建或编辑实例时，在模型栏或登录栏按 `F5`，空模型栏也可按 Enter。Tab 可跳过空模型，保留宿主默认。更换来源后，先前从列表选出的值需要重选。

候选按供应商和宿主原生值选择。名称相同的私有来源可用来源编号与修订区分。手填保留相同来源。已有匹配实例时可直接预览分配，否则先核对并保存新实例，再按 Enter 核对席位。没有勾选席位时，可用 `g`、`1`、`2` 分别设为全局、项目负责人和项目成员默认。保存实例本身不会改动任何席位。

| 操作 | 按键 |
|---|---|
| 选择成员 | ↑↓ 移动，空格切换一人，f 轮换角色，h 轮换宿主，a 切换当前筛选可见的成员，c 清空。换筛选保留已选名单 |
| 指定配置 | 成员行按 Enter 分层设置。Tab 进入共享目录，在实例或宿主行按 Enter 预览实例或恢复个人偏好。m 手填模型，0 使用宿主原生默认，i 重新继承默认，u 撤回待生效项 |
| 保存修改 | 核对预览的所有 ID、被替换的配置和生效时间，按 Y 确认或 Esc 取消。收到过期提示后按 r 刷新重选。网络中断可再次确认相同请求 |
| 维护目录 | n 新建，e 编辑，v 看引用，x 停用或启用，D 删除。选中一名成员，在宿主行按 F 清除该人的非当前偏好 |
| 默认值 | 在实例行按 g 设置全局默认，1 设置项目负责人默认，2 设置项目成员默认。在宿主行按同一键清除相应默认值 |
| 窄屏与语言 | 小终端上下分区，PgUp / PgDn 滚动，l 切换中英文，? 看帮助 |

按 `w` 选按需席位，按 `R` 看当前项目的常驻成员，按 `S` 管理状态目录下的秘书和 Manager。切换页面会清空勾选。常驻模式按 `b` 查找并重选子模型，按 `s` 切换保留或清空。主模型和子模型使用同一登录，切源后重新核对子模型。预览列出会中断的会话和作业，确认后逐人显示结果。服务模式只选一个角色，`U` 解除该角色的模型配置，确认后从下一次会话生效。旧服务不支持这些入口时会提示升级。详见[常驻和服务角色](workflows.md#常驻和服务角色)。

新建或编辑实例时，在「登录来源」行按 ← / → 选择宿主默认登录或本机已导入的来源。先核对宿主、别名、来源 ID 和修订，再保存。旧服务没有这一行。导入及换机步骤见[宿主指南](harnesses.md#为模型实例导入私有来源)。

发现缺失宿主时，先安装登录，再刷新。若本机服务未提供批量能力，请升级服务后重试。页面不会自动拆成多次单人写入。命令行与重放规则见[工单指南](workflows.md#模型实例和团队批次)。

## 记忆与检索模型

在配置页打开「记忆与检索」，或运行 `mpa memory`。选中 LLM、Embedding 或 Rerank 的任一配置项，先填地址，再填该服务的密钥。按 `a` 切换本次自动发现，`d` 刷新，`/` 搜索。模型栏按 Enter 打开候选列表。需要手填时在表单中按 `e`，或在列表中按 Ctrl+E。LLM 可按 `Q` 快速测试，按 `B` 采用自动预算。按 `T` 用当前配置单测所选服务，`t` 测试所有已启用草稿。样例可能计费。Esc 取消等待，`r` 重载，`s` 保存，`q` 返回。

发现候选、通过样例、启用服务和实际用于工单是四个独立状态。试调不会发送记忆或工程资料。用 `mpa memory status` 核对生产调用计数。切换向量配置后旧记录仍可按关键词查找，重建要另行预览和确认。详见[记忆管理接口](memory-api.md#discover-and-test-before-saving)。
