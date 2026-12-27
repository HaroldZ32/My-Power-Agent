# V15 四宿主和浏览器复验

2026-12-27，Linux x86_64，基于 `develop` 的 `3c00363` 和完整优化的 release 二进制。[V15](plan-m64-m70.zh-CN.md#verification) 的四个首页场景复测 4/4 通过，原生能力另测 4/4，浏览器 1/1。使用真实 CLI、默认首页、独立的临时身份和本机回环服务。回环模型控制工具选择，费用检查针对每人的对话轮次，未调用收费模型。模型自主选择、陌生用户试用和 macOS 发布验证单独记录。

## 逐宿主结果

四端均从实际 MCP 声明中获得 20 项个人工具。每端的六次启动都通过了 `whoami` 身份检查，项目正文由平台核实许可。表中请求数含工具发现和续答，仅统计[首页场景](../tests/e2e/personal_hosts.py)。每端耗尽时新增模型请求均为 0，恢复时均只启动 1 次。

| 宿主 | 首页首跑 | 复测 | 回环请求 | 单独核验的原生能力及限制 |
|---|---|---|---:|---|
| Codex CLI 0.180.0 | 选择超时 | 通过 | 12 | [app-server](../tests/e2e/native_codex.py) 传回两个原选项，取消中断且无空答，关闭后无弹窗 |
| DSH 0.3.0-rc.5 | 选择超时 | 通过 | 12 | 平台提问。[临时 ACP 策略](../tests/e2e/native_acp.py) 下资源冲突视图可一次允许、取消或拒绝，拒绝后不重复询问 |
| Pi 1.10.0 | 选择超时 | 通过 | 12 | [SDK](../tests/e2e/native_pi.py) 支持选择、否定确认、自填和断线恢复，撤权后拒绝迟到答复。独立 CLI RPC 另测三种取消 |
| AGY 1.6.4 | 通过 | 通过 | 18 | 平台提问。[ACP](../tests/e2e/native_acp.py) 拒绝或取消资源冲突读取后结束生成，显示中断。关闭原生转交后仍能使用平台许可 |

扩展首页场景的首跑为 1/4。Codex、DSH 和 Pi 的工具描述含有 `answered`，旧夹具误认用户已经选过，实际停在首次提问前。修正后仅从用户消息的 JSON 解析本轮 `continuation`。工具发现也改为解析 Codex 命名空间、DSH 和 Pi 函数名、AGY 的 `agent_channel` 服务器清单，避免把提示里的工具举例算成可用能力。上述结果独立于[首轮矩阵](acceptance-m64-m70.zh-CN.md#matrix)的 53 项宿主记录。

## 首页核对

| 真实终端输入 | 预期和实测 |
|---|---|
| `HELLO-USER` | 宿主暴露的个人工具与清单相符，认证回包的角色和编号匹配临时秘书 |
| 选个时间段 | 从 `DAWN` 和 `TWILIGHT` 中选第二项。原请求变为 `answered`，相同调用号的续答仅含后者作为所选答案 |
| 核对 red 的进度 | 核对工程实例和秘书身份后按 N 拒读，原请求为 `denied`。后续全部模型请求均不含该工程的工单标题 |
| 核对 blue 的进度 | 先用 `/budget` 限为 1 轮。第一次选择允许一次时已耗尽，待办保留原编号且未写决定。再补 1 轮，打开原待办再次选择允许一次，回执为 `allowed_once`。续答包含同一调用、当前工程实例、实际工单编号和标题，剩余轮次 0 |

每端实际拒读一次、批准读取一次、业务批准零次。两份工程看板前后相同。[离线反例](../tests/e2e/personal_hosts_test.py)另验 4 组，覆盖工具说明误导、身份或选项不符、续答对象陈旧及正文提前泄露。

## 浏览器

[会议审核](../tests/e2e/meeting_browser.cjs)使用 Playwright 和 Chromium 161.0.8219.4，视口宽 320、375、390、960 像素。按设备权限检查历史可见范围，拒绝过期决定，发言按文字显示。查看者离线期间，决定者确认第 2 版的“三十分钟”。重连后仅收到一条决定回执（此次为 #6）。解除配对后原页面不再显示会议，查看者仍可检索归档纪要。另验终端预览、取消和打开。浏览器范围限会议审核。

## 复测

准备四个 CLI、tmux 和可由 Node.js 加载的 Playwright 与 Chromium，参见[宿主指南](harnesses.md#个人对话中的宿主请求)。从仓库根目录执行。保留 Python 断言，浏览器步骤必须实际启动 Chromium。

```bash
cargo build --locked --release --bins
export MPA_E2E_BIN_DIR="$PWD/target/release"
export AGENT_CHANNEL_BIN="$MPA_E2E_BIN_DIR/agent-channel"
python3 -B tests/e2e/personal_hosts_test.py
printf '%s\n' codex dsh pi agy | xargs -P 4 -n 1 python3 -B tests/e2e/personal_hosts.py
python3 -B tests/e2e/native_codex.py
python3 -B tests/e2e/native_pi.py
python3 -B tests/e2e/native_acp.py dsh
python3 -B tests/e2e/native_acp.py agy
python3 -B tests/e2e/meeting_clients.py
```
