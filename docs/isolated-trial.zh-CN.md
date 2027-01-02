# 在本机单独试用 MPA

参见[第十版全员 DSH 实测](daily-trial-rc10.zh-CN.md)。该记录只适用于列出的构建与配置。

`mpa-try` 给当前 Linux 用户建立独立的空项目和团队。原来的 `mpa` 保留原程序、数据和服务。本页说明如何配置及恢复，不代表某个构建已经通过验收。开放自愿试用前，请核对该构建的[日常验收记录要求](plan-m86-m92.zh-CN.md#daily-check)、实际配置及未验项。这里不推荐切换默认版本。

## 日常入口

已完成配置时，在终端运行 `mpa-try`，进入中文首页向秘书说明需求即可。初始项目名为 `studio`。找不到命令时，直接运行 `"$HOME/.local/bin/mpa-try"`。

- `Ctrl+D` 切换对话。`F7` 查看我的交办，选中对应项目和目标，核对进度、待决定事项或结果。
- 若试用构建的 `mpa-try --help` 列出 `--quiet-assignments`，可用 `mpa-try --quiet-assignments` 仅关闭本次窗口的[首页交办提醒](secretary.zh-CN.md#等秘书提醒验收)。`F7` 和 `F6` 仍可用。下次直接运行 `mpa-try` 即恢复。
- 有待验收成果时，秘书首页的 `F6` 打开验收页。出现 `T` 时可先取本机副本，系统不会自动运行或验收。打开文件前请检查来源和内容。
- `R` 可选择退回修改。`Y` 仅验收。若提供 `D`，它会验收并创建待批目录交付单，请核对目标目录后单独确认。已关联个人交办的成果可从 `F7` 的已结束列表打开原交办，按提示用 `V`、`T` 取回。
- `Ctrl+C` 退出界面，在办工作仍可能继续。若要停止服务，请使用下面的停写步骤。

## 一次安装和首次配置

使用自己的 Linux 账号、Bash、支持 `renameat2` 的系统和 Python 3.9 或以上版本，需可用的伪终端、Unix 套接字和本机进程信息。准备可信的完整构建、Git、Node.js、DSH 和 Pi 及对应 Pi SDK。确认已有可用的文件登录，并了解发给模型服务的内容和费用。隔离目录与原环境共用这两个模型账号及其额度。

从仓库根目录执行，`RELEASE` 指向同版本的五个可执行文件所在目录。若使用解压的发行包，改成对应的绝对路径。先用[安装脚本](../scripts/trial/trial-stage.py)预检。

```bash
RELEASE="$PWD/target/release"
/usr/bin/python3 -I -B scripts/trial/trial-stage.py --release "$RELEASE"
```

默认查找 `~/.dsh/.credentials.yaml` 和 `~/.pi/agent/auth.json`。若位置不同或存在宿主路径覆盖，在预检和安装时使用相同的 `--dsh-source-home`、`--pi-source-agent-dir`、`--dsh-bin`、`--pi-bin`、`--node-bin` 和 `--pi-sdk-path` 指定所需绝对路径。登录来源参数填目录，SDK 参数填包目录或 JavaScript 入口。不要在参数里填写令牌。预检只核对安装条件，无法证明登录、模型可用性或余额。

核对预检结果后安装。在执行[首次配置](../scripts/trial/setup.py)前不要单独启动试用服务。逐条检查输出，失败就停在该步。

只在全新安装时选择团队。把下面的 `TEAM=pi` 改为所需选项，三条配置命令使用同一值。四个选项均要求两套宿主、登录文件、Node.js 和 Pi SDK 通过检查。

| `TEAM` | 负责人和成员 | 启用的试验 | 首配回执 |
| --- | --- | --- | --- |
| `pi`（默认） | Pi | 无 | `format=2`，`fast_path=false` |
| `dsh` | DSH | 无 | `format=2`，`fast_path=false` |
| `dsh-fast` | DSH | [成员单次提交](snapshots.zh-CN.md#dsh-成员单次提交试验)和[单成员候选复核](snapshots.zh-CN.md#单成员候选复核试验) | `format=2`，`fast_path=true` |
| `dsh-preview` | DSH | 上述两项，加上[按预览编号确认](snapshots.zh-CN.md#dsh-按预览编号确认试验) | `format=3`，`fast_path=true`，`confirm_preview=true` |

```bash
/usr/bin/python3 -I -B scripts/trial/trial-stage.py --release "$RELEASE" --install
TEAM=pi
/usr/bin/python3 -I -B scripts/trial/setup.py --home "$HOME" --team "$TEAM"
/usr/bin/python3 -I -B scripts/trial/setup.py --home "$HOME" --team "$TEAM" --apply
/usr/bin/python3 -I -B scripts/trial/setup.py --home "$HOME" --team "$TEAM"
```

安装结果应显示 `installed` 为真。后三条依次返回 `pristine`、`configured`、`verified`。三种 DSH 选项的 `team` 均为 `dsh`。每次核对 `fast_path`，仅 `--team dsh-preview` 还应显示 `confirm_preview=true`。带 `--apply` 的命令会启动试用服务，导入一个经摘要确认的空目录，通过管理入口组队并保存中文偏好。

配置和复核还会检查当前试用服务的启动环境。核对 `runtime_fast_path` 与 `fast_path` 一致。选择 `dsh-preview` 时还要核对 `runtime_confirm_preview=true`。如果系统限制读取进程环境，运行值为 `null`，只能确认保存的配置。发现运行设置不符时复核会停止，不会切换或重启服务。

开关只让符合条件的工单有机会选用相应流程。按编号确认仍需先完整预览，只有最近一次成功预览返回 `confirm_preview=true` 才能省略确认时的 `result`。未确认的预览随运行结束失效。实际采用须查工单回执，仍要实测候选、由负责人审查并由用户验收。试验不保证提速。

| 角色 | 宿主和模型 | 授权范围 |
| --- | --- | --- |
| 秘书 | DSH，`deepseek-official/deepseek-v4-flash`，high | 首页个人对话 |
| 总经理 | DSH，同上 | L2，仅限本次 `studio` 实例，可组织派工、调序和要求返工。未设到期时间，未启用主动观察 |
| 负责人和一位成员 | `--team pi` 用 Pi，`zai-coding-cn/glm-5.3-flash`，low。三种 DSH 选项均与秘书共用 DSH 模型档案，high | 该项目两个独立席位，默认配置仅用于本项目 |

三人的私聊分别绑定本人模型。新项目不会继承经理委托。配置不打开项目自动执行总开关，不授予跨项目共享、设备配对或 Git 发布权限。已授权的交办仍会调用模型。

日常启动直接运行 `mpa-try`。复核时给 `setup.py` 传入首次配置的 `--team` 选项。省略时默认 `pi`，没有 `team` 字段的旧回执也按 Pi 复核。启动器以私有回执 `~/.mpa-try/faststart.json` 恢复首配选择。`format=1` 的旧回执关闭全部试验。`dsh-fast` 和 `dsh-preview` 在冷启动时传入 `MPA_MEMBER_SUBMIT_ONCE=on` 和 `MPA_SINGLE_REVIEW=on`。只有 `dsh-preview` 还会传入 `MPA_CONFIRM_PREVIEW=on`。启动器忽略终端设置的这三个变量。

更换团队、开启或退出试验都要另建全新隔离环境，带 `--apply` 也不能原地切换。旧启动器无法读取 `format=3`。首配中断留下的 `faststart.pending` 或不合法的试验回执会阻止普通启动，仍可用 `mpa-try doctor --storage` 核对状态。需要停用现有试验时，先按下节核对工作、停写和备份，保留原安装及回执。

## 隔离边界和故障处理

[启动器](../scripts/trial/mpa-try.ready)使用 `~/.mpa-try/` 内的私有 HOME、状态、数据、记忆和插件，入口为 `~/.local/bin/mpa-try`。安装拒绝覆盖旧目录或已有命令。它不会迁移原有项目，也不会把成果自动写回导入目录。此机制隔离 MPA 状态，无法替代系统级沙箱。导入文件和批准外部交付前仍需检查实际范围。

已配置后，重复执行配置命令只核对运行中的服务。撤职、改组、模型变更或服务暂停都不会被脚本自动撤销。首次配置失败时，脚本会尝试标记 `setup-failed`，核对进程身份并停写。强制终止可能打断这些操作。若已有状态但缺少完整回执，立即按下节核对并停写，保留原目录和失败阶段。不要删除标记、手造回执或解除停写。固定的宿主或 SDK 路径失效时，普通启动会停止，以下离线维护入口仍可使用。

安装器和启动器均要求登录文件仅账号本人可读写。语言选项写作 `--lang zh` 或 `--lang en`，放在子命令之前。发布入口失败时，安装器尝试将刚创建且尚未初始化的目录移回原临时位置，保留诊断路径。先处理同名入口或目录权限冲突，再重新预检。不要覆盖原有命令或已有数据。

## 暂停、备份和恢复

先停止新交办，核对在办事项和外部操作。所有维护命令都用 `mpa-try`，以免误停原服务。

```bash
mpa-try doctor --pause
mpa-try doctor --storage
```

等到 `maintenance.phase` 为 `paused`，保存 `maintenance.id`，核对三个存储目录都在 `~/.mpa-try/` 内。选择源目录之外、父目录已存在的新私有路径作为 `BACKUP`。备份返回 `verified` 为真后，单独保存其 `sha256` 并赋给 `DIGEST`，再独立核验。

```bash
mpa-try doctor --backup "$BACKUP"
mpa-try doctor --verify-backup "$BACKUP" --digest "$DIGEST"
```

备份可能含敏感内容，未额外加密。外部交付物、宿主登录、启动器和试用配置回执需要另行保管。若要核对副本，将 `RESTORE` 指向另一个全新私有目录。还原副本保持隔离，请勿覆盖原状态或让旧程序写入新库。换机、回退及外部操作对账见[恢复指南](recovery.zh-CN.md)。

```bash
mpa-try doctor --restore "$BACKUP" --into "$RESTORE" --digest "$DIGEST"
mpa-try doctor --restore-status "$RESTORE"
```

决定继续使用原试用实例时，把本次停写编号赋给 `PAUSE_ID`，运行 `mpa-try doctor --resume "$PAUSE_ID"`。这只解除停写。随后用 `mpa-try` 启动。若要关闭[个人交办自动恢复](continuity.zh-CN.md)，在解除停写后的第一次启动改用 `MPA_CHAT_RECOVERY=off mpa-try`。开关由新服务启动时读取，不会改变已经运行的服务。后续重启若需继续关闭，仍须传入该设置。已发送而效果未知的操作需先核对，不要重复提交。

## 卸载试用版

退出所有试用终端，停止新增任务，核清在途交付，按上节停写。先把项目、未取回成果、交办记录和记忆备份到 `~/.mpa-try` **以外**并核验摘要。另行保存需要的本机试用副本、导出文件、`faststart.json` 和恢复所需资料。保留现有独立备份。不要执行恢复运行的步骤。

从试用目录之外运行以下命令。它只在入口是本次安装的符号链接、服务已停写且三个存储路径均相符时，撤下该链接并把试用目录移入新建的私有保留目录。若任一步失败，停止操作，核对路径和实际停写状态。

```bash
(
  set -eu
  base="$HOME/.mpa-try"
  entry="$HOME/.local/bin/mpa-try"
  test -L "$entry"
  test "$(readlink -- "$entry")" = "$base/mpa-try"
  test "$(readlink -e -- "$entry")" = "$base/mpa-try"
  test -O "$base"
  test -O "$base/mpa-try"
  report=$("$entry" doctor --storage)
  printf '%s' "$report" | /usr/bin/python3 -I -B -c '
import json, sys
from pathlib import Path
base, report = Path(sys.argv[1]), json.load(sys.stdin)
if report["maintenance"]["phase"] != "paused" or report["writable"] is not False:
    sys.exit("trial is not paused")
for name in ("state", "data", "memory"):
    if Path(report[name]) != base / name or (base / name).resolve(strict=True) != base / name:
        sys.exit("unexpected storage path")
' "$base"
  keep=$(mktemp -d "$HOME/.mpa-try-retired.XXXXXXXX")
  unlink -- "$entry"
  mv -T -- "$base" "$keep/installation"
  printf '保留目录 %s\n' "$keep"
)
```

确认备份可恢复且无需继续保留试用数据后，可在文件管理器中仅删除上一步打印的保留目录。原 `mpa`、导入来源、外部备份和共享的 DSH、Pi 登录文件都应保留。
