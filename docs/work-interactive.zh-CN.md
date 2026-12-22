# 在当前工作会话里协作

领取工单后，`project_info` 说明固定工作区和输入。`project_plan` 的 read、queue 和 `project_work` 的 read 返回此刻有权查看的看板、当前工单及近期回执。后续状态变化不会替换本轮源码。需要复核更新的交付时，重新用 `project_candidate` 打开指定版本。

`project_work` 只在工单会话里提供。以下操作都通过现有席位的认证通道，不传人员编号或任意项目。

| action | 内容 | 生效点 |
| --- | --- | --- |
| read | 读取 assigned_order、version、orders、receipts 和 observed_ms | 只读 |
| progress | request_id 和至多 2048 字节的 text，供负责人和 0 号查看 | 保存后返回 recorded |
| preview | 将完整收尾对象放在 result 中 | 返回 preflight 与 review_id，失败时在本轮修正 |
| confirm | 原样重传 result、review_id 及唯一 request_id | 返回 accepted 与 ticket，停止写入 |
| receipt | 按 ticket 查询本人的受理结果 | completed 或 failed，失败保留排查方向 |

例如，成员要提出问题，可把以下对象作为 preview 的 result。负责人答复时使用对应子单和问题版本。成员保存检查点、申请追加范围同样沿用原单。

```json
{"action":"wait","note":"成功响应应包含哪个字段？","checkpoint":"已跑现有测试"}
```

负责人可在 wait 或 submit 的 actions 中一次性提交派单、答疑和审核。批量依赖使用 ref 与 depends_on，任何一项校验失败都会回滚。受理后由服务回收宿主，核验 Git 分支的不可变提交或比较快照和预检时的文件，最后将交付与回执一同保存。异常退出、改动过晚、过期审核等都不会报告成功。0 号可用工程 work 接口查询 `{"action":"run.receipt","ticket":"受理编号"}`。断线先查回执，同一请求号只对应原请求。

旧宿主仍可直接返回最终 JSON。在一次运行里开始用工具写进度或确认后，最终消息不再重复写入工单。私信走 contacts 和 direct，进度、证据和交接只写明允许团队查看的内容。

状态库存储格式 43 增加交互回执，旧写入者会被拒绝。升级前停写并备份，恢复时使用匹配版本和独立目录。可复跑 `tests/e2e/interactive_tool_profiles.py` 并指定 pi、codex、dsh 或 agy。

## 续做和记忆

领取工单时，运行资料中的 `continuation` 汇集目标、当前工单、原问题与答复、决定、返工意见和最近交付。再次调用 `project_context`，选择 `continuation` 可以刷新。最近六次运行可附 `checkpoint`、`remaining` 和 `handoff`，只按同一项目实例和本人身份恢复。对接任者公开的进度、待办和验证方法请单独写进 `project_handoff`。自动记忆和自动召回都关闭时也能续做。

- `skills` 按 `query` 和 `offset` 查询本人技能。允许自动召回时，`recall` 会按当前项目实例和本人身份召回工作记忆。项目共享知识仍用 `project_kb_search`。历史材料可能过时，行动前要复核当前工单。
- 运行结束时，同一事务内释放席位、记录最终结果并登记采集任务。本机管理端可用 `run.capture` 和运行编号检查状态。`pending` 表示排队或退避重试，`collecting` 表示正在写入，`saved` 表示已写入，`skipped` 带有跳过原因。关闭自动采集时不新建记忆。存储故障恢复后自动重试，重启按原运行编号去重。
- 默认不启用助手。0 号可以用 `mpa task "核对登录重试次数" --assistants 1` 为整个目标分配至多两次只读协助。也可以在 `--assistants` 前指定 `--write src,tests`。在限次授权下，每次助手启动还要占用一次原授权额度。停止授权后不能继续调用。

需要阅读或审查时，向 `project_context` 传 `reader` 或 `reviewer`、`request_id`、`question` 和 `source`。其中 `source` 按 `project_candidate` 的参数指定一个有权查阅的页面。助手只接收本次问题和页面片段，使用独立临时目录，不取得通道、执行或管理凭据。复用同一个请求号和相同输入可查上一次结果。返回的意见供本人复核，无法作为第二人独立复验的证明。
