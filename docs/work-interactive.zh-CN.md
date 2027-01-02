# 在当前工作会话里协作

提交时，`result.evidence` 最多容纳 4096 个 Unicode 码点。写明实际结果、制品和核验结论。超长会返回 `evidence_too_long`，原文不会被截断提交。预览、确认和单次提交使用同一上限，完整工作请求仍受 65536 字节限制。等待时，外层 `result.note` 仍须单独填写，最多 4096 个 UTF-8 字节，子操作的说明不能替代它。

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

## 本机首页答复原工单问题

在服务进程设置 `MPA_QUESTION_RECEIPTS=on` 后，0 号可在秘书首页用 `/answer` 答复按需项目中负责人的根单问题和负责人上提的成员问题。面板保留原提问者、选项顺序、多选和建议项。另一张工单先完成时，刷新后只在身份、会话、原题、选项及权限仍匹配且未转到其他输入时恢复选择。答复让原单恢复排队，已有调度可能计费。

成员仍用 `project_question` 向负责人提问。负责人领取根单时，`member_question_count` 给出本次可处理的显式问题总数，`member_questions` 只列当前页的问题及上提状态 `raised`。当前页为空也可能有后续问题，可用 `next_after` 继续读取。负责人可照常回答、做试验或组织讨论。确需用户取舍时，在 `wait` 的 `actions` 中提交 `{"action":"raise_question","id":"子单编号","question_id":"原题编号"}`，保留等待备注，省略根单 `options`。同一批可上提多个不同子单的问题。普通等待、会议和权限请求继续走各自原路径。

首页 `member_question` 显示原提问人、上提人和原题选项，`order_id` 指向子单，`root_order_id` 指向根单。答复只解除对应子单的等待，成员从原单 `continuation.questions` 取得决定。负责人用相同编号和 `withdraw_question` 撤回后接回处理，也可直接答复原题。撤回、换任、撤权、替换原题或取消工单后，旧面板失效。来源会话撤权或关闭问题回执时，尚未解决的原题交回负责人，子单仍等待原题答复。已登记的答复仍可核对。上提不增加成员联系用户或读取其他项目资料的权限，原题仅供本机首页答复，不交给秘书模型摘要。

本机 Unix 管理接口 `POST /api/v1/secretary` 的 `personal.list` 或 `personal.receipt` 在符合条件的 `order_result` 上返回 `order_receipt.answer_review`。调用 `personal.answer_order` 时，`order_report` 填该事件的 `request_id`，`review` 原样传回 `answer_review`，`choices` 传从 1 开始的编号数组。自填答复传空数组和 `text`，允许多选时可同时选项并补充文字。服务在同一事务内重查来源、项目实例、提问人身份及任期、根单修订、问题和选项，按现有工单权限及版本检查写入。撤权、换题或复用其他卡片的凭据都会拒绝。

返回 `status=answered`、`question`、`choices`、原单 `id` 和当次看板 `version` 才能确认已登记。丢失响应可在仍有权限时原样重试，返回原回执，变更答复会冲突。首页只对有对应提交记录的旧问题标记“答复已登记”，`answer_receipt` 保留选项编号和是否补充文字，不重放原文。更换问题不会沿用旧答复。默认关闭此开关，旧客户端沿用原流程。每次服务重启都需要重新打开未答问题。停用或重启后仍可原样核对已提交的决定，不能用旧面板写入新决定。无需升级存储格式。

## 只读工单的整数验算

负责人和成员在普通只读工单中可选用 `project_context` 的 `calculate` 操作。工具发现时，服务根据当前运行的授权提供该操作，调用时再次核对。子单可以继承只读属性。变更工单、候选版本验证、联合比对、会议和常驻会话不提供此操作。验算只使用本次传入的数值，无需命令、助手或额外审批。它不提交工单，也不产生独立审核凭证。

只传 `action` 和 `steps`。每次可按顺序计算 1 至 32 步，每步包含 `op`、`left`、`right`。操作数用有符号 128 位整数的十进制字符串表示，不加正号、空白或多余前导零。零写成 `"0"`。也可用对象引用本次调用的前一步或更早的结果。

| `op` | `results` 对应项的字段 | 后续步骤如何引用 |
| --- | --- | --- |
| `add`、`subtract`、`multiply` | `value` 分别为和、左减右的差、积 | 只传 `step`，从 1 开始编号 |
| `divmod` | `quotient` 为商，`remainder` 为非负余数，余数小于除数的绝对值 | 同时传 `step` 和 `part`，后者选 `quotient` 或 `remainder` |

数值结果同样使用十进制字符串。除零、越界、无效引用或参数错误会使整批失败，出错步骤可定位时随错误返回 `step`。操作数和结果不写入工单回执。交付仍按原要求核对输入与结论。

## 续做和记忆

领取工单时，运行资料中的 `continuation` 汇集目标、当前工单、原问题与答复、决定、返工意见和最近交付。再次调用 `project_context`，选择 `continuation` 可以刷新。最近六次运行可附 `checkpoint`、`remaining` 和 `handoff`，只按同一项目实例和本人身份恢复。对接任者公开的进度、待办和验证方法请单独写进 `project_handoff`。自动记忆和自动召回都关闭时也能续做。

- `skills` 按 `query` 和 `offset` 查询本人技能。允许自动召回时，`recall` 会按当前项目实例和本人身份召回工作记忆。项目共享知识仍用 `project_kb_search`。历史材料可能过时，行动前要复核当前工单。
- 运行结束时，同一事务内释放席位、记录最终结果并登记采集任务。本机管理端可用 `run.capture` 和运行编号检查状态。`pending` 表示排队或退避重试，`collecting` 表示正在写入，`saved` 表示已写入，`skipped` 带有跳过原因。关闭自动采集时不新建记忆。存储故障恢复后自动重试，重启按原运行编号去重。
- 默认不启用助手。0 号可以用 `mpa task "核对登录重试次数" --assistants 1` 为整个目标分配至多两次只读协助。也可以在 `--assistants` 前指定 `--write src,tests`。在限次授权下，每次助手启动还要占用一次原授权额度。停止授权后不能继续调用。

需要阅读或审查时，向 `project_context` 传 `reader` 或 `reviewer`、`request_id`、`question` 和 `source`。其中 `source` 按 `project_candidate` 的参数指定一个有权查阅的页面。助手只接收本次问题和页面片段，使用独立临时目录，不取得通道、执行或管理凭据。复用同一个请求号和相同输入可查上一次结果。返回的意见供本人复核，无法作为第二人独立复验的证明。
