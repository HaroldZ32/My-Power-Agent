<div align="center">

<img src="docs/assets/logo.svg" alt="My-Power-Agent 图标" width="124" height="124" />

# My-Power-Agent

**本地优先的多 Agent 编排、快照隔离、受控交付与 MemOS 持久化记忆平台 —— 由你以 0 号身份全局把关。**

[![Release](https://img.shields.io/github/v/release/HaroldZ32/My-Power-Agent?style=flat-square&color=056657&label=Release)](https://github.com/HaroldZ32/My-Power-Agent/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/HaroldZ32/My-Power-Agent/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/HaroldZ32/My-Power-Agent/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/github/license/HaroldZ32/My-Power-Agent?style=flat-square&color=0d7a68&label=License)](LICENSE)
[![Rust 2021](https://img.shields.io/badge/Rust-2021-dea584?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%7C%20macOS-152e33?style=flat-square)](#安装)
[![Protocol](https://img.shields.io/badge/Protocol-MCP%20%C2%B7%20UDS%20%C2%B7%20HTTP-238873?style=flat-square)](#系统架构)

[English](README.md) | **简体中文**

[核心特性](#核心特性) · [系统架构](#系统架构) · [快速开始](#快速开始) · [终端面板](#终端面板) · [Agent 0 介入](#agent-0-如何介入) · [MemOS 记忆](#memos-持久化记忆与共享知识库) · [文档索引](#文档索引)

</div>

---

你用一句话描述目标，只读 **Leader（负责人）** 拆分原子工单，**成员**在独立工作区或一次性快照中执行，最后由 **你（0 号）** 核对实测证据并验收交付。所有任务、对话、快照和记忆均持久化保存在本地 Rust 守护进程（SQLite WAL）中 —— 关掉终端也能随时回来继续。

## 核心特性

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/helm.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>Agent 0 全局把关与持续跟进的秘书</strong><br/>
      运行 <code>mpa</code> 打开中英双语一对一首页：本机秘书可直查组织人员、分任职配置与宿主可发现模型（空实例目录亦可走完招聘与选型），跨重启追踪未结事项，直查项目业务资料并合并展示秘书拟办的变更。所有 Agent 仍按原有身份隔离私有记忆。终端内可用 <code>/desk</code> 切入工作台，或通过 HTTP <code>/desk</code> 配对网页与手机远程确认。
    </td>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/snapshot.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>工程快照与一次性隔离工作区</strong><br/>
      支持从普通目录（无需 <code>.git</code>）或指定 Git 提交只读预览并导入；每轮任务在独立副本中执行，受 <code>write_paths</code> 写入边界约束。
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/delivery.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>受控多目标交付与回执</strong><br/>
      同一验收版本可分别核准导出到本机新目录、<code>.tar</code> 源码包、本机 Git 新分支或 GitHub PR —— 逐单授权，绝不自动合并。
    </td>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/harnesses.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>多宿主混合组队，零厂商锁定</strong><br/>
      通过统一的本地 Rust stdio MCP 服务自由组合 <strong>Codex</strong>、<strong>DSH</strong>、<strong>AGY</strong> 与 <strong>Pi</strong>；自行安装并登录偏好的 AI 客户端即可接入。
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/memory.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>MemOS 持久化记忆与共享知识库</strong><br/>
      按 Agent ID 物理隔离 L1/L2/L3 分层记忆、任务轨迹与固化技能，内置共享知识库、FTS5 + 向量 RRF + MMR 混合检索及独立配置 TUI。
    </td>
    <td width="50%" valign="top">
      <img src="docs/assets/icons/recovery.svg" width="20" height="20" align="absmiddle" alt="" />&nbsp;<strong>持久邮箱、会议屏障与换机交接</strong><br/>
      SQLite WAL 事务消息与 Ready 屏障会议模式；完整支持离线预检、完整性备份、隔离还原及带签名的单实例换机交接。
    </td>
  </tr>
</table>

## 系统架构

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-zh-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-zh-light.svg" />
    <img src="docs/assets/architecture-zh-light.svg" alt="My-Power-Agent 系统架构图" width="100%" />
  </picture>
</p>

### 支持的 AI 宿主与安装包组件

所有平台的 AI 客户端均由你自行选择、安装并登录；安装器不会强制下载或默认绑定特定厂商。

| 宿主客户端 | 接入协议 / 适配方式 | 说明 |
| --- | --- | --- |
| **Codex** | `app-server` | 支持按需团队、快照工作区及可选日常插件（`plugins/codex/`） |
| **DSH** | ACP 宿主 | 支持托管团队、快照工作区及可选日常插件（`plugins/dsh/`） |
| **AGY** | ACP / 显式 Gemini API | 快照工单支持通过 `MPA_AGY_GEMINI_KEY_FILE`（`0600` 密钥）显式登录 |
| **Pi** | 原生扩展（Extension） | 支持按需团队、快照工作区及可选日常插件（`plugins/pi/`） |

安装后会在 `~/.local/bin` 提供 **5 个 Rust 二进制程序**：

| 二进制 | 用途 |
| --- | --- |
| `mpa` | 对话、工作看板、人员与配置 TUI（`mpa` / `mpa 0`）、快捷项目命令、`mpa demo` 与 `mpa doctor` 运维 |
| `agent-channel` | 本地守护进程（`serve`）、stdio MCP 服务（`mcp`）、独立管理 API（`admin-serve`）与底层 `call` |
| `agent-memory-tui` | 独立记忆配置与浏览 TUI（`mpa memory`），支持模型测试、L1/L2/L3、技能与共享库管理 |
| `mpa_project` | 进阶项目、工单、快照、秘书、跨端对话、项目知识库与交付管理 CLI |
| `mpa_agent` | 进阶 Agent 生命周期 CLI（`spawn` / `hire` / `list`），用于自定义与常驻团队 |

---

## 快速开始

### 安装

> [!IMPORTANT]
> **升级到 0.7.1 前请先停写并核验备份。** 最低写入版本与 0.7.0 一致，状态库为 54，个人和工作记忆为 3，共享知识库为 2。从 0.6.0 升级时，状态库最低写入版本从 53 升至 54。请保留兼容副本，在独立目录[预检和试恢复](docs/storage-preflight.zh-CN.md)。

> **开发分支**的状态库最低写入版本为 **63**。先停写，用原程序备份并核验，在隔离副本演练升级。实验版 58 仅限只读预检。保留原程序和原备份供回退，禁止调低版本号或用旧程序写新库。详见[存储预检](docs/storage-preflight.zh-CN.md)与[恢复步骤](docs/recovery.zh-CN.md)。

- **Linux x86_64 完整包**已在 Debian 12 slim 和 Ubuntu 24.04 空容器验证，内置本地 Git 和 Node，普通用户即可安装，无需 Rust、Python 或预装 AI 客户端。
- **macOS 包**需自行准备 Git 和相应运行环境。安装和试用本地示例无需 AI 客户端或账号。

#### 在线安装（推荐）

自动下载对应平台最新的预编译包并核对 SHA-256（需要 `sh`、`curl`、`tar`、`sha256sum` 或 `shasum`）：

```sh
curl -fsSL https://raw.githubusercontent.com/HaroldZ32/My-Power-Agent/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

#### 离线安装包

在[发布页](https://github.com/HaroldZ32/My-Power-Agent/releases)下载对应系统和架构的压缩包与同名 `.sha256` 文件。在下载目录执行以下命令，校验通过后再解压安装。

```sh
(
  asset="agent-channel-$(uname -s)-$(uname -m).tar.gz"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c "$asset.sha256"
  else
    shasum -a 256 -c "$asset.sha256"
  fi &&
    mkdir mpa-release &&
    tar -xzf "$asset" -C mpa-release &&
    cd mpa-release &&
    ./mpa install
) && export PATH="$HOME/.local/bin:$PATH"
```

<details>
<summary><strong>从源码构建与常用安装参数</strong></summary>

安装器默认不会改动 shell 启动文件和个人 AI 客户端配置。若新终端找不到 `mpa`，可将 `export PATH="$HOME/.local/bin:$PATH"` 加入 `~/.bashrc` 或 `~/.zshrc`。

```sh
# 在源码目录编译安装当前工作树（需要 Rust 工具链与 C 编译器）
./install.sh --from-source --no-plugins

# 仅只读检查 PATH 和本机客户端环境
./install.sh --check-only

# 在解压目录中交互式配置日常插件（面向独立 AI 会话）
./mpa install --interactive
```

在源码目录中执行 `./install.sh` 会下载最新发行包。在已解压的发行包目录中执行同一命令会直接安装本地文件。

Linux 安装器会在托管服务程序变化时等待工单收尾、核验备份并重启服务。遇到常驻会话或执行作业时会推迟升级，待其结束后重新安装。要保留原进程，请加 `--no-restart`。手动启动的服务需单独升级。详见[安装时更新托管服务](docs/storage-preflight.zh-CN.md#安装时更新托管服务)。

</details>

### 1. 无需 AI 账号先体验（零费用）

以下两种方式都不会调用模型或改动你的真实项目：

- **面板内置沙盒**：在终端运行 `mpa`，按 `/` 选择「入门与示例」→「体验示例任务」，直接练习退回修改与验收交付。
- **命令行创建示例队列**：
  ```sh
  cd "$HOME"
  mpa demo
  cd mpa-demo
  mpa status
  mpa doctor
  ```
  看到“本地队列已就绪”或 `Local queue ready` 即代表本地服务已可用。已有 `~/mpa-demo` 目录时会直接保留，进入目录运行 `mpa status` 即可。

### 2. 接入你自己的 AI 客户端并跑通第一单

1. 自行安装并登录 `codex`、`dsh`、`agy` 或 `pi` 中任意一个。
2. 运行 `mpa doctor` 检查检测结果，再初始化团队并创建第一张只读验证任务：

```sh
mpa doctor
mpa init                 # 检测到多个客户端时可显式指定：mpa init codex | dsh | agy | pi
mpa task "只读查看 README.md，引用文件中的一句原文，说明这个示例的用途。"
mpa status
```

确认队列中已有两名 Agent 与一条 `READY` 工单（`WO-` 编号）后，再决定是否启动执行。

> [!WARNING]
> **费用与隐私提示：** 执行 `mpa start`（或在面板开启自动执行）会把任务与相关项目上下文发给模型服务，可能产生费用。开启后新任务也会自动执行，直到运行 `mpa stop`。请仅在可信项目中开启。

```sh
mpa start
mpa status
```

| 看到的状态 | 接下来做什么 |
| --- | --- |
| `READY` / `RUNNING` | 等待领取或执行；自动执行关闭时可用 `mpa start` 开启 |
| `LOCKED` / `WAITING` | 查看等待条件和说明；确需你答复时，运行 `mpa answer 编号 "你的答复"` |
| `SUBMITTED` | 核对实测证据，按提示运行 `mpa accept 编号 "意见"` 或 `mpa rework 编号 "修改要求"` |
| `FAILED` | 查看失败原因，排查客户端登录、模型选择和工作区后用 `mpa retry 编号` 重试 |
| `ACCEPTED` | 验收完成；代码合并与外部推送仍需单独授权 |

只想试跑一单时，等负责人提交后执行 `mpa stop` 停止领取新任务；正在运行的任务可以收尾，此后仍可正常验收。

### 3. 接入自己的工程

进入空目录或已有本地提交的 Git 仓库（Linux 完整包可用 `mpa git status` 检查工作区）：

```sh
mpa doctor
mpa init
mpa task "只读检查项目，列出启动命令和每条命令的文件依据，不要修改代码"
mpa status
```

也可以对任意**普通目录（无需 `.git`）**或指定提交使用**只读工程快照**导入：

```sh
mpa init --snapshot-store my-app ~/projects/my-app
```

核对预览清单和排除项。确认导入时，在原命令末尾加上 `--confirm` 和本次预览显示的摘要，再执行一次。

> [!TIP]
> - 默认状态目录为 `~/.local/state/my-power-agent`（启动异常可查看其中的 `daemon.log`）；运行时、记忆和托管工作区默认位于 `~/.local/share/my-power-agent`。
> - `mpa` 按 Git 根目录定位项目。使用 `mpa_project` 操作同一服务时，请先设置 `export AGENT_CHANNEL_STATE_DIR="$HOME/.local/state/my-power-agent"`（如有自定义请沿用原绝对路径），再用 `mpa_project list` 查看项目名。
> - **AGY 快照工单**使用[显式 Gemini API 登录](docs/harnesses.md#守护进程中的-gemini-api-登录)：启动守护进程前设置 `MPA_AGY_GEMINI_KEY_FILE` 指向当前用户持有的 `0600` 私有密钥绝对路径。

---

## 终端面板

在交互终端运行 **`mpa`**（或 **`mpa 0`**）进入「秘书对话」、[「工作看板」](docs/work-overview.zh-CN.md)、[「人员」](docs/people.zh-CN.md)和「配置」。按 G 从工程或团队进入[工程小组](docs/groups.zh-CN.md)。建议使用 80 × 24 以上终端窗口（窄窗口自动切换为上下布局）。

在「配置」选好秘书的对话模型，回到首页就能打字，按回车即发送。没有项目也能连续对话。标题显示收件人，输入框显示宿主和模型。普通交流只带原话和本会话可用的近期历史，项目记录、工单和旧私信分别处理。

新发的个人消息使用[派单协议 2](docs/dispatch-v2.zh-CN.md)。请一起更新守护进程和终端。旧客户端仍可按原请求号核对已有回执，未标明协议的新消息无法启动工作。

可以试试**「给登录项目新招两个开发，都用 Codex，其他按默认来。」** 在同一份方案中核对人选、账号、职位和费用影响。可以修改或拒绝。模型没有可用工具时，文字建议无法创建审批单或改变团队。

| 按键 | 用途 |
| --- | --- |
| Enter / Ctrl+N | 发给当前对象 / 换行。整段粘贴不会提交 |
| `/links`、`/suggest` | 从秘书会话打开已核实的关联工作，按 Esc 返回。建议只填入输入框，修改后回车发送 |
| PgUp / PgDn、Ctrl+F | 浏览历史，单独折叠或展开长消息、工具日志与回执。私信中用 Ctrl+K 搜索 `fold` |
| Ctrl+D / Esc | 换人聊天 / 在他人会话空闲时回秘书。每个人的草稿分开保留 |
| Ctrl+O / `/pending` | 找回问题、读取许可或方案。用鼠标或数字选择，回车确认，Esc 暂缓 |
| Ctrl+L / `/history` | 收起本会话旧消息 / 恢复显示。待处理请求仍可查看 |
| `/profile` / `/org-chat` | 为联系人选个人对话配置或设置组织对话默认 |
| `/receipts` | 按原话或工具名查阅本人的历史回执，只读查看原结果与决定 |
| `/revoke` | 撤销当前对话会话的许可 |
| F8 | 切换终端原生选择和复制。也可在启动前设置 `MPA_MOUSE=off` |
| / 或 Ctrl+K | 搜索命令，可选 /chat、/ask、/tasks、/settings 等 |
| `/project` / Tab | 选择或添加项目 / 切页并保留草稿 |
| `/desk` / `/home` | 打开本机工作台 / 回到一对一对话 |
| `/dm` | 打开[单人私信](docs/direct-messages.zh-CN.md)。Ctrl+A 确认阅读，Ctrl+X 撤回空闲回复许可 |
| Ctrl+B / `/briefing` | 查看[上线简报](docs/briefings.zh-CN.md)。按 Enter 选择事项，查看可用操作 |
| `/scope` / `/coordinate` | 核对[写入申请](docs/work-scope.zh-CN.md)或查看总经理受托范围内的[跨项目协调](docs/manager-coordination.zh-CN.md) |
| 项目工作台 Ctrl+Y / Y | 查看增员或配置草案 / 确认已核对的这一步 |
| Ctrl+G / `/theme` | 展开目标进度 / 预览终端主题 |
| 工作看板按 A | 追问当前工单、已打开的小组或限定工程的成员 |
| ? / Shift+Tab | 空输入时查看帮助 / 反向切页 |
| Esc | 浏览记录、取消预览或中断本次模型生成 |
| 浏览时 I 或 Esc | 回到输入框 |
| 浏览时 ↑ ↓ / Enter | 移动选择、查看详情并选择操作 |
| PgUp / PgDn | 滚动长详情和回执 |
| Ctrl+R / Ctrl+C | 刷新或重连 / 退出。浏览时也可按 R 刷新、L 切换语言、Q 退出 |
| `/exit` | 在首页空输入框完整键入后按回车，也可从 Ctrl+K 菜单选中。退出只关闭终端，后台任务继续运行。粘贴或只输入命令前缀不会退出 |

### 在对话中核对权限和工作

提问只补充条件，回答不会授权。读取前核对工具、模型和资料范围。可以允许一次，部分范围可在同一会话允许 15 分钟。拒绝后同范围不会重复询问。业务批准只对当前版本有效。开工和对外交付前请核对额外调用与交付目标。选择「停止后续步骤」会拦下本次交付尚未发出的写入。已经发出的操作请查回执。参见[从排查到交付](docs/conversation.zh-CN.md#从排查到交付)。

用 `/project` 查看项目共享动态。配对设备只能按已有权限访问相应项目。`/chat` 分享原话，`/private` 本机记录，`/ask` 单独请模型参考共享上下文回答。项目工作台的对话授权仅在本次终端会话内对同一工程、策略和模型生效，用 `/local` 随时撤销。

如需手动办理，输入 `/new` 接入项目，`/drafts` 接续已保存的草稿，`/staff` 选人。在项目中用 `/actions` 打开独立表单，查看进度、新建目标或核对队列变更。用 `/delegate` 单独委托总经理推荐补员人选，核对任职后确认。

[M50–M56 验收记录](docs/acceptance-m50-m56.zh-CN.md)列出验证过的路径、真实模型对照和仍缺的证据。

从旧版本升级请先完成[存储检查](docs/storage-preflight.zh-CN.md)。

- 在「配置 → 实例与批量配置」[多选席位并预览变更](docs/workflows.md#模型实例和团队批次)。忙碌成员等当前 Run 收尾后切换。常驻成员与服务角色分别确认。
- 在「配置 → 记忆与检索」[查找和试调模型](docs/memory-api.md#discover-and-test-before-saving)。模型栏按 Enter 选模型，`d` 刷新，`e` 手填。LLM 可按 `Q` 快速测试。`T` 用当前配置单测所选服务，`s` 保存。试调可能产生费用。
- 在 `/tasks` 打开目标，选「在工程中核对」查看操作并[发起需求会议](docs/meetings.zh-CN.md)。通过 `/meeting` 或具有相应权限的配对设备跟进讨论和决定。

### 按工程运行队列

1. 用 `/project` 选择工程，打开 `/staff`。空团队先用 `l` 选负责人、`m` 选成员，逐人选宿主和模型。按 Enter 核对，再按 `Y` 确认。
2. 需要填写验收标准、允许写入快照时，在 `/staff` 用 `g` 填目标、`a` 填验收方法、`w` 选写入范围，按 `q` 核对并用 `Y` 排队。简单目标可在秘书菜单选单数 **`/task`**，进入独立输入框。自动执行关闭时按 Enter 就会建单，已开启时还需按 `Y`。这样添加的快照目标只读。
3. 用复数 **`/tasks`** 查看工单。回到秘书对话，若处于浏览状态先按 `I`。选择 `/start`，核对整个工程的队列及费用风险后按 `Y`。退出终端后自动执行仍然有效。选择 `/stop` 并确认后停止新领取，在途任务可以收尾。工程已暂停时需要先恢复，才能建单或改动自动执行。

### 交付与配置
- 快照项目出现交付单时，用 `/delivery` 打开**交付与回执**，核对版本、目标与动作后按 `Y` 确认。网页办理需[单独授予交付权限](docs/conversation.zh-CN.md#核对交付)。
- **配置**页可为秘书和总经理分别指定宿主与模型、打开记忆设置、授权项目直办或配对设备。查看历史记录无需模型宿主。`mpa --legacy` 可切回旧版面板。
- 浏览时按 **L** 切换语言。正常退出后，终端把最终语言保存到 `$XDG_CONFIG_HOME/mpa/language` 或 `~/.config/mpa/language`。启动时依次采用 `--lang zh|en`、`MPA_LANG`、上次退出语言和系统区域设置。非交互命令不会改动此偏好。

---

## Agent 0 如何介入

**0 号就是你。** `mpa` 和 `mpa 0` 打开同一个面板，无需额外创建 Agent、设置令牌或记忆指令。负责人负责拆分和复核子任务，你决定目标方向并验收最终结果。按 `/` 跳到「入门与示例」可随时查看指引。

### 示例：团队做首页时，你想改成先适配手机

打开项目。若已启用自动执行，先在秘书对话选择 `/stop` 并确认。用 `/tasks` 查看工单，按 `R` 刷新并打开负责人的任务。阅读目标、验收标准与已有依据，在详情底部选择「在工程中核对」并按 `Enter`，回到工程后再按 `Enter` 查看可用操作。

| 任务状态 | 你可以做什么 |
| --- | --- |
| **等待执行** | 核对目标。如需修改原单，请按[修改原工单](docs/workflows.md#修改原工单)操作；再次添加任务会创建新单 |
| **正在执行** | 等待本轮结束，当前不会向运行中的一轮直接插话 |
| **条件未满足** | 查看阻塞条件，优先处理前置依赖或待审批项 |
| **等待答复或成员交付** | 若负责人询问优先级，选择答复并输入“先做手机端，保留桌面布局”；仅在等待成员交付时通常无需答复 |
| **等待验收** | 选「退回修改」要求补充移动端测试，或核对依据后选「验收通过」填写意见（验收不会合并代码） |
| **执行失败** | 查看报错，排查客户端登录与工作区问题后选择「重试任务」 |

答复、退回与重试通常会让任务重新排队。若自动执行已开启，可能立即调用模型；若已关闭，可先检查整个队列再决定是否重新开启。

首页还可以拟办共享跟踪、简报订阅、跨项目关系、项目知识审核和失败交付恢复。确认前检查公开内容、影响范围与交付回执。在项目工作台按 `Ctrl+K` 可暂缓当前增员草案或恢复已保存的版本。详见[秘书指南](docs/secretary.zh-CN.md)。

### 收件箱、秘书与团队

- 在 **`/inbox`** 选中待答请示，按 `Enter` 回复常驻负责人。文字回复不会授予 Git 权限。验收工单请用 `/tasks`。
- **`/ask`** 会调用配置的宿主，可能产生费用。处理待决提案时用 `Enter` 选择批准或拒绝，核对操作后按 `Y`。若提示 `stale_work_version`，刷新后重新发起。
- 用 `/project` 打开工程，按 `Ctrl+K` 查看团队人数、名单和负载。用 `/availability` 查看人选，`/staff` 选人。已有增员草案时，按 `Ctrl+Y` 核对姓名，按 `Y` 确认。按回车可保留本机草稿或打开项目助手。先选资料范围，再单独输入要发送的内容。核对接收模型后只授权本次请求。用 `/local` 取消待处理请求。请勿粘贴敏感资料。[了解工作台草案与授权](docs/secretary.zh-CN.md#工作台中的增员草案)
- 用 **`/team`** 查看工程团队，用 `/staff` 调整按需团队。追问小组情况先打开该组再按 `A`。在个人页追问前，先用 `P` 限定工程。

<details>
<summary><strong>可选的命令行批量用法（空工程 / 已有仓库 / 只建队列）</strong></summary>

将 `app` 替换为实际项目名；旧版 `mpa 0 "状态 app"` 等单条命令仍保持兼容：

```sh
mpa init --local ~/projects/app ~/projects/api
mpa projects
mpa -p app init codex
mpa -p app task "设计首页并列出验收标准"
mpa -p app status
mpa 0 "inbox app"
```

- **空工程**：支持不存在的路径、空目录和无提交的空 Git 仓库，首次创建一个空提交。非空且无提交的目录请先提交要导入的文件。
- **已有仓库**：仅导入本地 `HEAD` 及其历史，原目录的暂存、未提交改动与未跟踪文件原样保留，不进入团队工作区。重复初始化保留原项目与工单。
- **只建队列**：使用 `mpa init --local ~/projects/app`；未指定客户端且检测到零个或多个客户端时也会先只建队列。开启 `mpa -p app start` 前请核对队列和费用。

</details>

---

## 快照隔离、受控交付与离线恢复

My-Power-Agent `0.2.0` 打通了从项目接管、隔离验证、外部交付到换机迁移的完整闭环：

- **本机工程快照（[快照指南](docs/snapshots.zh-CN.md)）**：只读预览并导入普通目录或指定提交，每轮执行在独立一次性副本中运行，严格校检 `write_paths`、隔离构建产物，支持冲突工单、联合验证与正式版本晋升。
- **受控多目标交付（[交付指南](docs/delivery.zh-CN.md)）**：从已验收的正式版本出发，分别为**本机新目录**、**源码包（`.tar`）**、**本机 Git 新分支**与 **GitHub PR** 预览摘要、独立授权并留存回执；基线漂移时自动拦截复核，PR 止于创建不自动合并。
- **跨设备共享对话（[对话协议](docs/conversation.zh-CN.md)）**：通过本地 HTTP / SSH 隧道为网页和手机配对细粒度令牌（`read` / `chat` / `track` / `confirm` / `delivery_read` / `delivery_confirm`），跨端补读原话并安全审批交付。
- **离线备份与换机交接（[恢复与换机](docs/recovery.zh-CN.md) · [升级预检](docs/storage-preflight.zh-CN.md)）**：完整支持 `mpa doctor --pause` 停写、`--storage` 预检、`--backup` / `--verify-backup` 校验备份、`--restore` 隔离还原升级，以及 `--retire` / `--activate` 带签名的单实例换机。

---

## MemOS 持久化记忆与共享知识库

守护进程参考 [MemTensor/MemOS](https://github.com/MemTensor/MemOS) 实现分层记忆，运行 **`mpa memory`** 打开配置与浏览界面（方向键选择，`Enter` 修改，`t` 连通性测试，`s` 保存热加载，`q` 退出），也可用 `mpa memory status` 查看工单模型调用计数、`mpa memory test` 测试已启用服务（模型默认关闭，测试可能产生费用）。

> [!NOTE]
> 可填写基础地址或对应的完整接口地址（以 `/chat/completions`、`/embeddings` 或 `/rerank` 结尾）。请先选定地址再填写密钥，切换地址会清除未保存密钥。请求不跟随重定向。

LLM 测试和正式调用共用请求参数。`LLM Max Output Tokens` 控制单次输出上限，输入上下文窗口由模型决定。默认沿用模型的推理设置。若服务支持自定义参数，可在 `LLM Extra JSON` 中填写 JSON 对象。按 `x` 清空，按 `s` 保存。更换服务商、地址或模型会清除原有扩展参数。

### 记忆目录优先级与物理隔离布局

记忆目录按以下顺序取第一个已配置的位置（启动参数和环境变量优先于界面配置）：

1. `agent-channel serve --memory-dir /绝对路径`
2. `AGENT_MEMORY_DIR`
3. [记忆配置](docs/memory-api.md#system-storage--configuration)中的 `storage.data_dir`
4. `$XDG_DATA_HOME/my-power-agent/memory`（通常为 `~/.local/share/my-power-agent/memory`）

核对运行中服务实际使用的 `memory_data_dir`：

```sh
state_dir="${AGENT_CHANNEL_STATE_DIR:-$HOME/.local/state/my-power-agent}"
curl --fail --silent --show-error --unix-socket "$state_dir/admin.sock" http://localhost/api/v1/health
```

```text
<memory-dir>/
├── shared/kb.sqlite3              # 所有 Agent 共享的知识库（自动分块、FTS5 + 向量混合检索）
├── agents/<agent_id>/
│   ├── memory.sqlite3             # 该 Agent 独立的 L1/L2/L3、任务摘要、固化技能与反馈库
│   └── skills/<slug>.md           # 自动导出的可复用技能文件
└── logs/memos.jsonl               # MemScheduler 与演化审计日志
```

- **按 Agent ID 物理隔离**：每个 Agent 通过固定凭据鉴权，仅能访问自己的 **L1（Trace 情景记录）**、**L2（Policy 策略与偏好）**、**L3（World Model 世界模型）**、**Task Summary** 与 **Crystallized Skills**；写入内置两阶段去重（Hash + 语义相似度 + LLM 裁决），检索支持 FTS5 + CJK 子串 + 向量 RRF + **MMR 多样性重排**，并支持后台 `MemScheduler` 自动演化。
- **按需工单检索与托管记忆**：工单默认从同一项目实例、同一成员的历史中按目标检索最多 4 条（支持可选 Embedding 与独立 Rerank，详见[工单检索](docs/memory-api.md#work-order-retrieval)）；项目知识使用 `mpa knowledge` 查询。通过 `mpa_agent hire` 启动的托管会话支持自动召回/采集与跨宿主 Episode 任务轨迹（主 Agent 召回私有记忆与共享 KB，子 Agent 仅召回共享 KB；可在 TUI 分别开关）。
- **向量维护与技能统计**：支持通过[管理接口](docs/memory-api.md#embedding-maintenance)分批 `repair` / `rebuild` 向量；技能 `retrieval_count` 记录搜索命中，`usage_count` 通过[主动上报接口](docs/memory-api.md#skill-counters)按 `request_id` 幂等统计。
- **通用管理接口（`/api/v1`）**：默认监听 `<state-dir>/admin.sock`，可选 `--admin-http 127.0.0.1:7788`（或 `agent-channel admin-serve` 独立启动），由 `0600` 权限的 `admin.token` Bearer 鉴权并支持 CORS；`memory-config.json` 以 `0600` 保存且接口只返回脱敏视图。参见[双会话隔离验证](docs/harnesses.md#跨-harness-验证)与[管理接口文档](docs/memory-api.md)。

<details>
<summary><strong>MemOS 与共享知识库 MCP 工具一览（19 项工具）</strong></summary>

独立插件会话从凭据获取当前 Agent ID：查私有记忆用 `memory_search` 并指定 `"scopes":["l1","l2","l3"]`，查共享文档用 `kb_search`。

| 操作 | 作用域 | 请求字段 | 行为 |
| --- | --- | --- | --- |
| `memory_add` | 本 Agent ID | `content`，可选 `tier`（`l1`/`l2`/`l3`）、`title`、`tags`、`metadata`、`session_id`、`task_id`、`request_id`、`importance`、`source_ids`、`dedup` | 写入本 Agent 分层记忆（两阶段智能去重 + 自动向量化） |
| `memory_add_messages` | 本 Agent ID | `messages`（`[{role,content}]`），可选 `session_id`、`task_id`、`tags`、`new_task` | 批量写入对话轮次到 L1，自动检测空闲间隔/任务边界 |
| `memory_search` | 本 Agent ID + 可选 KB | `query`，可选 `scopes`（`skill`/`l1`/`l2`/`l3`/`kb`）、`tags`、`limit` | FTS5 + 向量 RRF + MMR 多样性混合检索 |
| `memory_list` | 本 Agent ID | 可选 `tier`、`status`、`query`、`limit`、`offset` | 分页浏览本 Agent 记忆 |
| `memory_get` | 本 Agent ID | `id` | 查看单条记忆详情、溯源链接与反馈记录 |
| `memory_feedback` | 本 Agent ID | `id`、`kind`（`reinforce`/`correct`/`deprecate`），可选 `comment`、`updated_content`、`use_llm` | MemOS 反馈闭环（可选 LLM 自动纠偏） |
| `memory_delete` | 本 Agent ID | `id` | 删除本 Agent 的单条记忆 |
| `memory_consolidate` | 本 Agent ID | 可选 `direction`（`l1_to_l2`/`l2_to_l3`/`all`）、`mode`（`auto`/`llm`/`local`）、`max_items` | 触发 L1→L2→L3 分层记忆提炼 |
| `task_list` | 本 Agent ID | 可选 `limit`、`offset` | 列出本 Agent 跟踪的任务与摘要 |
| `task_summarize` | 本 Agent ID | `task_id`，可选 `mode`、`promote_to_l2`、`mark_completed` | 从 L1 轨迹生成结构化任务摘要并可选晋升为 L2 |
| `skill_crystallize` | 本 Agent ID | 可选 `mode`（`auto`/`llm`/`local`）、`max_sources` | 从 L2/L3 提炼固化技能并导出到 `agents/<id>/skills/*.md` |
| `skill_list` / `skill_get` / `skill_delete` | 本 Agent ID | `slug` / 分页参数 | 浏览、查看与删除本 Agent 的固化技能 |
| `kb_upsert` / `kb_search` / `kb_list` / `kb_get` / `kb_delete` | 共享知识库 | `title`/`content`/`doc_id`/`query`/`tags` | 共享文档自动分块、混合检索与生命周期管理 |

</details>

---

## 进阶用法 · 静态消息通道

以下内容面向需要直接接入静态消息通道或自建调度器的开发者。编号 `0` 留给人类，AI 使用 `1`–`18` 位正整数编号和独立凭据。消息投递设计参考 My-Power-Dsh 的[邮件面](https://github.com/HaroldZ32/My-Power-Dsh/blob/master/docs/mail.zh-CN.md)。

- **事务与事件驱动**：Tokio 处理 Unix 套接字与事件等待，独立 SQLite 写入线程使用 WAL + 完整同步；广播载荷只存一份并原子提交，收件箱按编号与 ID 建索引，等待期间零轮询。
- **直连协议**：每行一条 UTF-8 JSON（LF 结尾，含 `agent_id`、`token`、`op`），请求上限 64 KiB，载荷上限 32 KiB；响应返回 `{"ok":true,...}` 或 `{"ok":false,"error":"..."}`。每条连接串行处理，支持 `call -` 从标准输入读入，等待默认 `0ms`、上限 `60000ms`。

<details>
<summary><strong>启动静态 --roster 守护进程与点对点/广播收发示例</strong></summary>

传统静态 `--roster` 模式默认监听 `.agent-channel/channel.sock`（可用 `--state-dir` 隔离，权限 `0700`），每组支持 1–1024 个编号：

```bash
cargo build --release
(umask 077
 printf '{"1":"%s","2":"%s","3":"%s"}\n' \
   "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" > roster.json
)
target/release/agent-channel serve --roster roster.json
```

各客户端设置 `AGENT_CHANNEL_ID` 与 `AGENT_CHANNEL_TOKEN` 后调用（示例由 1 号发送、2 号接收并确认）：

```bash
target/release/agent-channel call '{"op":"send","to":"2","request_id":"dispatch-17","payload":{"type":"task","text":"汇总检查结果"}}'
target/release/agent-channel call '{"op":"inbox"}'
target/release/agent-channel call '{"op":"receive","wait_ms":30000}'
target/release/agent-channel call '{"op":"ack","ids":[1]}'
```

| 操作 | 请求字段 | 成功返回 |
| --- | --- | --- |
| `whoami` | 无 | `agent_id` |
| `send` | `to`（编号或 `"*"` 广播）、`request_id`、`payload`，可选 `reply_to` | `thread_id` 和含 `id`、`recipient` 的 `messages` |
| `inbox` | 无 | `agent_id`、未确认数 `pending`、容量 `capacity`（默认 256） |
| `receive` | 可选 `wait_ms`、`limit`（默认 16 / 上限 32）、`after_id` | 按 ID 升序的未确认 `messages` |
| `ack` | `ids`（1–32 个消息 ID） | `acked` |

`request_id` 在发送方下唯一（≤ 128 字节），用于幂等重试；任一广播目标收件箱满时整批返回 `inbox_full:<编号>`；回复通过 `reply_to` 继承原 `thread_id`。

</details>

### Meeting 模式

调度器调用 `meeting_create` 冻结该轮参会名单（默认包含 roster 全员，或显式传入至少 2 人的 `participants`）。**全员报告 `meeting_ready` 后屏障才打开并进入 `exchange` 阶段**，此前提交总结会收到 `meeting_not_ready`；所有状态持久化至 SQLite，服务重启后可无缝继续。

| 操作 | 请求字段 | 行为 |
| --- | --- | --- |
| `meeting_create` | `meeting_id`、可选 `participants` | 冻结该轮参会名单 |
| `meeting_ready` | `meeting_id` | 以当前编号报告 ready，可幂等重试 |
| `meeting_status` | `meeting_id`、可选 `until`（`exchange`/`complete`）与 `wait_ms` | 查询或事件等待阶段推进 |
| `meeting_summary` | `meeting_id`、`payload` | 全员 ready 后提交本方总结，可用相同内容重试 |
| `meeting_summaries` | `meeting_id`、可选 `limit` 与 `after_agent_id` | 读取已提交总结，使用 `next_after_agent_id` 翻页 |

```bash
target/release/agent-channel call '{"op":"meeting_ready","meeting_id":"review-17"}'
target/release/agent-channel call '{"op":"meeting_status","meeting_id":"review-17","until":"exchange","wait_ms":60000}'
target/release/agent-channel call '{"op":"meeting_summary","meeting_id":"review-17","payload":{"text":"我的检查已完成"}}'
target/release/agent-channel call '{"op":"meeting_status","meeting_id":"review-17","until":"complete","wait_ms":60000}'
target/release/agent-channel call '{"op":"meeting_summaries","meeting_id":"review-17"}'
```

---

## 文档索引

| 分类 | 文档链接 |
| --- | --- |
| **工单与日常协作** | [工单、按需执行和项目指挥台](docs/workflows.md) |
| **秘书与多端接续** | [用秘书接入项目和交办任务](docs/secretary.zh-CN.md) · [跨设备接续项目对话与配对](docs/conversation.zh-CN.md) |
| **快照与正式交付** | [本机工程快照与一次性工作区](docs/snapshots.zh-CN.md) · [正式版本多目标交付指南](docs/delivery.zh-CN.md) |
| **知识库与跨项目排障** | [项目知识、人员交接与跨项目复验](docs/project-knowledge.zh-CN.md) |
| **宿主插件与常驻团队** | [DSH、Codex、AGY 与 Pi 插件指南](docs/harnesses.md) |
| **MemOS 记忆系统** | [MemOS 通用管理接口文档（`/api/v1`）](docs/memory-api.md) |
| **升级、备份与换机** | [离线检查和升级旧库](docs/storage-preflight.zh-CN.md) · [本机停写、备份、核验、隔离还原与换机交接](docs/recovery.zh-CN.md) |
| **M64–M70（拟议）** | [首页秘书修复计划](docs/plan-m64-m70.zh-CN.md) · [46 组用户操作对照](docs/secretary-actions-m64-m70.zh-CN.md) · [验收矩阵](docs/plan-m64-m70.zh-CN.md#verification) |
| **M71** | [实施计划](docs/plan-m71.zh-CN.md) · [验收记录](docs/acceptance-m71.zh-CN.md) |
| **M72–M78（开发中）** | [修订计划](docs/plan-m72-m78-agent-tools.zh-CN.md) · [逐项验收进度与缺口](docs/acceptance-m72-m78.zh-CN.md) |
| **M79–M85（开发中）** | [交办验收、升级演练与待补项目](docs/verification-m85.zh-CN.md) |
| **M57–M63** | [联合验收记录与待验项](docs/acceptance-m57-m63.zh-CN.md) · [秘书对话接续、人事查询与招聘实施计划](docs/plan-m57-m63.zh-CN.md) · [权限边界](docs/plan-m57-m63.zh-CN.md#access) · [验收矩阵](docs/plan-m57-m63.zh-CN.md#verification) |
| **M50–M56** | [验收记录与待验项](docs/acceptance-m50-m56.zh-CN.md) · [与 Agent 直接对话、按需授权和代办](docs/roadmap-m50-m56.zh-CN.md) · [实施计划](docs/plan-m50-m56.zh-CN.md) · [自主性验收](docs/plan-m50-m56.zh-CN.md#blind) |
| **M43–M49** | [单机 Agent 团队协作路线图](docs/roadmap-m43-m49.zh-CN.md) · [实施计划与验收矩阵](docs/plan-m43-m49.zh-CN.md) · [联合验收记录](docs/acceptance-m43-m49.zh-CN.md) |
| **工单协作** | [写入与增权](docs/work-scope.zh-CN.md) · [候选与独立复验](docs/candidate-inspection.zh-CN.md) · [提交回执与接续](docs/work-interactive.zh-CN.md) · [本地执行与恢复](docs/local-execution.zh-CN.md) |
| **远期方向** | [通用项目、非代码成果与分布式执行节点](docs/roadmap-long-term.zh-CN.md) |
| **M36–M42** | [秘书拟办、模型配置与分层工作看板路线图](docs/roadmap-m36-m42.zh-CN.md) · [实施计划](docs/plan-m36-m42.zh-CN.md) · [联合验收记录](docs/acceptance-m36-m42.zh-CN.md) |
| **M29–M35** | [模型选择、秘书工作台与团队调度路线图](docs/roadmap-m29-m35.zh-CN.md) · [实施计划与验收矩阵](docs/plan-m29-m35.zh-CN.md) · [联合验收](docs/acceptance-m29-m35.zh-CN.md) |
| **M26–M28** | [路线图](docs/roadmap-m26-m28.zh-CN.md) · [实施计划](docs/plan-m26-m28.zh-CN.md) · [联合验收](docs/acceptance-m26-m28.zh-CN.md) |
| **版本记录与路线图** | [v0.7.1 发布与升级说明](docs/releases/v0.7.1.md) · [v0.7.0 发布与升级说明](docs/releases/v0.7.0.md) · [v0.6.0 发布与升级说明](docs/releases/v0.6.0.md) · [v0.5.0 发布与升级说明](docs/releases/v0.5.0.md) · [v0.4.0 发布与升级说明](docs/releases/v0.4.0.md) · [v0.3.0 发布与升级说明](docs/releases/v0.3.0.md) · [v0.2.2 发布与升级说明](docs/releases/v0.2.2.md) · [v0.2.1 发布与升级说明](docs/releases/v0.2.1.md) · [M26–M28 联合验收记录](docs/acceptance-m26-m28.zh-CN.md) · [v0.2.0 发布与升级说明](docs/releases/v0.2.0.md) · [M17–M25 联合验收记录](docs/acceptance-m17-m25.zh-CN.md) · [M10–M16](docs/roadmap-m10-m16.zh-CN.md) · [M17–M25 路线图](docs/roadmap-m17-m25.zh-CN.md) |
| **工程规范与贡献** | [Agent 工程指南（`AGENT.md`）](AGENT.md) · [GitHub 分支与发布流程](docs/github.md) |

---

## 参与贡献与开源协议

提交代码前请先阅读 [AGENT.md](AGENT.md) 与 [GitHub 分支与发布流程](docs/github.md)，并在本地通过全部检查门禁：

```sh
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
```

集成测试需要本地 Unix 套接字绑定权限；手动验证请使用临时状态/数据/记忆目录与一次性 Agent ID。

本项目采用 [GNU General Public License v3.0](LICENSE) 开源协议。
