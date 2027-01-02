# 项目知识、交接与跨项目排障

适用于同一守护进程的[按需项目](workflows.md)。项目名称可以复用。守护进程在创建项目时分配随机实例 ID，删除项目会移除它的知识、发布和设备授权。新项目即使同名也要重新授权。升级时会为已有项目补齐实例 ID，保留原工作记忆目录。

## 操作约定

先用 `mpa_project work --name A '{"action":"list"}'` 查当前看板。写入带上最新 `version` 和唯一 `request_id`，断线后原样重发。下例中的版本、项目、条目、关系和工单 ID 需替换为实际值。CLI 的 `knowledge`、`relation`、`issue` 分别给 action 加对应前缀，再发送到管理接口 `POST /api/v1/projects/{name}/work`。例如 CLI 的 `knowledge` 加 `seed` 对应 API 的 `knowledge.seed`。Run 结果中的 actions 直接使用完整操作名，由守护进程从 Run 获取身份。

## 给新成员留下可核查的依据

```bash
mpa_project knowledge --name A '{"action":"seed","entry":{"kind":"decision","title":"支付回调","modules":["payments"],"content":"同一交易只入账一次","basis":"并发回调回归通过","alternatives":"进程内去重无法覆盖重启","paths":["src/pay.rs"],"applies_to":"v1","tests":"cargo test callback"},"version":4,"request_id":"pay-1"}'
mpa_project knowledge --name A '{"action":"search","query":"入账","module":"payments"}'
mpa_project knowledge --name A '{"action":"get","id":"K-替换"}'
mpa_project knowledge --name A '{"action":"history","id":"K-替换"}'
mpa_project knowledge --name A '{"action":"preview","id":"WO-替换"}'
```

- `kind` 可取 `overview`、`architecture`、`decision`、`module`、`contract`、`development`、`issue`、`lesson`、`handover`。必填 `title`、`content`、`basis`，决策还需 `alternatives`。可带 `source`、`modules`、仓库相对路径 `paths`、`tests`、`applies_to`。修订已有条目在 entry 外加 `id` 和当前修订号 `base`。
- 查询默认取 ACTIVE。搜索可按 `module`、`kind`、`path`、`state`、`query` 过滤，支持 `offset` 和 `limit`，每页最多 32 项。离线使用 SQLite FTS5，短词直接查子串。管理端可用 `reindex` 重建本项目索引。预览按工单给出推荐资料。启动注入的已核准正文与目录预算为 8192 字节，超预算时用 ID 主动查。关闭自动召回时仍保留直接依赖、审阅、交接与问题信息。
- 按需 Agent 用 `project_kb_search`、`project_kb_get`、`project_kb_history`。守护进程检查当前 Run 和任职。知识是参考资料，正文不能授权执行操作。全局 KB、个人记忆和项目库相互独立。
- 私人停点填 `handoff`。共享内容显式填 `project_handoff` 和 `knowledge`，不要放凭据、私有对话和原始日志。以下可作为成员的最终结果。

```json
{
  "action": "wait",
  "note": "待复验并发回调",
  "handoff": "下次注意清理临时测试环境",
  "project_handoff": {"progress":"已复现","remaining":"并发回归","verify":"cargo test callback","unsynced":"无","blocker":"等待测试环境"},
  "knowledge": [{"entry":{"kind":"lesson","title":"并发回调","content":"用同一交易号回放两次","basis":"单次回调未能复现","modules":["payments"]}}]
}
```

提交时可附最多 8 条候选。随 `submit` 产生的候选需要原交付被验收。Leader 可在验收子单之后单独执行 `knowledge.approve`、`knowledge.return` 或 `knowledge.archive`，参数为 `id`、`revision`、`note`。作者不能自审，Leader 自己的候选交 0 号。候选加 `draft:true` 只存草稿，原作者可用 `knowledge.submit` 送审。退回后若要改正文，重新提交一条候选。批次中有非法操作时回滚整个批次，Run 标记失败。

已验收的代码提交命中关联路径、契约版本变化或 `knowledge.flag` 报告反例时进入 NEEDS_REVIEW。旧版退出默认召回。用新修订替换，历史保留。代码路径来自守护进程对已验证提交执行的 Git diff-tree，不能推断生产环境已升级。缺少可信差异时保守标记有关路径。

换人时先关 `automatic`，等 `active_runs` 为空，加入新人并交接 `leader`，核对未结单和交接后 `reassign`，再让原成员 `leave` 并恢复调度。缺少交接时改派单标记未知项，需检查原工作区的未同步内容。新成员工作区会检查交接提交是否存在，不自动合并。指挥台展示候选和现有版本的正文、来源、待复核原因及跨项目问题。

