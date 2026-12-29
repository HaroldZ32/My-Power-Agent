# V21 与 V25 的传输和升级复验

## 运行方式

从仓库根目录执行。准备 Python 3、tmux、Git、Node.js、Pi 及其 SDK，允许 Unix 套接字与本机回环。候选目录含 `agent-channel` 和 `mpa`。两个旧版目录各自提供对应提交构建的同名程序及 `plugins/pi`。标准 Cargo 目录 `target/release` 也可从该工作树加载插件。脚本在临时 HOME 建立身份、项目、凭据与回环账户。

```bash
export MPA_E2E_BIN_DIR="$PWD/target/release"
export OLD071=/path/to/v0.7.1
export M71_BIN_DIR=/path/to/writer55
bash tests/e2e/team_matrix.sh matter-transport
bash tests/e2e/team_matrix.sh protocol
```

[传输探针](../tests/e2e/matter_recovery.py)对新请求明确发送 `dispatch_protocol=2`，校验请求号、协议和首次入队状态。[旧库生成器](../tests/e2e/autonomy_legacy.py)只向旧守护进程发送旧格式。它通过一次性工程读取权限取得核实范围，在经理咨询后明确审批建单。Writer 55 再按原默认读取策略重启，建立真实的工单等待。工具帧、临时文本和回执使用随机标识。该流程只验协议、权限和存储效果，无法评价对话理解或模型选工具的质量。

## 2026-12-30 本机证据

Pi 1.10.0 连接临时回环端点。联合候选 `5b473fe0` 和基线 `0f290b31` 的 Git tree 同为 `7dcede3d76bef733d6a9926fd496d3c75e9bf886`。候选 `agent-channel` 的 SHA-256 为 `ec02e1f63cb384e0c1440a14011e571ed6e092ba1464534eaad2797b4777d834`，`mpa` 为 `835da30c8b3095537f9ded8e2882e94138538bf25c5840ed661e711f522d9693`。

| 检查 | 结果 | 实际耗时 |
| --- | --- | --- |
| [V21 短测](../tests/e2e/matter_silence.py) `--probe-only` | 认证后的 Pi 请求均携带 v2 与本次标识。完全静默、仅写入一帧的两端各启动一次。显式中断后各重启两次，没有重发或把临时帧存成最终结果 | 1.27 秒 |
| [V25](../tests/e2e/matter_upgrade.py) v0.7.1 `bcf630b6` | Writer 54 升 59。通过备份、隔离还原、持锁中断重试、两次迁移和旧程序拒写检查 | 13.44 秒 |
| V25 M71 `9eea83d6` | Writer 55 升 59。上述检查通过。旧等待以 `review_required_after_upgrade` 停止，未恢复订阅 | 14.44 秒 |

三个进程并行用时 14.48 秒。两条升级路径都核对原始待批、拒绝、取消、预算、工单和经理用量。两次重启时原请求仅回放已有回执，新编号沿旧协议被拒绝，新 v2 探针只启动一次。未发现补发、自动开工或新增交付通知。准备样本时，首次运行因缺少工程授权和明确建单审批而等待超时。补齐两项后，Writer 55 的读取复核模式仍无法创建旧等待，恢复该版本默认读取策略后通过。

V21 的完整计时脚本仍为 `python3 -B tests/e2e/matter_silence.py`，需单独安排真实长测。本轮未跑 120 秒慢响应、300 秒失联、真实限流和外部服务故障点。V25 结果限于上述两套旧库，其他 Writer 的离线升级另见 [Writer 演练](../tests/e2e/writer_rehearsal.py)。

## 回环矩阵与旧记录

[team_matrix.sh](../tests/e2e/team_matrix.sh) 的新组按实际检查命名。只有同组全部执行且全部成功，进程才返回零。指定 `MPA_E2E_REPORT` 可写入新的 JSON 文件。遇到固定对话时，每条保留原命令参数、`status: null` 和 `not_run` 原因，整组非零退出。

| 入口 | 当前可执行范围 | 本轮复验 |
| --- | --- | --- |
| `matter-transport` | 上述 3 项，强制核对两份旧库的 Writer | 3/3 |
| `protocol` | 恢复、核权、回执、退役入口等 11 项 | 11/11，1.12 秒 |
| `forms` | 30 项显式表单、控制面、执行与终端流程 | 未整组复跑 |
| `host-protocol` | 49 项宿主和工具协议检查 | 仅跑 Pi 团队读取 3.37 秒，私信另带 `--case V08` 验证 12 次认证回复 9.46 秒 |
| `storage-upgrades` | 9 项旧版存储、备份和交接。需要 `OLD020`、`OLD022`、`OLD030`、`OLD040`、`OLD050` | 未整组复跑 |

历史入口会继续执行可独立运行的检查。下表按原脚本及参数核对 156 条调用，含同一脚本的不同宿主或运行参数。完整清单在脚本的 `archive_case` 调用中。旧脚本保留在仓库，禁止直接拿固定语料做本机会话验收。替换时应拆出结构断言，对话部分另按 [AGENT.md](../AGENT.md) 在当次测试中独立出题。

| 历史入口 | 可执行 | 未运行 | 原因 |
| --- | ---: | ---: | --- |
| `dialogue` | 2 | 39 | `fixed-dialogue` 依赖固定用户对话，`retired-budget` 依赖已退役预算写入。本轮实跑 1.44 秒，离线判分和结构选择通过，整组按预期退出 1 |
| `journeys` | 30 | 18 | `legacy-text-routing` 依赖旧文本分类、草稿或固定会话 |
| `hosts` | 49 | 4 | `personal_hosts` 的四个宿主入口含固定对话 |
| `upgrades` | 9 | 5 | `mixed-upgrade` 将升级和旧文本路径混合。保留 `team_070_upgrade`、`team_060_upgrade`、`dialogue_journey`、`first_project`、`work_overview`，这些历史升级边界仍待单独复验 |
| `all` | 90 | 66 | 同上，未整组复跑 |
