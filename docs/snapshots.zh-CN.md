# 本机工程快照

`mpa_project snapshots JSON` 通过本机管理套接字调用 `POST /api/v1/snapshots`。旧项目可先试采集和还原。显式迁移前，现有 Hub、分支、工单领取方式均保持不变。操作不会在原目录运行 `git add`、提交或检出。旧命令 `new --snapshot` 仍可能改动原仓库，请勿把它用作只读采集。

## 从目录或提交新建项目

也可以[授权秘书按预览接管](secretary.zh-CN.md#按预览接管快照项目)，在工作台用 `/new` 登记目录，再核对团队和目标。以下说明直接导入的用法。

在新名称下预览导入。空目录也可以使用。指定的路径可包含空格，以下示例通过 `jq` 读取摘要。先让 `mpa` 和 `mpa_project` 连接同一状态目录。若服务使用自定义目录，请沿用原来的绝对路径。

```sh
export AGENT_CHANNEL_STATE_DIR="${AGENT_CHANNEL_STATE_DIR:-$HOME/.local/state/my-power-agent}"
preview=$(mpa init --snapshot-store demo "$HOME/work/sample")
printf '%s\n' "$preview" | jq '{source,paths,excluded,issues,digest}'
```

检查清单，确保 `issues` 为空、`digest` 有值且没有敏感文件。确认本次输入后执行下列命令。

```sh
digest=$(printf '%s\n' "$preview" | jq -er .digest)
mpa init --snapshot-store demo "$HOME/work/sample" --confirm "$digest"
mpa_project status --name demo
mpa -p demo status
```

如需以 Git 某次提交为基线，可以执行以下预览。核对后在最后一条命令末尾加 `--confirm` 和该次预览摘要。

```sh
repo="$HOME/work/repo"
commit=$(git -C "$repo" rev-parse --verify 'HEAD^{commit}')
mpa init --snapshot-store app "$repo" --commit "$commit"
```

- 省略 `--commit` 时读取目录中实际存在的文件，包括未跟踪和部分已忽略文件。普通目录导入不会创建 `.git`。内嵌裸库和版本库元数据排除在目录采集外。
- 指定提交时使用完整小写 SHA-1 或 SHA-256。直接读对象，不检出或改写索引，不执行工作树过滤器，也不自动获取缺失对象。支持独立的 `.git` 目录和裸库，裸库必须给出提交。链接工作树、外部对象池与子模块等无法安全读取的来源须先整理。LFS 指针按提交中的原始字节保存。预览的 `working_changes` 按文件内容和约定元数据对照工作目录与指定提交，`working_issues` 列出比对问题。两项均不进入指定提交的基线，也不代表暂存区状态。
- 确认时重新核对项目名、来源身份、版本、根摘要和排除项。写入后先读回并实际还原，成功才在同一事务发布项目、基线、保留关系和回执。回执含项目实例 `uid` 和 `snapshot.id`。该模式不创建 Hub，启用本地工单队列，支持[按需执行](#一次性工作区)，禁止常驻雇用。项目内可运行 `mpa status`，多项目共用目录时请显式指定项目名。
- 普通目录模式也需要守护进程能运行 Git，快照写入 MPA 的私有裸库。写入前若返回 `snapshot_ref_exists`，说明本次快照引用已存在，请核对原操作。若返回 `snapshot_ref_probe_failed`，说明查询命令异常退出，无法判断引用是否存在。检查守护进程使用的 Git 和数据目录读权限，再用原请求重试。两种情况下都不会继续写入或覆盖引用。
- 连接中断可重放原命令。默认请求 ID 为 `baseline-<digest>`，也可在确认时用 `--request-id ID` 指定。相同项目和输入的重试返回同一回执。已用 ID 永久绑定原操作。删除后若有意重建相同项目，请重新核对预览并指定新 ID。
- 启动时若已固定的对象可完整还原，就补登记原项目。其他中断保留预约。可查询 `pending_imports`，恢复原输入后重试。放弃时按该项的 `snapshot.id` 调用 `cancel_import`，释放名称和路径，保留隔离记录。取消不能撤回已完成的导入。

## 一次性工作区

快照项目使用按需团队。导入和迁移后默认暂停自动领取。先给项目添加已有的独立 Agent，再指定 Leader，最后下单并开启调度。下面的 Bash 示例需要 `jq`，假设项目名为 `demo`，两个空闲的 Agent ID 为 61 和 62。

```bash
demo_work() {
    mpa_project work --name demo "$1"
}
demo_update() {
    local version
    version=$(demo_work '{"action":"list"}' | jq -er .version) || return
    demo_work "$(jq -c --argjson version "$version" --arg request_id "$1" \
        '. + {version:$version,request_id:$request_id}' <<<"$2")"
}
demo_update demo-lead-seat '{"action":"join","agent":"61","harness":"codex"}'
demo_update demo-member-seat '{"action":"join","agent":"62","harness":"pi"}'
demo_update demo-leader '{"action":"leader","agent":"61"}'
demo_update demo-parser '{"action":"create","outcome":"修复解析器并补测试","scope":"parser","write_paths":["src/parser","tests/parser.rs"],"acceptance":"给出失败复现和回归结果"}'
demo_update demo-enable '{"action":"automatic","on":true}'
demo_work '{"action":"list"}' | jq '{orders,active_runs}'
```

示例中的请求 ID 供首次执行使用。断线时重发原 JSON，版本号也要保持一致。新任务使用新的请求 ID。关闭自动领取用 `{"action":"automatic","on":false}`，在途任务仍可收尾。

- `scope` 描述工作内容。`write_paths` 才授予文件或子目录的改动范围，最多 128 项，按相对路径逐段匹配。省略或空数组表示只读。`.` 显式授权整个工程，仍须遵守排除规则。Leader 自身只读，派单的 `create` 必须显式传入允许的子集。旧 Hub 切换后没有范围授权的旧单保持只读。不得向不可信的宿主开放系统权限。路径校验控制哪些文件可以进入成果，宿主自身仍需配置操作系统隔离。
- 调度按项目实例、工单版本、当前基线和依赖版本固定输入。同一 Agent 全局只有一张活动工单。无依赖时从当前基线开始，单依赖必须已有验收且能读到对应快照。旧提交使用迁移时的精确映射。多个依赖会先生成组合输入。缺少记录时查看 `blockers`。缺少对象时等待，核对并修复原版本后用 `answer` 唤醒。
- 每次快照执行单独分配临时目录，Python 默认不写字节码，pip、npm 和 Node 编译缓存重定向到源码目录之外。授权安装的 Node 依赖可用 `npm install --prefix "$MPA_DEPENDENCY_DIR" <包名>`，CommonJS 可通过 `NODE_PATH` 查找。运行结束后清理这些临时内容。需要保留的构建产物写到 `target/`。源码目录内的 `node_modules/`、`.env`、异常链接及越权路径仍会阻止交付并保留现场。
- 每轮还原到托管数据目录的 `snapshots/runs/<uid>/<run>`。文件是独立副本，不创建工作树 Git 元数据。支持 Codex app-server、DSH ACP、Pi 和使用[显式 Gemini API 登录](harnesses.md#守护进程中的-gemini-api-登录)的 AGY ACP。AGY 未指定绝对密钥路径或强制打印模式时显示 `snapshot_harness_unverified`。文件安全检查和 ACP 握手在实际启动时执行，失败则停止该次执行。
- 成员用原生工具完成任务，返回 `{"action":"submit","evidence":"实际验证结果","handoff":"余留风险"}` 或 `{"action":"wait","note":"所需信息"}`。不要提供提交、快照 ID 或差异清单。只读 MCP 工具 `project_snapshot` 支持 `source`、`history` 和 `diff`，默认查询本轮输入、沿第一父快照的最近 16 条记录，以及相对基线的路径变化。差异每页 32 条，传 `offset` 继续读取。可指定已授权的 `id` 或 `from` 和 `to`。不提供 Git 同步和外部写入。
- 成功等待产生 `working`，提交产生 `candidate`。构建结果放在顶层 `target/`，独立保存为 `artifact`，并应用相同的文件安全检查。下游还原不混入构建产物。其他排除项、越权、硬链接、异常文件或身份不明会保留现场。只读单允许没有文件变更。续做和返工会得到新目录，加载此前快照和最新意见。改派可继续使用同一份工程成果。旧证据与每轮差异都保留。
- 用 `demo_work '{"action":"history"}'` 找到 Run ID，用 `demo_work '{"action":"snapshot.run","run":"替换成实际 ID"}'` 看本轮输入、路径差异、候选、制品及保留原因。用下文的 `verify` 或 `restore` 查验内容。工单的 `snapshot_id` 表示本单最近一次保存的内容，项目正式版本另行验收。

### DSH 成员单次提交试验

此项默认关闭。使用独立临时状态试验时，在启动守护进程前设置 `MPA_MEMBER_SUBMIT_ONCE=on`。清除该变量或改为 `off` 并重启即可关闭。现有回执继续可查。首轮只覆盖用于短任务对照的 DSH 宿主，其他宿主沿用原协议。

普通快照交办的实现成员，以及执行非独立候选复验的成员，可在本轮 `project_work` 的动作列表出现 `submit_once` 时主动选择它。完成写入和实测后，调用一次并提供新的 `request_id` 与 `result`。实现结果只含 `action=submit` 和 `evidence`，复验还须提供布尔值 `passed`。问题、扩权、会议、恢复草稿、独立复验、负责人审查、晋升及对外投递沿用原流程。客户端没有列出该动作时仍可用 `preview`、`confirm` 分步提交。

守护进程先预览，再对同一结果重新扫描并确认。预览失效时应检查当前工单和文件。回执丢失时只用同一请求号和完全相同的参数重试。初始回执中的 `submission_mode=submit_once` 记录本次选择，`status=accepted` 表示已收到提交请求。宿主停止后仍需校验封存内容并完成工单事务，才能得到 `completed`。实际候选核验与用户验收仍按下文执行。

### DSH 按预览编号确认试验

在独立临时状态中启动守护进程前设置 `MPA_CONFIRM_PREVIEW=on`。默认关闭，和单次提交、单成员复核分别控制。仅对 DSH 的普通快照交办启用。负责人和成员仍须先在 `project_work` 用完整 `result` 预览。最近一次成功预览返回 `confirm_preview=true` 后，可仅发 `action=confirm`、原 `review_id` 和新的 `request_id`。若主动提供 `result`，则按原样核验，不能只填部分字段。

预览只需要 `action=preview` 和 `result`。客户端若随附合法的 `request_id`，服务只校验格式，不占用回执编号，也不改变预览编号。确认时仍须提交有效的 `review_id` 和 `request_id`。

每次运行只在内存中保留一份成功预览，新的成功预览替换旧的。确认仍会复查授权、版本、文件和所有子单操作。编号或内容不符时重新核对并预览。回执丢失时原样重试。问题确认、联合核验、用户审批、最终验收和对外投递仍按各自流程办理。清除开关或改为 `off` 并重启即可停用。运行结束后未确认的预览失效，已确认的回执仍可查询。

### 单成员候选复核试验

此项默认关闭，和 DSH 的单次提交开关相互独立。启动守护进程前设置 `MPA_SINGLE_REVIEW=on` 可试用。仅有负责人和一名成员、只涉及一个项目的普通快照交办，若没有独立复核或事先审查要求，负责人可在首次收到 `order.single_review_available=true` 时选择。首次 `wait` 的 `result.actions` 只创建一张实现子单，同层的 `result.single_review` 提供 `verifier`（同一成员 ID）和 `checks`（具体实测要求）。未选择时按原流程先审查实现，再申请组合。

`single_review.checks` 可写成一段文字或有序的非空文本列表。每项都要有实际内容且不能含 NUL。生成核验单时按原顺序逐项换行，含分隔换行在内最多 4,096 个 UTF-8 字节。原回执保留原格式。无效的预订沿用常规复核。记录里的 `requested` 只表示负责人提出了符合格式的请求，实际采用须查提交和两份审查回执。

理想情况下共四轮。负责人派工，成员实现并自检，同一成员在新目录实测已封存的只读候选，最后负责人一起审查。核验记录保留 `independent=false`。此时两张子单均为 `SUBMITTED`，`integration.kind=single_review` 的候选还不能用于发布或联调。负责人用 `project_candidate` 分别打开两份交付，检查文件和实测证据。通过后同一批 `submit` 需带两条独立的 `accept`、各自的 `review_ref` 和本次 `integration_id`。正式版本仍由用户单独签收。

清除开关或改为 `off` 后重启即可关闭。尚未完成的预订随连接结束而丢弃。任职、授权、基线或交付变化时重新按普通流程审查。已有回执和待核查的运行继续保留。

### 中断和收尾

先撤销 Run 凭据，保存回复，确认受管进程组已停止，再采集文件并把目录身份、内容根和变更路径记入 `sealed`。对象写入中断时先核对私有引用。需要补写时只接受同一目录中与记录完全一致的字节。确认可还原后进入 `captured`。记忆按 Run 去重，结果和工单状态一起提交为 `finished`。清理前重新核对快照和目录。若清理中断，检查同级的 `.cleanup-<run>` 目录。清理成功后为 `cleaned`。

无安全检查点的中断不能恢复未保存的编辑。超时、异常退出、磁盘满或未确认的内容会保留待核对。先停写并备份，再恢复磁盘空间或缺失对象，重启核对执行状态。`retained` 需要人工检查，重试使用上一个有效输入。`finished` 仍有目录时先比对新增文件，避免覆盖。运行时生成的记录会阻止直接回退到旧 Hub。

[工单测试](../tests/work_queue.rs)覆盖领取、缺失输入和跨项目排他。[守护进程测试](../tests/exec_git_mcp/snapshot_runs.rs)用模拟宿主验证等待、返工、文件变更、越界、另存制品、对象暂缺、采集后重启、收尾失败和现场保留。2026-12-19 另用真实 CLI 和本机回环模拟模型验证了 Codex 0.179.0、DSH 0.2.2-rc.5 与 Pi 1.10.0 的工具发现、两轮身份调用、无 Git 工作目录、原生工具写文件、派单与验收、冷启动、取消、重启和退出。AGY 1.6.0 使用 ACP v1 和本机模拟模型验证同一套身份、只读来源工具、成员写入、验收、清理和重启，见[可复跑演练](../tests/e2e/agy_loopback.py)。

同日又在一次性项目用 `SIGKILL` 中断测试守护进程六次。停写前中断两次，均保留当时目录且没有登记候选。对象写入前和建立私有引用后各中断两次，重启后均只生成一份候选和一条收尾记录，逐份核对内容摘要，SQLite 完整性与外键检查通过。

## 组合候选

多依赖工单会先显示 `requires_integration`。自动领取开启且其他条件满足时，守护进程按依赖顺序合成输入，再分配席位。例如 B、D 都依赖 A，C 依赖 B、D 和 A。生成 C 的输入时只应用一次 A，之后按 B 和 D 各自的起始快照计算差异。重排队列不会改变依赖顺序。C 保存工作进度后改派，依赖版本仍有效时，新成员会加载那份工作快照，并沿用原来的组合输入来计算差异。

Leader 可以从同一目标下选择已验收子单。将选择放在 `wait` 回复中，可在同一批操作里验收最后一张子单。只填工单 ID，依赖自动补齐。下面的 ID 需要替换成实际值。

```json
{
  "action": "wait",
  "note": "组合解析器和回归用例",
  "actions": [{"action": "accept", "id": "WO-tests", "note": "已复核回归结果"}],
  "integrate": {"orders": ["WO-parser", "WO-tests"]}
}
```

只要有一项越权或未验收，整批操作均不生效。选择会绑定项目实例、起始版本、目标和所选工单的版本、交付 Run、基线和候选 ID。每一步保存双方父快照和来源。原始目录保持不变。完成后，工单的 `integration.state` 变为 `ready`，`integration.snapshot_id` 是本次合成的确切输入。Leader 在新目录接续，提交时在 `submit` 中用 `integration_id` 引用当前 `integration.id`。生成候选不会推进正式版本。

用上文的 `demo_work` 查询组合进度和来源。中途重启会核对已保存的步骤。若状态为 `failed`，先排除磁盘或对象问题，再用同一个组合 ID 重试。选择过期时保留历史记录，按新的工单和版本重新组合。

```bash
demo_work '{"action":"integration.get","id":"替换成组合 ID"}'
demo_update demo-retry '{"action":"integration.retry","id":"替换成组合 ID"}'
```

[组合测试](../tests/exec_git_mcp/composition.rs)覆盖共同依赖、同批验收回滚、错误来源、审查期间重新提交、修订和在发布快照后中断再启动。Leader 的验收意见只对本轮看到的交付有效。若出现 `stale_child_review`，请重新读取子单后再审查。

2026-12-19 用 Codex 0.179.0、DSH 0.2.2-rc.5 和 Pi 1.10.0 的真实 CLI 接本地模拟模型，验证了派单、授权写入、验收、生成组合快照、按该快照接续和重启。另在一次性项目上分别于对象写入前和私有引用建立后强制终止守护进程各三次。六次重启均按原 ID 完成，逐份还原后内容一致。另在本机 NVMe 上用一万份小文件和 8 MiB 二进制样本做三处修改。并行分工、下游组合和目标组合共 8 轮执行、5 步合成，含清理用时 118.32 秒，快照目录文件逻辑大小净增 89,424 字节。还原后的内容根与[独立校验样本](../tests/snapshot_trial/daemon.py)一致。耗时仅代表当次实测。

另用三个一次性项目共享九个席位，完成九张目标、81 次成员交付和 153 步合成。117 轮执行中同时占用席位最多为九个，按身份核对没有重复占用。重启后执行总数不变，逐项核对组合内容及外键均通过。

### 处理冲突

工单组合对每一步做三方合并。基线取成员本轮成果相对的起始快照，左侧是当前已合成的内容，右侧是这名成员的候选。同一文件中互不重叠的文本修改可以自动组合。含空字节、非 UTF-8、超过 1 MiB 或 32,768 行的文件，以及超过差异计算上限的内容，双方同时改动时转人工判断。手动 `merge` 接口仍按路径判断。

重叠编辑、删除与修改并发或二进制冲突会生成一张独立子单。默认交给右侧工单的成员，Leader 也可以在 `integrate` 中指定在任的非 Leader 成员，例如 `{"orders":["WO-parser","WO-tests"],"resolver":"63"}`。冲突单的写入范围仍受原目标授权约束。如果左侧把目录换成了文件或符号链接，右侧又编辑或新增了目录下的文件，阻挡路径的节点也列入冲突。处理人可以移除该节点并重建目录，链接指向的文件不会因此获得写入授权。原目标只授权子路径时，守护进程拒绝扩大权限。普通工单一次最多指定 128 条写入路径。守护进程可以从中推导出更多冲突路径，逐条复核，最多 4,096 条，路径列表的 JSON 最多 128 KiB。冲突路径超出授权或列表上限时组合会停下，先核对目标范围和 `integration.get` 返回的原因，必要时分批集成。其他可执行的目标会继续调度。

1. 查看 `integration.order_id` 对应的处理单。它的 `resolution` 包含起始快照、双方目标和版本、冲突路径及草稿 ID。草稿保留能直接合并的修改，冲突处先保留左侧。若组合后出现名称碰撞或不安全的链接，改从左侧完整内容开始核对右侧差异。
2. 处理人用 `project_snapshot` 调用 `{"action":"conflict","path":"src/parser.rs"}`。只允许查看分配给本轮的冲突路径。每侧返回最多 8,192 字节，`offset` 按字节续读。`kind` 标明文件、目录、链接或缺失。文件返回摘要和十六进制字节，能按 UTF-8 解码且不含空字节时也返回文本。
3. 在草稿中处理冲突、运行测试并用 `submit` 说明选择和验证结果。暂时无法判断时用 `wait`。Leader 复核处理单，在 `wait` 的 `actions` 中用 `accept` 验收或用 `rework` 退回。验收后，守护进程把处理结果和双方来源写入新快照，继续余下步骤。应在新候选上重测，冲突单的测试仅说明当时的草稿。
4. `integration.get` 的 `resolutions` 记录每次已验收的处理结果。下游已解决的冲突只在同一项目版本、相同的有序输入及相同的合成内容下复用。修订目标或来源后，未完成的旧处理单会失效。下游工单在等待解决冲突时被跨项目问题锁住，旧组合也会失效。正在处理的成员结束后释放席位，已采集结果保留供核查。解锁后根据最新输入重新派单。

[冲突测试](../tests/exec_git_mcp/conflicts.rs)覆盖重叠修改、二进制、删除、共享输入、等待期间重启、改派权限边界和原目标修订。当前序选择改变草稿，或一方移除末尾换行且另一方追加新行时，须重新判断冲突。

用一次性工程让五张子单修改同一处，四次冲突各自验收后重启，合成结果仍包含全部五项修改。另在冲突草稿和处理结果写入私有库的前后分别强制终止守护进程，四次恢复后都只有一份已验收记录。写版本 11 遗留的待处理冲突升级到 12 后沿用原计划，只生成一张处理单。

在持久磁盘上导入一万个小文件和一个 8 MiB 二进制文件，两个成员共改三处，其中一处冲突。处理冲突、验收、准备下游输入并在目标上复验共经过 10 次 Run 和 5 个合成步骤。一次 Linux 实测用时 181.73 秒，初始导入另用 5.46 秒，私有库净增 115,203 字节。独立实现复算的还原摘要与预期一致，原目录保持导入时的摘要。

另用三个项目共享九个席位，每个项目安排三张目标。135 次执行中共完成 90 次成员交付，含 9 次冲突处理。每张目标在下游准备输入时解决一次冲突，最终组合核对通过后复用这一次的验收结果。九个席位没有重复占用，重启后执行次数不变。

## 联合验证和正式版本

快照项目从正式版本 1 开始。这是导入基线，尚无验收记录。Leader 选择已验收的成果时，在 `integrate` 中同时指定一名在任的非 Leader 成员 `verifier` 和具体的 `checks`。下面沿用前面的成员 62。

```json
{
  "action": "wait",
  "note": "等待联合回归",
  "integrate": {
    "orders": ["WO-parser", "WO-tests"],
    "verifier": "62",
    "checks": "运行 cargo test --locked，报告解析器与下游回归结果"
  }
}
```

- 组合就绪后自动创建只读验证单，编号见 `integration.check_id`。每次试验从 `integration.snapshot_id` 还原到新的独立目录。成员先核对本轮输入，再执行验证。通过时返回 `{"action":"submit","passed":true,"evidence":"实际命令、结果和余留风险"}`，失败时将 `passed` 设为 `false`。无法执行时用 `wait` 说明阻碍。构建产物放在 `target/`。服务核对本轮输入、采集记录及源码内容，实际测试结论由成员报告并由 Leader 审查。
- 需要写文件的交办即使只派一名成员，负责人也要选入包含实际实现的子单并安排候选验证。只接受子单、只选只读报告或缺少验证人时，预览会返回 `snapshot_delivery_required`，可在原轮补齐。没有独立复验要求时，可由原作者核验组合后的实际文件。有独立复验要求时仍须另选合格成员。
- 失败的验证单不能验收。环境问题可用 `rework` 要求重新验证。需要改代码时取消旧验证单，修订来源或补派任务后重新集成。旧的冲突单和验证单不能充当新的集成来源。旧版已提交但没有验证单的交办，由 0 号用 `rework` 退回后按新流程重测。只读交办与手工目标仍可单独提交报告。
- 通过时，Leader 在 `submit` 的 `actions` 里验收对应验证单，附上 `integration_id` 和验收意见。0 号核对目标、验收标准、验证证据及原始 Run，确认后使用 `version.promote`。普通 `accept` 无法推进正式版本。使用组合的快照 ID，Leader 提交时生成的只读副本另有 ID。
- 晋升时读回现有版本和候选，重新计算差异并试还原。事务中复核项目实例、当前正式版本、工单与队列版本、Leader、验证结果和依赖锁。失效时保留候选证据，重新选择来源、集成和验证。已经使用组合输入的下游工单保留自己的工作检查点。独立完成的其他成员成果仍可选用。
- 晋升和恢复均按相对上一版的实际路径差异复核知识，目录按完整路径段匹配。差异清单编码超过 32 KiB 时回执保留数量，所有带路径的知识进入待复核状态。两项操作都不会改动原目录或授权对外写入。

在本机运行 `mpa` 或 `mpa 0`，选好项目后按 `/` 进入「工单和证据」。旧面板 `mpa --legacy` 在「任务」页提供相同操作。打开等待验收的目标，核对目标、验收标准、负责人结论、候选快照与验证人提供的证据。子任务列表列出已验收的工作，最终验收以联合验证所用的候选快照为准。

选择「验收为正式版本」，填写意见后回车。用 ↑↓ 滚动复核项目实例、基线、目标版本和验证 Run。按 Y 确认，按 N 或 Esc 取消。证据缺失时可退回修改。其他人改动队列或版本后，旧确认会被拒绝，按 R 刷新再核对。响应中断时先查看已验收目标上的版本号和证据。之后即使正式版本前移，工单也保留当时验收的版本号。需要源码包或 PR 时，再[补充交付目标](delivery.zh-CN.md#从终端补充目标)并分别授权。

也可以用下列命令查看待审批项。先核对 `verification`、`outcome`、`acceptance` 与 `result`。保留这次读取到的 `board`，避免批准查看后发生变动的工单。

```bash
board=$(demo_work '{"action":"list"}')
jq '.orders[] | select(.state=="SUBMITTED" and .integration.verification.passed==true)' <<<"$board"
goal='替换为要批准的目标工单编号'
approval=$(jq -ce --arg id "$goal" '
  . as $b | .orders[] | select(.id==$id and .state=="SUBMITTED" and .integration.verification.passed==true)
  | {action:"version.promote",request_id:("approve-"+.integration.id),
     expected_instance:$b.instance,version:$b.version,revision:$b.project_version.revision,
     id,order_version:.version,integration_id:.integration.id,
     snapshot_id:.integration.snapshot_id,verification_run:.integration.verification.run,
     note:"已核对本轮回归结果，批准晋升"}' <<<"$board")
demo_work "$approval"
```

响应丢失时，原样重发 `approval`。同一请求不会重复晋升。用 `version.list` 逆序查看最近 50 个版本，下一页把返回的 `next` 作为 `before`。用 `version.get` 核对完整回执。下面示例恢复到先前的版本 2，要求当前版本大于 2。操作会追加新的恢复记录，原记录和快照不变。恢复到导入基线不会产生验收资格。

```bash
demo_work '{"action":"version.list"}'
prior=$(demo_work '{"action":"version.get","revision":2}')
board=$(demo_work '{"action":"list"}')
jq '{project_version,instance}' <<<"$board"
jq '{revision,snapshot_id,root,approved_revision}' <<<"$prior"
recovery=$(jq -ce --argjson old "$prior" '
  select(.instance==$old.uid and .project_version.revision>$old.revision)
  | {action:"version.restore",request_id:("restore-"+(.project_version.revision|tostring)+"-to-2"),
     expected_instance:.instance,version,revision:.project_version.revision,
     target_revision:$old.revision,snapshot_id:$old.snapshot_id,note:"回到复核过的版本 2"}' <<<"$board")
demo_work "$recovery"
```

[验收测试](../tests/work_queue/projects.rs)覆盖并行目标重测、验证失败、换人、修订、中断回滚、重启重放和跨项目修复回执。跨项目问题仍需[接收方复验](project-knowledge.zh-CN.md)。

2026-12-19 通过真实 Codex 0.179.0、DSH 0.2.2-rc.5 和 Pi 1.10.0 CLI 接入本机模拟模型。两次编辑同一路径并解决冲突后，独立成员用原生工具验证合成内容，三个宿主都完成了晋升、重启后重放原请求和追加恢复记录。另用模拟宿主让三个项目共享九个席位。九个并行目标经历 190 次执行、18 次冲突处理和 234 步合成。两次重启后核对九份晋升回执和全部 81 条成果路径，未发现重复晋升或丢失修改。

用写入版本 12 生成一份未验证的旧候选，升级到写入版本 13 后仍可查询旧记录，直接晋升被拒绝。退回后新建验证单，通过后使用上面的命令演练晋升和恢复。读取快照期间及事务提交后共用 `SIGKILL` 中断测试守护进程五次。重启后按原请求重放，最终有一次晋升、两次恢复，数据库完整性和外键检查均通过。

同日 Linux 持久磁盘实测，一万个小文件和 8 MiB 二进制样本导入及建队用时 5.62 秒。三处改动含一处冲突，11 次执行、5 步合成、独立验证和晋升共用 155.57 秒，快照目录文件逻辑大小净增 115,804 字节。另行还原并独立复算摘要，再追加恢复到导入基线的记录，累计用时 165.19 秒。原工程摘要不变。时间仅代表本次样本。

## 从旧 Hub 迁移

旧项目不会自动切换。先用配套的状态、托管数据和记忆目录副本演练，关闭原副本以外的写入进程。迁移适用于没有常驻成员的项目。仍在使用常驻团队的项目可继续用旧流程。所有步骤只通过本机管理套接字开放。

### 暂停领取并预览

以下命令使用 Bash 和 `jq`。保留项目实例、迁移 ID 和确认摘要，重试时复用原参数。示例只修改名为 `demo` 的项目。

```bash
migration_step() {
    mpa_project snapshots "$(jq -nc --arg action "$1" --argjson fields "$2" \
        '$fields + {project:"demo", action:$action}')"
}
info=$(migration_step migration_status '{}')
request=$(jq -c '{uid,request_id:"legacy-01"}' <<<"$info")
paused=$(migration_step pause_migration "$request")
key=$(jq -c '{uid,id}' <<<"$paused")
preview=$(migration_step preview_migration "$key")
jq . <<<"$preview"
```

- `pause_migration` 保存原自动执行策略，在该项目的领取事务中阻止新 Run，也禁止新的旧式 Git 写入。暂停状态跨重启生效，其他项目可继续领取。既有 Run 可照常收尾。用 `migration_status` 查询当前或最近一次操作，`mpa doctor --storage` 的 `counts.paused_migrations` 包括暂停和已准备的迁移。
- 若 `waiting` 列出活动 Run、工单、子 Agent、命令进程或已预占和已发出的 Git 操作，等它们结束或按[旧回写工作流](workflows.md#把已核对的提交交到一个新分支)对账后再预览。缺失提交、不可读取的库或条目见 `missing`。成员工作区的未同步提交见 `unsynced`，暂存区及工作目录改动见 `dirty`。这几类问题都会阻止确认。保留现场，必要时取消迁移，在旧流程中完成核对和同步。
- `baseline` 是预览时的 Hub HEAD，`branches` 列出 Hub 分支。检查每个版本的 `sources`、`roots`、`excluded`，以及成员工作区的 `workspaces` 和排除项。工作目录按快照规则比对，排除项不会作为工程文件转入。迁移不提交用户的未保存文件，不改动原仓库、成员工作区或 Hub。
- `references` 按项目实例关联工单及版本、依赖、交接、历史 Run、提交记录、项目知识、跨项目修复与 Git 交付。历史合并产生了不同的交付提交时，还要核实登记的外部仓库身份并读取该版本。原回执和原提交字段继续保留。预览不会展示 Run 的私人记忆。

### 核验副本再切换

先核对预览并确认 `digest` 有值。首次导入会逐一固定提交对应的快照并实际还原。中断后可重放同一条命令，或重新启动后查询进度再重试。相同 Hub 身份及提交的多轮导入复用映射。

```bash
approved=$(jq -ce 'select(.digest != null) | {uid,id,digest}' <<<"$preview")
ready=$(migration_step import_migration "$approved")
jq '{state,mapping,baseline}' <<<"$ready"
```

`prepared` 表示映射已核验，项目仍走旧路径。此时或暂停期间可用 `migration_step cancel_migration "$key"` 解除暂停，保留已导入的快照和审计记录。下一次迁移需新请求 ID。确认切换后再执行以下命令。

```bash
migration_step activate_migration "$approved"
mpa_project status --name demo
```

切换会重新核对提交图、工作区、实际还原内容和工单状态。输入变化时停止切换，重新核对后再开始。切换保留项目实例、记忆与旧 Hub，在一个事务中登记当前快照并关闭自动执行。重放同一确认不会重建项目，也不会重发历史交付。

### 回退

切换后若队列、工单和正式版本尚未推进，可先运行 `back=$(migration_step preview_rollback "$key")` 并检查 `jq . <<<"$back"`。其中 `retain` 列出新增的手动采集和合并快照。确认保留列表和将恢复的调度策略后执行以下命令。

```bash
migration_step rollback_migration "$(jq -ce 'select(.digest != null) | {uid,id,digest}' <<<"$back")"
```

回退前再次核对旧 Hub、工作区及增量的还原结果，事务中固定新增快照并恢复原模式和调度设置。增量保留在私有库，可通过 `restore` 取出，不会自动写入旧分支。清单变化需重新确认。已有新工单执行、验收、版本变动或增量不完整时，保留现状与两套存储，先做完整备份和前向核对，禁止覆盖式回退。切换模式不会降级状态库，也不能撤销已经生效的外部交付。

## 在已登记项目上试用

先停止向工程写入的进程，核对预览。以下示例使用 `jq` 取出返回字段。

```sh
preview=$(mpa_project snapshots '{"project":"demo","action":"preview"}')
printf '%s\n' "$preview" | jq '{uid,root,source,paths,excluded,issues}'
```

确认目录、文件范围和排除项。指定纳入内容后再采集。空的 `issues` 和非空的 `root` 表示可以继续。守护进程重新采集时若根摘要不一致，须重新预览。每次新操作使用新的 `request_id`。网络或终端中断时，可重放原请求。

```sh
request=$(printf '%s\n' "$preview" | jq -c '{
  action:"capture", project:"demo", uid, expected_root:.root, request_id:"baseline-01"
}')
saved=$(mpa_project snapshots "$request")
id=$(printf '%s\n' "$saved" | jq -r .id)
mpa_project snapshots "$(jq -nc --arg id "$id" '{action:"verify", project:"demo", id}')"
mpa_project snapshots "$(jq -nc --arg id "$id" '{
  action:"restore", project:"demo", id, request_id:"inspect-01"
}')"
```

还原结果的 `path` 指向受管数据目录的 `snapshots/views/<uid>/` 下的独立副本。只在新目录内创建，校验全部内容后原子就位。原请求重放会核对已有副本，拒绝覆盖改动。可用新请求 ID 再建一份。回收快照不会移除已还原的副本。

## 本机接口

所有请求均带 `project` 和 `action`。快照 ID 只在原项目实例内有效。HTTP 管理令牌、设备和工单 Agent 均不能使用本机管理入口。重建同名项目后，旧 ID 和旧预览失效。

| action | 其余参数 | 结果 |
| --- | --- | --- |
| `preview_import` | 绝对目录 `location`，可选 `commit` | 只读预览来源、清单、排除项、问题及确认摘要 |
| `import` | 原预览参数及 `digest`、`request_id` | 建立新项目，返回已核验的基线和回执 |
| `pending_imports` | 无 | 该项目名尚未完成的导入 |
| `cancel_import` | `id` | 取消该项目名及 ID 对应的未完成导入 |
| `preview` | 无 | 项目 `uid`、目录身份、路径清单、排除项、问题清单、根摘要 |
| `capture` | `uid`、`expected_root`、`request_id`，可选 `parents` 数组 | 独立 ID、格式、根摘要、父快照、用途、来源、时间。同请求参数变动会被拒绝 |
| `list` | 可选 `after` | 每页最多 100 条记录，含状态和保留原因。把非空 `next` 作为下次的 `after` |
| `verify` | `id` | 重新校验项目、记录、目录、对象及根摘要。缺失或损坏会报错 |
| `restore` | `id`、`request_id` | 校验后的独立副本路径 |
| `diff` | `from`、`to` | 按路径排序的 `changes`，包含权限及链接变动 |
| `merge` | `uid`、`base`、`left`、`right`、`request_id` | 三方按路径合并，生成新快照。双方不同地修改相同路径、删除与新增子项等情况返回 `conflicts`，不发布部分结果 |
| `retain`、`release` | `id` | 设置或取消本机手动保留，不能移除业务保留 |
| `preview_gc` | 无 | 计划回收的 `ids`、`uid`、计划摘要 `token` 和保留时长 |
| `gc` | 预览返回的 `uid`、`token` | 复查计划后回收。计划已变时重新预览，确认后再执行 |
| `reconcile` | 无 | 重查该项目写入中和回收中的记录，分别列出完成和待核对的 ID |

## 文件范围与限制

- [清单](../src/snapshot/tree.rs)沿用[试验格式](snapshot-backend-trial.zh-CN.md)。每个目录保存按 UTF-8 名称排序的子项及 SHA-256。保留空目录、二进制内容、可执行标志和目录内相对链接。可执行文件还原为 `0700`，其他文件为 `0600`。所有者、时间、完整权限位和扩展属性不属于该格式。
- 内置排除项包括 `.git`、`.hg`、`.svn`、`.env`、`.ssh`、常见密钥及凭据文件名、`target`、`node_modules` 和部分缓存。**按名称筛选无法识别任意文件中的密钥。** 目录采集会纳入未提交文件，也可能纳入 Git 忽略的文件。预览有意外路径时请先在干净副本中整理。状态、托管数据和记忆目录不得与来源重叠。
- 逐项报告不支持的名称、大小写或 Unicode 归一化冲突、硬链接、特殊文件、越界及循环链接。读取使用已打开的目录描述符，禁止跟随链接。内容通过私有临时文件分块读取，限制为 50,000 项、64 层、单文件 256 MiB、总计 1 GiB，并限制清单大小。每次还原、校验和合并均要预留临时空间。

## 持久化和恢复

状态库最低写版本升至 10。快照记录和保留关系与工单共用 SQLite。每个项目实例在受管数据目录使用独立的 `snapshots/<uid>.git`，不接受远端、外部对象池或用户配置。Git 仅用作本地对象索引。相同内容可以产生多个 ID，复用文件和目录对象。采集或合并成功只表示快照已经登记，不改变工单验收、正式版本及外部交付状态。

1. 先登记请求、参数摘要、操作 ID 和预期记录。操作 ID 同时用作快照 ID。随后写入对象、固定独立引用并刷盘。读回校验后，在同一事务登记不可变记录、映射及保留原因，提交后发送变化通知。
2. 重启时检查未完成记录。若引用和内容完整，按原意图补登记。否则隔离为 `quarantined`，保留现场。可修复存储后重放完全相同的原请求。已完成的快照缺失时，须从配套备份恢复。切勿以当前目录或另一版本代替。
3. 手动采集及合并默认保留。最后一项保留解除后至少等七天。写入中的父快照、仍有任一业务引用的快照均受保护。回收先在事务里复查并标为 `collecting`，再核对保留对象、移除引用并清理独占内容。中断可续做。已回收 ID 保留审计记录，原请求不能复活它。
4. 删除项目后，旧实例的私有库和记录保留供人工核查，同名实例无法接管。备份时同时保存状态库和托管数据目录。升级与回退见[预检说明](storage-preflight.zh-CN.md)。

## 复验

```sh
cargo build --locked --release --bins
python3 -B tests/snapshot_trial/daemon.py --small
python3 -B tests/snapshot_trial/daemon.py
python3 -B tests/snapshot_trial/daemon.py --snapshot-project
```

[守护进程样本](../tests/snapshot_trial/daemon.py)使用一次性 HOME 和本机进程。万文件样本与原 Python 试验的四个根摘要逐一相同。四路还原及回收后保留版本均由独立实现逐路径校验。耗时包含 CLI 通信和守护进程内部校验，单独预览不计入采集。磁盘净新增统计私有库与还原副本。中断、隔离和迁移用例见[控制面测试](../tests/control_plane/snapshots.rs)与[存储测试](../tests/storage_preflight.rs)。

### 2026-12-19 复跑记录

Linux、Git 2.53.0，本机临时文件系统，单次观测。下表的分配量取操作结束时的文件系统块数，四份还原目录在核验后移除。临时文件系统不代表持久磁盘写入延迟，不能直接与[试验报告](snapshot-backend-trial.zh-CN.md)中的跨后端中位数比较。

| 操作 | 耗时 ms | 净增字节 | 结束时分配字节 |
| --- | ---: | ---: | ---: |
| 首次采集 | 774.3 | 10,783,196 | 10,805,248 |
| 修改三处 | 296.6 | 42,302 | 10,907,648 |
| 并发还原四份 | 393.7 | 38,908,684 | 208,318,464 |
| 二进制改写 4 KiB | 683.8 | 8,410,108 | 19,345,408 |
| 整体替换 8 MiB | 663.2 | 8,407,350 | 27,779,072 |
| 回收中间两版 | 456.9 | −8,362,873 | 19,316,736 |

在一次性进程上另做三次 `SIGKILL`。写入前中断的记录重启后隔离，改动来源后无法冒充原请求，恢复原内容重试沿用同一 ID。引用已生成时中断，重启可核验原对象并补登记。移除待回收引用后中断，重新启动完成回收且保留版本仍能校验。此演练覆盖进程退出和 SQLite 事务中断，物理介质损坏须另行从配套备份恢复。

### 持久磁盘复验

将 `TMPDIR` 指向仓库内的 `target` 再跑同一命令。样本进程设置 `GIT_CEILING_DIRECTORIES`，防止旧建项流程发现上层仓库。Linux ext4、NVMe 上并发还原四份，按文件串行写入和刷盘用时 32.66 秒。限制同时读取的请求为四个，每份最多八个线程独立写入和刷盘后，同一台机器用时 4.97 秒。所有线程退出后才建立链接、核验清单和移动目录。以下为调整后的单次结果。

| 操作 | 耗时 ms | 净增字节 | 结束时分配字节 |
| --- | ---: | ---: | ---: |
| 首次采集 | 802.2 | 10,783,237 | 10,842,112 |
| 修改三处 | 358.1 | 42,344 | 11,010,048 |
| 并发还原四份 | 4,971.8 | 38,908,684 | 210,116,608 |
| 二进制改写 4 KiB | 730.0 | 8,410,148 | 19,492,864 |
| 整体替换 8 MiB | 727.6 | 8,407,392 | 27,959,296 |
| 回收中间两版 | 465.6 | −8,362,979 | 19,365,888 |

在同一持久磁盘上增加 `--snapshot-project` 复跑两次。万文件目录首次确认分别用时 5.28 秒和 5.34 秒，包含导入前重扫及登记前的完整还原核验。修改三处净增 42,344 字节，四份并发还原分别耗时 4.90 秒和 5.02 秒。基线重放回执相同，四次目录摘要均与对照实现一致，回收后基线与最后版本仍能还原。另在对象写入前、写入引用后和读回对象后分别发出 `SIGKILL`。重启及重试都只创建一个项目，沿用预约时的两个 ID，写入前中断并改动来源时拒绝原确认。导入中断、取消和仓库隔离用例见[导入测试](../tests/control_plane/snapshot_import.rs)。

### 旧工程复验

按[兼容性演练](storage-preflight.zh-CN.md)使用 M16 的真实程序和一次性状态，加入 `--migrate-hub`。状态库先升级至写版本 8，再到 9 并重复一次。样本的已交付分支修改了 256 个小文件中的三个，保留 8 MiB 二进制和可执行文件。两轮导入之间取消第一次迁移，此后重启、切换、还原交付、核对旧回执并回退。

2026-12-19 的一次 Linux 临时文件系统观测中，首次确认导入用时 472 毫秒，第二次 134 毫秒，私有库两次均为 8,464,535 字节。还原旧交付用时 41 毫秒，逐文件内容和可执行标记一致。切换及回退前后的原仓库与 Hub 文件摘要一致。另见[中断及历史合并测试](../tests/git_operations/migration.rs)和[按项目暂停领取测试](../tests/work_queue.rs)。
