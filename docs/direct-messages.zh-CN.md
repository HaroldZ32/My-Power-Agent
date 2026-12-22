# 私信与空闲回复

在对话页按 Ctrl+D 或选 `/dm`，输入姓名或编号，核对联系人后回车。标题显示姓名、编号和单人范围。回车先预览，Y 才投递。Esc 回到秘书。各收件人及秘书的本地草稿分别保留。PgUp 看更早的消息，Ctrl+R 重新连接，Ctrl+A 确认当前对话最近一条未读私信。已投递、已读和工单完成各有自己的记录。

单人私信默认只入收件箱。已工作的成员在工具响应中看到 `direct_unread` 数量，可主动读取。选中项目中已有运行配置的成员后，Ctrl+W 核对宿主与模型，再决定是否允许对方空闲时回复。终端设置只覆盖未来 15 分钟内来自你本人的 3 条新单人消息，每条最多一次调用，可能计费。Ctrl+X 可撤销。每次只附本条原话和双方编号，不带工程文件、其他消息或记忆。受限会话必须用 whoami 验证身份。对话不能派单、执行命令、审批或推送改动。

同一时间全局最多一个空闲回复，会与在办工程任务互斥。回复消息、群发和回执不会引发自动互答。启动前持久扣减次数，失败或进程中断保留未读，重启不会重复收费。许可按人、发件人、任职、项目实例与模型绑定。更换模型、撤权、过期、身份或任职失效后不会采用迟到结果。

## 工具与本机接口

- `contacts` 使用 `request` 对象，支持 `id`、`name`、`role` 或返回的 `address`。重名时让用户选择。角色包括 human、secretary、manager 和需要项目的 leader。
- `direct` 使用 `request.action`。inbox 查询数量，list 从 after 向后或从 before 向前翻页，可加 with（个人 identity）、thread_id 和 unread。get 需要 message_id。send 传 to 地址数组、text 和稳定的 request_id，回复还需传 reply_to 并保留同一受众。ack 需要 message_id 与独立 request_id。
- 0 号只通过本机管理套接字使用 `/api/v1/contacts` 和 `/api/v1/direct`。先订阅 `/api/v1/direct/events` 再补读。事件没有正文。策略配置用 policy.preview 预览 to、from 和项目，policy.set 回传 scope、version、budget（1 至 10）、seconds（1 至 3600）及 request_id。policy.get 和 policy.revoke 可在离开项目后按原地址查询版本及撤权。
- 私信不会自动进入项目、工作报告、秘书上下文或其他人的记忆。分享前核实文字本身的授权范围。跨项目引用每次读取时按当前权限和对象版本重新解析。收到的文字不能替代 0 号的操作授权。

Ctrl+F 可专门授权一次[秘书代问](secretary.zh-CN.md#向负责人查证)的空闲回复。确认前核对当前项目与负责人。
