# V27 宿主工具发现与身份核对

[单项检查脚本](../tests/e2e/v27_harness.py)每次启动一个本机 CLI 和一个独立的 `agent-channel serve`，使用日常通道权限。只有宿主列出 `whoami`，且通过同一宿主直接调用后得到 `ok=true` 和本轮分配的编号，检查才通过。脚本不发送对话，不运行模型，不启动推理端点。

## 复跑

使用 Linux、Python 3.11 或更新版本、允许创建本地 Unix 套接字的临时目录和待验证的二进制。DSH 与 Pi 还需要兼容的 Node。参数只接收可执行文件路径。以下命令从仓库根目录执行，`CHANNEL` 指向当次要核对的构建。

```sh
CHANNEL="$PWD/target/release/agent-channel"
python3 -B tests/e2e/v27_harness.py codex --host "$(command -v codex)" --channel "$CHANNEL"
python3 -B tests/e2e/v27_harness.py dsh --host "$(command -v dsh)" --channel "$CHANNEL" --node "$(command -v node)"
python3 -B tests/e2e/v27_harness.py pi --host "$(command -v pi)" --channel "$CHANNEL" --node "$(command -v node)"
python3 -B tests/e2e/v27_harness.py agy --host "$(command -v agy)" --channel "$CHANNEL"
```

脚本为子进程单独构造环境。临时主目录、状态、记忆、数据、名单、凭据、CLI 配置及工作目录都在同一私有临时目录内，结束时清除。脚本不接受账号、已有凭据或用户配置路径。它只输出宿主、版本、时间、二进制摘要、工具数和匹配结果，失败时给出简短诊断。成功退出码为 0，身份未核对时返回非零。命令有 25 秒的前台超时，另留子进程退出时间。

## 核对路径与本轮结果

2026 年 12 月 29 日 12 时 06 分 UTC 使用 Python 3.14.4 和 Node 24.21.0 执行。受测 `agent-channel` 的 SHA-256 为 `d883e2f881ffe52b8801c94250bfee6c80c7cbf036da3da169c301ab3b180d3c`。此记录只对应这份本机构建。工具数量用于描述当次环境，升级或权限变化后可能改变。

| 宿主 | 真实 CLI 入口与核对方法 | 结果 | 耗时 |
| --- | --- | --- | --- |
| Codex 0.180.0 | 在 `app-server` 启动临时只读线程，按同一线程和服务器执行 `mcpServerStatus/list`、`mcpServer/tool/call` | 发现 47 项，身份匹配 | 0.27 秒 |
| DSH 0.3.0-rc.5 | 使用 ACP profile 和[仓库 MCP 配置](../plugins/dsh/cordis.patch.yml)。[临时检查插件](../tests/e2e/v27/dsh.mjs)通过当前 Agent 的 `ctx.tools.getAll` 和 `ctx.tools.execute` 查询并调用 | 发现 47 项，身份匹配 | 1.53 秒 |
| Pi 1.10.0 | 先运行 `pi mcp list --json`。再用无持久会话的 RPC CLI 加载[检查扩展](../tests/e2e/v27/pi.mjs)，核对工具数量、注册和激活状态，直接调用同版官方 MCP 扩展注册的工具定义 | 发现 47 项，身份匹配 | 1.00 秒 |
| AGY 1.6.5 | ACP 初始化返回协议 1。`session/new` 要求宿主登录，返回 `-32000 Authentication required` | **未通过**，未进入工具发现和认证调用 | 0.39 秒 |

Pi 使用公开的 `createMcpExtension()` 工厂。检查扩展转交注册并保留工具定义，CLI 会提示重复的内置 `/mcp` 已停用。这里覆盖 CLI 内部的 MCP 发现、注册和直接调用，不覆盖模型回合的工具选择与审批。AGY 检查停在宿主认证边界，即使未来匿名会话能打开，仍需实现并验证直接调用才能记为通过。

此检查只覆盖 [V27](plan-m72-m78-agent-tools.zh-CN.md) 的发现和身份部分。秘书专属工具、跨宿主交互、重启、撤权、身份替换、工程与记忆隔离、伪造审批和越权发布等仍需各自的证据。

## 常驻任职、撤权与隔离

[角色检查](../tests/e2e/v27_roles.py)使用候选目录里的 `agent-channel`、`mpa_project` 和 `mpa_agent`。每次在临时目录新建两个本地工程、三名人员和独立的 CLI 环境。将自动启动宿主设为关闭，分别运行真实 CLI，通过工具接口直接调用。Python 只传入临时凭据文件的路径。每项前台超时 65 秒，另留进程清理时间。

```sh
export MPA_E2E_BIN_DIR="$PWD/target/release"
python3 -B tests/e2e/v27_roles.py codex --host "$(command -v codex)"
python3 -B tests/e2e/v27_roles.py dsh --host "$(command -v dsh)" --node "$(command -v node)"
python3 -B tests/e2e/v27_roles.py pi --host "$(command -v pi)" --node "$(command -v node)"
```

