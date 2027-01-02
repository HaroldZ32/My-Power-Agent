# 正式版本交付

从[快照项目的正式版本](snapshots.zh-CN.md#联合验证和正式版本)取出已验收的源码。Leader 可以为同一版本提出多张交付单。每个目的地独立授权、执行和核验。切到新版本不会改变在途工单的来源。交付故障也不会退回已通过验收的开发工单。

## 建单与核准

Leader 在执行用户的交付请求时，从上下文 `versions` 选取明确的版本和快照，在回复的 `actions` 中按目标列出 `delivery.create`。可以指定项目席位 `executor`，默认由 Leader 负责。执行者是受委派的责任人，实际读写由受控适配器完成。宿主无需获得目标写权限。只有用户 0 可以批准。秘书、成员、交接说明和模型回复都不能授权。

在 `mpa` 或 `mpa 0` 的对话页按 `/` 选「交付与回执」。也可在[网页核对交付](conversation.zh-CN.md#核对交付)，用独立配对权限查看和决定。普通提案确认和聊天授权不能批准交付。

在本机首页通过秘书核对目录或归档交付后，打开该会话的「回执」，选择本次交付记录。发布、重试或对账确认成功后，详情会显示当次批准的完整路径。路径只供本机用户查看，模型的工具结果不会带上目录。这里显示的是当时的记录，查看不会重新交付，也不会重新检查文件是否仍在原处。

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

## 本机交付中断后

如果目录或源码包已经发布，服务却没能保存回执，启动时会按原交付单核对一次。只有项目仍可执行、没有暂停、授权仍有效，且原操作、尝试、目标父目录、发布对象身份和内容摘要都吻合，才会补记一次成功回执。可用 `delivery.get` 查看原单的 `receipt.reconciled` 和 `attempt`。核对期间其他成员可以工作。

目标丢失、内容改变、同内容的替换件、授权失效或证据不完整时保留 `UNCERTAIN`。这次检查不会再次发布文件、签发新尝试或访问远程服务。请核对原目标，再用 `delivery.reconcile` 检查原单。Git 和 GitHub 交付仍按下文分步核对，未确认的推送和创建 PR 不会被自动重发。

## 让 Leader 处理已登记的交付要求

秘书收到[源码包和 PR 的要求](secretary.zh-CN.md#交付要求和次日进度)后，只记录意向。正式版本晋升后，用户在本机补充交付目标。没有仓库信息时可以先填源码包，稍后单独填 PR。填目标不需要访问 GitHub，也不会打开目标路径。

### 从终端补充目标

1. 在本机运行 `mpa` 或 `mpa 0`。按 P 选项目，按 `/` 选「交付与回执」，打开已验收版本的「补充交付目标」。列表先显示需要核对的交付，然后是待填目标和历史记录。已办结、已停止跟踪或还没[晋升正式版本](snapshots.zh-CN.md#联合验证和正式版本)的事项不显示此入口。旧服务须先升级到支持 `delivery.plan.v1` 的版本。
2. 两个目标都未登记时，选择「源码包和 PR」「仅源码包」或「仅 PR」。只剩一项时直接填写。源码包填写绝对路径，文件名以 `.tar` 结尾，文件须尚不存在。PR 填写 GitHub 的 `所有者/仓库名`、新分支短名（如 `delivery/login`）和公开标题。基线分支沿用交办原话。不要输入令牌或带凭据的网址。
3. 为 PR 核对与基线提交内容一致的 MPA 版本号。若有接管记录，表单会带出当时的版本号，可以修改。再填从可信渠道核对的完整 40 位 Git 提交号。按回车前进，↑ 返回上一项，Esc 放弃整张表单。
4. 阅读项目、已验收版本、快照与具体目标。↑↓ 滚动，Y 给 Leader 登记准备单，N 或 Esc 取消。即使项目已切换到其他版本，来源仍是该目标获准的版本。自动执行已开启时 Leader 可能立即运行并产生费用。若工单板已变动，请按 R 刷新，确认有无准备单，再按最新状态办理。
5. Leader 提案后，在同一列表[逐单核对和授权](conversation.zh-CN.md#核对交付)。授权源码包不会批准 PR，PR 也不会合并。交付卡片含目标详情，仅向具备交付查看权限的设备开放。

### 从命令行补充目标

以下示例接续项目 `app` 的交办 `login-full`，使用 Bash 和 jq。先核对版本验收记录、[GitHub 仓库绑定](#绑定仓库)和导入基线。示例假设项目 v1 对应目标仓库 `develop` 的确切提交。将其完整 SHA-1 放入 `BASE_COMMIT`，将新源码包的绝对路径放入 `ARCHIVE`。替换示例仓库、交付分支和标题。勿在参数中填写访问令牌。

```bash
app_work() {
  mpa_project work --name app "$1"
}
mpa_project secretary '{"action":"status"}' | jq -e '.capabilities | index("delivery.plan.v1") != null'
intake=$(mpa_project secretary '{"action":"receipt","request_id":"login-full"}')
board=$(app_work '{"action":"list"}')
approved=$(jq -er --argjson r "$intake" '
  .orders[] | select(.id==$r.order_id and .state=="ACCEPTED") |
  .integration.promoted_revision' <<<"$board")
source=$(app_work "$(jq -nc --argjson v "$approved" '{action:"version.get",revision:$v}')")
base=$(app_work '{"action":"version.get","revision":1}')
jq '{order_id,revision,snapshot_id,verification}' <<<"$source"
plan=$(jq -enc --argjson b "$board" --argjson s "$source" --argjson base "$base" \
    --arg tar "${ARCHIVE:?}" --arg commit "${BASE_COMMIT:?}" '
  select($s.uid==$b.instance and $base.uid==$b.instance and $s.action=="version.promote") |
  {action:"delivery.plan",expected_instance:$b.instance,version:$b.version,
   request_id:"login-targets-1",order_id:$s.order_id,revision:$s.revision,snapshot_id:$s.snapshot_id,
   targets:[{method:"archive",destination:$tar},
            {method:"github",destination:{repository:"example/library",base_ref:"refs/heads/develop",
             target_ref:"refs/heads/delivery/login",pull_request:{title:"补齐登录测试"}},
             baseline:{revision:$base.revision,snapshot_id:$base.snapshot_id,commit:$commit}}]}')
printf '%s\n' "$plan" | jq .
```

核对无误后，提交同一份请求。断线重试时保留原始 `plan`，包括工单板版本和请求 ID。其他客户端只能按各自权限核对已提出的交付。

```bash
prepared=$(app_work "$plan")
app_work '{"action":"list"}' | jq --argjson p "$prepared" '
  .orders[] | select(.id==$p.id) | {state,note,delivery_plan}'
```

- 仅本机管理套接字接受 `delivery.plan`。原事项须仍在跟踪，目标已验收且与晋升记录匹配。按原话的顺序选择部分或全部出口。同一目标、正式版本和方式只登记一次。主动再次交付请用[独立建单](#建单与核准)。
- 服务给当前 Leader 排一张只读准备单。关闭自动执行时继续等待。模型收到来源、版本、快照、方式和 PR 基线分支。导出路径、仓库和提交等目标参数由服务保存。Leader 可用 `wait` 说明阻塞，或用 `submit`、核对证据和唯一动作 `{"action":"delivery.propose"}` 提案。
- 提交成功后，准备单的 `delivery_plan.delivery_ids` 列出交付单。先核对每张单的预览，再分别授权。项目切换版本后来源保持不变。源码包可单独交付，PR 止于创建。
- 目标填错时，提案前可取消准备单并重新登记。办结或停止跟踪原事项后，未提交的准备单不能再建单。已提出的交付单需单独取消或撤权。执行失败或结果不明时，按[核验和恢复](#核验和恢复)处理原单。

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

## 推送到 GitHub 并创建 PR

`method:"github"` 适用于 GitHub.com 同一仓库内的 SHA-1 分支。目标分支必须不存在。服务只会向一个明确的目标推送，按需创建一份 PR。它没有合并、部署、删除或更新现有引用的接口。推送和 PR 可能触发目标仓库已配置的流水线，请事先检查仓库规则。

### 绑定仓库

在守护进程的状态目录创建 `credentials.github.json`，仅限当前用户读写，权限 `0600`。禁止使用软链接、硬链接或共享目录。文件是 JSON 数组，每个仓库只配一项。每项包含 `repository`（如 `example/library`，大小写与 GitHub 返回的全名一致）、`id`（[仓库元数据](https://docs.github.com/en/rest/repos/repos#get-a-repository)中的数字 ID）和 `token`。在可信编辑器或凭据管理工具中填入密钥。不要将密钥放入命令行、项目、交办消息、模型提示或工单。

使用仅限该仓库、短期有效的[安装令牌](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/authenticating-as-a-github-app-installation)。推送需要仓库内容写权限，开 PR 另需[拉取请求写权限](https://docs.github.com/en/rest/pulls/pulls#create-a-pull-request)。仓库保护和工作流权限仍生效。令牌到期后由管理员更新文件。适配器不会请求扩大权限。未配置、权限不符、仓库改名或身份不符时停止。凭据仅用于固定的 GitHub API 和隔离仓库的 Git HTTPS 子进程。关闭代理、跳转及用户 Git 配置，服务不记录上游错误正文。

### 核对提案和授权

示例沿用上文的 `delivery_work`。事先在可信渠道核对仓库全名和 `develop` 的完整提交号，分别放入非机密变量 `repo` 和 `old`。本次基线必须与项目版本 1 的快照内容相符。目标为 `delivery/v2`。以下命令先在本机建单并预览，只读取远端。确认提案中的 PR 标题和正文确实允许公开。

```bash
board=$(delivery_work '{"action":"list"}')
source_v=$(delivery_work '{"action":"version.get","revision":2}')
external_v=$(delivery_work '{"action":"version.get","revision":1}')
proposal=$(jq -enc --argjson b "$board" --argjson v "$source_v" --argjson prior "$external_v" \
  --arg repo "$repo" --arg old "$old" '
  select($v.approved_revision and $v.uid==$b.instance and $prior.uid==$b.instance) |
  {action:"delivery.create",method:"github",request_id:"demo-github-v2-1",
   expected_instance:$b.instance,version:$b.version,revision:$v.revision,snapshot_id:$v.snapshot_id,
   acceptance:"只推送新分支和创建 PR",
   destination:{repository:$repo,base_ref:"refs/heads/develop",target_ref:"refs/heads/delivery/v2",
     pull_request:{title:"交付已复验的版本 2"}},
   baseline:{revision:$prior.revision,snapshot_id:$prior.snapshot_id,commit:$old}}')
order=$(delivery_work "$proposal")
base=$(jq -c '{id,serial,operation_id,expected_instance:.uid}' <<<"$order")
preview=$(delivery_work "$(jq -c '.+{action:"delivery.preview"}' <<<"$base")")
jq '{source,actions,plan,digest}' <<<"$preview"
delivery_work "$(jq -c '.+{action:"delivery.changes"}' <<<"$base")"
```

- 仅推送时省略整个 `pull_request` 字段。新建远端分支和推送由一次 Git 请求完成，必须同时列明 `create_branch` 与 `push`。创建 PR 还需 `open_pr`。适配器不支持事后追加动作。每次核准都使用当前预览的完整动作列表。
- 预览会读取远端引用并在一次性裸仓库生成候选。核对源快照、仓库身份、完整提交、文件树、完整差异和目标引用。变更路径超过一页时继续查 `delivery.changes`。推送以[要求目标不存在的显式租约](https://git-scm.com/docs/git-push)保护新引用。GitHub 无法将基线读取、新分支推送和开 PR 包在一笔本机事务中。适配器在每次写入前重查基线，检查期间基线仍可能前移。已发出的动作保留核对记录。
- 批准后开启自动调度的项目可以自行执行。下面演示显式执行，授权有效期为 15 分钟。

```bash
grant=$(jq -c --argjson p "$preview" '
  .+{action:"delivery.authorize",request_id:"demo-github-grant-1",version:$p.version,
     digest:$p.digest,actions:$p.actions,expires_ms:((now+900)*1000|floor)}' <<<"$base")
queued=$(delivery_work "$grant")
execute=$(jq -c '{action:"delivery.execute",expected_instance:.uid,id,operation_id,serial}' <<<"$queued")
delivery_work "$execute" | jq '{state,step,pushed,receipt,reason}'
delivery_work "$(jq -c '.+{action:"delivery.steps"}' <<<"$base")"
delivery_work "$(jq -c '.+{action:"delivery.verify"}' <<<"$base")"
```

### 分步核对

`step` 标记当前外部动作。推送和开 PR 各有持久的操作 ID，分别写进提交说明和 PR 正文。第一个动作完成后，`pushed` 保留推送回执。最终回执的 `pull_request.url` 和 `number` 标明找到的 PR。已确认推送后重新核准时只请求 `open_pr`。执行者或授权过期不会自动删除分支。

- 明确拒绝用 `delivery.retry` 重试当前步骤。结果未知时先用 `delivery.verify` 只读核对，再用 `delivery.reconcile` 补记有证据的结果。核对推送时要求仓库、目标引用、确切提交、父提交、文件树和操作标记匹配。核对 PR 时还检查头尾仓库、分支、提交、标题、正文与链接，包含已关闭的 PR。一次精确查询返回 100 条、存在歧义、分支移动、原记录被编辑或无法查清时，保留待核对状态。不得靠再次发送来探测上次结果。
- 补记推送成功后，如果仍有开 PR 的步骤且未撤权，工单回到队列。已关闭自动调度时需以最新 `serial` 显式执行。若基线已经变化，按下一节重新集成。已推送过的分支继续保留，修订时选择另一个尚不存在的目标。恢复或重试均不改写已验收版本。

## 外部基线变化后重新集成

基线分支前移或被重写后，Git 交付会暂停。已授权的单在执行中发现变化时，先记下 `DRIFTED` 和 `observed_commit`，再尝试从同一仓库读取新提交。可安全读取时，`external` 记录一份独立快照。原始来源、基线、目标和旧回执仍保留。预览时发现变化会返回 `git_baseline_changed`。此时只有用户确认采集后才保存输入。

沿用上一节的 `delivery_work` 和原始 `order`，下面的命令只读差异。核对仓库、基线引用、前后两个提交、根摘要、排除项数量和路径。若 `fast_forward` 为假，历史有分叉或改写，要特别核对删除和覆盖。按 `next` 传 `offset` 分页，全部页面的 `digest` 要一致。

```bash
paused=$(delivery_work "$(jq -c '{action:"delivery.get",id,expected_instance:.uid}' <<<"$order")")
key=$(jq -c '{id,operation_id,serial,expected_instance:.uid}' <<<"$paused")
drift=$(delivery_work "$(jq -c '.+{action:"delivery.drift"}' <<<"$key")")
jq '{plan,items,next,digest}' <<<"$drift"
```

如已保存的 `external.commit` 与刚核对的提交一致，沿用原输入。若尚未采集或基线再次变化，确认后运行以下命令。服务重读提交并核对差异摘要。中断后用原请求重试，已封存的内容可按原快照 ID 补登记。遇到 `capture_error`、仓库身份变化、基线丢失或不安全的文件，先检查原仓库和工单历史，不要直接重发写操作。

```bash
if [[ $(jq -r '.external.commit' <<<"$paused") != $(jq -r '.plan.commit' <<<"$drift") ]]; then
  capture=$(jq -c --argjson d "$drift" '
    .+{action:"delivery.capture",version:$d.version,digest:$d.digest,
       request_id:("capture-"+$d.digest)}' <<<"$key")
  paused=$(delivery_work "$capture")
fi
board=$(delivery_work '{"action":"list"}')
jq '{source,baseline,external}' <<<"$paused"
jq '{project_version,leader,automatic}' <<<"$board"
```

确认要把该外部变化合入显示的内部正式版本。如果用户已经开始下一版，这一步决定要采用哪个内部版本。原交付单不会跟随看板自动切换。示例指定成员 62 处理 `src` 内的冲突，由 63 在独立工作区做联合验证。请按团队、实际授权路径和验收条件修改。省略 `write_paths` 时不能改动冲突文件。

```bash
combine=$(jq -ec --argjson b "$board" '
  select(.uid==$b.instance and .state=="DRIFTED" and .external.snapshot_id) |
  {action:"delivery.integrate",expected_instance:.uid,id,serial,operation_id,
   version:$b.version,request_id:("integrate-"+.external.snapshot_id),
   external_id:.external.snapshot_id,revision:$b.project_version.revision,
   snapshot_id:$b.project_version.snapshot_id,write_paths:["src"],resolver:"62",verifier:"63",
   checks:"运行项目联合测试并核对外部改动",acceptance:"保留双方独立改动并解释冲突选择"}' <<<"$paused")
ticket=$(delivery_work "$combine")
jq '{goal_id,integration_id,external_input}' <<<"$ticket"
```

新目标采用[组合、冲突处理和联合验证](snapshots.zh-CN.md#联合验证和正式版本)流程。以旧外部基线快照为共同输入，左侧为选定的内部正式版本，右侧为独立的外部快照。冲突订单只能写入列出的冲突路径。Leader 核对处理结果和验证报告。返工时仍需保留该外部输入及指定的检查条件。若内部版本再次变化，旧候选失效，任务显示 `stale_external_input`。核对新版本后另起集成请求并使用新的请求 ID。自动调度暂停的项目需按原有策略恢复领取才能继续。

```bash
board=$(delivery_work '{"action":"list"}')
goal=$(jq -ec --arg id "$(jq -r '.goal_id' <<<"$ticket")" '.orders[]|select(.id==$id)' <<<"$board")
jq '{state,acceptance,result,integration}' <<<"$goal"
```

等目标达到 `SUBMITTED`，核对结果和验证证据后，由用户决定晋升。晋升不会自动向外部仓库写入。下面再为新来源建立关联修订，沿用原目的地并生成新操作 ID。

```bash
promotion=$(jq -ec --argjson b "$board" '
  select(.state=="SUBMITTED" and .integration.verification.passed) |
  {action:"version.promote",id,version:$b.version,expected_instance:$b.instance,
   request_id:("promote-"+.integration.id),order_version:.version,
   revision:.integration.revision,integration_id:.integration.id,
   snapshot_id:.integration.snapshot_id,verification_run:.integration.verification.run,
   note:"已核对外部输入和联合测试"}' <<<"$goal")
approved=$(delivery_work "$promotion")
board=$(delivery_work '{"action":"list"}')
revision=$(jq -ec --argjson b "$board" --argjson v "$approved" '
  select(.external.snapshot_id==$v.external_input.snapshot_id and .uid==$b.instance) |
  {action:"delivery.revise",id,serial,operation_id,expected_instance:.uid,version:$b.version,
   request_id:("revise-"+$v.integration_id),revision:$v.revision,snapshot_id:$v.snapshot_id,
   method,destination,executor,acceptance,
   baseline:{delivery_id:.id,snapshot_id:.external.snapshot_id,commit:.external.commit}}' <<<"$paused")
order=$(delivery_work "$revision")
base=$(jq -c '{id,serial,operation_id,expected_instance:.uid}' <<<"$order")
preview=$(delivery_work "$(jq -c '.+{action:"delivery.preview"}' <<<"$base")")
jq '{source,actions,plan,digest}' <<<"$preview"
```

再按上一节核准并执行，给授权请求换一个新的 `request_id`。新分支的父提交应为采集的外部提交，变更清单只包含相对该提交需要写入的路径。基线再次变化时重新核对。切到另一仓库时单独核准新目标并增加映射，先前的映射可用 `delivery.baselines` 追溯。

## 用交付回执发布修复

A 报告的问题由 B 修复。先按[跨项目问题单](project-knowledge.zh-CN.md#a-调-b-的接口出错)建立有 `report` 和 `receipt` 权限的关系，把问题绑定到 B 的修复目标。用户验收并晋升该目标后，为具体目的地核准交付。B 的 Leader 可在 `deliveries` 中用 `order_id` 对照问题的 `repair`，再核对交付方式和版本。存在多个候选时先问清选哪份。

也可以通过本机管理端操作。示例中问题第一轮的序号为 2，交付单已完成。用双方的 `issue` 查询操作 `list` 查 `id`、`round`、`serial` 和当前工作队列 `version`。每次新操作都要用新请求 ID，断线重放使用原参数。

```bash
mpa_project issue --name B '{"action":"list"}'
mpa_project issue --name B '{"action":"deliver","id":"I-替换","round":1,"serial":2,"delivery_id":"D-替换","tests":"登录接口回归通过","version":22,"request_id":"announce-1"}'
mpa_project issue --name A '{"action":"list"}'
```

守护进程使用 B 自己的已确认回执，核对该轮修复的晋升记录、Run、来源和授权。要求创建 PR 的交付单还须有推送与 PR 两份回执。只允许引用已完成的交付单。传入原始 `receipt`、错误版本或错误摘要都会被拒绝。回执中的 `revision` 转成 `v` 加版本号，例如 `v2`。恢复旧内容后使用恢复产生的新版本号。源码包的 `digest` 为原始 tar 文件的 SHA-256，其他方式使用经核验的快照内容根。接收方能读到版本、快照 ID、方式、摘要和你明确公开的 `tests`，请勿在说明里填写私密信息。交付路径、审批记录、仓库地址和 PR 链接不会自动转发。

问题进入 `AWAITING_VERSION`。建分支、创建 PR 和导出源码都无法证明 A 已部署新版。等测试环境实际可用后，A 分配一个独立、就绪的回归子单，指定环境。这里的 `release` 和 `digest` 是目标值。

```bash
mpa_project issue --name A '{"action":"verify","id":"I-替换","round":1,"serial":3,"order":"WO-替换","environment":"staging","release":"v2","digest":"目标摘要","version":15,"request_id":"verify-1"}'
```

复验成员独立读取实际加载的版本、计算摘要并复现原故障，在提交里报告 `observed` 和 `evidence`。无法测量时等待。修复参与者、该交付的 Leader 和执行者均不能复验或复核。实测版本或摘要不符时，退回测试单重新加载。验收及结案都会重新核对当轮授权、回执和原始 Run 证据。复验通过且经独立审核后，A 用 `resolve` 解除这一项问题锁。测试失败时用 `reopen` 进入下一轮。原先的手动暂停、审批和其他问题仍有效。具体操作见[复验与结案](project-knowledge.zh-CN.md#a-调-b-的接口出错)。

## SVN 和 Mercurial 契约样例

`python3 -B tests/e2e/vcs_contracts.py` 在临时目录创建本地仓库，需要 Python 3、`svn`、`svnadmin`、`svnlook` 和 `hg`。[样例](../tests/e2e/vcs_contracts.py)约定回执绑定出口、仓库身份、相对路径、预期基线、实际版本和文件 SHA-256。用固定版本回读文件，篡改任一字段都应失败。路径用带空格的文件名，拒绝越界、元数据路径和软链接。

| 验证项 | Subversion 1.14.5 | Mercurial 7.2 |
|---|---|---|
| 版本和回读 | 仓库 UUID 与修订号，按修订号读取 | 样例仓库名与根变更集，按完整节点 ID 读取 |
| 冲突 | 陈旧工作副本提交失败，更新后状态为冲突 | 分歧推送失败，合并后有未解决路径 |

两份样例只覆盖本地普通文件。生产交付未启用这两种出口，建单时会拒绝。远端凭据、目录和元数据保真、未知结果核对仍需独立验证。

## 核验和恢复

| 状态 | 处理 |
|---|---|
| `WAITING_APPROVAL` | 尚未授权，重新预览并核对范围 |
| `QUEUED`、`PREPARING` | 已授权或正在准备。领取、创建临时产物及正式发出操作之前分别重查权限 |
| `DRIFTED` | Git 基线已变化，`observed_commit` 记录读到的提交，原授权不能直接重试。按[外部基线变化后重新集成](#外部基线变化后重新集成)核对变化，批准新来源 |
| `FAILED` | 确认操作未生效。排除故障后在有效授权内用 `delivery.retry`，复用操作 ID 并递增尝试次数。父目录身份改变或授权到期时需重新核准 |
| `ISSUED`、`UNCERTAIN` | 已发出或结果待核对。先查 `delivery.verify`。使用 `delivery.reconcile` 复核并补记原操作，证据不足则保留现场。禁止再次发送、改派或强制删除项目 |
| `REVOKED`、`CANCELLED` | 尚未发出的操作失去授权。前者可重新核准，后者已关闭 |
| `SUCCEEDED` | `receipt` 保留版本、快照、根摘要、目标、内容摘要、字节数和确认时间。核验发现后续改动时仍保留原回执 |

- `delivery.get`、`delivery.history` 按 `id` 查单或操作历史。后者及 `delivery.list` 每页最多 32 项，下一页传 `after` 等于上页的 `cursor`。核对命令沿用示例中的 `base`。目录的 `digest` 是快照根摘要，`bytes` 累加普通文件长度。包的 `digest` 是整个 tar 文件的 SHA-256。
- 每次更改工单前重读最新订单和看板，传 `expected_instance`、工单 `id`、订单 `serial`、看板 `version` 及新的 `request_id`。用 `delivery.reassign` 加 `executor` 改派，保留初始 Leader 和原始要求。更换 Leader 或人员离任会使未发出的授权失效。改目标或来源时，用 `delivery.revise` 提交完整建单字段。省略 `executor` 会沿用原单执行人并重新检查席位。关联的新单必须重新授权。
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

[基线变化测试](../tests/delivery/drift.rs)覆盖核准前后变化、历史改写、外部路径冲突、内部版本变化、采集中断和返工复验。用写入版本 15 生成已交付、排队和基线已变化三种记录，升级到 16 后执行上面的重新集成命令。分别在外部快照的私有引用写入前后终止测试服务，再次采集均复用原快照 ID，未创建额外分支。

在一次性项目上分别用 Codex CLI 0.179.0、DSH 0.2.2-rc.5 和 Pi 1.10.0 配合本机模拟模型，由成员读取三方冲突并处理，另一成员在独立工作区验证，Leader 复核。新版本交付后，额外的上游文件和早先交付的分支都保持原样。另在本机 HTTP 接口上对采集、集成、晋升、修订、授权和执行各提交八次相同请求，重启后按原请求核对，共创建一份输入、一个集成目标和一个新分支。

在相同的一万个文件和 8 MiB 样本上，外部仓库增加了 257 条修改。按 128、128、1 条读取三页差异，采集并还原后逐文件核对。核准版本 5 后重新交付，父提交与外部提交一致，保留了 257 条修改，实际新增差异仍只有原来的三个路径。

另一次三项目演练中，27 份交付单的外部基线均在授权后变化。终止进程时有 16 单暂停、4 单准备、7 单排队。重启后按原操作重试四单，从暂停记录补采 12 份输入，核对 27 个独立快照。每个项目各选一份原版本 2 的单，明确选择当前版本 4 重新集成，晋升到版本 5 后另行核准。三个仓库各新增一个分支，父提交和同事新增的文件均吻合。

[GitHub 交付测试](../tests/delivery/github.rs)用临时裸仓库、真实 Git HTTP 传输和[本机模拟 API](../tests/fixtures/github.py)。测试包括拒绝越权动作、身份改变、撤销权限、移走凭据、上游推进、PR 被关闭、来源仓库不符、重复记录和本地回执未提交。写入版本 16 升级至 17 后保留已有回执、外部输入和暂停设置。运行上述示例时，只得到一个新分支和一份 PR。未使用真实 GitHub 账户测试适配器的写操作。

在 Git 推送生效和模拟 PR 创建成功后分别终止守护进程，各发出 12 次并发核对。共发生一次推送和一次开 PR。模拟另一份 PR 请求无响应且找不到匹配记录，追加 24 次核对或执行请求后仍待核对，另一个目录交付成功。另一轮有 13 单争用七个目标，发起 52 次 HTTP 执行请求，故意丢弃七份 PR 响应。重启后并发核对 35 次，核对到 14 份分步回执。受限设备访问的 17 项管理操作均被拒绝。

在相同的一万个文件和 8 MiB 二进制样本上，用本机模拟 GitHub 创建两个分支和两份 PR。首次交付只修改三个路径，预览和授权共 1.60 秒、执行 0.87 秒、核对 0.01 秒。外部增加 257 条修改后重新集成并批准版本 5。第二个分支保留全部外部变更，独立解包复算摘要一致。这些时间仅反映本机传输。

[跨项目复验测试](../tests/delivery/handoff.rs)在两个快照项目间传递源码包。只在包末尾追加空字节，登录回归仍通过，摘要校验拒绝验收。换回原包后再删除步骤回执或改动 Run 的实测证据，均无法解锁。另用版本 17 的两个项目和四张问题单模拟升级中断。升级到 18 后，保留一份原有修复声明和一笔待执行交付。分别在修复发布和解锁后强制终止服务，48 次发布请求共关联三个问题轮次，36 次结案请求只移除两把锁。撤销关系下的锁、旧问题和人工审批仍保留。
