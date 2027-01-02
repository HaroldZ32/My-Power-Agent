# 工单、按需执行和项目指挥台

**工单（Work Order）** 由 MPA 守护进程保存。用户 0 给项目 Leader 下目标，Leader 给项目成员下子单。Agent 换宿主、下线或换项目时，队列仍保留。每次执行只取一张工单，宿主内部的 Goal 和 TODO 仍由宿主管理。

快照模式使用[一次性工作区](snapshots.zh-CN.md#一次性工作区)，由守护进程收集成果，成员无需操作 Git。正式版本可通过[交付工单](delivery.zh-CN.md)导出到新目录、源码包或本机裸仓库的新分支。也可以[推送到 GitHub 并创建 PR](delivery.zh-CN.md#推送到-github-并创建-pr)。若交付期间[外部基线变化](delivery.zh-CN.md#外部基线变化后重新集成)，可核对外部输入、重新集成和验证，再批准新的交付单。下文关于分支和 Hub 的操作适用于旧模式。换人、知识审核、定向共享和跨项目复验见[项目知识与交接](project-knowledge.zh-CN.md)。

## 本机 0 号入口

需要负责人逐行核对交付或安排另一名成员独立验证时，请参阅[候选文件、差异和复验](candidate-inspection.zh-CN.md)。

查找联系人、区分同名人员和复核角色地址，见[联络目录](contacts.zh-CN.md)。

第一次介入项目请先看[按状态决定下一步](../README.zh-CN.md#agent-0-如何介入)。普通按需团队通过工单交付。常驻团队的负责人另有消息和请示通道。

在交互终端运行 `mpa` 或 `mpa 0` 打开[对话与配置](conversation.zh-CN.md#终端操作)。默认进入本机一对一秘书对话，输入 `/desk` 或 `/project` 可切换到项目工作台（在工作台中按 Ctrl+P 选择项目）。直接输入，Ctrl+N 换行，`/` 跳到工单、证据、团队、请示和提案。按 Esc 浏览，上下键选择，回车操作。在秘书对话中，Tab 打开工作看板，Shift+Tab 进入配置页。浏览时按 R 刷新，按 L 切换语言，I 返回草稿，Q 退出。首页还可键入 `/exit` 后回车或按 Ctrl+C 退出。正常退出会保存当前语言，后台任务继续运行。`mpa --legacy` 和 `mpa 0 --legacy` 保留旧版面板。脚本里无参数的 `mpa` 遇到重定向时显示帮助，`mpa 0` 仍可从标准输入读取指令。

在系统终端执行 `mpa init --local ~/app ~/api` 批量初始化项目。单条命令如 `mpa 0 "status app"` 仍可使用。旧版提案会调用指定宿主，未指定时使用 Codex，提案需要另行批准。网页设备权限按入口单独授予。

`mpa init` 使用 `POST /api/v1/projects` 的 `head_only: true` 选项，只从仓库根目录克隆当前 HEAD 所在分支的历史，不带其他分支或标签。它与 `snapshot: true` 互斥。进阶 `mpa_project new` 的默认工作区检查规则保持原样。

## 从 mpa 进入高级操作

第一次使用请跟随[安装与示例](../README.zh-CN.md)。用 `mpa init` 建好的团队已经完成了下面的建项目、创建身份、任职和指定 Leader。无需重复操作。要查看这些项目的详细记录，使用同一状态目录。

```sh
export AGENT_CHANNEL_STATE_DIR="$HOME/.local/state/my-power-agent"
mpa_project list
```

若之前设置过自定义目录，请保留原值。`mpa_agent list` 的常驻职位和按需团队分开记录。按需成员请查看 `mpa status`，或用 `mpa_project work --name 项目名 '{"action":"list"}'` 查看 `seats`。

同一编号可能先后由不同成员使用。`mpa status` 和终端工单详情只在该单的 `owner_verified` 为 `true` 时显示现任成员姓名。若显示“历史编号 #2 · 身份未核实”，表示归属证据不足或旧版服务未返回核验结果。请先核对交接记录。明确改派未结子单后，即使编号相同，也只更新该单的归属，已关闭的旧单仍保留历史编号。

## 按姓名找人和改名

在本机使用 `mpa_agent people` 查看姓名、编号和职位。快速组队时自动分配英文姓名。已有自定义名称优先保留。秘书有自己的姓名，总经理沿用任职人员的姓名。切换项目、运行环境或职务不改名。

```sh
mpa_agent people Ethan
mpa_agent people '#123'
mpa_agent rename 123 'Ethan Chen'
```

完整姓名优先于短名，同名时先核对编号。改名预览后输入 `y` 确认。`--json` 模式只取预览。显示名最多 64 个字符，不接受控制字符。改名不改变内部标签、身份、凭据、记忆目录和已留存的署名。新会议创建时固定姓名。编号回收再用会产生不同的身份代次。

本机管理端经 UDS 调用 `POST /api/v1/people`，`list` 和 `resolve`（`query`）返回 `people.v1` 能力。`preview_rename` 提交 `id` 与 `display_name`。用户核对后给返回的 `apply` 补上唯一 `request_id` 原样提交。重试沿用请求号，身份或姓名修订变化时重新预览。远程设备不能使用此接口。

## 查看人员负载

本机运行 `mpa_agent availability`。可指定待补员的项目、职位和宿主。以下命令分别查看全员状态、为 app 筛选 Pi 工程成员。

```sh
mpa_agent availability
mpa_agent --json availability app member pi
```

| 状态 | 含义 |
| --- | --- |
| `ineligible` | 不能担任所选职位，查看 `reason` 处理常驻任职、管理任期、已有席位或宿主要求 |
| `running` | 存在未收尾的工程或会议 Run。`finishing` 为真表示已有结果，仍占用执行名额 |
| `scheduled` | 有排队、等待、阻塞、待审、会议或需要成员答复的事项 |
| `shareable` | 已有按需任职，当前没有未了工作 |
| `idle` | 没有任职或工作。选择后仍需检查宿主和模型 |

使用本机 `POST /api/v1/people`，先从 `list` 检查 `people.availability.v1`，再发送 `{"action":"availability","project":"app","role":"member","harness":"pi"}`。职位可选 `leader` 或 `member`。可附 `expected_instance` 固定项目，选择 `model` 或用 `profile_id`、`revision` 引用实例。省略模型时按既有默认设置解析。`candidates` 只列可选编号，`people` 解释每个人的资格与当前负载，`appointments` 分项目给出职责和宿主证据。管理与常驻职位不进入工程候选。`meetings` 包含进行中的会议，不能与 `active` 相加。查看人员不启动宿主，也不运行推理。

`observed_ms` 和 `observation` 标识本次观察。对同一筛选条件带 `expected_observation` 可检查变化。用户为目标项目选择人员后，将其 `review` 原样放进本机 `join` 请求的 `person_review`，保持项目实例、职位、宿主和模型选择不变，同时传入板版本和唯一请求号。身份、任职、模型或跨项目排期改变时重新核对。按需加入和任命 Leader 仍是两项操作。全局名单只通过本机套接字提供。

模型单列 `model_state`。未配置、宿主默认、已配置但未核实、实际观测、观测不符和不可用分别显示为 `unconfigured`、`host_default`、`unverified`、`observed`、`mismatch` 和 `unavailable`。已有观测只对应当时的宿主、模型与实例修订。私有来源缺失时重新导入并复核绑定，不能依赖默认登录。

## 手动配置独立项目和网页服务

以下示例适用于需要自己指定 Agent 编号、宿主和 HTTP 端口的用户。请准备安装好的程序、一个有初始提交的干净 Git 仓库和已配置的宿主。下例假设使用新状态目录、空闲的 Agent ID 和新项目。在两个终端中使用相同的 `AGENT_CHANNEL_STATE_DIR`。先在终端一启动守护进程，只有使用网页时才需要 HTTP 端口。

```bash
export AGENT_CHANNEL_STATE_DIR="$HOME/.local/state/mpa-demo"
agent-channel --state-dir "$AGENT_CHANNEL_STATE_DIR" serve --admin-http 127.0.0.1:8790
```

在终端二配置项目。完成 `spawn` 后，按需职位使用 `join`，常驻职位使用 `hire`。不要给按需运行的 Agent 额外启动独立宿主。

```bash
export AGENT_CHANNEL_STATE_DIR="$HOME/.local/state/mpa-demo"
mpa_project new --name demo --location /path/to/repo
mpa_agent spawn --name lead --id 71
mpa_agent spawn --name engineer --id 72
mpa_project work --name demo '{"action":"enable","version":0,"request_id":"init"}'
mpa_project work --name demo '{"action":"join","agent":"71","harness":"codex","version":1,"request_id":"a71"}'
mpa_project work --name demo '{"action":"join","agent":"72","harness":"codex","version":2,"request_id":"a72"}'
mpa_project work --name demo '{"action":"leader","agent":"71","version":3,"request_id":"lead"}'
mpa_project work --name demo '{"action":"create","outcome":"修复空输入错误并补回归测试","scope":"parser","acceptance":"给出提交和测试结果","version":4,"request_id":"parse"}'
mpa_project queue --name demo
mpa_project work --name demo '{"action":"automatic","on":true,"version":5,"request_id":"go"}'
```

最后一步允许调用实际模型并在托管工作区执行任务，可能产生费用。设置 `MPA_HOST_MODE=off` 会关闭自动执行器。运行期间可以查队列、原始证据和等待原因。

```bash
mpa_project work --name demo '{"action":"list"}'
mpa_project work --name demo '{"action":"history","after":0}'
mpa_project director '{"action":"projects","agent":"71"}'
mpa_project director '{"action":"inbox","project":"demo"}'
```

## 可重试的建项

需要在中断后继续同一次建项时，从第一次请求就带上 `--request-id`。路径可以是相对路径或指向项目根目录的链接。守护进程按用户、解析后的来源目录和请求 ID 查重。先检查要导入的内容，排除凭据、私有配置和运行状态。

```bash
mpa_project --json new --name demo --location /path/to/repo --request-id demo-create-1
mpa_project --json imports
```

空目录或普通目录仍会初始化 Git 并生成首次提交。已存在的仓库需要干净的工作区，明确选择 `--snapshot` 会暂存和提交本地修改。初始化和显式快照的提交中会写入 `MPA-Import` 操作标记。指定请求 ID 的流程在仓库根目录执行，拒绝仓库内的普通子目录、链接的 Git 目录和来源不明的既有 Hub。未带请求 ID 的旧建项命令同样拒绝仓库内的普通子目录，防止快照误提交父仓库的改动。旧命令不能用来恢复已登记的建项。

带请求 ID 的导入在检查和暂存时沿用守护进程用户的 Git 忽略规则，包括 `core.excludesFile` 或默认的 `$XDG_CONFIG_HOME/git/ignore`（未设置时为 `~/.config/git/ignore`）。只读取有效的忽略文件路径，提交时仍禁用用户钩子。忽略规则不影响已经跟踪的文件。请先检查已暂存的内容。

成功时返回 `state=created`、`operation_id`、`project_uid`、创建当时的 `project` 和 `receipt.source_commit`。同一请求只返回首次建项回执。当前进度另用 `mpa_project status --name demo` 查看。改名或改变 `--snapshot` 选项会触发 `request_id_conflict`。同名项目被删除再创建后，旧请求返回 `stale_project_instance`。

`mpa_project imports` 列出未完成的建项。`initializing` 表示首次提交尚待确认，`ready` 表示来源已固定，正在等待 Hub 或数据库登记。用原始参数重试，会核对提交标记或已发布的 Hub，再补办能够确认的步骤。发现 `project_import_needs_reconciliation` 时保留现场和操作 ID，核对用户后续提交与原来源。不要删改操作表、覆盖 Hub 或用其他请求 ID 强行恢复。管理 API 在 `/api/v1/project-imports` 接受 POST 建项请求和 GET 未完成记录查询。旧服务不支持这个入口，客户端会直接报错。

## 核对 Git 成果

旧的 `mpa_project apply --name demo --branch mpa/agent-71` 只指定了来源分支。它没有固定来源提交、目标仓库、完整目标引用和预期旧提交。升级后客户端会在本地拒绝此命令。旧客户端向新服务发送同类请求时，无可用授权返回 `git_grant_required`，有旧授权仍会收到 HTTP 409 和 `git_apply_target_required`。拒绝不会消耗授权。重新授予 `--grant-git-once` 或 `--grant-git-branch` 也无法补足这些字段。

成果仍保存在项目的 Hub。运行 `mpa_project status --name demo` 查找 `Hub Git`，从工单证据核对获准的完整提交。在原项目以外的新目录检查它，避免切换或修改当前工作区。下面的示例只在副本里创建交付分支。

```bash
hub=/absolute/path/to/workspaces/demo/hub.git
approved=替换为已核对的完整提交哈希
review=$(mktemp -d) &&
git clone --no-local --no-checkout -- "$hub" "$review" &&
test "$(git -C "$review" rev-parse --verify --end-of-options "$approved^{commit}")" = "$approved" &&
git -C "$review" switch -c delivery/demo "$approved"
```

将结果合入原仓库前，还需人工核对目标分支及其当前提交。请在删除项目之前保留需要的副本。初始化是另一项操作，`mpa_project new` 遇到普通目录会初始化 Git 并提交，显式指定 `--snapshot` 还可能在原仓库暂存并提交本地修改。

### 把已核对的提交交到一个新分支

需要本机管理权限。先生成一条待确认记录。这一步只读取项目和两个仓库，在守护进程的数据库登记请求。

```bash
mpa_project --json apply --name demo --branch mpa/agent-71 \
  --target-ref refs/heads/delivery/demo-1 --request-id demo-delivery-1
```

交付时按真实的 Git 提交祖先检查对象完整性。替换引用和 `info/grafts` 不会改变检查结果。若提示 `git_incomplete_history`，先从可信副本恢复缺失的对象，核对来源和目标后再继续。

核对返回的 `project_uid`、`binding.repository`、`repository_id`、`hub_id`、`source_commit`、`checkout`、`checkout_commit`、`target_ref` 和 `operation`。新建分支时 `expected_old` 为 `null`，表示目标必须不存在。来源应与人工核验的提交一致。仅在确认这些值后，再分别执行批准和写入。下面的占位值来自同一份核对记录。

```bash
op=已核对的操作ID
digest=已核对的完整摘要
mpa_project apply --name demo --operation-id "$op" --approve "$digest"
mpa_project apply --name demo --operation-id "$op" --execute
mpa_project apply --name demo --operation-id "$op" --status
```

确认后仍可在发出写入前用 `--revoke` 代替 `--execute` 撤销授权。检查结果时只把 `state=applied` 和 `receipt.commit` 当作成功凭证。断线后用同一操作 ID 查状态。用 `mpa_project apply --name demo --in-flight` 可找回所有已预占和待核对的操作 ID。也可原样重发准备请求，同一项目实例、用户和请求 ID 会返回已有记录。替换分支或操作会收到 `request_id_conflict`。目标或来源有变化时先核实，撤销原授权，换请求 ID 重新确认。

| 状态 | 后续操作 |
|---|---|
| `pending` | 仍需人工核对和批准 |
| `approved`、`reserved` | 尚未发出写入，可以撤销。预占后中断可用原操作 ID 恢复 |
| `issued` | 结果待核对。同一目标不能再发起写入，项目暂时不能删除。`--status` 会用目标提交和包含操作 ID 的引用日志核对。证据不足时保留记录和仓库，不能改库解锁 |
| `applied` | 相同 ID 只返回原回执。即使事后删除了分支也不会重建 |
| `failed`、`revoked` | 未提交目标更新。核对失败原因后用新的请求 ID 准备 |

新建交付分支时，若已确认的检出提交在隔离仓库中可见且原仓库拥有完整历史，传回原仓库的对象包会排除这部分已有内容。更新引用前还会核对目标提交所需的对象。出现 `git_incomplete_history` 时先修复缺失的对象并核对操作状态。隔离校验仍需为完整来源历史预留临时空间。

合入已有分支需要单独准备和确认。在第一条命令中指定 `--merge --target-ref refs/heads/integration` 和新的请求 ID，核对 `operation=merge` 与 `expected_old`。合并在隔离的裸仓库内生成双亲提交。冲突、目标正被检出、检出状态改变、分离 HEAD、符号分支、关联工作树或本机 Git 不支持所需事务时都会停止。可先用前面的独立副本导出成果。此入口不会切换检出分支、改动暂存区、向外部远端推送或运行用户的 Git 钩子。对象写入和引用更新分开，引用未提交时仍可能留下未被引用的 Git 对象。

管理客户端向 `/api/v1/projects/{name}/git-operations` 发送 POST 请求，使用 `action=prepare` 和 `request_id`、`branch`、`target_ref`、`operation`（`create_branch` 或 `merge`）。其余动作 `approve`、`execute`、`status`、`revoke` 都需 `operation_id`，只有 `approve` 还要 `digest`。`action=in_flight` 可列出尚未核销的预占和待核对操作。限定项目的配对设备和 Agent 无权调用这个管理入口。每次写入只使用该操作自己的批准。

### 在工单历史中核对操作

用 `mpa_project work --name demo '{"action":"history","after":0}'` 查看本项目的 `project.import` 和 `git.apply` 记录。前者来自带请求 ID 的建项，后者来自已确认成功的回写。返回的 `response` 与原回执相同。重复查询、重发或补收尾不会再添一条。回执登记不改变工单状态或看板版本。

`git.apply` 的 `matching_runs` 只列出本项目中记录了相同来源提交的已结束 Run 和工单 ID，最多返回最近 50 个，超出时 `matching_runs_truncated` 为真。这个列表便于查证提交来源。工单验收结果和用户授权分别以工单状态、审批记录为准。

## 工单操作

在秘书首页按 F6 进入项目，选择已提交的普通文字根单和「验收通过」，核对原成果后按 Y 确认，按 E 可补写意见，Esc 取消。验收会解除等待该结果的依赖，已有调度可能计费。文件交付、正式版本和退回修改仍需按原流程核对并填写意见。

`mpa_project work --name demo JSON` 等价于向 `/api/v1/projects/demo/work` 发 POST 请求。写入传入列表顶部的 `version` 和自己生成的唯一 `request_id`。领取和收尾也会变更版本。断线时原样重试，改动请求内容要换 ID。遇到 `stale_work_version` 时先刷新并核对目标。保留前缀 `internal:` 供守护进程使用。

常驻宿主启动、项目恢复或丢失事件时，服务按当前任职补查可开始、需接续或待负责人处理的外置工单。提醒不包含任务正文。成员通过 `project_plan` 的 `work` 操作重新查看看板，接续自己的 `RUNNING` 工单时不要再次领取。换任后由现任负责人处理待审子单。

常驻成员的工单写入回执绑定提交时的人员身份和工程实例。换人复用编号后，即使已明确改派给新人，也不能重放前任的请求。旧版本缺少身份证据的成员回执仍在工程历史中，重放时返回 `request_id_conflict`。先查看历史和工单当前状态，确认仍需操作时再用新请求号办理。管理员原有的请求可继续原样重试。

| 操作 | 字段和效果 |
|---|---|
| `create` | `outcome`、`scope`、`acceptance` 必填。用户工单自动归 Leader。Leader 创建子单还要给出 `parent` 和成员 `owner` |
| `draft:true`、`publish` | 草稿暂不执行。用 `publish` 加 `id` 发布 |
| `depends_on` | 创建时填写已有同级工单 ID 数组。仅 `ACCEPTED` 解锁。[快照项目](snapshots.zh-CN.md#组合候选)会先为多依赖工单生成组合输入。相同写入范围的未结子单须有依赖顺序 |
| `hold`、`release`、`approve` | 创建时可带 `hold:true` 和 `approval:true`。用工单 ID 解除手动锁或由用户通过审批。各锁独立 |
| `move` | `id`、`position`，从 1 开始的项目内位置。调度时跳过锁定项，不打断当前执行 |
| `start`、`wait`、`submit` | 负责人领取、等待答复或提交。等待需 `note`，提交需 `evidence`，代码交付应另附完整 `commit` |
| `answer`、`accept`、`rework` | `id` 和 `note`。答复等待项、验收或退回。Leader 审成员，用户审 Leader。换任后不能自验，用户可接手复核。仅本机收件箱提供 `text_acceptance` 的普通文字根单，明确验收时可原样带回该引用和 `expected_instance` 并省略 `note` |
| `staffing.request` | 仅限当前 Leader 在运行中的主单回包里申请增员。主单退回返工后可在新一轮申请，前次交付仍可查。相同需求沿用原申请及决定 |
| `revise` | `id`、新 `outcome` 和 `acceptance`。列出重新打开的工单及下游，历史保留。不覆盖正在执行的工单。修改范围和依赖请取消后重新发单 |
| `retry`、`cancel`、`reassign` | 失败后确认工作区才重试。取消不解锁下游。Git 和快照复验单绑定复验人，换人须[重新发起复验](candidate-inspection.zh-CN.md#安排另一名成员复验)。改派其他未结子单用 `id` 和 `owner`，由用户或项目负责人指定在任的非负责人。旧单缺少可靠身份时可在核对后指定同号成员。需先等在途 Run 结束。改派会把子单转为 `READY`，已有执行授权可能立即生效 |
| `automatic`、`priority` | `on:false` 停止新领取。项目 `priority` 从 0 到 100，值大优先，同级按最近领取记录轮转 |
| `join`、`leader`、`leave` | `agent` 为正整数字符串。加入或更新任职需 `harness`，可带 `model`。交接前先停止新领取并等活动 Run 结束，卸任后才能离开 |
| `leader.preview` | 传 `agent` 和 `expected_instance`，只读列出拟任者待移交的子单和候选人。确认后可在同版 `leader` 请求中附 `expected_instance` 和 `transfers:[{"id":"WO-…","owner":"…"}]`，任一目标不合法则全部回滚 |

未指定接手人时，子单显示 `assignment_required`。新 Leader 收到主单后可改派，0 号也可以直接指定。团队没有其他成员时由 0 号先补员。升任前本人已提交的子单由 0 号审核，禁止自己验收。

等待答复的工单会显示 `question_id` 和最近 16 轮 `questions`，更早的操作保存在工程历史里。答复可显式传入 `question_id`。Leader 的批量答复只对本轮领取时看到的具体问题和版本有效。遇到 `stale_child_question` 时整批动作作废，原问题和有效答复保留。重读当前问题后再继续，调度仍遵守原有授权和预算。

改派时核对 `handover` 中的交付 Run、版本、证据及提交或快照。新交付未附共享交接说明时，系统会从本次公开证据生成交接，未说明的剩余工作和复验方法标为未知。上一份说明以 `previous.historical=true` 标记，仅供查阅。个人记忆中的停点不会转交给接手人。

例如，用户验收已提交的目标工单时，用实际 ID 和最新版本替换示例值。

```bash
mpa_project work --name demo '{"action":"accept","id":"WO-替换","note":"复核测试通过","version":16,"request_id":"review-1"}'
```

## 为具体目标开会

在项目对话用 `/tasks` 打开根目标详情。选择「在工程中核对」，返回工程后选择「为此目标开会」。设 `meeting_first=true` 可要求实施前讨论，`meeting_decision=true` 单独保留拍板权。省略时不从目标或验收文字推断。已开会议按会议规则处理。常驻团队从信箱获取本人席位的会议通知，重连后可补读。

[会议指南](meetings.zh-CN.md)说明参会名单、预览、按轮报到、只读发言及跨设备决定。按需团队的参会人只在实际执行时占用一个 Run。如有待切换的模型实例，在对应 Run 收尾后生效。项目手动队列和暂停仍然有效。工单的 `meeting_waits` 逐项列出等待中的会议，`decisions` 提供获准的摘录。不能用普通答复、验收或重试解除会议等待。未决问题需在[共享对话](conversation.zh-CN.md#设备参与会议)决定，或者本机明确接手。

## 修改原工单

用 `/tasks` 打开工单详情。在底部选择「在工程中核对」并按 Enter，返回工程后再按 Enter 查看该工单可用的操作。回答负责人的问题用「答复任务」，需要补充已交付结果时用「退回修改」。**目标本身或验收标准变了**，可以用以下高级操作修改原单。「添加任务」 会另建任务。

先在系统终端停止新领取并检查状态。以下命令以按需项目 `app` 为例。已有自定义状态目录时请沿用它。

```sh
export AGENT_CHANNEL_STATE_DIR="${AGENT_CHANNEL_STATE_DIR:-$HOME/.local/state/my-power-agent}"
mpa -p app stop
mpa_project work --name app '{"action":"list"}'
```

找到 `orders` 中要修改的 `id`，确认相关任务、子任务和下游任务已结束当前执行。查看 `active_runs` 可以核对仍在执行的工单。把示例中的工单号和 **列表顶层** `version` 换成实际值。每次新的修改都要使用新的 `request_id`。

```sh
mpa_project work --name app '{"action":"revise","id":"WO-替换","outcome":"首页先适配手机端，保留桌面布局","acceptance":"提供手机端和桌面端的验证结果","version":12,"request_id":"homepage-mobile-1"}'
mpa -p app status
```

检查返回的 `affected`。修改会重新打开目标及依赖它的下游工单，清除这些工单当前显示的结果、提交和备注，历史记录保留。草稿仍为草稿。遇到 `active_work_run` 请等待相关执行收尾。出现 `stale_work_version` 时重新读取列表，核对变动后再决定。确认整个队列可以继续并接受模型调用费用后，才运行 `mpa -p app start`。

## 秘书、总经理和设备

本机用户可以通过[秘书直办](secretary.zh-CN.md)完成导入、组队和下单。项目 `/ask` 在本次授权范围内只读查询。需要提交工作建议时，打开项目助手，核对接收端和本轮资料，再逐项选择是否提交。

`mpa_project director JSON` 对应 `POST /api/v1/director`。旧版 `ask`、`advise`、`refresh` 仅在原权限仍有效时按原请求号和内容重读已有回执。新请求返回 `upgrade_required_use_project_assistant`。回复正文不会生成操作。可在收件箱查看已有提案和记录。

```bash
mpa_project director '{"action":"inbox","project":"demo","after":0,"after_entry":0,"after_report":0}'
```

检查返回的提案原文和版本后，使用实际的 `seq` 作决定。拒绝用 `approve:false`。同一决定可重试，已处理的提案不能反向操作。秘书可以拟定工单操作及对常驻 Leader 请示的文字答复，不能授予 Git 权限。原始报告、决策和工作记录的分页游标分别是最后一条报告的 `id`、条目的 `seq` 和 `history.cursor`，每页各 50 项。

```bash
mpa_project director '{"action":"decide","project":"demo","seq":2,"approve":true}'
```

总经理使用单独的空闲 Agent。先查询当前任期 `epoch`，任免时必须匹配。秘书新任命默认提议全组织协调。管理接口用 `scope` 明确覆盖现有和后续项目，也可改用 `projects` 限定到指定项目实例。指定期限时使用 Unix 毫秒。下面的示例使用一天有效期，任期从 0 开始。

```bash
mpa_agent spawn --id 73 --name manager
mpa_project director '{"action":"manager"}'
until_ms=$(( ($(date +%s) + 86400) * 1000 ))
mpa_project director "{\"action\":\"appoint\",\"agent\":\"73\",\"epoch\":0,\"scope\":\"organization\",\"expires_ms\":$until_ms,\"level\":1,\"watch\":true}"
mpa_project director '{"action":"coordination.list"}'
mpa_project director '{"action":"dismiss","epoch":1}'
```

L0 只观察，L1 可以提供建议，均不能代为派单。L2 在授权项目内可调整就绪工单顺序、暂挂就绪工单、要求已提交的子工单返工。一对一对话中的[项目委托](secretary.zh-CN.md#让总经理安排项目)还可由总经理安排目标和工单，给现有成员分工。新增任职由用户决定。任免会撤销旧任期的待批提案。`watch:true` 在阻塞情况变化时请求分析。L3 可单独委托限定范围的跨项目修复目标，默认关闭。

总经理审查使用配置的专属宿主和当次身份。排期冲突只可通过 `manager_submit` 建议等待、按给定候选调序或另行审查人手。跨项目问题只可建议等待或选择当前获准的待处理问题。执行前重新核对任期、权限、问题与看板版本。旧提案出现 `status=stale` 时请查看最新看板，通过当前入口重新提议。旧 `refresh` 字段仅为兼容已有回执保留。

**W26 同项目单次调序试验。** 在隔离实验中以 `MPA_MOVE_ONCE=on` 启动守护进程，默认关闭。已有排期冲突且同一项目内有两位已任职人员分别负责的两项就绪新工作时，在任 L2 经理的本轮工具可获得 `manager.move_once.v1`。经理可显式选 `move_once`，让给定的另一项工作在该项目下一次普通领取时优先。原 `move` 仍按既有授权改变看板次序。没有经理回复时正常领取继续进行。

先按原优先级和轮转选项目，再核对任期、实例、权限、两项工作、任职、人员占用和宿主。两项都必须未领取过。单次调序不改看板顺序、长期优先级、目标、人员或模型，不授予派工和跨项目排序权。撤换经理、任期届满、相关状态改变或重启会使旧选择失效。停用开关后重启即可退出试验。已经领取的工作继续走原有权限和恢复流程。

通过 `coordination.receipt` 和原 `problem` 查询。收到 `suggestion` 只说明已记录选择。只有领取事务提交后，回执才会显示 `applied`、`automatic_once` 和对应 `attempt`。查回执不能再次生效。另开 [W25 观测](daily-baseline.zh-CN.md#W25-普通工单离线排期)时，原队首保留在 `heads`，实际提前领取的工作另列为 `move_once`。离线额度池和限流证据不进入此执行入口。

**W26 跨项目单次调序试验。** 独立开关 `MPA_CROSS_PRIORITY=on` 默认关闭。本机用户可在 `/coordinate` 中将两个指定项目实例争用同一人的一次领取顺序委托给在任 L2 经理，也可随时撤销。经理通过原核对入口指定优先实例，建议与授权可按任意顺序到达。只有领取提交后才会消费授权。见[操作与撤回说明](manager-coordination.zh-CN.md#W26-跨项目优先领取一次)。

网页通过守护进程的 `/desk` 接入[项目对话](conversation.zh-CN.md)。共享输入框仅发送消息或添加待办。模型咨询在独立的「项目助手」中核对接收端与本次范围。以下旧设备接口限原提案令牌使用，网页不再提供切换入口。

旧版设备的工单历史每页至多 50 项，仅含序号、时间、操作人和动作名。分页仍使用 `history.cursor`。请在管理端查看完整请求与回执。提案设备的工单板不含交付单列表或准备单的交付关联。需要核对交付时，另用[项目对话的交付权限](conversation.zh-CN.md#核对交付)。

```bash
mpa_project director '{"action":"pair","project":"demo","label":"laptop"}'
```

在客户端执行 `ssh -N -L 8790:127.0.0.1:8790 user@server`，打开 `http://127.0.0.1:8790/desk`，填写项目名和设备令牌。刷新可补读。服务端执行以下命令撤销设备，或用同一标签重新配对。保持 HTTP 仅监听回环地址。

```bash
mpa_project director '{"action":"unpair","project":"demo","label":"laptop"}'
```

## 查看和更换运行环境

使用本机管理入口查看当前工程的 Run。常驻会话、个人记忆和外部交付各自保留原记录。下面的 `app`、Agent ID、版本和项目实例值需替换为当前工程的实际值。

```sh
mpa_project work --name app '{"action":"list"}'
mpa_project work --name app '{"action":"run.history","after":0}'
mpa_project work --name app '{"action":"run.history","order_id":"WO-替换"}'
mpa_project work --name app '{"action":"run.history","run":"替换为本次执行的ID"}'
```

`run.history` 按领取顺序每页最多 8 条。用最后一条的 `seq` 作为下次的 `after`。跨请求保存列表中的 `instance`，后续可传入 `expected_instance` 避免同名项目重建后查错对象。正在运行时可用 `active_runs` 中的 `id` 复查同一行。

| 记录 | 如何核对 |
|---|---|
| `claim` | 领取事务保存项目实例、工单修订和验收条件、依赖版本、快照基线、输入和正式版本修订，以及 MPA 包版本、写入版本、配置的宿主及模型 |
| `host` | 每次重新启动宿主并读取握手结果，记录传输方式、版本、适配器能力和进程管理情况。ACP 的 `agent_version` 可与安装包版本不同。旧 Hub 工作区还记录交给宿主前的 `workspace_commit`。它只表示当时的 Git HEAD，未提交改动需另查工作区 |
| `session` | 记录宿主实际报告的模型。若明确报告与请求不符，会在发送工单前拒绝，并保留符合格式的报告。缺少实际报告时显示未知。模型提供方的构建版本仅在宿主明确提供时记录 |
| `mcp_protocol` | 本次 Run 的工具服务器首次列出工具时报告协商的 MCP 版本。这项诊断不授予任何权限 |
| `ended_ms` | 未完成收尾时为空。旧 Run、未走到相应阶段或宿主未报告的信息显示为 `null`，不会用今天的配置补写 |

### 让下一次执行使用新模型

按需团队的本机用户可调整现有席位。先从 `list` 取得项目实例和看板版本。用新的请求 ID 指定宿主和模型。使用 `null` 表示采用宿主默认模型。模型标识需以英文字母或数字开头，可含 `_.:/-+`，最长 160 字节。凭据和服务地址在宿主自己的私有配置中管理。

```sh
mpa_project work --name app '{"action":"runtime.set","agent":"72","harness":"pi","model":"provider/model","expected_instance":"替换为项目实例","version":24,"request_id":"switch-72-1"}'
```

- 空闲时直接更新席位。已有执行时，回执 `after_run` 标明生效前要完成的 Run，看板的 `pending_runtimes` 显示待生效设置。当前执行仍使用原宿主、模型和验收条件。新设置和当前 Run 的收尾一起提交，包括重启后中断收尾的情况。重复提交原请求会返回原回执。要替换待生效设置，请重新读取看板版本并使用新请求 ID。
- 同一 Agent 在其他项目的设置保持原样。更换模型不会重派已验收成果，也不会打开已关闭的自动执行。显式报告不兼容的 ACP 版本或拒绝选择目标模型时，先查看工单诊断和 Run 记录，修正配置后再按原单重试。快照项目仍需满足[一次性工作区](snapshots.zh-CN.md#一次性工作区)的宿主要求。
- 宿主的上下文和授权不会随 Run 重用。交接依据是已保存的工单、版本、依赖和可见的项目知识。查看[秘书持续服务与工程升级恢复](continuity.zh-CN.md#工程如何跨版本接续)了解宿主丢失时的处理方法。

### 模型实例和团队批次

在本机打开 `mpa`，从配置页选择项目和「实例与批量配置」。[键盘操作](conversation.zh-CN.md#实例与批量配置)与以下命令共用本机 Unix 套接字。配对设备、HTTP 管理和 Agent 工具不能提交模型批次。配置团队使用的宿主模型与记忆设置相互独立。

先用 `mpa models` 查询本机目录的 `version`、`profiles`、`defaults` 和 `capabilities`。以下命令对应 `POST /api/v1/models`，示例中的版本需按上一步的结果替换。只填写显示名、稳定 ID、宿主和模型标识。不要在名称或模型中填写登录材料、私有路径或服务地址。

```sh
mpa models '{"action":"create","profile_id":"daily","name":"日常","harness":"pi","model":"provider/model","version":0,"request_id":"daily-1"}'
mpa models '{"action":"references","profile_id":"daily"}'
mpa models '{"action":"default.set","harness":"pi","profile_id":"daily","revision":1,"version":1,"request_id":"default-1"}'
```

- `get` 和 `references` 可指定历史 `revision`。编辑用 `edit`，保留 ID 和宿主，带上当前修订、名称、模型、目录版本及新请求 ID。编辑产生新修订，已选的修订保持不变。核对引用后选择受影响的席位重新预览。重发同号同参请求可查原回执，同号改参会报冲突。
- `disable`、`enable`、`delete` 都带上实例 ID、当前修订、目录版本及新请求 ID。停用会阻止选择和后续领取，已领取的 Run 保留原输入。删除前先解除当前、待生效、其他宿主偏好、默认值和建队模板引用。删除保留历史，ID 不复用。
- 全局默认按宿主保存。项目默认在 `default.set` 加上 `project`、`expected_instance` 与 `role`（`leader` 或 `member`）。清除默认值时传 `"profile_id":null` 并去掉修订。查看项目 `list` 的 `runtime_defaults` 可核对建队来源。新席位省略模型时，先用项目角色默认，再用全局默认，最后用宿主默认。显式 `model:null` 直接使用宿主默认。已有席位的旧式 `join` 覆盖仍可清空模型。秘书模板可指定 `profile_id` 和 `revision`，或用 `inherit:true` 继承默认值。旧模板保留原选择。
- 按需项目支持 `runtime.batch.v1`。从项目 `list` 取 `instance` 和看板 `version`，与目录版本分开使用。每个项目的批次单独预览、提交。下例需要相应宿主已安装且席位已存在。

```sh
mpa_project work --name app '{"action":"runtime.preview","expected_instance":"替换为项目实例","version":24,"changes":[{"agent":"71","profile_id":"daily","revision":1},{"agent":"72","harness":"dsh","model":null}]}'
mpa_project work --name app '{"action":"runtime.batch","expected_instance":"替换为项目实例","version":24,"changes":[{"agent":"71","profile_id":"daily","revision":1},{"agent":"72","harness":"dsh","model":null}],"preview":"替换为预览返回的摘要","request_id":"apply-1"}'
```

`effects` 列出各席位的旧值、原待生效配置、目标、来源和 `after_run`。每批提交 1 至 256 个明确 ID，不接收角色通配符。名单、版本、预览内容或目标修订过期时整批拒绝。成功只推进一次看板版本。空闲席位立即生效，忙碌席位在指定 Run 收尾后切换。查看 `pending_after`、`runtime_errors` 和 `runtime_observations` 可核对延迟生效、无法启动的原因和最近一次报告。`run.history` 的 `claim.profile_id` 和 `claim.profile_revision` 固定领取时的选择，`claim.revision` 仍表示快照项目的正式版本。宿主没有报告时实际模型未知。

要使用不同登录，请先在本机[导入来源](harnesses.md#为模型实例导入私有来源)。在实例 `create` 或 `edit` 请求中原样传入导入回执中的 `source_ref` 对象，其中只有 `source_id`、`revision` 和 `kind`。编辑时省略沿用原来源，显式传 `null` 恢复宿主登录。不要给席位或工单直接传来源。运行历史的 `claim.source_ref` 只记录引用，同名的新来源不会替代缺失的旧来源。

只传 `agent` 和 `harness` 可恢复本次任职在这个项目对该宿主的选择，未选过则解析默认。加 `inherit:true` 可跳过历史偏好、重新解析默认。已绑定实例失效时需明确替换。改为 `{"agent":"72","cancel_pending":true}` 预览并撤回当前待生效项。已生效的设置用新批次恢复。清除未使用的宿主偏好可用 `runtime.forget`，传 `agent`、`harness`、`expected_instance`、看板 `version` 和新 `request_id`。离任会清除个人的项目偏好。

#### 推理强度和生效时机

本机目录声明 `runtime.effort.v1` 后，可给直接选择或模型实例的 `create`、`edit` 请求加 `effort`。只使用同一来源、宿主、型号和角色的发现结果。例子中的 `high` 仅在该模型列出此档时可选。

```json
{"agent":"72","harness":"codex","model":"sample","effort":"high"}
```

同一配置省略字段保留显式设置，`null` 恢复默认。换模型或来源需复核旧档位。AGY 同时传发现返回的完整原生变体，恢复默认时使用同组明确列出的默认型号。Pi 旧型号中的档位不能与新字段冲突。已用私有来源的成员仍传完整的 `profile_id` 和 `revision`，修改一人可另存新实例。仅在明确切回原宿主登录时才在批量直接设置中加 `host_login:true`。

常驻主子模型共用来源，`sub_model` 和 `sub_effort` 单独选择。换来源时复核二者。服务角色从下次会话生效。已领取的工单将 `requested_effort` 冻结在 `claim`，调整在 Run 结束后生效。历史缺失的值保留未知。选型按不可变实例修订核对，显式档位只有宿主报告匹配且已核实时才累计同配置的提交记录。

首次迁移会在同一事务创建常驻子模型偏好表并提高邮箱最低写入版本，旧程序无法安全改写新配置。升级前做好完整备份，回退用升级前的副本。

### 常驻和服务角色

按需席位、常驻进程、秘书和 Manager 分开确认。先从[设置页](conversation.zh-CN.md#实例与批量配置)切到对应角色，或用本机 `mpa models`。先按下面的示例读到当前版本，再用真实值替换示例。使用相同请求号和参数重试会返回已保存的结果。

```sh
mpa models '{"action":"resident.list","project":"app"}'
mpa models '{"action":"resident.preview","project":"app","expected_instance":"project-a","version":7,"changes":[{"agent":"11","profile_id":"daily","revision":1},{"agent":"12","harness":"pi","model":null,"sub_model":null}]}'
mpa models '{"action":"service.list"}'
mpa models '{"action":"service.preview","version":3,"changes":[{"agent":"secretary","profile_id":"daily","revision":1}]}'
```

核对 `effects`，再把 `.preview` 改为 `.apply`，保留预览时的参数并附上返回的 `preview` 和自选的 `request_id`。席位同时列出 `runtime_observations`，显示最近一次已记录会话的请求和实际报告，可能与新选择不同。没有报告时为未知。

- 常驻预览按本次任职和项目实例核对名单、模型、子会话与作业。省略 `sub_model` 会保留子模型，显式 `null` 清除，也可填新的模型 ID。重启前先保存工作，正在运行的子会话和执行作业将中断。批次先原子提交选择、撤销旧身份校验值，再按成员重启。成功者保持新会话，失败者单独显示 `degraded` 和原因。离线设置显示 `configured`。若守护进程在确认重启前退出，重放会显示 `interrupted`。用 `mpa_agent status --id 12` 核对后，可执行 `mpa_agent restart --id 12`。重复原批次不会再次重启。
- 服务预览使用秘书策略版本，每次仅一位 `secretary` 或 `manager`。给当前会话保留原登录，下一次启动重新核对选择和来源。用 `{"agent":"manager","clear":true}` 解除服务模型。配置模型不会任命 Manager、延长任期、授权直办或更改团队。任命和撤销仍走原来的项目管理入口。
- 两类目标均可指定实例、恢复某宿主的上次选择、填显式模型或用 `inherit:true` 重新继承。服务角色只继承全局默认。清除非当前偏好用 `resident.forget` 或 `service.forget`，沿用列表中的版本和作用域，并传 `agent`、`harness`、原偏好对象 `expected` 和 `request_id`。常驻成员离任时会清除本次任职的偏好和最近报告。原有 `mpa_agent switch` 和服务 `profile` 仍按传入值更新对应宿主的偏好。

### 重建一名成员的工作记忆

换向量服务或模型时，旧记录仍可用关键词检索。同一地址下的同名模型换版，先调高 `embedding.space_revision`。默认关闭工作向量服务。只有目标服务可以接收过滤后的工单结果和查询时，才同时打开 `embedding.enabled` 和 `consolidation.work_embedding`。这两个开关允许处理新的查询与结果。重建历史记录还要逐批确认。

1. 从本机管理套接字执行 `mpa_project work --name demo '{"action":"list"}'`，核对 `instance`、成员和项目状态。使用当前项目实例与仍在任的 Agent。已中止的项目不接受请求。旧库先按[离线升级步骤](storage-preflight.zh-CN.md)处理。
2. 替换下例的实例 ID 和成员。预览在本机完成。每页默认 16 条，范围为 1 到 64 条。

   ```sh
   mpa_project work --name demo '{"action":"embedding.preview","selection":{"expected_instance":"替换为实例ID","agent_id":"71","mode":"repair","after_id":0,"limit":8}}'
   ```

3. 核对 `preview.request` 下的项目、看板版本、`selection` 和 `runs`。用 [Run 记录](#查看和更换运行环境)核对任务来源。查看 `endpoint`、模型、修订号、行 ID 和正文总字节数。模型只接收这些工作记录的过滤后正文。不要外传 `confirmation`。放弃本批时直接丢弃预览。
4. 同意发送时，将返回的 **整个 `preview` 对象** 原样用作 `embedding.rebuild` 的 `preview` 字段。下例中的 `PREVIEW` 为该对象的 JSON 字符串，不含外层的 `ok`。预览和确认之间留出人工核对步骤。

   ```sh
   mpa_project work --name demo "{\"action\":\"embedding.rebuild\",\"preview\":$PREVIEW}"
   ```

5. 查看 `report.updated` 和 `skipped`。若 `done` 为 `false`，用 `next_after_id` 作为下次预览的 `after_id`。配置变动、看板版本改变、记录改写、服务重启和确认过期都需要重新预览。已发出的原文无法收回。服务响应期间若成员离任会丢弃响应，若原文改变会跳过该行。

`repair` 只选缺失或不兼容的向量，`rebuild` 刷新范围内可核实为本人的记录。如果一页全是前任或缺少领取身份证据的历史，预览会显示零条。`done=false` 时按 `next_after_id` 继续，不会转发跳过的内容。记录的 Run 与工单不匹配时，整批拒绝。每次确认仅在本次服务运行的五分钟内有效，最多保留 64 个待确认批次。HTTP 管理令牌、配对设备和模型工具都不能发起工作记忆重建。个人记忆、技能与共享知识单独使用[管理接口](memory-api.md#embedding-maintenance)。

## 按需协作和恢复

**并行执行工单**　守护进程的 `MPA_WORK_CONCURRENCY` 可设为 1–16，启用宿主时默认 16。把互不依赖的任务在同一批交给不同成员，分别限定可写路径，把必须等待合并的工作列为后续依赖。并发上限不会解除同一 Agent 的运行锁、验收、费用或项目授权。若观察到逐个执行，请核对实际任职、工单依赖、执行授权及启动环境中是否设了 `MPA_WORK_CONCURRENCY=1`。测试矩阵按场景并行的 `MPA_E2E_JOBS` 独立控制，不影响生产调度。

- Leader 用结构化结果派单并休眠。子单提交、提问或失败会唤醒父单。批量操作在一次事务内校验，任何一项不合法都不会部分生效。例子中的 `ref` 只在本次批次内有效。
- 每个 Agent 全局只有一个活动 Run。项目 A 的 Leader 可同时任职项目 B 的成员。分别 `join` 并指定职位，使用 `director` 的 `projects` 查询。工作区在各自项目的 `workspaces/<project>/agents/<id>`，分支为 `mpa/agent-<id>`。成员在工作区提交后，通过 MCP 工具 `mpa_git_sync` 传入 `{"action":"push"}`，由守护进程将本人分支同步到项目的本地 Git 仓库。若宿主不能直接写入 Git 索引，可传 `{"action":"push","paths":["src/parser.rs"]}` 先提交列出的文件。仅接受本工作区中 1 至 32 个已存在的普通文件，其他暂存内容不会一并提交。若提交成功但同步失败，重试时省略 `paths`。该操作不接受目标分支、远端地址或强制更新。提交工单时提供完整 commit，系统会检查分支可达性。Leader 只能引用当前目标下已验收子单的提交。下游找不到已验收的版本会等待。代码合并仍需人工授权。
- 每次执行创建新的宿主会话。结果先写入工单库，再按自动采集设置将脱敏结果存入 `<memory-dir>/work/<project>/<memory_key>/<id>`，最后关停宿主并提交状态。启用自动召回时按任务目标检索本项目实例中本人的历史，最多带入四条，缺额用近期记录补足。检索结果和近期补位都在本机按原 Run 的项目实例与人员身份核对，再决定能否发给重排服务或放进宿主上下文。同一人改名或复聘后可复用已核实的记录。删除后同号重建不会继承前任记录。可在 `mpa memory` 中选择嵌入和重排服务。不要在证据中填写凭据。旧私有记忆不自动共享。
- 用户可用 `mpa_project director '{"action":"share_skill","project":"demo","agent":"71","slug":"review","content":"列出每项验收条件及对应证据"}'` 将通用经验保存一份，跨项目复用。使用 `remove_skill` 删除。仅向每次执行提供按名称排序的前八条。
- `pause` 阻止新领取，正在执行的任务可以收尾。`resume` 重新选单。`abort` 取消未完成工作。超时或未留下结果的中断执行会标记为 `FAILED`。已保存的交付在重启时按 Run ID 补收尾。旧 Run 无法核实原身份时，保留工单结果，跳过该次自动采集与向量请求。若记忆写入重试失败或无法确认宿主退出，查看守护进程日志，修复存储或确认旧进程退出后再重启。
- 按需运行开放本次授权的身份、项目、成员、项目知识和计划读取，另向成员开放上述本地分支同步操作。协作用工单结果、提问和答复。常驻模式的通用邮箱、会议、子 Agent、完整记忆和 Git MCP 工具仍走原接口。工作区和工具限制依赖所选宿主的执行环境，使用可信的宿主和工作区。

```json
{
  "action": "wait",
  "note": "等待实现和测试",
  "actions": [
    {"action":"create","ref":"fix","owner":"72","outcome":"空输入返回空结果","scope":"parser","acceptance":"记录实现提交"},
    {"action":"create","owner":"72","outcome":"覆盖空输入","scope":"tests","acceptance":"新用例通过","depends_on":["fix"]},
    {"action":"create","owner":"72","outcome":"记录参数约定","scope":"docs","acceptance":"给出调用示例"}
  ]
}
```

## 常驻项目兼容

旧项目继续使用 [PLAN 与派单](harnesses.md#编写-plan-和派单)。`queue` 中 `orders` 为 PLAN 派单快照，`workflow` 为外置工单。不会自动重发旧消息。常驻 Agent 可通过 `project_plan` 调用 `{"action":"work","request":{"action":"list"}}`，写入操作放在同一个 `request` 中。避免在两套接口重复布置同一任务。

迁往按需模式前先收尾已有执行、保存工作区、核对未验收派单，再解除常驻聘用。项目没有常驻成员和运行中工单后才能 `enable`，随后逐个 `join` 并指定 Leader。旧 PLAN 保留供核对，未完成的旧派单不会自动转为可执行目标。`automatic` 可随时关闭。常驻聘用命令和列表仅反映常驻身份。
