# 正式版本交付

从[快照项目的正式版本](snapshots.zh-CN.md#联合验证和正式版本)取出已验收的源码。Leader 可以为同一版本提出多张交付单。每个目的地独立授权、执行和核验。切到新版本不会改变在途工单的来源。交付故障也不会退回已通过验收的开发工单。

## 建单与核准

Leader 在执行用户的交付请求时，从上下文 `versions` 选取明确的版本和快照，在回复的 `actions` 中按目标列出 `delivery.create`。可以指定项目席位 `executor`，默认由 Leader 负责。执行者是受委派的责任人，实际读写由受控适配器完成。宿主无需获得目标写权限。只有用户 0 可以批准。秘书、成员、交接说明和模型回复都不能授权。

下面用本机管理接口演示同一流程。项目名为 `demo`，版本 2 已经晋升。示例使用 Bash 和 jq。请在状态、记忆、托管数据和项目源目录之外准备一个可信的现有父目录。目标名必须还不存在。先查已提议的工单，避免再次建单。

```bash
delivery_work() {
  mpa_project work --name demo "$1"
}
board=$(delivery_work '{"action":"list"}')
version=$(delivery_work '{"action":"version.get","revision":2}')
delivery_work '{"action":"delivery.list"}' | jq '.items[] | {id,state,source,destination}'
```

若 Leader 已建单，可通过 `delivery.get` 读取指定的 `id` 并赋给 `order`，跳过以下建单命令。用户也可以直接为当前 Leader 建单。确认 `approved_revision` 有值，纯导入基线或尚未验收的候选不能交付。

```bash
parent=$(pwd -P)
create=$(jq -enc --argjson b "$board" --argjson v "$version" --arg dest "$parent/demo-v2.tar" '
  select($v.approved_revision and $v.uid==$b.instance) |
  {action:"delivery.create",expected_instance:$b.instance,version:$b.version,
   request_id:"demo-v2-archive-1",revision:$v.revision,snapshot_id:$v.snapshot_id,
   acceptance:"只导出已验收的版本 2 源码",method:"archive",destination:$dest}')
order=$(delivery_work "$create")
```

同一版本再交到新目录时，另起请求，重新读取 `board`，改用 `method:"directory"` 和新路径。使用新的 `request_id`。一个请求 ID 只对应一次决定，网络中断时应重放原始 JSON。成功重放会得到当时的响应，当前状态以 `delivery.get` 为准。

```bash
base=$(jq -c '{id,serial,operation_id,expected_instance:.uid}' <<<"$order")
preview=$(delivery_work "$(jq -c '.+{action:"delivery.preview"}' <<<"$base")")
jq '{source,leader,executor,acceptance,actions,plan,digest}' <<<"$preview"
delivery_work "$(jq -c '.+{action:"delivery.manifest"}' <<<"$base")" | jq '{items,next}'
```

每次最多返回 128 个清单项，有下一页时传 `offset` 等于上页的 `next`。核对来源、文件摘要、负责人、允许动作、目的地绝对路径和预期产物。目录只允许 `["restore"]`，源码包只允许 `["archive"]`。预览摘要绑定项目实例、工单修订、来源、目的地、父目录身份、内容、验收标准和人员。确认后再运行下一段。此处授权有效期为 15 分钟。启用自动调度时核准后可能立即执行。

```bash
grant=$(jq -c --argjson preview "$preview" '
  .+{action:"delivery.authorize",version:$preview.version,request_id:"demo-v2-grant-1",
     actions:$preview.actions,digest:$preview.digest,expires_ms:((now+900)*1000|floor)}' <<<"$base")
queued=$(delivery_work "$grant")
```

如已关闭自动调度，用户可以显式执行已核准的这一单。两端同时提交相同执行请求只有一次能领取，之后按原工单查询。

```bash
execute=$(jq -c '{action:"delivery.execute",expected_instance:.uid,id,operation_id,serial}' <<<"$queued")
delivery_work "$execute" | jq '{state,receipt,reason}'
delivery_work "$(jq -c '.+{action:"delivery.verify"}' <<<"$base")"
```

## 创建本机 Git 交付分支

用 `method:"git"` 向本机已有的裸仓库创建一个新分支。唯一可授权的动作是 `create_branch`。目标引用必须不存在，预览的 `expected_old` 为 `null`。选定一个已知的项目版本作为外部基线，服务会核对对应快照与外部提交的文件树。不能把当前工作区内容当作基线。请使用同一用户控制、无链接工作树的完整裸仓库，避免在交付期间替换仓库目录或更改仓库配置。适配器不会执行目标的钩子、检出、使用外部对象池或连接远端。

下面沿用前面的 `delivery_work` 函数。示例仓库是当前目录下的 `out.git`，`develop` 指向导入版本 1 对应的提交。要交付的版本 2 已经正式验收。先核对这两个版本和预期的完整提交号，再用新的请求 ID 建单。

```bash
repo="$(pwd -P)/out.git"
old=$(git --git-dir="$repo" show-ref --verify --hash refs/heads/develop)
board=$(delivery_work '{"action":"list"}')
source_v=$(delivery_work '{"action":"version.get","revision":2}')
external_v=$(delivery_work '{"action":"version.get","revision":1}')
proposal=$(jq -enc --argjson b "$board" --argjson v "$source_v" --argjson prior "$external_v" \
  --arg repo "$repo" --arg old "$old" '
  select($v.approved_revision and $v.uid==$b.instance and $prior.uid==$b.instance) |
  {action:"delivery.create",method:"git",request_id:"demo-git-v2-1",
   expected_instance:$b.instance,version:$b.version,revision:$v.revision,snapshot_id:$v.snapshot_id,
   acceptance:"交到新的 delivery/v2 分支，保留 develop",
   destination:{repository:$repo,base_ref:"refs/heads/develop",target_ref:"refs/heads/delivery/v2"},
   baseline:{revision:$prior.revision,snapshot_id:$prior.snapshot_id,commit:$old}}')
order=$(delivery_work "$proposal")
base=$(jq -c '{id,serial,operation_id,expected_instance:.uid}' <<<"$order")
preview=$(delivery_work "$(jq -c '.+{action:"delivery.preview"}' <<<"$base")")
jq '{source,actions,plan,digest}' <<<"$preview"
delivery_work "$(jq -c '.+{action:"delivery.changes"}' <<<"$base")"
```

- 核对 `plan.repository_id`、基线和目标引用、父提交 `base_commit`、拟创建的 `commit`、Git 树 `tree` 和快照根摘要 `digest`。预览最多列 128 项且路径合计不超过 8 KiB。完整差异用 `delivery.changes` 分页查看，传上页的 `next` 作为下一页的 `offset`。每项包括变更前后的类型和摘要或链接内容，`null` 表示该侧不存在。路径清单的摘要应与 `plan.changes_sha256` 相符。
- 同一仓库的写入依次执行，不同仓库可以并行。轮到当前交付时，重新核对基线、目的地和授权，再从隔离仓库传入增量对象。Git 在同一笔引用事务中核对基线提交和目标不存在。最终写引用前再检查授权。撤权或争用失败时可能已经安装尚未被引用的对象。不会重写已有分支，也不接触用户工作区和暂存区。
- 保留外部基线中原本就有的排除项。若实际 Git 差异会改动这些文件、存在不支持的子模块、快照含 Git 常规检出无法表达的空目录，或没有可提交的差异，则停止。要完整保留空目录可选目录或源码包。工单、模型提示和 JSON 请求均不能提供 Git 凭据。
- 选择以下命令即表示许可创建这一条本机分支。示例使用 15 分钟有效期。开启自动调度时可省略显式执行，按工单状态查看结果。

```bash
grant=$(jq -c --argjson p "$preview" '
  .+{action:"delivery.authorize",request_id:"demo-git-grant-1",version:$p.version,
     digest:$p.digest,actions:$p.actions,expires_ms:((now+900)*1000|floor)}' <<<"$base")
queued=$(delivery_work "$grant")
execute=$(jq -c '{action:"delivery.execute",expected_instance:.uid,id,operation_id,serial}' <<<"$queued")
delivery_work "$execute" | jq '{state,receipt,reason}'
delivery_work "$(jq -c '.+{action:"delivery.steps"}' <<<"$base")"
delivery_work '{"action":"delivery.baselines"}'
```

`delivery.steps` 列出该单的动作、操作 ID、尝试次数、状态和回执。核对已发出的分支更新时，服务要求同一仓库、目标引用、确切提交、父提交、内容和最新引用日志中的原操作标志都匹配。手动重建相同的提交无法补签。缺少日志时保留待核对状态。已核准的外部基线和已确认的输出会追加到 `delivery.baselines`，按项目实例分页，下一页传 `after` 等于上一页的 `cursor`。每次新交付仍需按目标核准。

## 核验和恢复

| 状态 | 处理 |
|---|---|
| `WAITING_APPROVAL` | 尚未授权，重新预览并核对范围 |
| `QUEUED`、`PREPARING` | 已授权或正在准备。领取、创建临时产物及正式发出操作之前分别重查权限 |
| `DRIFTED` | Git 基线已变化，`observed_commit` 记录读到的提交，原授权不能直接重试。应重新集成和验证后再批准新来源 |
| `FAILED` | 确认操作未生效。排除故障后在有效授权内用 `delivery.retry`，复用操作 ID 并递增尝试次数。父目录身份改变或授权到期时需重新核准 |
| `ISSUED`、`UNCERTAIN` | 已发出或结果待核对。先查 `delivery.verify`。使用 `delivery.reconcile` 复核并补记原操作，证据不足则保留现场。禁止再次发送、改派或强制删除项目 |
| `REVOKED`、`CANCELLED` | 尚未发出的操作失去授权。前者可重新核准，后者已关闭 |
| `SUCCEEDED` | `receipt` 保留版本、快照、根摘要、目标、内容摘要、字节数和确认时间。核验发现后续改动时仍保留原回执 |

- `delivery.get`、`delivery.history` 按 `id` 查单或操作历史。后者及 `delivery.list` 每页最多 32 项，下一页传 `after` 等于上页的 `cursor`。核对命令沿用示例中的 `base`。目录的 `digest` 是快照根摘要，`bytes` 累加普通文件长度。包的 `digest` 是整个 tar 文件的 SHA-256。
- 每次更改工单前重读最新订单和看板，传 `expected_instance`、工单 `id`、订单 `serial`、看板 `version` 及新的 `request_id`。用 `delivery.reassign` 加 `executor` 改派，保留初始 Leader 和原始要求。更换 Leader 或人员离任会使未发出的授权失效。改目标或来源用 `delivery.revise` 加完整建单字段，生成关联的新单，重新授权。
- `delivery.revoke` 撤权，`delivery.cancel` 取消。单独停用某个出口用 `delivery.adapter`，传项目实例、看板版本、请求 ID、`method` 和 `enabled:false`。重新启用不会恢复旧授权。撤权对已经发出的动作保留核对义务。不得自动删除、覆盖或撤回目标上的产物。
- 服务重启后准备中断的单按已知失败处理，已发出但无回执的单转为待核对。失去响应时使用原操作的目标身份及内容核对。即使另一个文件字节完全相同，也不能据此替原操作签收。

## 本机出口的边界

- 目录和未压缩的 `.tar` 只取固定的源码快照。保留空目录、可执行标志和通过快照检查的内部软链接。包不携带本机时间和用户信息，长路径和非 ASCII 名称使用 PAX。还原目录和普通文件只授予所有者访问权。
- 遵循[快照采集边界](snapshots.zh-CN.md)，拒绝越界链接、硬链接、缓存、常见凭据文件名和仓库元数据，额外检查私钥头。无法识别任意文件里的所有秘密。批准前请检查源码及全部清单，工单和验收说明中也不要放入密钥。
- 使用物理绝对路径，父路径不能含软链接。先在目标同一父目录独占创建受限的隐藏临时项，刷盘、回读并核对内容，再用禁止替换的重命名发布。原路径已占用时停止。只在可信父目录交付，核验期间避免并发改名或修改。进程突然结束后可能留下 `.mpa-delivery-操作ID-尝试次数`，按历史和内容检查后再处理残留项。服务不会批量删除名称相似的文件。
- 本机适配器没有网络发布、合并或部署权限。跨项目问题仍需按[原复验流程](project-knowledge.zh-CN.md)确认接收方实际加载的版本。

## 验证记录

在 Linux 的一次性项目上用写入版本 13 完成验收，升级到 14 后运行上面的命令。保留了原晋升回执和暂停设置。在读取来源和写入临时目录期间分别撤权，最终目标均未出现。另用 `SIGKILL` 中断测试服务三次，覆盖临时写入中断、正式写出后丢失回执和核对后重启。两次实际发布各有一条发出记录，复核通过后回执齐全。数据库完整性和外键检查通过。

本机 HTTP 演练向五个新路径发起 60 次并发执行请求，涉及 15 份授权。五次发布成功，其余十单明确失败，目标文件内容完整。受限对话设备无法进入管理接口，授权过期后执行被拒绝。构造数据和故障注入见[交付测试](../tests/delivery.rs)和[存储预检测试](../tests/storage_preflight.rs)。

在 Linux、NVMe 和 ext4 上用同一批一万个小文件和 8 MiB 二进制样本跑完 11 次 Run、五步组合和独立验证。在版本 3 生效后导出已验收的版本 2，共 10,105 个清单项。目录逐文件串行写入并刷盘的一次测量为 40.83 秒，复用快照还原的并发限制后为 4.50 秒。后一次演练中，包大小为 18,683,904 字节，导出用时 0.26 秒。两种产物均经独立读取和根摘要复算，重放返回原回执。时间不含预览和授权，受本机负载影响。

[Git 出口测试](../tests/delivery/git.rs)覆盖 SHA-1、SHA-256、并发争用、符号引用、二进制、执行位、软链接、基线和仓库身份变化。六个目标分支同时交付到同一仓库，关闭 Git 自带的锁等待仍能全部完成。另在临时裸库的 Git 引用事务准备后撤权，分支未创建。等待该仓库的另一单也被撤权，目标中没有它的提交对象。另一仓库在等待期间成功交付。在真正写入前后分别终止测试守护进程，确认前者可沿用操作 ID 重试，后者按原引用和日志补记。丢弃 Git 提交确认响应时，程序核验目标后返回成功。升级自写入版本 14 的排队和已确认动作保留原状态。

复用上面的一万个文件与 8 MiB 样本，在原空目录显式放入空的 `.keep` 后建立基线，修改三个文件，按已批准的版本 2 生成 SHA-256 仓库中的新分支。实际差异仅含这三个路径。独立解包后根摘要吻合。一次测量中预览和授权共 3.99 秒、执行 2.61 秒、复核 0.64 秒。

三个项目共用九个席位，重启时中断一次运行，核对保留现场后用原工单重试。九次晋升后，向三个临时裸库并发交付 27 个分支。模拟九份回执未入库，停止进程再启动，发起 54 次并发核对。每个分支只有一次引用更新，父提交、内容、操作标志和 30 条基线映射均吻合。另用 15 份授权并发争用五个目标引用，60 次 HTTP 请求最终只产生五条新分支。