## A 调 B 的接口出错

1. 0 号在 A 登记指向 B 的关系。反向调用单独登记。`group` 只作展示。按用途选用 `contract`、`issue`、`development`、`report`、`receipt`。双向排障需要同时允许报告和回执。
2. B 的 Leader 在 actions 里用 `relation.publish` 明确选择条目修订和字段，0 号也可通过管理端执行。条目必须 ACTIVE，且模块和适用版本匹配。仅支持标题、正文与测试，测试还需要 development。来源、审核人和内部路径不会随条目自动导出。每份新修订单独发布。
3. A 调用项目查询工具时附上 `relation`。授权失效或修订过期后查询不再返回原正文。已经发给运行实例的文字无法收回。

```bash
mpa_project relation --name A '{"action":"grant","provider":"B","module":"login","applies_to":"v1","permissions":["contract","report","receipt"],"expires_ms":1893456000000,"version":5,"request_id":"link-1"}'
mpa_project relation --name B '{"action":"publish","relation":"R-替换","id":"K-替换","revision":1,"fields":["title","content"],"version":6,"request_id":"export-1"}'
mpa_project knowledge --name A '{"action":"search","relation":"R-替换","query":"user_id"}'
mpa_project issue --name A '{"action":"report","relation":"R-替换","category":"schema","reproduce":"GET /login","expected":"user_id 为整数","actual":"收到字符串","impact":"登录联调受阻","blocked":["WO-替换"],"consume_wait":"WO-替换","version":7,"request_id":"bug-1"}'
mpa_project issue --name B '{"action":"list"}'
mpa_project issue --name B '{"action":"authorize","id":"I-替换","round":1,"serial":1,"version":8,"request_id":"fix-1"}'
```

A Leader 可直接用 `issue.report` 报告本目标的子单。可选 `reference:{"id":"K-…","revision":1}` 引用已发布的契约。`blocked` 为空表示提示，`consume_wait` 指定解决后自动恢复的等待单。其余等待仍需答复。每个问题单独加锁。后续操作都要带 `id`、`round` 和最新 `serial`。用 `issue list` 查当前值，`issue history` 带 `id` 和可选 `after` 查各轮证据。

