# 跨设备接续项目对话

同一守护进程提供 Unix 套接字和 HTTP。终端、网页与手机都按项目实例补读原话、待确认项和办理回执。项目删除后，即使再次使用同名项目，也需要重新配对。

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

## 客户端请求

在本机用 `mpa_project conversation JSON`，在手机上将同一 JSON 发往 `POST /api/v1/conversation`。HTTP 请求头带 `Content-Type: application/json` 和 `Authorization: Bearer <设备令牌>`。令牌不进 URL、命令历史、诊断记录或消息。设备的每次请求都要给出 `project`。本机管理端省略项目可读取全部共享历史。下例是客户端首次连接的请求和部分结果。

```json
{"action":"capabilities","project":"app"}
```

```json
{"ok":true,"project":"app","instance":"项目实例编号","device":true,
 "capabilities":["conversation.v1","conversation.sse.v1","secretary.continuity.v1"],
 "permissions":["cancel","chat","confirm","read","track"],"delivery_confirmation":false}
```

按能力与动作权限的交集显示控件。管理端还会报告 `director.proposals`。旧版提案使用独立的 [director 端点和令牌](workflows.md#秘书总经理和设备)，在网页选择「旧版提案」。两种令牌不互通。未声明交付确认能力时，不能用普通确认办理对外操作。

| 权限 | 请求及边界 |
|---|---|
| `read` | 必选。查看能力、共享消息、事项、订阅与上下文，按本设备的请求号查回执。允许用 `send` 记录明确的进度查询 |
| `chat`、`model` | `chat` 或 `follow_up` 只记录对话。调用已配置模型需另有 `model` 并显式提交 `use_host:true`，可能产生费用 |
| `create`、`answer`、`move`、`rework` | 通过 `send` 交办、答复、调整优先级或退回，须同时满足项目授权。设备不能导入、接管或更改授权 |
| `automatic`、`confirm` | 前者可请求开启自动执行，后者可以确认或拒绝本项目的待确认操作。确认自动执行后可能产生团队模型费用 |
| `track`、`revise`、`finish`、`cancel` | 建立、修改、办结或撤销跟踪。修改、办结与撤销须提交当前 `matter_id` 和 `revision` |
| `interrupt`、`subscribe` | 中断当前设备的一次生成，或调整项目的通知订阅 |

每次新的写入分配一个唯一的 `request_id`，建议用随机 UUID，最长 128 字节。超时后用本设备原号查 `receipt` 或原样重发。新的设备会得到独立的请求号空间。跨设备对照消息中的 `operation_id`，不使用他人的请求号重放。发起请求返回的 `message_id` 指向原话，`cursor` 可从这条原话接着补读。处理消息时只保存已经消费到的游标。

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

### 断线补读

`messages` 按升序返回 `messages`、`more` 和 `cursor`，每页最多 50 项，通常以 512 KiB 分页，单条大消息独立成页。使用上页的 `cursor` 作为下次 `after`，直到 `more=false`。事项按 `offset` 每页取 50 项。

`GET /api/v1/conversation/events?project=app&after=27` 使用同一认证头及 `Accept: text/event-stream`。浏览器可用带请求头的 `fetch` 读取响应流。若有 `Last-Event-ID`，优先按它续传。忽略冒号开头的注释。每个事件的 JSON 包含 `seq`、`timestamp_ms`、`project_name`、`kind`、`payload`。持久消息的 SSE `id`、`seq`、`payload.message_id` 相同，按实例和消息编号去重。重连可补读已提交的消息。

| 事件 | 处理 |
|---|---|
| `user`、`decision` | 显示用户原话或决定 |
| `progress`、`confirmation`、`clarification` | 显示办理进度、确认或追问。后续回执和事项修订使旧按钮失效 |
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

关闭网页或切回旧版提案不会删除对话。状态库升级到最低写版本 6 后，旧守护进程应继续使用升级前保留的副本。详情见[存储预检](storage-preflight.zh-CN.md)。
