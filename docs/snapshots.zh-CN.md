# 本机工程快照

`mpa_project snapshots JSON` 通过本机管理套接字调用 `POST /api/v1/snapshots`。旧项目可先试采集和还原。现有 Hub、分支、工单领取方式均保持不变。操作不会在原目录运行 `git add`、提交或检出。旧命令 `new --snapshot` 仍可能改动原仓库，请勿把它用作只读采集。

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

状态库最低写版本升至 7。快照记录和保留关系与工单共用 SQLite。每个项目实例在受管数据目录使用独立的 `snapshots/<uid>.git`，不接受远端、外部对象池或用户配置。Git 仅用作本地对象索引。相同内容可以产生多个 ID，复用文件和目录对象。采集或合并成功只表示快照已经登记，不改变工单验收、正式版本及外部交付状态。

1. 先登记请求、参数摘要、操作 ID 和预期记录。操作 ID 同时用作快照 ID。随后写入对象、固定独立引用并刷盘。读回校验后，在同一事务登记不可变记录、映射及保留原因，提交后发送变化通知。
2. 重启时检查未完成记录。若引用和内容完整，按原意图补登记。否则隔离为 `quarantined`，保留现场。可修复存储后重放完全相同的原请求。已完成的快照缺失时，须从配套备份恢复。切勿以当前目录或另一版本代替。
3. 手动采集及合并默认保留。最后一项保留解除后至少等七天。写入中的父快照、仍有任一业务引用的快照均受保护。回收先在事务里复查并标为 `collecting`，再核对保留对象、移除引用并清理独占内容。中断可续做。已回收 ID 保留审计记录，原请求不能复活它。
4. 删除项目后，旧实例的私有库和记录保留供人工核查，同名实例无法接管。备份时同时保存状态库和托管数据目录。升级与回退见[预检说明](storage-preflight.zh-CN.md)。

## 复验

```sh
cargo build --locked --release --bins
python3 -B tests/snapshot_trial/daemon.py --small
python3 -B tests/snapshot_trial/daemon.py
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