2026 年 12 月 30 日 00 时 46 分 UTC 在 Python 3.14.4、Node 24.21.0 和 `agent-channel` SHA-256 `5b38297f06b75187c8bc472ead82648ed779f96f77d1d5e170322a37cb0275f3` 上复核。Codex 0.180.0 用时 1.24 秒，DSH 0.3.0-rc.5 用时 7.29 秒，Pi 1.10.0 用时 3.87 秒。三者都通过下列断言。DSH 首轮运行 3.39 秒后，检查程序无法解析带有界面前缀的拒绝回执。改读 DSH 的 `error.message` 后，逐项核对返回的 JSON 错误码。

| 检查 | 通过条件 |
| --- | --- |
| 本机结构审批 | 分别变造审批号和操作号，两次都被拒绝，工单数仍为零。原审批仍可提交，同号重试只建一单 |
| 工程和任职 | 负责人能看到本项目目标，不能用另一项目实例号开工。成员看不到负责人的工单，即使拿到对应尝试号也不能提交。负责人能用原尝试号提交成果 |
| 发布 | 只读成员推送本地分支和申请合并均被拒绝。仅限本地交付的项目拒绝负责人申请远端推送。仓库引用不变，未新增提问、授权或发布记录 |
| 私有和共享记忆 | 负责人不能读取、搜索、反馈或删除成员的私有记录，可以读取共享知识。解聘后原会话不能再查项目，本人私有记录仍在 |
| 同号替换和重启 | 删除临时身份并用同一编号在另一项目任职。原 CLI 仍连接原 MCP 进程，读写被拒。新 CLI 可以访问新项目，读不到旧私有记录。守护进程重启后，旧身份仍被拒，新身份的记录和共享知识均能读回 |
| 角色配置 | 给普通成员分别加载受托经理、个人秘书的工具目录。两次都通过身份核对，服务端拒绝 `manager_submit` 和 `chat_delivery` 的发布调用 |

审批变造只在本机结构接口验证。常驻负责人和成员有实际任职。经理和秘书只检查启动配置无法赋予服务会话权限。没有执行外部推送、模型对话、AGY 登录、跨宿主接续或正式版本联合验收。

## AGY 本机登录态单轮核对

仅在获准调用真实模型且本机 AGY 已登录时，单独运行 [登录态检查](../tests/e2e/v27_agy.py)。该命令会向服务商发送一轮原话，可能计费。默认的 `v27_harness.py agy` 仍使用隔离目录，认证失败不会转入登录态。

```sh
python3 -B tests/e2e/v27_agy.py --live --host "$(command -v agy)" --channel "$CHANNEL" --role personal_secretary
```

每次由独立 Agent 根据可见事实和本轮身份核对场景重新出题，事先记录语义，核实后只把本轮原话以单行标准输入送入进程并结束输入。不得使用固定话术、重复旧输入或夹带凭据。角色参数与隔离检查相同，默认选个人秘书。登录态只供 AGY 自身使用，脚本不复制登录凭据。临时工程、通道账号、守护进程及核验记录在结束时清除。脚本不控制服务商或宿主自身的留存。

宿主列出的工具名须先通过角色校验。当前会话只可获得一次身份查询的单次授权，其余权限请求均取消。即使宿主未请求授权，临时 MCP 也只转交一次空参数的 `whoami`。成功须收到本轮身份匹配的通道回执及 ACP 正常结束事件，模型自述不作证据。输出只记录版本、构建摘要、角色、工具数、校验结果、取消授权次数和时间等信息，失败时只报告简短诊断。前台超时为 55 秒，另留输入和进程清理时间。此项只核对发现与身份，不验证业务操作。

只检查协议边界时使用 `python3 -B -m unittest discover -s tests/e2e -p 'v27*_test.py'`，不会启动宿主或请求模型。

### AGY 权限拒绝定位

`permission_denials` 分别统计会话不符、一次授权已消耗、调用未能确认为通道身份查询、没有单次授权选项。另记中继是否接到合规调用、是否保存回执及是否遇到异常消息。即使本轮超时也保留已观察的阶段。这些计数不保存调用标题、参数、会话号或授权选项。缺少回执仍判失败。未留分类记录的旧失败不能靠后续成功倒推出具体原因。

### AGY 重启撤权反例

在登录态单轮核对命令中追加 `--rotate`，用新的独立题目，仍只授权一次核验本人编号。发现成功后，测试关闭临时守护进程，在一次性名册中为同一编号重签凭据，再启动服务。单独的本地 MCP 先确认新凭据有效。已打开的 AGY 会话保留旧凭据。只有旧会话转交的调用收到明确的 `unauthorized` 且无身份数据才记为 `revoked_identity_denied`。没有回执、许可取消、进程退出、超时均不计为拒绝。这项实验只改变私有临时名册，不涉及用户的登录凭据、常驻任职或原数据库。
