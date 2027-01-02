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

<a id="version-evidence"></a>

## 隔离验证中的版本采用

仅在隔离副本上，同时设置 `MPA_PUBLICATION_PREVIEW=on` 和 `MPA_VERSION_EVIDENCE=on` 后启动守护进程。下面的管理操作只对本机用户的 Unix 套接字开放。移除任一开关并重启可关闭采用入口。请先阅读[写入版本与回退](storage-preflight.zh-CN.md#开发分支的状态库升级)。

使用方在原有授权下明确选择某个在办步骤。系统从当前工单核对执行人、任职、产物、范围和验收要求，并检查父单的规划、移交和暂停状态。引用固定到该工单修订。其他工单更新看板后仍可核对原引用。改派、更换任职或步骤修订变化时必须重新核权。不能把目录、关注或只读样例当成已采用的版本。

| 具体来源 | 采用前的证据 | 允许核对的字段 |
| --- | --- | --- |
| `knowledge` | 原关系下发布的 `ACTIVE` 知识修订。已有发布可直接引用 | 仅既有投影中的 `title`、`content`、`tests`，测试另需 `development` |
| `supported` | 提供方核对正式版本的原始批准和已成功交付的回执，再通过具有 `receipt` 权限的关系独立声明支持期限。关系的 `applies_to` 对应交付版本，如 `v2`。当前正式版本变化不自动替换仍在支持期内的旧版 | `revision` 和 `digest` 中提供方明确发布的部分 |
| `candidate` | 提供方的当前目标整合已就绪，真实快照、整合选择和输入一致。授权绑定具有 `development` 权限的关系、具体接收步骤、隔离环境标识和输入摘要 | 仅 `digest`，只用于候选联调核对 |

每次写入带本项目的 `expected_instance`、看板 `version` 和新的 `request_id`。同一实例的版本操作重试使用原请求。返回 `recorded` 和对象 `id` 只证明操作已记录，重放不会返回旧正文，也不能证明当前仍可读。这些操作不改变工单或看板版本。

以下命令演示使用方 A 直接采用知识。替换其中的实例、工单、执行人、修订和关系编号。

```bash
mpa_project relation --name A '{"action":"adoption.bind","expected_instance":"使用方实例","version":7,"request_id":"use-1","order_id":"WO-替换","order_version":2,"owner":"8","source":{"kind":"knowledge","relation":"R-替换","purpose":"contract","id":"K-替换","revision":1,"fields":["content"]}}'
mpa_project relation --name A '{"action":"adoption.check","expected_instance":"使用方实例","id":"PA-替换"}'
mpa_project relation --name A '{"action":"adoption.cancel","expected_instance":"使用方实例","version":7,"request_id":"cancel-1","id":"PA-替换"}'
```

对另两类来源，提供方通过 `relation.version.publish` 指定 `relation`、`fields`、`expires_ms` 和 `source`，截止时间不得超过关系期限。使用方在 `relation.adoption.bind` 中沿用上面的工单字段，按下表替换 `source`。提供方可通过 `relation.version.revoke` 带发布返回的 `id` 撤销该项支持或联调授权。

| 来源 | 提供方的 `source` | 使用方的 `source` |
| --- | --- | --- |
| 已确认交付 | `kind=supported`、`delivery_id`、`revision` | `kind=supported`、发布返回的 `id`、所选 `fields` |
| 只供联调 | `kind=candidate`、提供方的 `order_id`、`order_version`、`snapshot_id`、`recipient`、`environment`、`input_digest` | `kind=candidate`、发布返回的 `id`、`fields=["digest"]`、原 `environment` 与 `input_digest` |

`recipient` 是使用方的 `expected_instance`、`version`、`order_id`、`order_version` 和 `owner` 组成的对象。`environment` 是操作者限定的隔离环境摘要，`input_digest` 是选定整合快照的树根摘要，两者均用 64 位小写十六进制。核对候选时还须在 `relation.adoption.check` 的顶层提供这两个值。环境声明不会替代执行时的实测证明。

每次核对都重查来源、字段、期限和具体步骤。关系撤销会先标记直接引用失效。知识进入待复核或被取代时，原采用不会随状态恢复而复活。取消单项采用不影响其他使用方。单独的 `adoption.bind` 只建立引用，不影响工单领取和签收。详见[本地核对协议](../tests/work_queue/projects/adoption.rs)和[候选与正式交付回归](../tests/delivery/version_evidence.rs)。

<a id="required-inputs"></a>

## 把已核对的发布列为工单必要输入

在上述两个开关之外设置 `MPA_REQUIRED_INPUTS=on`，重启后可在本机 Unix 管理接口操作。当前只支持按需 Git 项目中已明确范围、处于 `READY` 的普通根单。每单可指定一个已采用且仍为 `ACTIVE` 的知识修订。适用于本机用户亲自核对授权字段的步骤。这里不向模型传送正文，不证明成员实际读取或运行过材料，也不等待供方工单或本单签收。

1. 用 `relation.adoption.bind` 取得对应工单的采用编号。调用 `relation.input.review`，带上使用方 `expected_instance`、原 `order_id` 和采用编号 `id`。核对返回的负责人、成果、范围、验收标准、修订、所选字段和原值。`replaces` 表示将替换的旧编号。
2. 调用 `relation.input.set`，除上述三个参数外，带上预览返回的 `version` 和 `review_id`，另给新的 `request_id`。操作会推进看板版本。重试相同请求只返回原回执。已生效的限制不依赖开关。
3. `relation.input.get` 只需 `expected_instance` 和 `order_id`。状态为 `unbound`、`active` 或 `requires_review`。过期、撤权、修订失效、采用取消、任职或工作要求改变，都会阻止该单的后续领取、受管操作和签收。已签收的历史保留。单纯领取、提交或其他工单的变动不会改变本次核对。
4. 要换版，先把新修订绑定到同一工单，再核对和设置。要明确取消必要条件，调用 `relation.input.release`，带上当前的 `expected_instance`、`order_id`、`id`、`version` 和新的 `request_id`。已提交的结果须先退回返工。运行中或外部效果不明时，先按原路径收尾或对账。仍可取消工单。关闭开关后仍能在本机查询和解除，既有采用记录保留。

可复查[到期、撤权和换版回归](../src/store/work/relation/evidence/required/tests.rs)与[升级和部分恢复回归](../tests/storage/required_input_writer.rs)。

### 三个项目依次使用同一来源

假设 B 将 A 发布的修订列为工单必要输入。B 的运行实例提交一份新知识，交付验收后，B 审批这份知识并向 C 发布其中的标题。C 再把 B 发布的修订列为本方工单的必要输入。C 只能按与 B 的关系读取标题，不能据此查看 A 的条目、授权或工单。

若 B 撤销与 A 的关系，或第一段授权先到期，C 立即无法读取这份发布，关联工单也不能再领取或签收。限制在 B 复核和通知送达之前就已生效，重启后仍按原运行和修订核对。此时在 C 查询会看到两种不同的状态。

| 在 C 查询 | 此时的结果 | 下一步 |
| --- | --- | --- |
| `relation.adoption.status` | B 的发布尚未被标记失效，本方采用仍可显示 `recorded`。截止时间只对应 C 的直接授权 | 需要读取时用 `relation.adoption.check` 核对，失效时返回 `publication_unavailable` |
| `relation.input.get` | `state` 已是 `requires_review`，已提交的工单仍保留 `order_state=SUBMITTED` | 暂停签收，等待 B 核对，或按本方权限退回返工、改用有效的新修订 |

B 已验收的工单保留历史。若 B 经本地复核用 `knowledge.flag` 将所发布修订标为待复核，C 对应的直接采用会变成 `needs_review`，原因是 `revision_inactive`。通知只唤醒直接使用方。没有依赖 A 的其他修订仍可使用，撤销或取消单项采用不会触发其他工单重跑。

系统只沿生成该修订的运行实例已登记的必要输入核对有效性，不从正文或来源说明推断依赖。手工录入的独立知识、单纯的采用引用、正式版本和候选摘要不参与这条检查。遇到重复的采用编号、超过 64 层上游必要输入，或无法核实原绑定时，停止沿用相关发布。参见[三项目撤权、恢复与隔离回归](../tests/work_queue/projects/adoption/chain.rs)和[较早授权到期回归](../src/store/work/relation/evidence/required/tests/chain.rs)。

### 查看原采用是否需要复核

在原使用方项目中，用采用回执的 `id` 查询。沿用上述两个隔离开关及本机 Unix 套接字限制。省略 `wait_ms` 时立即返回，指定 0 到 30000 毫秒时最多等待该时长。重连或重启后用相同的实例和采用编号重新查询。

```sh
mpa_project relation --name A '{"action":"adoption.status","expected_instance":"使用方实例","id":"PA-替换","wait_ms":15000}'
```

返回原采用编号、使用方工单及修订、截止时间、状态和原因。查询不读取上游正文，不显示提供方、其他使用者或授权明细。

| 状态 | 本机用户可以据此做什么 |
| --- | --- |
| `recorded` | 已登记，尚无永久失效标记且未到期。读取前仍须用 `adoption.check` 核对当前来源、步骤和权限。提供方暂停、候选发生变化或改派等情况仍可能使核对失败 |
| `needs_review` | 原因包括关系撤回 `relation_revoked`、版本授权撤回 `version_revoked`、知识修订失效 `revision_inactive` 和到期 `expired`。停止沿用原引用，在本方工单核对影响。需要其他版本时重新选择并明确绑定 |
| `cancelled` | 本方已取消这条采用。其他引用独立保留 |

失效写入提交后，守护进程只唤醒等待该实例和采用编号的本机查询。到期按记录的期限唤醒，超时也会重查。断开时不会排队转发通知或正文。撤权生效无需等待提醒送达。历史回执、已发送材料和用户选定的正式版本保持原状。参见[撤权与隔离回归](../tests/work_queue/projects/adoption/revocation.rs)。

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
