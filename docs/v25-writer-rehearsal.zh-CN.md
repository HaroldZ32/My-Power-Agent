# V25 旧写入器隔离演练

[演练脚本](../tests/e2e/writer_rehearsal.py) 对应[升级保护清单](plan-m72-m78.zh-CN.md#migration)和[正式 59 升级路径](plan-m72-m78-agent-tools.zh-CN.md#71-从正式基线只升级一次)。

2026 年 12 月 29 日 22:51（北京时间），在 Linux 上用联合候选 Writer 59 完成四档旧库演练。整轮耗时 11.78 秒，另计四档旧程序编译时间 51.3、33.2、33.4 和 33.8 秒。每档创建 4 个项目、10 张旧单并在升级后新增 1 张挂起的工单，**40 张旧单新增执行记录合计为 0**。

| 旧写入器 | 源码 | 停写备份及升级到 59 | 旧程序隔离还原 | 59 隔离还原同一旧备份 |
|---|---|---|---|---|
| 54 | v0.7.1 · `bcf630b6` | 通过 | 54 | 59 |
| 55 | M71 · `9eea83d6` | 通过 | 55 | 59 |
| 56 | `2d79ee8f` | 通过 | 56 | 59 |
| 57 | `8391c1c4` | 写入中断后重试通过 | 57 | 59 |

## 复验方法

准备各版可信源码与独立构建目录。用 `cargo build --locked --release --bin agent-channel --bin mpa` 构建所需二进制，实验 58 仅需 `agent-channel`。同包名同版本的归档源码若共用构建缓存，须核实每档确实重编。以下参数只指定程序，脚本自行创建和清理临时状态。使用 Python 3，启用断言，允许本机 Unix 套接字。57 的中断用例要求系统支持 `RLIMIT_FSIZE`、`SIGXFSZ` 及 4096 字节的 SQLite 页。

```sh
python3 -B tests/e2e/writer_rehearsal.py \
    --writer 54 "$BIN54" --writer 55 "$BIN55" \
    --writer 56 "$BIN56" --writer 57 "$BIN57" \
    --experimental "$BIN58/agent-channel" --candidate "$BIN59" --candidate-writer 59
```

每次启动时均核对实际生成的邮箱 `min_writer`。各档只使用临时 HOME、一次性身份、独立的状态、数据、记忆和项目目录。旧守护进程通过本地 API 新建项目、任职、工单、订阅和授权。脚本对 SQLite 只读检查，无业务数据注入。禁止把现有用户库、备份、身份或凭据交给此脚本。

1. **停写前**保留两张同内容不同号的 READY、手工挂起、待审批、草稿、取消、项目暂停、明确停止调度及自动调度开启时仍受手工锁保护的工单。54–56 另有未消费的有限单目标授权和零轮个人预算。57 的旧接口已停用。
2. **停写与备份**使用原版 `mpa doctor --pause`、`--backup` 和 `--verify-backup`。在停写期间执行 59 只读预检，核对按实例分组的清单及邮箱和 WAL 摘要。随后用原程序解除本次停写，保持守护进程关闭，离线执行升级。
3. **真实中断**只为一次性的 57 → 59 升级子进程设置 8192 字节文件上限并关闭核心转储。首个 WAL 帧无提交标记，第二个帧写入途中触发 `SIGXFSZ`。复开时仍为 57，未见 `dispatch_call_items`，旧单和通知完好。解除故障后重试成功。
4. **升级复查**逐项核对表、索引、触发器等建库定义与全新 59 一致，复跑迁移比对计数。验证项目实例、工单顺序、归属、状态、版本、约束、外键及库完整性。区分看板显示的 LOCKED 和底层带独立阻塞条件的 READY。核对有限授权须待核实，旧回执重放不扣次数。
5. **拒写与还原**分别用 54–57 和实验 58 的 `storage-migrate`、`serve` 尝试写入 59，另用 59 尝试写入实验 58。均拒写且邮箱和 WAL 摘要未变。59 新增工单后再次停写并另存、核验新备份，核对已送达与排队的阻塞通知合计无重漏。分别在独立目录用原程序和 59 两次还原同一旧备份，停在 `isolated`，复核原单。

本次没有调用模型或外部服务。覆盖了有效授权、零预算和待审批工单，未模拟真实模型已消耗完额度、用户拒绝的旧对话审批、已发未回的模型请求或远端交付。通知核对覆盖队列与已送达记录的合计，没有强制模拟投递进程崩溃。旧库还原副本没有激活为可写实例。

## 本次二进制标识

以下为实际执行文件的 SHA-256。联合候选 59 以二进制标识为准，复验新提交时应重新构建并记录结果。

| Writer | agent-channel | mpa |
|---|---|---|
| 54 | `255c74abab96b30d7790fef1e2b7eb6b566934c5c64ae7d9e91fa5d508bf4e89` | `b5d4a997fa9aae054a40d8cee92e70684dcdc563c48027fc890fc6736c2ba999` |
| 55 | `75428a049245bf956b1a9ea96b547d9ebf0da4edbd4b014dc89f1acf62b1dda2` | `e0e8958e08780144bfcaa652fde6d927ef68c3e20bf2670db4a41fbb9b92a26f` |
| 56 | `05c027456da9067bab9a7b7ff4a29f90bb1a19f4b98632617214fa469d76647c` | `c0f25aa7625d32bb11601667568fd8850a4257002b05f37ab96b77cd45a01cdf` |
| 57 | `b96845587d484efa3037c80f5b7888167a33ff3244a499aa211316771d5ede3b` | `bfde8de56c284932427f14e3cf8e9fe83229f479f7cb0ff42626821778733dc0` |
| 58 | `91aab6ddcf46d91988ba62ff8762a727b8de0cf89db90234553c2bda3d883b58` | 未使用 |
| 59 | `a0d6c9bee07662040fdc69d90a309bcac7ec26a825e9251d3d5154eacef13a1a` | `cfd13d6999d61028eeab72d16ae5b12b47b1e145115d666f57764ee821600098` |

## M79 写入器 61 复验

2026 年 12 月 31 日，用 P02 和 P03 的联合构建在本机 Linux 验证。每档旧库独立创建 4 个项目、10 张旧单。停写备份、升级、旧程序拒写、重复启动、旧备份原版和新版隔离还原全部通过。升级后再加 1 张挂起工单并还原新备份，逐项比对 11 张工单、实例、阻塞通知和订阅。升级没有给 60 张历史工单增加任何运行。实验写入器 58 与 61 双向拒写。写入器 57 的中断注入后可继续迁移。

第一轮用时 9.92 秒。加入升级后的带业务数据备份还原检查后，整轮 21.88 秒。相邻版本脚本另外核对 59 到 60、60 到 61 两次启动与空库新旧备份还原，共 1.32 秒。使用一次性状态和身份，宿主关闭。本轮不含对话和真实跨机迁移。54 至 57 沿用上表二进制，58 从 `7a1ab9c7` 重编。联合构建含 `f4386b18` 与 `9dffb237` 的代码。

| 写入器 | agent-channel SHA-256 | mpa SHA-256 |
|---|---|---|
| 58 | `1914ba2e81d230553b37fe122eea52823cbde6a1ea84a1f62cdd82c405eab6e9` | 未使用 |
| 59 | `ad113d4508baa9b8f6c478aa022e302cfc0ea2ca88f1ba8cb2566958c5d0e840` | `c1a36d8836dfcaccb88e41cead7bb61855dc5b23873c0bf66acb9e22a276465b` |
| 60 | `f5855b7cea43e8f7f0505eb8b85919536fc5a2bb2d4066b09e6915e705bfa8ec` | `2c10d499044b6b1b125fefe9559b7c1b41ced49b8e3dc1500c02a0bb89526c15` |
| 61 | `b1c17793cb3f0de0eb5f307c12b5fcb738d6067a12dc88cb649ae76d47f21e81` | `d1fddfbf8d8ce26a3a5990a55503b67b305b511cacc5c8b61ac3452e8c0c8fb3` |

```sh
python3 -B tests/e2e/writer_rehearsal.py \
    --writer 54 "$BIN54" --writer 55 "$BIN55" --writer 56 "$BIN56" \
    --writer 57 "$BIN57" --writer 59 "$BIN59" --writer 60 "$BIN60" \
    --experimental "$BIN58/agent-channel" --candidate "$BIN61" --candidate-writer 61
python3 -B tests/e2e/staffing_writer.py --writer-59 "$BIN59" --candidate "$BIN60"
python3 -B tests/e2e/staffing_writer.py --writer-60 "$BIN60" --candidate "$BIN61"
```

## W29 写入版本 67 定向复验

以下是 [W29 和 V20](plan-m86-m92.zh-CN.md#m92) 的复验步骤。上文各轮结论仍只适用于当时的二进制。先核对可信构建的提交和文件摘要，`BIN63` 至 `BIN67` 指向各自的二进制目录。无需传入安装目录、状态、项目、身份或凭据。

```sh
python3 -B tests/e2e/writer_rehearsal.py \
    --writer 63 "$BIN63" --writer 64 "$BIN64" \
    --writer 65 "$BIN65" --writer 66 "$BIN66" \
    --candidate "$BIN67" --candidate-writer 67 --audit-assignments \
    --experimental "$BIN58/agent-channel"
python3 -B tests/e2e/staffing_writer.py --writer-64 "$BIN64" --candidate "$BIN65"
python3 -B tests/e2e/staffing_writer.py --writer-65 "$BIN65" --candidate "$BIN66"
python3 -B tests/e2e/staffing_writer.py --writer-66 "$BIN66" --candidate "$BIN67"
python3 -B tests/e2e/assignment_upgrade.py "$BIN66/agent-channel" \
    --previous-writer 66 --candidate "$BIN67/agent-channel" --candidate-writer 67
```

- **实际旧库。** 第一条可重复指定所需的 `--writer`，按各版分别建库。没有实验版 58 时，可将最后一行参数改成 `--released-only`，输出 `experimental_58_checked=false`，本次不计 58 双向拒写。核对原工单、通知、实例和导入快照的编号与树根摘要。升级前后的备份分开保存。用原版和候选分别还原旧备份，再用候选还原新备份。三个副本都要停在 `isolated`，并实际拒绝迁移、启动服务和启动管理服务。回退后不激活旧副本。
- **相邻版本。** [逐版脚本](../tests/e2e/staffing_writer.py) 另验空库的连续两次启动和三份隔离还原。各脚本按实际 `min_writer` 检查版本，核对 64 的重试表、65 的共同安排表、66 的版本和采用表、相应索引与失效触发器。67 在 `project_exports` 上新增两条保护触发器。普通旧单升级不能自动生成必要输入、领取凭据或设置与解除回执。
- **合成历史。** [拒写脚本](../tests/e2e/assignment_upgrade.py) 使用 [M16 临时夹具](../tests/fixtures/m16-mailbox.sql)，旧程序范围为 60 到候选之前。保留暂停根单、待核查运行、未决提案和未结问题。按旧版能力通过 SQL 加入重试限额、[共同安排及其原引用](../tests/e2e/fixtures/writer-65-arrangement.sql)与已撤销的版本和采用记录。66 升 67 时先核对原采用仍为可选，再补入合成的必要输入、回执与运行凭据。旧程序只读检查不可写，迁移和启动因写入版本被拒，逐次核对邮箱及旁文件摘要不变。复验其他旧版时一并替换旧程序路径和 `--previous-writer`。
- **离线检查。** `python3 -B tests/e2e/test_writer_rehearsal.py -v` 只用标准库和临时 SQLite 校验脚本断言。需另跑上述真实二进制。合成记录不能证明真实业务签发或外部效果。备份时点后的外部操作、并发切换、真实停收和重新启用仍须按[回退顺序](plan-m86-m92.zh-CN.md#release)单独核对。

<a id="writer-68"></a>

## W19 写入版本 68 的迁移检查

`BIN67` 和 `BIN68` 分别指向已核对来源的二进制目录。脚本使用独立临时状态。第一条只检查演练脚本的断言。其余三条分别覆盖真实建库与还原、空库连续重启、带合成历史的升级及旧程序拒写。

```sh
python3 -B tests/e2e/test_writer_rehearsal.py -v
python3 -B tests/e2e/writer_rehearsal.py --writer 67 "$BIN67" \
    --candidate "$BIN68" --candidate-writer 68 --audit-assignments --released-only
python3 -B tests/e2e/staffing_writer.py --writer-67 "$BIN67" --candidate "$BIN68"
python3 -B tests/e2e/assignment_upgrade.py "$BIN67/agent-channel" \
    --previous-writer 67 --candidate "$BIN68/agent-channel" --candidate-writer 68
```

核对普通迁移后 `joint_member_grants` 行数为零，`joint_member_active` 仅约束未撤销许可。第四条在核对旧记录后增加一条已撤销且未领取的合成许可，再验证 67 拒写和邮箱摘要不变。另用[迁移用例](../tests/storage/joint_member_writer.rs)和[还原用例](../tests/storage/restore.rs)检查中断回滚、回执顺序和已撤销记录。以上步骤只覆盖存储，仍需单独验证成员实际比对和负责人复核。
