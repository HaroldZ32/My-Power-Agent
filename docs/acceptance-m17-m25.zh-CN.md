# M17–M25 联合验收

2026-12-19 在 Linux 上验证了 [ROADMAP 的两个场景](roadmap-m17-m25.zh-CN.md#用户最终能做什么)和 [PLAN 的 V1–V8](plan-m17-m25.zh-CN.md#verification)。结论适用于下面列出的环境。文中 v1、v2、v4 是项目版本，写入版本 24、25 指状态库兼容要求。

**登录项目**从指定提交导入。换人、解冲突和联测后，源码包与 PR 中的登录测试文件逐字节相同。回环服务只收到一次推送、一次建 PR 请求。模拟仓库的 `develop` 未移动，用户检出的另一分支和未提交草稿也未改变。

**普通目录**经退回补测后验收为 v2。恢复到原始内容、重启、再还原到已验收内容后，最新版本 v4 仍指向 v2 的验收记录。两项测试在新导出目录中通过。源目录、执行目录和导出目录均无 `.git`。MPA 的私有快照库仍需要 Git。

<a id="reproduce"></a>
## 在本地复跑

本轮在 Linux 上通过格式检查、Clippy 和 518 项 Rust 测试。下列三个用例随完整测试运行。单独复跑时在仓库根目录执行命令，需要 Rust、Python 3、Git、tar 和本机套接字。测试使用一次性身份、临时数据库、脚本宿主和本机[托管平台测试服务](../tests/fixtures/github.py)，无需登录外部服务。

```sh
cargo test --locked --release --test delivery roadmap -- --nocapture
cargo test --locked --release --test exec_git_mcp handover_preserves_a_submitted -- --nocapture
```

从输出中找到三行带前缀的 JSON。每轮独立分配标识，按同一行内的关系核对。

| 前缀 | 如何判断恢复正确 |
|---|---|
| [`roadmap`](../tests/delivery/roadmap.rs) | 用 `order` 找到原目标，`verification` 标识验证 Run。两张交付单 `archive` 和 `github` 引用同一 `snapshot`，各有单独授权。测试时钟推进到次日约定时刻，`reminder` 仅出现一次 |
| [`plain`](../tests/delivery/roadmap.rs) | `rework_versions` 为 2，`revision` 为 4，`approved_revision` 为 2。用 `export` 对照导出回执，`root` 是内容根摘要 |
| [`pending`](../tests/exec_git_mcp/handover.rs) | 换机前 `order` 已提交，`dependent` 仍锁定。接收端用新模型配置执行 `review`，沿用成员的 `run`。解锁后下游的 `input` 必须等于原 `snapshot`。整条链共 5 次执行 |

<details>
<summary>展开本次三个临时项目的回执与关联标识</summary>

下列记录按输出前缀分组。PR 编号和提交属于一次性仓库。换机用例的 `snapshot` 和 `input` 一致。另以四路并发重复该用例 48 次，每轮均满足这一条件。

```json
{
  "roadmap": {
    "archive": "D-bb1828e4f2b329e07e66de48de131117",
    "commit": "5cc63554ae9e8c482a075e6a30ff6cf929cd98c3",
    "digest": "8e7685330f8269e9b3ac534aba5e652c7057af00888acf2d8b83d1e4084a35a2",
    "github": "D-16aac9ef8723e15582718f302ad17eea",
    "instance": "11c4c303ac68709b533c54aa6b1265a3",
    "order": "WO-2b81d97d3dfc5d44e45c",
    "pr": 9,
    "reminder": 20,
    "revision": 2,
    "snapshot": "596967a45081bab21024c765ea4da98c",
    "source": 1,
    "verification": "8cb330df07d3f74a355b0138a689fe74"
  },
  "plain": {
    "approved_revision": 2,
    "export": "D-2e0a2a2f9f99910b54065043154be084",
    "instance": "10bb0fe92311672dd786dd8265d0abd3",
    "order": "WO-7e4025dbbaf374b7c962",
    "revision": 4,
    "rework_versions": 2,
    "root": "7c0fac6fc65a8269375794a1fb6ca004f0e86a764b35cdb19ef384df699e81f6",
    "snapshot": "8ef988e372b6c3860f6d52257e4931fb"
  },
  "pending": {
    "dependent": "WO-4964614c2d09c012fdca",
    "input": "41901d10082eddc1970c2b82d03c2007",
    "instance": "9269607a1ddd927128527d6a24f5ff88",
    "order": "WO-ce8a88de233becc1c01f",
    "review": "0cc95f408b2c8649795bb202e896f27e",
    "run": "74ea5a03c2f125009e5d15dfca84e959",
    "snapshot": "41901d10082eddc1970c2b82d03c2007"
  }
}
```

</details>

<a id="matrix"></a>
## 故障与结果

| 项目 | 操作与观察 | 回归入口 |
|---|---|---|
| V1 原仓库 | 切换用户分支、推进源或目标、撤回授权。过期请求被拒绝，原有分支和工作区未被覆盖 | [回写](../tests/control_plane.rs)、[目标漂移](../tests/delivery/drift.rs) |
| V2 一句话交办 | 导入、组队后打断建单，重发同一请求。三个步骤各有回执。另在真实客户端演练中，每组以 8 路并发提交同一请求 32 次，只产生一个项目、一套团队、一张目标单 | [秘书接管](../tests/control_plane/secretary_intake.rs) |
| V3 多项跟踪 | 等待 A 时接收 B，两次调整 A 的提醒时间，关闭向量服务并更换宿主。重启后只收到修订 3 的一次提醒。A 的配对设备无法读取 B | [会话恢复](../tests/work_queue/continuity.rs)、[改期](../tests/work_queue/followups.rs) |
| V4 跨端确认 | 终端与网页并发决定同一事项，断线后补读同一结果。撤销设备后断开订阅，历史补读也被拒绝 | [双端会话](../tests/control_plane/conversation.rs)、[交付卡片](../tests/delivery/cards.rs) |
| V5 写入中断 | 在对象导入前后、引用核对及工单收尾阶段中断。复用原预留与已保存结果，收尾一次。无有效检查点的改动保留现场。查询 Git 引用异常时停止写入，修复环境后原请求可续办 | [导入](../tests/control_plane/snapshot_import.rs)、[快照与收尾](../tests/exec_git_mcp/snapshot_runs.rs) |
| V6 集成验收 | 改派、更换 Leader、并行修改同一文件、基线推进和联测失败。过期证据无法晋升，冲突双方保留，重新验证通过后才产生正式版本 | [组合](../tests/exec_git_mcp/composition.rs)、[解冲突](../tests/exec_git_mcp/conflicts.rs)、[旧版本复验](../tests/work_queue/projects.rs) |
| V7 两项交付 | 未配置 GitHub 时先交付源码包。创建 PR 后丢弃响应并强停守护进程。重启时保留 `UNCERTAIN`，主动对账补回执，没有重复开发、推送或建 PR，未执行合并 | [按目标建单](../tests/delivery/plan.rs)、[丢失响应](../tests/delivery/github.rs)、[跨项目复验](../tests/delivery/handoff.rs) |
| V8 升级与换机 | 在升级事务内终止进程，回滚后核对快照，再升级两次。隔离还原、原机停用与新机接手后，旧实例、设备、Agent 凭据不能继续写入。原来暂停的调度仍暂停。激活前可签发退回凭证 | [还原](../tests/storage/restore.rs)、[交接与退回](../tests/exec_git_mcp/handover.rs)、[运行记录](../tests/exec_git_mcp/environment.rs) |

<a id="hosts"></a>
## 真实客户端演练

另在独立 HOME 下启用实际 CLI。模型和 GitHub API 使用回环服务，固定模型回复，Git 推送使用临时仓库。以下是本轮手工组合的结果。上面的 Rust 命令可在没有这些客户端的环境复跑。

| Leader 和成员 | 秘书切换 | 独立运行 Python 单测 |
|---|---|---|
| Codex 0.179.0 | Pi → DSH | Codex |
| DSH 0.2.2-rc.5 | Codex → Pi | DSH |
| Pi 1.10.0 | DSH → Codex | Pi |
| AGY 1.6.0 | AGY → Codex | Pi |

- **验收后升级。** 用写入版本 24 的程序接管登录项目。先验收一名成员的成果，再换人并解冲突。终端确认正式版本后，用临时数据库触发器延长升级事务，确认写锁后强停。回滚保留导入基线、v2 验收记录和全部快照。升到写入版本 25 后旧程序拒绝启动。四组分别完成两项交付、配对设备补读和目录迁移，均只收到一条改期后的提醒。四份源码包的 SHA-256 同为 `ce814b519f572cf1ab129d8f91881525d8d7835f21071a5f77e696708edc056d`。这个摘要对应手工样本，仓库内 `roadmap` 样本的文件内容另有定义。
- **验收前换机。** 另跑五组 Leader 宿主切换，分别是 DSH → Pi、Pi → Codex、Codex → DSH、AGY → Codex、Codex → AGY。换机用同机不同目录和独立进程模拟。两个项目共八个交付出口在接手后全部关闭，已结束的 Run 无需重做。重新配对后可补读原提醒，显式恢复调度后才继续验收。
- **终端与网页。** Firefox 161.0 在 320、390、412 和 1280 像素宽度下核对交付要求和时区。终端与网页在 55 轮对话后仍能获得同一待确认结果。在 PATH 仅提供 Git 与 Node 的隔离目录验证了中文 `mpa demo`、本地队列和快照还原，缺少 AI 客户端时自动执行保持关闭。

[AGY 的独立检查](harnesses.md#守护进程中的-gemini-api-登录)可复跑工具发现、身份和中断。真实模型的判断质量、计费、线上仓库权限和网络条件均未在本轮验证。[SVN 与 Mercurial](../tests/e2e/vcs_contracts.py)只验证本地回执契约。当前可选交付方式和重新授权步骤见[交付指南](delivery.zh-CN.md)与[换机指南](recovery.zh-CN.md#换机交接)。

<a id="storage"></a>
## 存储与恢复

从 M16 样本分别直升和经写入版本 1 至 24 逐步升级，包含写入版本 22 两种记忆库样本。最终重复执行写入版本 25 的迁移。两条路径得到相同的二进制摘要与交付提交。另用 18 个数据库演练隔离还原。完成第一步后强停，重试和核验用时 4.54 秒。

下表为一次 Linux 持久磁盘观测，样本含一万个小文件和一个 8 MiB 二进制文件。字节变化统计私有快照目录中各阶段的逻辑净增量，包括还原视图。四份视图校验完即移除。回收后重新还原基线与最终版本，独立计算内容根并与各自原记录核对。结果供复验时对照，耗时随硬件与负载变化。

| 操作 | 用时（毫秒） | 字节变化 |
|---|---:|---:|
| 确认导入 | 5,279.7 | +10,783,240 |
| 改三处 | 396.4 | +42,342 |
| 并发还原四份 | 4,943.6 | +38,908,684 |
| 二进制改写 4 KiB | 769.0 | +8,410,152 |
| 替换整个二进制文件 | 772.9 | +8,407,392 |
| 回收两个中间版本 | 501.4 | −8,362,944 |

按[跨版本兼容说明](storage-preflight.zh-CN.md#在临时目录验证跨版本兼容)准备旧程序。单独核对当前版本时可运行以下命令。选择空间充足、路径较短的临时目录，使用持久磁盘复测前可先将 `TMPDIR` 指向该目录。

```sh
cargo build --locked --release --bins --target-dir target
python3 -B tests/snapshot_trial/daemon.py --snapshot-project
python3 -B tests/e2e/offline_backup.py
python3 -B tests/e2e/handover.py --trials 18
```

若还原中断或碰到外部锁，按[隔离还原的状态表](recovery.zh-CN.md#还原隔离副本)处理。旧机停用后的退回条件见[中断与回退](recovery.zh-CN.md#中断与回退)。恢复旧文件不能撤销已经发生的外部操作。
