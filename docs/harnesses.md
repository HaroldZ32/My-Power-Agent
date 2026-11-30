# DSH、Codex 与 AGY 插件

三个插件调用同一个本地 `agent-channel mcp` 服务进程入口，访问同一个 Unix 套接字。每个 harness 进程绑定一个固定 Agent ID。为同一次协作启动两个实例时，分配不同编号即可互通。

## 准备

先按 [通道说明](../README.zh-CN.md) 启动守护进程。将发布包中的二进制加入 `PATH`，或从源码运行 `cargo install --path . --locked`。在启动各 harness 前设置绝对路径：

```sh
export AGENT_CHANNEL_STATE_DIR=/absolute/path/to/.agent-channel
export AGENT_CHANNEL_CREDENTIALS_FILE=/absolute/path/to/agent-2.json
```

凭据文件采用 `{"agent_id":"2","token":"对应编号的令牌"}`，归当前用户所有，文件权限为 `0600`。每个实例只传自己的文件路径。Codex 与 AGY 也可在环境中同时提供 `AGENT_CHANNEL_ID` 和 `AGENT_CHANNEL_TOKEN`。守护进程使用完整 roster，插件只使用本 Agent 凭据。

## DSH

通过 MPD 使用的 `@deepseek-ai/dsh-mcp-client` 挂载 [Cordis overlay](../plugins/dsh/cordis.patch.yml)。在已含 MCP 客户端的 DSH profile 上执行：

```sh
dsh tui --patch /absolute/path/to/plugins/dsh/cordis.patch.yml
```

可设置 `AGENT_CHANNEL_BIN` 指向绝对二进制路径。若 profile 缺少 MCP 客户端，先通过 `dsh plugin --profile tui add @deepseek-ai/dsh-mcp-client` 安装与当前 DSH 兼容的版本。模型侧工具名以 `mcp__agent_channel__` 开头，例如 `mcp__agent_channel__whoami`。

## Codex

从仓库根目录注册本地 marketplace，再安装插件：

```sh
codex plugin marketplace add "$PWD"
codex plugin add agent-channel@my-power-agent
```

在有上述环境变量的终端启动新会话，用 `/mcp` 检查 `agent_channel`。[插件清单](../plugins/codex/.codex-plugin/plugin.json)随源码提供。也可直接使用 [MCP 配置示例](../plugins/codex/config.toml.example)，将对应表加入本地 Codex 配置。选择其中一种安装方式即可。参见 [Codex MCP 配置](https://learn.chatgpt.com/docs/extend/mcp?surface=cli)和[插件打包文档](https://developers.openai.com/plugins/build/plugins)。

## AGY

从仓库根目录安装本地插件（或传入 `plugins/agy` 的绝对路径）：

```sh
agy plugin install ./plugins/agy
agy plugin list
```

如需在安装前校验插件结构，可运行 `agy plugin validate --strict ./plugins/agy`（要求 `agent-channel` 已在 `PATH` 中）。[插件清单](../plugins/agy/plugin.json)和 [MCP 配置](../plugins/agy/mcp_config.json)随源码提供。

在有上述环境变量的终端启动 `agy` 新会话即可自动继承 `AGENT_CHANNEL_STATE_DIR` 与本 Agent 凭据；插件加载的 MCP 服务名为 `agent-channel_agent_channel`，暴露全部 29 个工具（`whoami`、`inbox`、`send`、`receive`、`ack`、`meeting_*`、`memory_*`、`task_*`、`skill_*` 与 `kb_*`）。也可不安装插件，直接使用 `agy mcp add agent_channel agent-channel mcp` 或将 [MCP 配置](../plugins/agy/mcp_config.json) 合并到本地 `~/.gemini/config/mcp_config.json` 或工作区 `.agents/mcp_config.json`（二选一，避免重复挂载）。在 IDE 或桌面端未从终端继承环境变量时，可在本地 `mcp_config.json` 的 `env` 中填写 `AGENT_CHANNEL_STATE_DIR` 和 `AGENT_CHANNEL_CREDENTIALS_FILE`（勿提交到 Git，也不要把变量设为空字符串 `""`）。参见 [Antigravity 插件文档](https://antigravity.google/docs/plugins)和 [Antigravity MCP 文档](https://antigravity.google/docs/mcp)。

## 跨 harness 验证

1. **消息通道与 Meeting：** 在两个实例各调用一次 `whoami`，核对固定编号；由一个实例用 `send` 发给另一个，后者用 `receive` 读取并在处理后 `ack`。Meeting 流程依次调用 `meeting_create`、各实例的 `meeting_ready`、`meeting_status`、`meeting_summary` 和 `meeting_summaries`。
2. **持久化记忆隔离与共享知识库：** 在实例 1 调用 `memory_add` 写入 L1 记忆、调用 `kb_upsert` 写入共享文档；在实例 2 验证 `memory_search`（仅 `l1`/`l2`/`l3`）无法读到实例 1 的私有记忆，但 `kb_search` 或包含 `kb` 的 `memory_search` 可以立即检索到共享文档。工具字段与管理接口见 [通道与记忆说明](../README.zh-CN.md) 与 [MemOS 管理接口文档](memory-api.md)。
