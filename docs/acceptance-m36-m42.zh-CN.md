# M36–M42 联合验收

以 v0.3.0 合回 `develop` 的 `83e1cfb` 为基线，按 [ROADMAP](roadmap-m36-m42.zh-CN.md#done) 和 [PLAN 验收矩阵](plan-m36-m42.zh-CN.md#verification) 核对。下文按功能提交记录本轮分支和联合演练的结果。[H1–H5](#joint) 记录完整路径和人工验收边界，[复跑](#rerun)列出命令与依赖。

**核验范围。** 本文记录发版准备期间的观测。各节的提交号用于定位功能或回归用例。首轮整合 `dc837ab` 通过 900 项 Rust 测试。补充人选核对与路径保护后，在与 `be1b0fb` 逐文件一致的合并预演上重新验证，格式检查、发布模式全目标 Clippy 和可执行文件构建通过，906 项 Rust 测试通过。另以同一组程序复跑 35 个终端与工作流场景、32 组真实宿主回环、两版升级与隔离恢复、会议网页和 6 组 Konsole 渲染检查，均通过。默认跳过的 `real_subagent_effort` 已单独对四个宿主实测，结果见 [C](#c)。Linux 和 macOS 的检查记录见 [GitHub Actions](https://github.com/HaroldZ32/My-Power-Agent/actions/workflows/ci.yml)。

联合验收 [#144](https://github.com/HaroldZ32/My-Power-Agent/pull/144)（[分支](https://github.com/HaroldZ32/My-Power-Agent/actions/runs/50843626961)、[PR](https://github.com/HaroldZ32/My-Power-Agent/actions/runs/50843650123)）和备份兼容修复 [#145](https://github.com/HaroldZ32/My-Power-Agent/pull/145)（[分支](https://github.com/HaroldZ32/My-Power-Agent/actions/runs/50852451901)、[PR](https://github.com/HaroldZ32/My-Power-Agent/actions/runs/50852474701)）的最终提交均通过 Ubuntu 和 macOS 检查。两者合入后的发布候选在 Linux 上通过了 908 项 Rust 测试，其中包含 65 项存储测试。

## 环境与证据

- 本机为 Ubuntu 26.04.1 LTS，Linux 7.0.0-48-generic x86_64，Rust 和 Cargo 1.99.0、Git 2.53.0、tmux 3.6、Python 3.14.4、pexpect 4.9.0、Node.js 24.21.0。浏览器回归使用 Chromium 161.0.8219.4。
- 使用临时 HOME、状态库、数据与记忆目录、试验工程和一次性身份。终端通过 tmux 操作实际程序。颜色用 Ratatui 缓冲区测量，另在 Xvfb 中启动 Konsole 25.12.3 检查实际渲染。报告只列演示名、公开版本、计数与状态。
- **本机规则与脚本替身**用于检验解析、错误、延迟、重试、并发和权限。**真实宿主与回环服务**用于检验工具发现、认证、模型、档位和实际发出的请求。回环服务按用例返回数据。线上账号的完整目录、模型质量、网关支持与实际费用均未验证。
- **独立代理盲测**分别检查未见代码时的意图抽取、未见操作脚本时的终端使用。后续固定回包复跑只能检验处理链路。两轮终端试用均由独立代理完成。没有招募真人参与，也未评估不同实体显示器上的主观可读性。

<a id="a"></a>
## A　M36　秘书拟办、修订与续办

本机草案 `266f1d2`，受限理解 `c5d3013`、`810655f`，按来源核对档位 `eeb834b`、`b4cf8ce`。`3c737f0` 复现 Pi 简写丢档，`0e6448f` 在发现型号后保留其档位，显式冲突要求重选。操作见[秘书指南](secretary.zh-CN.md#在默认输入框增员)。

| 编号 | 前提与核对路径 | 观察与边界 |
|---|---|---|
| A1 | [人数和语序](../tests/work_queue/staffing/drafts.rs)与[默认输入](../tests/e2e/secretary_drafts.py)。替换“一名”“3 个”，混用 Pi、Agent 和中文 | 人数按新成员计算。已有负责人的工程输入指定 Codex 和 X 的增员请求，直接预览新增席位。未进入建单，也无需切换到 `/ask`。独立改写见 H1 |
| A2 | [切换工程](../tests/e2e/secretary_composer.py)、[切换来源](../tests/e2e/secretary_effort.py)与 H3。选择工程后继续改宿主、选序号、撤回 | 当前输入按工程保留。切 Pi 找不到 X 时保留原要求，撤回恢复前一方案。同名人员按身份定位。同一模型来自两个登录时需选择来源。`eb1139a`、`7a23685` 另核对序号与候选变化。人选、负载或档位变化后先看差异，过期引用不能确认 |
| A3 | [建人和入组](../tests/e2e/project_staffing.py)、[补员](../tests/e2e/staffing_requests.py)与 H1。分别从已有候选、缺负责人、人数不足和已有缺员申请开始 | 缺人或缺必要选择时不提交。核对前无新席位。新身份和入组分别确认，凭据文件权限为 `0600`。部分补入后按剩余缺额继续，普通增员不改变原有工单、负责人或执行授权 |
| A4 | [草案重启与回执](../tests/e2e/secretary_drafts.py)、[两次丢回包](../tests/e2e/secretary_recheck.py)、[跨工程断线](../tests/e2e/cross_project.py)。建人后重启，另测改名、移走来源、提交后丢回包 | 两个临时登录，分别丢弃两步确认的返回内容。两次重启后仍只有一个新身份，续办入组后凭据文件未重建。过时的核对不能提交，重放原请求只补一人，另一工程和已有额度未变。同号异参被拒。`8aae7e7`、`84b625b` 直接用终端显示的草案回执号重开查回。只保留子操作编号的旧记录标注为步骤 |
| A5 | [许可、取消与恢复](../tests/e2e/secretary_understanding.py)、[授权竞争](../tests/work_queue/staffing/understanding.rs)、[原有动作](../tests/e2e/secretary_cards.py) | 放弃外发后保留原话且调用为零。会话许可可用 `/local` 撤销。处理中断、重启和同号重放不会再次发送。配对端被拒。原有 `/chat`、`/private`、`/ask` 和 `/staff` 保留。`2d81b99` 向 v0.3.0 服务提交相同的 Codex 增员请求，直接打开两人可选的手动组队表单。按 Esc 恢复原话，工作板未变，未创建消息或组队回执。看板回退见 D3。`1aa921e` 的 `--stall` 用 Pi 连接不回复的回环端点，最终整合复跑在 120.2 秒后显示结果未知。两次查询回执都未重发，保留原输入 |
| A6 | [只读语义](../tests/work_queue/staffing/drafts.rs)与[伪造字段](../tests/e2e/secretary_understanding.py)。输入否定、假设、引述报告或会议文字，替身夹带授权和请求号 | 查询没有可提交的核对单，额外管理字段被拒。迟到结果不能覆盖已取消的草案。组队、建单、执行、补员委托和交付分别核权 |

**点名和续改。** `30cdba3`、`60f35f4` 和 `537af39` 复现了无空格的中文名单丢失、只改人名仍沿用推荐人选、编号与显示名碰撞和名单不齐。`7caabbe`、`6470345` 按最新名单逐人核对。测试中点名 10 号和 11 号时不再推荐 2 号和 3 号。将初始推荐改为 Nora 和 Ellis 后，再提供不完整名单会停止核对，重启、刷新、换宿主仍不能提交。撤回后仅加入指定的 4 号和 5 号。另一组中，2 号显示名为 9，3 号显示名为 2。输入 `@9` 找不到成员，输入 `@2` 只改 2 号。`cd84067` 复现了「请加两名成员，用 Codex，账号照旧」被误当作名单的情况，`4805107` 按各段内容核对。`32b1119` 的[双登录 Pi 续改回归](../tests/e2e/secretary_paraphrases.py)在 14 句改写后另测「账号照旧」，没有指定新来源，与普通增员的推荐顺序一致，未增加模型调用。

**授权范围。** `493e66c` 复现了未识别的转发文字和紧跟中文标点的路径被送往模型的问题，`7e67568` 统一检查来源和斜杠上下文。`324f8a0` 在终端仍持有同一工程会话许可时，先后粘贴「请查看：/home/demo/private.txt」和「转发：请过目」。修复前回环模型收到了路径并返回增员提议。修复后两次都保留本机原稿，取消的草案未重开，调用次数未增加。拒绝的请求未占用请求号。明确指定的 Pi 型号 `fixture/bench` 仍可识别。

<a id="b"></a>
## B　M37　从任职开始配置

分层选择器 `bf00643`，强度选择与组队预填 `447e93e`。入口和预期范围见[人员指南](people.zh-CN.md)与[宿主指南](harnesses.md)。

| 编号 | 前提与核对路径 | 观察与边界 |
|---|---|---|
| B1 | 从人员目录选任职，在[配置选择器](../src/bin/mpa/console/models.rs)只改模型或强度，再从秘书核对同一目标 | 已有成员定位到当前登录及修订。H2 从个人页只改一份任职，无需重选宿主，秘书可恢复同一份绑定 |
| B2 | [双登录手选](../tests/e2e/model_selection.py)、[来源校验](../tests/model_sources.rs)。切换宿主，查看同名模型，刷新、取消、移走来源 | 选中的来源与领取记录、收到回环请求的端点一致。来源缺失时停止，别名相同也不能代替原修订。取消不改席位 |
| B3 | [发现回退](../tests/e2e/discovery_fallbacks.py)、[发现隔离](../tests/model_discovery.rs)与[分层选择](../src/bin/mpa/console/models.rs) | 替身区分未安装、旧宿主、不完整列表、仅当前和超时。超时后回收探测进程。Codex 替身返回的候选截断到 256 项时仍保留当前值。`4998847`、`5bbb73c` 在 DSH 和 AGY 增加第 258 项为当前型号、顶层与嵌套字段同时出现、当前值缺席候选列表三种边界。`81c9097` 保留当前值和来源，AGY 优先读取嵌套字段，不把未列出的 high 添加到 low 的可选档位。手填可保留来源。宿主默认和恢复偏好分开核对 |
| B4 | [新增和已有成员](../tests/e2e/effort_selection.py)、[常驻主子模型与服务角色](../tests/e2e/harness_profiles.py) | 单独保存实例后席位未变。常驻换源、重启、秘书和总经理分别核对身份。组队预填行曾把显式模型显示成宿主默认，`66b88b8` 复现，`6ecb7f8` 修正。`a658aeb` 区分显式宿主默认和未指定，`e2b3657` 覆盖手填相同子模型时保留原档位 |
| B5 | [多选与取消](../tests/e2e/model_console.py)、[混合宿主](../tests/e2e/mixed_runtime.py)、[配置事务](../tests/work_queue/environment.rs)与[常驻部分失败](../tests/e2e/resident_batch.py) | 选择 4 人中 3 人，涉及 2 个 Pi 登录和 1 个 Codex 登录。分别只改强度、只换模型、显式切到同一 Pi 登录。每次先取消再确认，未选的负责人一直未变。按需批次遇到过期核对整批不写。常驻成员各自重启，结果分开记录，见下方。混合团队和常驻回归见 `3b84e73`、`319c3b8`、`5cd769e` |

**常驻批次。** 三人在同一工程。让两个 Pi 登录提供同名模型，第一处禁用推理，第二处支持 high。第一人启动时被拒，未发推理请求。此时断开提交端，等到第二人按 high 启动并完成认证的 `whoami`，才按原号取回结果。未选负责人的会话保持原样。同号重试没有拉起新会话，异参和过期核对均被拒绝。只修复第一人并重启服务后，仍能取回原批次和修复批次各自的回执。[中断中的恢复](../tests/work_queue/environment.rs)与[跨宿主切换](../tests/cross_harness_switch.rs)另核对失败时的中断与恢复。

<a id="c"></a>
## C　M38　推理强度与宿主证据

能力发现 `7ced737`，运行快照 `8b75646`，宿主下发 `f3102aa`、`6332db7`，回环验证 `bf3efd0`、`63de5a0`。每种宿主分别运行[双来源工单、旧登录、角色、会议](../tests/e2e/harness_profiles.py)和[子代理重启](../tests/e2e/subagent_effort.py)。独立档位与子代理共 20 组，另跑未指定独立档位的 16 组。前四种路径核对可见工具和认证的 `whoami`，子代理检查不会获得主会话的通道工具。下面只列本次发现的示例，完整目录取决于登录和版本。

| 编号与实际版本 | 模型和发现结果 | 选择 low / high 后的观察 |
|---|---|---|
| C1　Codex CLI 0.179.0 | 部分目录 12 项。`gpt-5.5` 列出 low、medium、high、xhigh | 主会话下发、线程回报和回环请求一致。并发子代理重启前后各保持原档。隔离配置、默认继承和不支持的档位另用[协议测试](../tests/host_effort.rs)核对 |
| C2　DSH 0.2.2-rc.5 | `deepseek-official/deepseek-v4-flash` 列出 off、low、high、max | ACP 先选模型再读可用档位。low 下发并获回报。high 已是当前值时没有重复设置，回报和请求均为 high。替身覆盖变更后选项、非法档位和恢复 |
| C3　Pi 1.10.0 | `fixture/bench` 列出 off、minimal、low、medium、high。无推理能力的目录项另标不支持 | SDK 回报和请求分别为 low、high。独立档位和旧式 `:level` 均在子代理重启后保持。[桥接测试](../tests/e2e/pi_effort.py)覆盖冲突和 SDK 降档拒绝 |
| C4　AGY 1.6.1，Gemini | 33 项，使用 `gemini-3.1-pro-low` 与 `gemini-3.1-pro-high` 的完整原生 ID | low 已是当前值，宿主回报 low，回环预算为 1024。high 发出选择，回环预算为 -1，工单与会议均无对应宿主回报，保留**未核实**。旧独立型号 `independent-low` 经 H4 原样保留 |

- **C5**　[单人改档](../tests/e2e/secretary_effort.py)与 H4 覆盖共享实例、恢复默认与旧客户端。原登录上的新修订单独核对，其他引用者保持原值。旧客户端改名不清除 high，显式清除不改旧修订。
- **C6**　两个临时登录各运行一名成员。第一人已领取 low 时登记 high，当前 Run 仍为 low，下一次领取才切换。第二人并发使用 high。每个宿主的会议有 5 次认证会话，另一次中断后撤销尝试并退出宿主。常驻成员换源后重启，秘书与总经理按各自配置开新会话。选择、下发和报告分别读取 `claim.requested_effort`、`session.sent_effort`、`session.effort`。`7a7d046` 单独保存常驻批次本次启动的观测，重放时不借用下次启动的报告。按需、后续服务、未来子会话和没有证据的旧回执显示未核实。`a9fb465` 在登录选择实测中先检查回执再返回列表。`35c3480` 复核组队和秘书已办回执，只有本次变更过的任职才显示新增的强度报告。
- **C7**　[报价和会议](../tests/e2e/effort_reviews.py)与[委托](../tests/work_queue/staffing/delegated.rs)。实例从 low 修订到 high 后，旧报价无法选中，旧组队核对返回冲突。修改无关实例不妨碍新核对。再修订目录后，原会议预览失效，已绑定席位仍保留第 2 版 high。委托池中的档位修订后，迟到的总经理建议转回手选，未加入候选人。已核实的 ACP 当前值即使无需重复下发也计入对应档位的实测成绩，见 `017bf96`。

DSH、Pi 和 AGY 显式选择档位需要托管会话。Codex 无头模式无法取得线程回报。AGY OAuth 的覆盖范围限于替身。缺少报告、报告冲突和宿主拒绝的处理方式见[会话中的推理强度](harnesses.md#会话中的推理强度)。

<a id="d"></a>
## D　M39　主题、键盘与返回路径

菜单问题 `b28adb1`、`5d9ecfd`，主题 `151d48c`、`5228dda`，四页导航 `70dcf13`。

| 编号 | 前提与路径 | 观察与边界 |
|---|---|---|
| D1 | [固定色计算](../src/theme.rs)、[tmux 样式采集](../tests/e2e/terminal_theme.py)与[Konsole 渲染](../tests/e2e/terminal_emulator.py)。切深色、浅色、高对比和自动，取消、保存再重启 | 固定色正文与背景达到 4.5∶1，高对比达到 7∶1，选区背景差异达到 3∶1。`/` 和 `@` 菜单清屏后均有前景和底色。`5e49946` 分别在未声明真彩的 `xterm-256color` 和 `NO_COLOR=1` 下采集 `capture-pane -e -p`。有限色与禁色环境下，两类菜单移动前后均有行标识、加粗与反显。三款固定主题各取命令和选人菜单一张图，6 张实测均能采集到页面底色和焦点色 |
| D2 | [增员](../tests/e2e/secretary_drafts.py)与[全键盘换模](../tests/e2e/keyboard_review.py)。中英文 `NO_COLOR`，108×29，依据页面提示使用方向键、空格、Enter、Esc、`?` 和 Y | 勾选 #8652 后将光标移到 #8651，核对对象仍为 #8652。保存实例和改席位时各先按普通 Enter 再 Esc，均未提交。重新选择并分别按 Y 后只改 #8652。`9026ecf` 复现四处帮助缺失，`8bc3de6` 修复 |
| D3 | [输入与重连](../tests/e2e/secretary_composer.py)、[旧服务](../tests/e2e/work_overview.py)和 H2。Tab 经过秘书、看板、人员与配置，返回原稿 | 中文、多行粘贴、正文问号和历史保持，切工程不混稿。旧服务缺少看板能力时提示不可用，原输入与 `--legacy` 可用 |
| D4 | [画面回归](../src/bin/mpa/console.rs)设置三个长目标、120 行回复与分段进度。另用 [tmux](../tests/e2e/secretary_composer.py) 检查中断、离线和浏览历史（`82a41fa`） | 进度结束后最新回复末行可见。浏览时收到新消息后，光标与详情仍在原消息。中断后片段未进入历史。离线编辑后重连，补读只出现一次，原稿保留。长证据不随依赖数量重复渲染 |
| D5 | [模型栏](../tests/e2e/model_fields.py)、[会议室](../tests/e2e/meeting_clients.py)与主题脚本。中英文 32×12、80×24、宽屏及 19×6 极小窗口 | 窄屏可取消、粘贴、保存和重启，极小窗口提示最低尺寸。Chromium 320–960 像素另测会议重连、撤权和回执。32×12 中英文下可看到观察时间、选中项和帮助。64 字符工程名可在详情中读全。首次使用时发现的翻页问题见 H5 |

`f3bf2fa` 在 110×29 的 tmux 终端检查组队、模型席位和操作菜单、会议、记忆配置及其编辑弹窗和本机错误提示。另在命令及选人菜单移动焦点。深色、浅色、高对比和自动识别浅底四组，按文字位置读取实际真彩前景、背景及修饰符。有限色和 `NO_COLOR` 两组，核对行标识、加粗、反显及颜色重置。六组连续复跑三次，工作板和记忆配置均未改变。

<a id="e"></a>
## E　M40　全局与工程看板

[只读汇总](../tests/work_queue/overview.rs) `670595c`，[看板演练](../tests/e2e/work_overview.py) `9727c3c`、`81cc109`、`1839c3b`。筛选与计数口径见[看板指南](work-overview.zh-CN.md)。

| 编号 | 前提与路径 | 观察与边界 |
|---|---|---|
| E1 | 查看未组队工程、常驻团队和按需团队，打开待办 | `add8b54` 在同一查询中核对常驻团队 1 人、按需团队 2 人和各自负责人。排队、启动、运行和待用户验收分别计数。摘要没有工单正文、执行证据或邮箱内容 |
| E2 | 从工程进入团队、工单和根目标，展开已验收及取消项 | 样例根目标的已验收数为 1，纳入计算的子单为 2，另有 1 张取消单。点开分别命中原单。等子单与等 Leader 审核未增加用户待办 |
| E3 | 筛选需关注的工单，顺着依赖查上游。另测缺员、会议、暂停、失败和审批 | 只读查询无事件和唤醒。等待原因与下一步处理人可核对。超过 100 条请示时只答复所选问题，过期答复被拒 |
| E4 | 在分页中间插单，换筛选并断开重连，再尝试旧实例游标 | 每页 32 张，原集合无遗漏和重复。换筛选返回 `work_cursor_expired`，重连可保留筛选。`8656425` 将请示翻页绑定到原工程实例，保留第 101 条以后的选择与未发送答复。事件重复与缺口由[页面测试](../src/bin/mpa/console/work/tests.rs)覆盖 |

一次本机采样中，两工程共 67 张工单，首份汇总约 1.2 毫秒，脚本序列化后 1054 字节，守护进程常驻内存前后均为 33084 KiB。[SQL 计数测试](../src/store/work/secretary/overview.rs)另建 70 个常驻工程，取 1 行与 64 行的语句数相等且不超过 8 条。数值只描述该夹具。

<a id="f"></a>
## F　M41　人员、任职与历史

[人员工作页](../tests/e2e/people_workspace.py) `69f3dd5`、`e95f116`，[归属回归](../tests/work_queue/workspace.rs) `94e0273`。入口见[人员目录](people.zh-CN.md)。

| 编号 | 前提与路径 | 观察与边界 |
|---|---|---|
| F1 | 从目录搜索空闲、离任、常驻、按需及服务角色，打开同名成员。再从工程或秘书答复打开 | 按编号和身份区分。目录覆盖无当前工单的人员。已任职人员的增员资格与在线状态分开。`cd3a79b`、`21b0717` 复核常驻负责人交接再换回。目录、增员查询和小组均只有一名现任负责人，保留自定义岗位 |
| F2 | H2、H3 同一人任职两个工程。切换概况、工单、执行记录、任职和配置 | 目录可看全局任职。由工程进入时只看该实例。切换后显示对应的工单、角色和绑定实例。登录来源由 H2 在换模核对页和领取记录中验证 |
| F3 | 转交、改名、离任后再加入、删除后复用编号。切状态、时间范围并在翻页时插入记录 | 当前责任和历史参与分开。按领取时身份核对执行记录，复用编号不继承前任历史。`c026a39`、`f022186` 对无分派历史的旧工单核对最近领取、工程实例与身份。当前负载与工程筛选均排除无法核实的旧归属。更早的可靠证据只证明参与，无法核对的记录保留在原工程。`3be280f`、`2db2de7` 另验同号换人后不得领取、查看或提交前任子单，原成员重新加入仍可继续。缺少可靠证据的旧子单需用户或负责人显式改派。`60500fb`、`97c054c` 覆盖管理员工作板、命令行和终端的工单归属显示。未核实的历史编号不再套用当前席位的姓名。103 项终端与 188 项工单测试通过 |
| F4 | 从有执行记录、仅有历史报告、无活动和执行失败的人员查看证据 | 可核对工单、执行起止、结果、汇报编号与时间。缺少宿主回报时显示未核实。`e4b6822` 将已领取、未打开宿主会话的执行标为启动中，已有会话、已交结果和已结束分别按实际阶段展示。工程中止后，从个人页的工单和执行记录仍能查看只读证据，禁止实时操作（`48becd1`、`cf7ca4c`）。未采集完整工具时间线 |
| F5 | H2 从个人页只改一份任职，核对另一工程和模型请求计数 | 另一工程未变，浏览和配置过程调用为零。工作页不返回私有记忆、个人邮箱或原始工具输出。`5446911`、`3d55a00` 另覆盖编辑中离任再聘和总经理更换。旧任职在预览和提交时均被拒绝。`d237838` 阻止复用上任的宿主观测。`4d105f0`、`0519988` 验证宿主握手期间改任后，即使是同一人，也不会把原工程提示交给新任期。在途 Run 的切换另见 C6 |

**F3　常驻工单回执。** `4153fe4` 和 `db909e4` 在[常驻成员测试](../tests/work_queue/owner_guard.rs)复现两种旧请求。把未结子单明确改派给同号新人后，重放前任的开工请求曾返回成功，工单实际仍为 `READY`。旧成员回执没有身份证据时也会误报成功。`56b4cd4` 把外部成员回执与提交人的原身份及工程实例绑定。两种旧请求均返回 `request_id_conflict`，不会重新执行。新人的开工请求可重试，管理员原回执和工程审计记录不变。与归属显示用例合跑 189 项工单测试，全部通过。

**F3　工作记忆。** `b1010f6`、`cff8272` 和 `aec9468` 在[召回和向量修复](../tests/exec_git_mcp/work_embeddings.rs)及[执行恢复](../tests/exec_git_mcp/snapshot_runs.rs)中新增四项回归。原实现按工程实例和编号取记录，同号新人可能收到前任的工作记忆。`1fa30e5` 在本机核对领取身份、Run、工单和工程实例，核对通过的历史才可补位、重排或交给宿主。同一人改名和复聘可继续使用。修复向量时跳过前任的记录，整页为空仍可翻页。旧确认和工单错配均被拒。未确认原身份的已保存结果可以收尾，但不采集，也不请求向量。上述四项先在旧实现失败，修复后与原有召回、向量和恢复测试共 12 项全部通过。

<a id="g"></a>
## G　M42　小组与跨页追问

[小组事务](../tests/work_queue/groups.rs) `e6aefe1`、`818c004`，[终端维护](../tests/e2e/work_groups.py) `8aca623`，[对象引用](../tests/work_queue/work_links.rs) `579ec6d`、`77dfd5b`。操作见[小组指南](groups.zh-CN.md)。

| 编号 | 前提与路径 | 观察与边界 |
|---|---|---|
| G1 | 建同名组，增减成员、指定联络人、改名和归档，重复确认并发请求 | 组号可消歧。旧版本和已变更的任职被拒。同号重放返回原回执，失败回滚不留回执。联络人未获得项目派单或验收权。任职与小组合并后，Linux CI 和本机 Clippy 检出服务角色函数没有小组查询参数。`ef31707`、`c832f2c` 把查询放回原有工程和人员范围，比较全局目录和工程页的同一份任职，两处均保留两条小组关系和联络人标记。在空构建目录重编，197 项工单回归通过 |
| G2 | H3 与[规模测试](../tests/e2e/group_scale.py)覆盖兼任、调组、未分组、协作和跨组依赖 | 存量工单仍归原主责组，协作单列。归档保留历史。128 个同名组、384 条在任关系、80 张主责工单、40 次主责转移，最后一组协作 80 张单，汇总无重复。16 次列表请求中位约 2.5 毫秒，最大约 2.8 毫秒，响应 30214 字节。`665717c` 在变更核对中列出受影响的协作工单，并核实历史负责人的身份。`c193180`、`961ed82` 覆盖 32 列中英文小组底栏，翻页步长按实际可见行数计算。`ba4411c`、`b1d7c92` 核对小组和个人工作中的执行人，两处均使用当前人员快照验证归属 |
| G3 | [秘书联动](../tests/e2e/work_links.py)和 H3。从 `Ctrl+O` 打开关联对象，从对象按 A 追问，逐层返回 | 小组、个人、工单和依赖可返回原稿。对象追问限本机只读。会议可带范围追问，配置预览和回执都能打开当时的任职并返回。涉及两个同名人员时先定位。`799842f`、`534dfb9` 核对 32×12 筛选后的工单全号和目的地。对象追问页只显示实际可用的打开、刷新和返回操作，不从缺少调度状态的答复推断已停用自动执行 |
| G4 | 用伪造链接、其他工程、旧身份和配对端请求工作内容，再同名重建工程 | 旧任职、重用编号和过期实例不能取得新对象。配对端不能跨界查询本机全局资料。链接按服务返回的对象键复核，文本不能生成管理操作。`58a8f27`、`6621cad` 验证关闭工单仍能按证据打开原责任人，不会因同号换人而显示新人的任职。链接和旧归属专项共 11 项通过。`81e1878`、`578625c`、`8b14f32` 复现并修正 `@1-2` 被当作 `@1`、全角标记按姓名匹配的问题。混合有效和无效编号的提问不返回成员或工单，合法编号可紧接中文问题 |

<a id="joint"></a>
## H　联合场景

### H1　默认输入增员与独立改写

[终端演练](../tests/e2e/workbench_journeys.py) `0513934`、`e5cadce`、`b13e24e`、`5cd769e`。工程已有负责人、一名空闲人员和一个可发现的临时 Codex 登录。初始实例目录为空，没有任命总经理。

1. 在中文默认输入框输入「给这个工程加个用 Codex 的工程成员，模型用 gpt-5.5，effort 选 high。」唯一登录匹配，澄清 0 次。无需输入 Agent、实例或来源编号。
2. 「就按这个办」只打开核对。首次按 Y 单独保存实例，席位不变。再次核对团队并确认后只加入预览中的一人。
3. 要求新建 June，沿用同一模型和档位。服务生成编号。确认创建身份后关闭终端，重新进入显示「未入组」。确认剩余步骤后 June 使用相同配置。负责人和原席位不变，未建单、未自动执行，回环推理调用为 0。
4. [授权分支](../tests/e2e/secretary_understanding.py)另用 Pi 和固定响应。放弃外发没有请求，会话授权后只得到建议，撤销后再次询问。仅本次许可另在 API 层验证。

**独立抽取。** 两轮各七句。[原句与保存结果](../tests/e2e/secretary_paraphrases.py)来自未读仓库的独立代理。第二轮由不同代理分别改写和抽取。抽取者只取得抽取指令与虚构输入。独立抽取使用本次会话的 Codex（GPT-6）。MPA 只向临时 Pi 回环服务请求保存的结果。这 14 个例子可复验处理路径，无法估计普遍识别率。

**本机接续。** 回放脚本先试本机处理，只有未识别的可办理输入才经 Pi 回环返回保存的结构。首轮英文请求中的 “a pair of extra hands” 与 “two teammates” 触发了人数错误，`e9c750a` 复现，`4b1213f` 修正。首轮第 3、7 句由本机处理，其余五句回放独立抽取结果。

**第二轮。** 原实现把保留负责人误作改任，未保留明确点名，也曾把“别从其他组调人”理解成取消整项新建。修复见 `aaead23`、`4c13d1d`、`b2658ee`。

| 序号 | 输入要点 | 实测处理 |
|---|---|---|
| 8 | 小满使用 Pi 的 `fixture/bench`，负责人不变 | 本机保留姓名，仅询问一次同名登录来源，再核对新增席位 |
| 9 | 邀请 Nora 和 Ellis | 独立结果只有人数 2。服务对照原话与合格人选，预览两位指定成员。未按空闲排名改选他人 |
| 10 | 小夏原账号换 `fixture/draft` | 本机打开新实例预览，保留原来源 |
| 11 | Linda 有无卡点 | 回放进度意图，只读 |
| 12 | 查空闲，暂不增员 | 本机只读 |
| 13 | 新建星河，别从其他组调人 | 本机仅预览创建身份 |
| 14 | 转述群聊增员提议，暂不执行 | 本机未生成办理预览 |

两轮共 14 句连续通过。每张预览都取消，复查实例、席位、负责人、工单与执行授权均未变。

**审查补测。** 另用 `9112413`、`fc50d3f` 分别复现两条输入。英文 “Please add two engineers and use Codex.” 原先识别出人数和宿主，却误认为还要找一份名单。中文「请不要动负责人，给我加两个成员」误入只读。修复 `bb81b3b`、`b731b1e` 后，前者预览两位推荐人选并沿用 Codex，后者保留原负责人只增加两名成员。宿主要求写在名单前后都保留明确点名，缺人、同名和真正否定仍会拦截。两组解析和办理回归共 24 项通过。

**会议记录。** `1417423` 复现「以下是会议记录。请不要动负责人，给我加两个成员。」误建草案。修复 `77bd8af` 后，中英文会议记录既不能新建草案，也不会覆盖正在核对的方案。去掉转述前缀后可以核对并提交原话中的两名成员。两组解析和办理回归增至 25 项，全部通过。

### H2　同一任职的三条路径

[三入口](../tests/e2e/workbench_journeys.py) `5cd769e`、`f087c0f` 以 Pi 的两个登录和四份实例开始。A 中该成员用第一个来源，B 中同一人担任负责人、使用另一个来源。

1. 在组队页选择 Pi、来源、`fixture/bench` 和 high，核对后入组。从人员目录选择 A 的任职，预览改用 `fixture/alternative`，核对原登录、两个实例及修订、档位和生效时间。取消后工作板版本和席位未变。随后仅把强度改为 low。
2. 通过秘书草案接口要求保留账号恢复 high，回读结果与原绑定完全相同。秘书对更换 `fixture/alternative` 的预览与个人页对应的 `runtime.preview` 逐项一致，另含姓名和身份。先取消，复核后再确认，恢复原型号。切至 Codex 后从个人页预览恢复 Pi，上次选择包含原登录、型号、实例修订和档位。取消后版本未变。秘书仅收到切回 Pi 的要求，恢复同一绑定。再从个人页确认切回 Codex 和 Pi，两次都与已保存值逐项相同。另预览 low 后取消。
3. 上述过程模型调用为 0。另行允许 A 执行一张试验工单后，领取来源、Pi 的 high 回报和回环请求一致，认证的 `whoami` 成功。另一来源没有请求，B 的工作板未变。不同档位的并发和 AGY 原生 ID 另见 C4、C6。该路径未穷举所有宿主在三个入口的全部排列。

### H3　从异常追到个人，再回到原稿

[双工程演练](../tests/e2e/workspace_journey.py) `f51383f`、`566d2cc`、`d8af566`。A 有两个小组和两名同名 Alex，一人同时任职 B。Pi 先在 A 提交试验结果，核对领取身份、执行证据和认证工具调用。

- 从看板异常进入主责组，找到具体 Alex，打开执行记录和已验收工单，核对证据，再查看未分组与跨组依赖。下游提示等待依赖，上游提示用户审批，待决定只计一次。
- 从目录选同一身份，切换到 B，只看到另一份任职的工作。回到秘书问阻塞，同名时要求选人。打开关联对象再从对象追问，逐层返回两份原稿。
- 调组后，存量主责和协作关系均保留。离任再任的旧引用、同名工程重建后的旧链接以及配对设备越界访问均被拒绝。分支上共完成五次演练。一次样本中提交使用 2 次回环 POST 和 1 次认证 `whoami`，其后浏览与追问新增请求为 0。
- 在深色和浅色下分别以 32×12、118×34 跑通异常、主责组、个人、受阻工单与上游决策，回原稿后再切另一工程的任职。四组都从终端读取主题保存值和带样式的画面，原稿仍可编辑。

### H4　旧服务、迁移、重启与隔离恢复

[v0.3.0 专项](../tests/e2e/workbench_040_upgrade.py) `89fe54b`、`bed52e9`，另保留 [v0.2.2 回归](../tests/e2e/workbench_upgrade.py)。

- Linux 托管升级的自动备份曾通过摘要核验，却在旧版隔离还原时报 `restore_count_changed`。`8f83640` 复现后，`dd8d31b` 将旧表实有计数与[迁移预期](recovery.zh-CN.md#核对升级前的计数)分开保存。用 0.3.0 和 0.2.2 分别安装、写入一条记忆并升级。两版自动备份各用原版和新版核验并还原，原版写入版本分别为 35 和 29，新版均为 38。四份隔离副本的记忆归属和内容相符。另用仍在停写的独立工程核对两版及两种清单布局，原机停用后每次只激活一个副本。自动升级解除停写的备份没有这项权限。
- `e974f73` 从正常停服且没有维护记录的 v0.3.0 工程开始，用旧版离线核验备份和摘要，跳过停写和解除命令。迁移后原有计数一致，新增的 7 项计数均为 0。原版能把备份恢复到写入版本 35 的隔离副本。
- 用 v0.3.0 建立没有独立档位的配置、两个同名 Pi 来源、AGY 变体和独立型号。留下一次待生效切换、未结束的会议、待验收报告和接入、建人、组队三步回执。新客户端向旧服务写显式档位被拒，原配置不变。
- 写入版本 35 的副本持有写锁时，升级未能开始。解除写锁后迁移两次均得到 38。[事务回滚测试](../tests/storage_preflight.rs)另在写入版本更新至 36、37、38 时分别注入中断，核对新增结构与版本一起回滚，再次升级成功。旧程序拒绝迁移和启动。旧客户端改名保留 high 与来源，未经重新核对的换源被拒。重启保留两份来源、原生 ID、旧回执和 Run 历史。接入草稿只续办最后一步，回执可重放。
- `77e7def`、`759c3a9` 在 v0.3.0 由负责人创建一张暂停且从未领取的子单。升级后解除暂停，只剩 `invalid_owner`。看板没有人员链接，`mpa status` 保留名册姓名，但子单仅标出未核实的历史编号。明确改派给同号成员后，子单回到 `READY`，身份和姓名均匹配。重启后仍然一致，始终没有领取记录。对应的旧版隔离副本没有分派证据，新版副本保存了明确改派的身份。
- 分别用对应程序核验并隔离还原 35 和 38 的备份，两份副本均禁止普通启动。另用空白状态比较默认模型和报告，没有自动调度或额外显式档位。[小组恢复](../tests/e2e/work_groups.py)另行比对四张表，内容逐项一致。
- v0.2.2 的写入版本从 29 升至 38，私有记忆从 2 升至 3。恢复 5 个数据库时在第 1 个后中断，同一会话续办成功。交接后旧凭据失效，两个旧来源需重绑，原执行授权和委托未转移。Linux 安装升级保留身份，重复安装保持进程号。
- [首次接入](../tests/e2e/first_project.py)另测全新团队和复用 v0.2.2 三个席位。两次均由 Pi 完成 5 次执行，验收第 2 版。原来的未领取根目标仍由现任负责人负责。首次比对遇到管理端新增字段，`278700a` 要求 `owner_verified=true`，且工单其余字段、原席位、负责人和调度开关全部不变，复跑通过。
- 额外用 v0.2.0 的发行包核对写入版本 25 的旧工程、两席配置、待生效切换和换机后重绑。两种服务模式各测旧端连新服务、新端连旧服务和新端连新服务。另跑三种会议决策路径、离线备份的 18 步恢复与 9 次换机演练，均通过。
- 回退时先[停写和预检](storage-preflight.zh-CN.md)，使用对应旧版的兼容备份在新目录[隔离恢复](recovery.zh-CN.md#还原隔离副本)。该副本用于核对，不能直接启动运营。需要另行处理备份之后的进度，不能让旧程序覆盖新库。

### H5　无操作脚本的首次使用

独立代理在全新上下文中操作实际 tmux，未读代码和测试脚本。首轮约 11 分钟。从中文 94×26 缩至 32×12，切换英文、高对比、断线重连并重启。约 3 分 25 秒找到 `/staff`。完成新增 Lily、改用 nova、查看 Linda 工单和取消一次修改。后台复核 Linda 仍用 `fixture/bench`，Lily 使用 `fixture/nova`，保留 1 张工单，推理调用为 0。

记录两次误操作。输入态按提示用 R 重连时把字母写入了正文。连续发送 Esc 和 Tab 未关闭帮助，单独按 Enter 可继续。另发现窄屏翻页漏行和组队草稿的模型标注错误。重连提示及翻页修复见 `aa1b0b3`，模型标注修复见 `6ecb7f8`。第二轮由另一个未读脚本的代理独立试用。

第二轮从中文 94×26 开始，两次 Tab 后约 10 秒读到 Linda 的工单，约 106 秒完成增员。打开帮助两次，误把 `/staff` 输入团队搜索框一次，另有一次过快按 Enter 后需重按。新成员 Lily 采用 Codex 默认配置，手填型号后只检查核对页并取消。未继续切换账号或试用其他型号。重启后仍为原配置，保留 1 张工单，推理调用为 0。英文 32×12 下约 17 秒到达工单。高对比预览后 Esc 恢复。断线约 2.7 秒显示 Ctrl+R，约 12 秒手动重连后未发送的原稿仍在。整个终端重启后按约定清除未发送文字。

两轮试用暴露的其他问题已分别复现。团队已有成员时增加 `+` 拟办和 `M` 手选入口。区分提交成功和外部版本变化，避免把自己的写入误报为过期（`14edb83`、`75f554e`）。[团队反馈](../tests/e2e/team_staffing_feedback.py)连续运行五次，另用旧服务复核。窄屏下翻页提示、观察时间和姓名旁的编号改由 `4142e54` 覆盖。两轮都未观测到未经确认的写入。

<a id="rerun"></a>
## 复跑

在仓库根目录用同一个 Bash 会话运行。准备 Git、Rust、Python、pexpect、tmux、Node.js、四个宿主和 Pi 本地 SDK。需要本机 Unix 套接字及回环网络。网页用例还需 [Playwright 和 Chromium](meetings.zh-CN.md#本机复测)。脚本会临时更换 HOME。运行前请用 `PLAYWRIGHT_BROWSERS_PATH` 导出已安装浏览器的缓存绝对路径。如果 Playwright 安装在其他目录，再用 `NODE_PATH` 指向对应的 `node_modules`。把旧版源码和备份放在工作树以外、有足够编译空间的短路径下。下例在 `/tmp` 下建临时目录。若该分区空间有限，请替换为其他短路径。脚本创建一次性登录和工程，无需提供个人账号或真实工作区。

### 构建与旧版夹具

```bash
set -euo pipefail
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
cargo build --locked --release --bins
MPA_E2E_BIN_DIR="$(cd "${CARGO_TARGET_DIR:-$PWD/target}/release" && pwd)"
export MPA_E2E_BIN_DIR
lab=$(mktemp -d /tmp/mpa.XXXXXXXX)
export TMPDIR="$lab" MPA_E2E_TMPDIR="$lab"
for version in v0.2.2 v0.3.0; do
  mkdir "$lab/$version"
  git archive "$version" | tar -x -C "$lab/$version"
  cargo build --locked --release --bins --manifest-path "$lab/$version/Cargo.toml" \
    --target-dir "$lab/$version/target"
  mkdir -p "$lab/$version/target/release/plugins"
  cp -R "$lab/$version/plugins/pi" "$lab/$version/target/release/plugins/"
done
old="$lab/v0.3.0/target/release"
older="$lab/v0.2.2/target/release"
```

### 新增场景与旧版兼容

```bash
for case_name in secretary_drafts secretary_understanding secretary_paraphrases secretary_recheck \
    secretary_effort effort_reviews effort_selection pi_effort terminal_theme \
    people_workspace work_groups group_scale work_links workbench_journeys workspace_journey \
    mixed_runtime resident_batch team_staffing_feedback keyboard_review; do
  python3 -B "tests/e2e/$case_name.py"
done
python3 -B tests/e2e/secretary_understanding.py --stall
python3 -B tests/e2e/work_overview.py --legacy-bin-dir "$old"
python3 -B tests/e2e/workbench_040_upgrade.py --legacy-bin-dir "$old"
python3 -B tests/e2e/workbench_upgrade.py --legacy-bin-dir "$older"
python3 -B tests/e2e/first_project.py --legacy-bin-dir "$older"
```

Linux 可另装 Xvfb、xauth、D-Bus、Konsole 与支持 XCB 的 Pillow，再运行 `python3 -B tests/e2e/terminal_emulator.py "$lab/render"`。只采集新建的虚拟显示器。

### 宿主矩阵

保留前文导出的 `MPA_E2E_TMPDIR`。在一份较深的检出目录中，临时状态库的 `admin.sock` 绝对路径长达 108 字节，Linux 报 `path must be shorter than SUN_LEN`。同一二进制在短路径下可正常监听。

`real_subagent_effort` 需要显式选择已安装宿主，普通 Rust 测试会跳过它。每次调用使用两个隔离环境。Pi 另测旧模型规格。

```bash
for host in codex dsh pi agy; do
  python3 -B tests/e2e/harness_profiles.py "$host" --effort
  python3 -B tests/e2e/harness_profiles.py "$host" --effort --legacy
  python3 -B tests/e2e/harness_profiles.py "$host" --effort --roles
  python3 -B tests/e2e/harness_profiles.py "$host" --effort --meeting
  MPA_TEST_HOST="$host" cargo test --locked --release --test host_effort \
    real_subagent_effort -- --ignored --nocapture
done
```

复跑未指定强度的路径时，去掉上述四行 `harness_profiles.py` 里的 `--effort` 并同样遍历四种宿主。另跑 `python3 -B tests/e2e/agy_loopback.py`，检查 AGY 的 Gemini 回环。

### 既有路径

下列终端与跨工程回归覆盖原有入口。首轮 `secretary_cards`、`staffing_recommendations` 和 `first_project` 未通过，更新进度折叠、团队草案与建议确认的断言后复跑成功。复用旧版团队时新增的核验字段与复跑结果见 H4。

`goal_grants` 有一次只读到核对页上半部分。在随后一轮 120 次授权前采样中，两次抓到标题已出现、「Leave queued」仍在绘制的画面，分别在 3 和 4 毫秒后读全。`e447f0d` 改为只在同一帧内读全标题、选中目标、调用上限、会议许可、发布草稿和保留排队的另一目标后才继续。完整授权与撤销路径另连续执行 10 次，全部通过。

```bash
for case_name in secretary_composer secretary_cards project_staffing staffing_recommendations \
    staffing_requests intake_drafts first_project cross_project goal_grants delegated_staffing \
    model_console model_fields model_selection discovery_fallbacks meeting_clients; do
  python3 -B "tests/e2e/$case_name.py"
done
```

### 更早的模型配置、备份与换机

另取 [v0.2.0 的同平台发行包](https://github.com/HaroldZ32/My-Power-Agent/releases/tag/v0.2.0)和配套校验文件，核验 SHA-256 后完整解压到 `$lab/v0.2.0`。本轮实测三个旧版本均使用对应版本的 Linux x86_64 发行包。用于 `--legacy-bin-dir` 的路径是包含五个程序和插件的目录。

```bash
python3 -B tests/e2e/model_compat.py --legacy-bin-dir "$lab/v0.2.0" --bin-dir "$MPA_E2E_BIN_DIR"
python3 -B tests/e2e/model_profiles.py --legacy-bin-dir "$lab/v0.2.0" --bin-dir "$MPA_E2E_BIN_DIR"
python3 -B tests/e2e/model_handover.py --legacy-bin-dir "$lab/v0.2.0"
python3 -B tests/e2e/model_meeting.py
python3 -B tests/e2e/offline_backup.py --bin-dir "$MPA_E2E_BIN_DIR"
python3 -B tests/e2e/handover.py --trials 9 --bin-dir "$MPA_E2E_BIN_DIR"
```