| 操作 | 在哪个项目执行 | 额外字段及条件 |
|---|---|---|
| `triage` | B | 可选，用 `note` 登记初步判断，不创建目标 |
| `authorize` 或 `bind` | B | 0 号批准创建目标，或 B Leader 用 `goal` 绑定已有目标。快照项目可由 0 号在授权时指定 `write_paths`。成环时进入 DISPUTED 并保留原锁 |
| `deliver` | B | 目标已由 0 号验收，登记 `release`、`digest` 和 `tests`。快照项目的修复需要[晋升回执](snapshots.zh-CN.md#联合验证和正式版本)，再给出确切的 `revision`、`snapshot_id`，`digest` 为对应内容根。旧提交保留 `commit`。也可提供已确认的 [`delivery_id` 和 `tests`](delivery.zh-CN.md#用交付回执发布修复)，由系统核对修复目标并读出版本和制品摘要。A 暂时保持锁定 |
| `verify` | A | 提供相同 `release`、`digest`、实际 `environment` 和独立就绪子单 `order`。复验与复核均须避开修复参与者，使用交付回执时还须避开交付 Leader 和执行者。复验单不得沿用旧交付、冲突处理单或集成验证单。可在同批创建测试单后用 ref 引用 |
| `resolve` 或 `reopen` | A | 复验成员在 submit 中提供 `observed:{"version":"v1.2","digest":"实际制品摘要","passed":true}` 和 evidence。版本或摘要不符时退回重新加载。独立 Leader 或 0 号验收测试单后填写 `note`，通过才解相应锁。失败需 passed 为 false，重开后新一轮重新授权 |
| `dispute` | 任一方 | 提供 `note` 说明分歧，由 0 号协调 |
| `cancel` 或 `risk` | A | 0 号给出 `note`。取消仍保留锁，明确接受风险才释放对应锁，均不记为修复成功 |

版本核对依赖执行者填写的实测证据和审核，守护进程不会主动连接部署环境。撤权用 A 的 `relation revoke` 加关系 `id`，未结问题转人工。停用前处理完未结依赖并备份整个状态目录。不要在仍有问题锁时降级调度器。

## 查看可用发布，预览使用步骤

这是 [M89](plan-m86-m92.zh-CN.md#m89) 的隔离验证功能。管理入口默认关闭。在隔离环境启动守护进程时设置 `MPA_PUBLICATION_PREVIEW=on` 可启用，移除设置并重启即可关闭。开关不改变现有授权、数据格式或其他关系操作。

本机用户可以通过 Unix 套接字在使用方项目上查询已授权的发布。先从工作看板取得使用方实例、版本和现有定向关系，核对关系的 `from` 与该实例相同。以下两项操作只读，不需要 `request_id`。HTTP 和配对设备没有这两个入口。

```bash
mpa_project relation --name A '{"action":"sources","expected_instance":"使用方实例","relation":"R-替换","purpose":"contract","limit":12}'
mpa_project relation --name A '{"action":"adoption.preview","expected_instance":"使用方实例","relation":"R-替换","purpose":"contract","id":"K-替换","revision":1,"fields":["content"],"version":7,"order_id":"WO-替换","order_version":2,"owner":"8"}'
```

- `sources` 按一条关系列出可用的条目编号、修订和已发布字段名。目录不含字段值。每次最多 32 项，有 `next_offset` 时用作下次的 `offset`。两次查询间发布可能变化，选择时始终使用条目编号与修订。`purpose` 必须是该关系允许的知识类别，取 `contract`、`issue` 或 `development`。报告和回执权限不含知识读取。
- `adoption.preview` 的 `version` 来自使用方看板，`order_id`、`order_version` 和 `owner` 来自同一张工单的 `id`、`version` 和 `owner`。选用已经明确产物与验收要求的在办步骤。系统检查当前执行人和任职，从工单取回产物、范围和验收要求。已改派、已取消或仍在规划的步骤不能沿用原预览。
- 两个项目都要处于活动状态。每次请求都重查方向、实例、模块、适用版本、授权期限和 `ACTIVE` 状态。`fields` 只选本条发布中的 `title`、`content`、`tests`，读取测试还要求 `development`。一条关系不足时不合并其他授权。`missing_fields` 仅列请求中缺失的字段，不返回部分正文。无权使用的关系或已失效的发布返回 `publication_unavailable`。

返回 `preview` 时，`source` 标识来源，`publication` 记录所选修订和字段，`entry` 是供本机用户核对的发布内容，`step` 是拟使用步骤。预览不会保存采用关系、创建等待、向执行人或模型发送资料、批准变更或完成验收。已查看的内容和接收人引用不能替代后续核权。

## 有限委托

不任命总经理也能走完以上流程。L1 可以提议 `issue.authorize`，需本机管理权限确认。单项目设备不能批准跨项目目标。L3 默认关闭，启用时需给出两个项目、有效关系、类别及当前任期。可以按需要指定截止时间。一次任期只委托一条定向关系。仅允许为已报告或重开的对应问题创建修复目标，记录实际操作者和委托人。没有 Git 合并权限。

```bash
mpa_project director '{"action":"appoint","agent":"73","epoch":0,"level":3,"projects":["A","B"],"expires_ms":1893456000000,"delegation":{"provider":"B","relation":"R-替换","category":"schema"}}'
```

用 `mpa_project director '{"action":"manager"}'` 查看当前任期、获授权的工程与关系。撤权使用 `dismiss` 带当前 `epoch`。过期、撤权、任期变化、关系或轮次不符时不能继续执行。

## 复跑两轮修复联调

在仓库根目录使用已登录的 Codex 和 DSH。此测试会向已配置的宿主发送真实模型请求，需允许本机回环 HTTP、Unix 套接字和临时 Git 仓库。它只在显式传入 `--live` 时运行。

```bash
cargo build --locked --release --bins
python3 tests/e2e/live_project_repair.py --live
```

[联调脚本](../tests/e2e/live_project_repair.py)创建两个一次性项目和四个身份。两个 Codex Leader 负责派单和验收，DSH 成员运行回归测试、检索公开契约和提交修复。脚本扮演 0 号，通过公开 CLI 登记关系、报告问题、授权、部署和确认复验结果。A 请求 B 的登录接口，B 回调 A 获取租户。脚本只部署已核对的 JSON 数据制品，原仓库不接收 Agent 提交。

第一次交付只修复普通租户，复验必须发现旧租户仍返回字符串并重开问题。第二次交付修复两个租户。每次部署前用服务当前返回的旧版本尝试复验，必须被拒绝。脚本还检查问题锁期间可执行独立工单、重启后原联调单只恢复一次、发布单仍需审批。任何步骤失败都会让脚本非零退出。
