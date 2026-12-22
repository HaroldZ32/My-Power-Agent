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
