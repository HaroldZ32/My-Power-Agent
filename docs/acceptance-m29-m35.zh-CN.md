# M29–M35 联合验收

以 v0.2.2 合回 `develop` 的 `6bb16e4` 为起点，按 [ROADMAP](roadmap-m29-m35.zh-CN.md) 和 [PLAN](plan-m29-m35.zh-CN.md) 核对。各节列出功能提交和对应的评审记录。联合用例的提交和复跑方法见 [H1–H3](#joint) 与[复跑](#rerun)。

在联合提交 `e96cd3a` 上，格式检查、发布模式 Clippy、698 项 Rust 测试和 5 个程序的构建全部通过。加上 `edccaca` 的旧项目复跑，端到端共实跑 39 组，含 17 组客户端与联合场景、16 组真实宿主组合、6 组旧版兼容与备份回归。另见[复跑说明](#rerun)中的离线测试与更早版本升级。

## 环境与证据范围

- 本机使用 Ubuntu 26.04.1 LTS，Linux 7.0.0-48-generic x86_64，Rust/Cargo 1.99.0，Git 2.53.0。终端使用 tmux 3.6、Python 3.14.4 和 pexpect 4.9.0。浏览器使用 Node.js 24.21.0、Playwright 1.66.1 和 Chromium 161.0.8219.4。
- 每个场景单独分配 HOME、临时目录、状态库、工作目录、记忆库和凭据。试验身份会在临时环境销毁时一并清除。本文仅列测试文本、计数、公开版本和状态值。
- **测试替身**覆盖固定输入、协议报文、模型列表、失败、超时、竞争及恢复。三种内部 LLM 协议均连接本机 HTTP 服务。模型输出、价格、成本上限与额度均为试验数据。
- **真实 CLI 与回环服务**运行已安装的宿主，逐次核对工具发现、身份、模型、来源与接收方。H1 的代码写入和测试命令在临时快照执行。终端、浏览器、SQLite 迁移、隔离恢复和版本切换运行实际程序。
- **线上服务未测**。未使用生产登录、付费推理或对外发布测试项目。未验证真实费率、OAuth 账号可见的完整目录或本地机器以外的模型质量。四个宿主的实际运行环境为 Linux。macOS 由仓库 CI 覆盖基础检查。

<a id="a"></a>
## A　内部 LLM

[M29 协议与六类业务操作](../src/memory/llm/protocol.rs) 在 [#87](https://github.com/HaroldZ32/My-Power-Agent/pull/87) `0e091b4`，[预算和中断恢复](../src/memory/service/batches.rs) 在 [#90](https://github.com/HaroldZ32/My-Power-Agent/pull/90) `d00a60c`。配置与调用见[记忆 API](memory-api.md)。

| 编号 | 核对项与入口 | 观察 |
|---|---|---|
| A1 | [旧配置、默认策略](../src/memory/config.rs)与[协议重启测试](../tests/memory/protocols.rs) | 缺协议的旧配置继续走 Chat，保留启用值、输出上限和扩展参数。新配置重启后，Chat、Responses、Messages 分别使用对应端点、输出字段及鉴权。读取配置时密钥与扩展内容不外显 |
| A2 | [列表与探测](../tests/memory/model_probes.rs)、`discovery_stays_on_protocol_and_does_not_accept_redirects_or_reserved_fields` | 完整操作地址与基础地址均保留网关前缀。错配后缀、越权扩展和含密钥的请求参数被拒绝。换地址不继承旧密钥，重定向未触发第二次调用 |
| A3 | `native_protocols_bind_wire_auth_path_and_final_text_after_restart` 和 `incomplete_or_untrusted_responses_never_become_text` | 每协议收到 6 次业务请求。逐项断言 L1→L2、L2→L3、去重、反馈修正、技能提炼、任务摘要，共 18 项。验证多段文本、仅推理、拒答、截断和无效业务结果，不发布残缺摘要 |
| A4 | [窗口与输出测试](../src/memory/config/tokens.rs)及[预算用例](../tests/memory/budgets.rs) | 共享窗口 32768、输入估计 30000、余量 512 时，显式 4096 被拒，自动预算为 2048，边界值 2256 可用。独立输入窗口同例可输出 8192。仅有名称的 `unknown-64k` 仍为未知 |
| A5 | [批次规划](../src/memory/llm/batch.rs)、`restart_after_truncation_preserves_coverage_and_requires_explicit_retry` | 110 条事件在第 2 批截断，已完成、失败和未发批次可查。重启未自动重发，明确重试后按顺序覆盖 1–110，同号回执只晋升一次。超大单条、批数限制和总预算不足均在发送前拦截。进程中断的在途调用记为 `unknown`，新增事件也不会绕过 |
| A6 | `catalog_limits_and_quick_sample_do_not_certify_a_larger_draft`、[探测与离线检索](../tests/memory/model_probes.rs) | 固定样例 `Ping` 以 64 输出预算成功。相同草稿要求 4096 而上限为 256，实际预算验证报 `output_limit`，服务共收到 1 次请求。禁用、超时、限流和无响应均有单独结果，关闭推理时本地关键词检索可用 |

实际长度估计采用序列化输入的 UTF-8 字节数并预留余量。只有服务明确给出的额度和实际用量才列作已知数据。批次账本与原始记忆分开保存。私有记忆库最低写入版本为 3，共享知识库仍为 2。

<a id="b"></a>
## B　选模、发现与运行

[内部模型栏](../src/tui/probes.rs) 见 [#93](https://github.com/HaroldZ32/My-Power-Agent/pull/93) `d25b0dc`，[发现](../src/orchestrator/discovery.rs) 见 [#89](https://github.com/HaroldZ32/My-Power-Agent/pull/89) `be75b6e`，[席位预览](../src/bin/mpa/console/models/selection.rs) 见 [#96](https://github.com/HaroldZ32/My-Power-Agent/pull/96) `e01b0f5`。

| 编号 | 核对项与入口 | 观察 |
|---|---|---|
| B1 | [内部三栏](../tests/e2e/model_fields.py)、[配置探测](../tests/memory/model_probes.rs) | 中英文 32×12 终端分别从三个空模型栏按 Enter。关闭自动发现后手动刷新，取消、粘贴搜索、回车选中、保存、重启均保留预期值。三栏仍关闭，服务只收到 3 个列表请求。单项草稿试调另行验证 |
| B2 | [选择器](../src/tui/model_picker.rs)、[请求失效与诊断](../src/tui/probes.rs)、[服务端列表](../tests/memory/model_probes.rs) | 空列表、单项、重复、分页、截断、未知类型及无权访问分别核对。刷新时保留仍可用的原生选择值。取消和重载使旧响应失效，首项高亮不会修改配置 |
| B3 | [来源隔离](../tests/model_discovery.rs)、[终端选择](../tests/e2e/model_selection.py) | 同一作用域并发查询只启动 1 次探测。供应商同名模型及同模型不同登录保留供应商和修订。显式选择前无席位写入。缺失或变更的私有来源不会复用缓存或默认登录 |
| B4 | [运行握手](../tests/exec_git_mcp/environment.rs)、[Pi](../tests/pi_host.rs)、[来源修订](../tests/model_sources.rs) | 明确型号冲突时业务正文发送数为 0，缺少报告时显示未知。相同别名不能替代丢失修订。AGY OAuth 不可用于快照，Gemini 来源可用 |
| B5 | [批量配置](../tests/work_queue/environment.rs)、[常驻切换](../tests/cross_harness_switch.rs)、[终端](../tests/e2e/model_console.py) | 按需席位延至旧 Run 收尾后生效。过期和跨项目变更被拒。主子模型与服务角色单独预览，常驻逐人回报。H3 验证一次性恢复待生效批次 |
| B6 | [四宿主矩阵](../tests/e2e/harness_profiles.py)和[失败替身](../tests/e2e/discovery_fallbacks.py) `7b427ae` | 实际宿主结果见下表。单独模拟未安装、旧版不支持枚举、仅当前值、探测超时及超长目录。超时进程退出，刷新后目录截断到 256 项，配置不变 |

### 四宿主记录

每个宿主分别运行按需双来源、原登录、常驻及服务角色、只读参会四组。原登录也使用临时配置。发现阶段无推理和真实席位令牌，执行阶段通过 MCP 工具发现与 `whoami` 核对一次性身份。下表候选数仅指该版本在本次试验环境中返回的可见项。

| 宿主版本 | 发现范围 | 实际会话报告 | MCP |
|---|---|---|---|
| Codex CLI 0.179.0 | `partial`，13 个目录候选 | `gpt-5.4` | 2025-06-18 |
| DSH 0.2.2-rc.5 | `complete`，1 个 | `deepseek-official/deepseek-v4-flash` | 2025-11-25 |
| Pi 1.10.0 | `complete`，1 个 | `fixture/bench` | 2025-11-25 |
| AGY 1.6.1 | `complete`，33 个，Gemini 测试来源 | `gemini-3.1-pro-low` | 2025-11-25 |

另跑 [AGY 独立演练](../tests/e2e/agy_loopback.py)，核对接入与选人、受限工具、文件收集、审核、秘书身份和中断后重放。

首轮 Codex 试验选择了宿主通用目录里的 `gpt-6.3-astra`，试验网关没有收到业务请求。复跑使用该来源明确配置的 `gpt-5.4`，核对了实际请求。通用候选只能说明宿主列出了该名称，服务可用性仍需单独验证。


<a id="c"></a>
## C　姓名与负载

[显示名](../src/store/people.rs) 见 [#88](https://github.com/HaroldZ32/My-Power-Agent/pull/88) `8453348`，[可用性](../src/store/work/availability.rs) 见 [#92](https://github.com/HaroldZ32/My-Power-Agent/pull/92) `364bed81`。

| 编号 | 核对项与入口 | 观察 |
|---|---|---|
| C1 | [迁移预检](../tests/storage_preflight.rs)和 H3 | 既有自定义名 `Custom Lead` 保留。由项目、职位和实例推导的内部标签获得独立显示名。重试与换机后姓名、编号和旧记录一致。秘书身份独立，任期变动不更换人员身份 |
| C2 | `allocation_is_finite_and_prefers_unused_given_names`、[人员解析和改名](../tests/control_plane.rs)、[手选团队](../tests/e2e/project_staffing.py) | 小词表耗尽后仍能返回并以编号区分。多个 Ethan 只筛选，不自动选人。改名绑定身份代次及修订，原号重试返回同一结果，编号重用后旧请求失效 |
| C3 | [负载测试](../tests/work_queue/availability.rs)及[会议测试](../tests/work_queue/meetings.rs) | 常驻与按需兼任、排队、审批、暂停、会议、服务职位和在途 Run 分别计数。服务模型的可用性与工程任职资格分开。刷新从库中恢复席位与最新工单状态，无模型调用 |
| C4 | `availability_join_rechecks_other_projects_before_changing_the_board` 和 H2 | 其他项目领取工作后，旧的选人核对失效。预览后改名或移走私有来源均未加入席位。受限设备无法列出全局人员，A 的请求没有带出 B 的原文和证据 |

<a id="d"></a>
## D　秘书主对话

[输入与导航](../src/bin/mpa/console/composer.rs) 见 [#91](https://github.com/HaroldZ32/My-Power-Agent/pull/91) `1795def`，[行动卡](../src/store/work/secretary/cards.rs) 见 [#94](https://github.com/HaroldZ32/My-Power-Agent/pull/94) `81b7175`。操作指南见[秘书](secretary.zh-CN.md)。

| 编号 | 核对项与入口 | 观察 |
|---|---|---|
| D1 | [真实终端](../tests/e2e/secretary_composer.py)、[导航单测](../src/bin/mpa/console/conversation/tests.rs)和 H1 | 启动后直接输入，中英文、32×12 窄屏、多行粘贴、`Ctrl+N`、历史、命令、提及及旧界面通过。无项目进入接入流程。多项目需要明确实例，切换后历史互相隔离 |
| D2 | [行动预览](../tests/work_queue/cards.rs)、[对话实测](../tests/e2e/secretary_cards.py) | 询问负载和取消预览都没有项目消息或新工单。模糊对象、成员报告、引用和伪造确认不能建单。私聊、本机查询、项目共享、显式发给模型的内容分别处理 |
| D3 | `live_progress_distinguishes_queued_startup_finishing_and_user_review`、[单目标终端](../tests/e2e/goal_grants.py) | 并发新增任务使旧核对失效，重新核对可见就绪数 0→1。关闭执行器、排队、启动中、执行中、收尾和待验收分开显示。选择整队开工时列出 2 张就绪任务和费用影响，取消后总开关仍关闭 |
| D4 | [断线与流式回复](../tests/e2e/secretary_composer.py)、[设备重连](../tests/control_plane/conversation.rs)和 H2 | Pi 完成带身份的工具调用和增量输出，中断后未重发。守护进程重启期间能继续输入，游标补读没有重复原话。失去回执时仅重查已提交请求 |
| D5 | [模型选择](../tests/e2e/model_selection.py)、[交付权限](../tests/delivery.rs)和 H1 | 批量换模进入专用界面，模型选择、项目版本验收、退回、会议决定和交付分别核对。H1 在提交证据后仍需用户意见与独立确认才晋升第 2 版。没有推送和对外 PR 操作 |

<a id="e"></a>
## E　接入、组队与缺员恢复

[接入草稿](../src/store/work/secretary/drafts.rs) 见 [#95](https://github.com/HaroldZ32/My-Power-Agent/pull/95) `4d02685`，[项目组队](../src/store/work/secretary/staffing.rs) 见 [#98](https://github.com/HaroldZ32/My-Power-Agent/pull/98) `dfab69f`，[缺员处理](../src/store/work/shortages.rs) 见 [#100](https://github.com/HaroldZ32/My-Power-Agent/pull/100) `0d6d4e4`。独立的[快照根目录修复](https://github.com/HaroldZ32/My-Power-Agent/pull/86) `2b81482` 防止临时目录向上借用父仓库。

| 编号 | 核对项与入口 | 观察 |
|---|---|---|
| E1 | [导入接口](../tests/control_plane/intake_drafts.rs)、[终端草稿](../tests/e2e/intake_drafts.py) | 新建目录、普通目录、Git 已提交快照、未提交差异和排除项均在接入前核对。预览没有修改索引或创建项目。越出批准范围的写入、链接和私有目录被拒绝 |
| E2 | `intake_recovers_created_directory_before_digest_and_rejects_replacement`、`intake_recreated_name_never_resumes_the_deleted_instance` 和 H1 | 同名抢建、源目录替换、实例变化、策略或草稿修订变化会停止旧请求。重启后能读回原回执，取消保留已创建资源。过期组队页面按 F5 打开原草稿并保留输入 |
| E3 | [组队事务](../tests/work_queue/staffing.rs)、[建人和重试](../tests/e2e/project_staffing.py) | 无模板可手选。只有 Leader 不能排队工程任务。身份写入后、凭据发布前中断，原号重试发布同一份私有文件，权限 0600。名单一次生效，保留原团队和全局模板 |
| E4 | [总经理建议](../src/store/work/secretary/staffing/advice.rs)、`a_late_or_untrusted_manager_reply_only_returns_to_manual_selection` | 未任命、只配置模型或未覆盖新项目时不能发起咨询。单独核准扩展范围后只收到建议与备选，用户再次确认才写席位。撤职或超过任期后旧建议失效，仍可在本机选人 |
| E5 | `leader_alone_cannot_queue_engineering_and_new_work_never_turns_on_scheduling`、[执行卡](../tests/e2e/secretary_cards.py)和 H1 | 只接入时没有目标。仅登记为 `DRAFT`，排队为 `READY`，项目自动执行关闭时都未发起宿主调用。已有自动执行会显示可能立即开工的提示 |
| E6 | [申请实测](../tests/e2e/staffing_requests.py)、[补员并发测试](../tests/work_queue/staffing/requests.rs) | 缺两人、先补一人时余量为 1。有在途任务先等待收尾，结束后重验，不自动确认。部分补入后退出会重新计缺额，失效预览或回执写入故障均未留下半份团队 |
| E7 | `filling_the_gap_keeps_meeting_hold_approval_and_child_dependencies` 和 H2 | 补齐后只解除本次缺员等待。暂停、会议、审批和依赖保持原样。拒绝后只通知一次。挂接和拒绝申请均未改变在途快照子单已经领取的版本 |

<a id="f"></a>
## F　会议室与返回回执

[终端会议室](../src/bin/mpa/console/conversation/meetings/room.rs)和[网页](../src/desk.html)见 [#97](https://github.com/HaroldZ32/My-Power-Agent/pull/97) `b5a4ccd`，[返回回执](../src/store/work/meetings/receipt.rs) 见 [#99](https://github.com/HaroldZ32/My-Power-Agent/pull/99) `23ba872`。

| 编号 | 核对项与入口 | 观察 |
|---|---|---|
| F1 | [终端与浏览器](../tests/e2e/meeting_clients.py)、[浏览器断言](../tests/e2e/meeting_browser.cjs) | 从命令、历史邀请和工单进入同一问题。窄屏可见阶段、报到与决定入口。按参与者或纪要查找，原文与摘要分开。网页首次载入即可从工单进入。返回后恢复对话草稿和位置 |
| F2 | [并发与设备权限](../tests/control_plane/conversation.rs)、H2 | 发言不触发决定。两台有权设备同时选择同一项只产生一条决定，随后相反选择返回冲突。过期问题、无决定权或撤权设备不能提交 |
| F3 | [会议执行](../tests/work_queue/meetings.rs)及[跨端场景](../tests/e2e/model_meeting.py) | 名单冻结，未完成报到时不进入意见阶段。核对缺席、暂停、调用上限、补充材料、总经理失效与关联重开。只重试指定尝试，预算用尽后等待用户处理。取消后保留未决问题 |
| F4 | [归档中断](../tests/work_queue/meeting_crash.rs)、`return_receipt_reloads_archive_and_separates_release_eligibility_and_real_progress` | 在决定、纪要和事件写入边界中断，复跑只归档一次。回执能定位决定人、来源、条件和剩余阻塞。解除会议等待、可领取与已开始分别显示，独立任务可推进。工程上下文和默认记忆未出现试验中的私有发言标记 |


<a id="g"></a>
## G　单目标授权、推荐和补员委托

[执行授权](../src/store/work/grants.rs) 见 [#101](https://github.com/HaroldZ32/My-Power-Agent/pull/101) `e3c7d69`，[人员与模型建议](../src/store/work/secretary/staffing/recommend.rs) 见 [#103](https://github.com/HaroldZ32/My-Power-Agent/pull/103) `01409cd`，[总经理补员委托](../src/store/work/secretary/staffing/delegate.rs) 见 [#104](https://github.com/HaroldZ32/My-Power-Agent/pull/104) `912c671`。两个开关默认关闭，授予其中一项不会自动授予另一项。

| 编号 | 核对项与入口 | 观察 |
|---|---|---|
| G1 | [授权矩阵](../tests/work_queue/grants.rs)、[真实终端](../tests/e2e/goal_grants.py) | 两张共用成员的目标中仅指定草稿发布并开工。先入队的其他目标保持 `READY`。原本已开启全队调度的项目需要先单独确认暂停。设备与 MCP 的旧权限不能授予单目标执行 |
| G2 | [快照与交付](../tests/delivery.rs)、`goal_grants_apply_to_only_opted_in_meetings_and_share_the_call_limit` | 指定目标完成合成与验证，合成记录归属且不扣模型次数。预先排队的导出仍在队列，外部目标不存在。授权外的依赖和会议未被启动，获准参会仍受会议预算约束 |
| G3 | `charges_and_claims_commit_together_and_restart_never_restores_a_budget`、`enabling_the_queue_waits_for_an_inflight_run_even_before_expiry_is_reconciled` 和 H2 | 5 次授权领取 1 次后剩 4 次，撤销后原 Run 可收尾，重启未补额。超时、修订、提交和退回不延续旧授权。刚过期但还有在途 Run，或撤销后仍有合成在构建时，整队调度不能提前开启 |
| G4 | [比较用例](../tests/work_queue/staffing/recommendations.rs)和[真实选择](../tests/e2e/staffing_recommendations.py) | 两个私有来源均报告 `fixture/bench`。设定上限后，无报价与超额候选不能入选。符合价格条件的修订可预填，仍需人工核对。人员变化会重排，同名或缺失来源不会触发替代调用。比较阶段推理数为 0。改名后保留成绩，删除并复用同一编号后个人成绩为 0，原模型的成功提交仍为 1 |
| G5 | [委托事务](../tests/work_queue/staffing/delegated.rs)和[实测](../tests/e2e/delegated_staffing.py) | 仅有效委托之后的合格申请可进入总经理流程。越权职位、超额、跨项目撤人、过期、人工先行处理和撤销任期均未自动变更名单。在途撤销后保留已扣调用和审计，不重发。切换负责人再换回，不恢复委托。待派请求调用次数为 0，已领取的请求保留 1 次调用，迟到的结果没有加入人员。暂停期间仍可撤销。H3 验证换机时旧授权和委托同时失效 |

<a id="joint"></a>
## H　联合场景

### H1　从空白状态到用户验收

[首次使用脚本](../tests/e2e/first_project.py) `00ab71e` 从空白目录启动，用试验提供方和临时 Pi 登录代替个人账号。预期是不任命总经理、不输入模型 ID、Agent 编号或 JSON，也能组队并验收登录目标。

1. 在内部模型设置选 Responses 和目录中的候选。保持禁用，列表端点仅接到一次查询。
2. 原样输入「帮我把 ~/projects/my-app 加进来。」核对快照，将写入范围限定为 `login.py`，接入后打开项目。
3. 原样输入「看看谁有空，给我安排一个负责人和两名工程成员。」分别只填姓名，空白编号由程序生成。逐次确认身份，再选择 Leader 和两名成员，保存到同一草稿。
4. 原样输入「先把登录功能做好，有问题再来问我。」用户补充仅做登录、连续失败 5 次后锁定 10 分钟和测试条件。排队后只有 1 个目标，仍为 `READY`，自动执行关闭，Pi 调用为 0。
5. 从回执单独授权。5 个 Run 依次完成拆单、实现、代码审核、验证、最终审核。实现成员写入临时快照，另一成员执行 `python3 -B verify_login.py`，核对跨设备、并发、第五次失败和 600 秒解锁边界。用户查看证据、输入意见并确认后，目标从 `SUBMITTED` 进入 `ACCEPTED`，正式快照为第 2 版。原目录的文件仍为初始内容。

**从 v0.2.2 的旧项目复跑。** `edccaca` 先在已发布的 v0.2.2 中建立项目 A，配好私有来源、负责人和两名成员，留下一张 `READY` 工单。用新程序启动同一实例，重走上面三句话。从 A 的对话接入 my-app，选用原有三人和同一登录来源。组队与建单各有一条回执，未重复创建身份。再次完成 5 次 Run 并验收第 2 版后，A 的实例、席位、负责人、调度开关和工单内容仍与升级前一致。

### H2　一个成员两个项目

[跨项目脚本](../tests/e2e/cross_project.py) `aaeb789`。预期是 A 的局部授权与会议能推进自身目标，B 的既有计划和结果保持不变。

- B 已开启项目调度，有一份待验收报告和一张暂停的后续工单。A 经授权咨询总经理并由用户采纳名单。同一成员在 A、B 使用不同私有来源。
- A 只批准当前目标与相关会议。Leader 申请一名测试成员。先改名，再移走目标登录，两次旧核对均未生效。恢复原来源后，目标同时存在缺员和会议等待。
- 补员提交后在读取响应正文前断线。重启并重放原请求，只增补一人，授权剩余额度未变。两台已配对设备同时选择 10 分钟，得到同一回执。再选 30 分钟返回冲突，事件流只有 1 项正式决定。
- 决定补足原需求中的问题，目标、输入、验收和写入范围未改。原授权内的新成员执行校验，报告 `10 minutes = 600 seconds`。Leader 审核后用户验收，A 的其他任务仍排队。撤销任期后再次申请咨询被拒，本机推荐仍可用。B 的模型、偏好、工单、消息、运行记录、记忆、交付列表及开关与基线一致。

### H3　从 v0.2.2 升级、交接和隔离回退

[升级脚本](../tests/e2e/workbench_upgrade.py) `aaeb789`、`ddd543d` 和 `cc5bbce`。预期是保持旧记录与可恢复步骤，拒绝不兼容写入，换机后不继承旧凭据或执行权。

- 用 v0.2.2 二进制和同版本 Pi 插件准备两套来源、自定义名与系统标签、旧 Chat 配置、未验收报告和在途会议。在延期换模提交时捕获 SQLite 一致性副本。另用旧版正常停写，制作并校验兼容备份。
- 持有记忆库写锁，使迁移在状态库最低写入版本从 29 升至 35 后中断。观察到数据库锁错误，私有记忆库仍为 2。另做 12 次在这个边界终止进程的试验，均能续跑。旧版预检报告不可写，迁移和启动均被拒绝。新版继续迁移至 3，重复执行后计数相同。待生效批次只应用一次，原请求仍可查询。
- 新终端连接旧服务时提示先升级。新服务载入旧文件，未改旧模型、输出值或附加参数。选择 Responses 后用旧终端修改并保存，操作失败，原配置文件逐字节不变。
- 带有效单目标授权和总经理补员委托停写。在恢复进度已记录第 1 个数据库后中断，使用原摘要和同一会话续跑，5 个数据库完成验证。原机停用后新机激活，旧 Agent 凭据和旧配对均失效。旧授权与委托均为 `transferred`。两席位报告 `model_source_unavailable`，重新导入后还需按新修订重新绑定。
- 兼容备份交给 v0.2.2 的 `doctor --restore` 在新目录复原，重放得到相同恢复记录。状态库仍为 29、记忆库为 2，完整性检查通过，待验收报告和未结会议仍可查。副本保持 `isolated`，普通启动被拒绝。没有用旧版覆盖新机进度。实际回退条件见[恢复指南](recovery.zh-CN.md#中断与回退)。
- Linux 上另用全新的 HOME 安装 v0.2.2，启动托管服务后写入一条私有记忆。安装本轮程序后进程号改变，原凭据通过身份核验，原 Agent 搜索到同一条记忆。状态库写入版本为 35，私有记忆库为 3。单独校验安装器备份成功，再次安装相同程序保留进程号。

## 发现与修复

| 复现条件 | 修复与复验 |
|---|---|
| 临时目录位于另一个 Git 工作树内 | 独立限定快照仓库根目录，验证父仓库无意外提交。后续试验将临时目录放到工作树外 |
| 失败批次产生无效标题、标签或技能标识 | 在提交完成状态前验证业务结果。失败批次可显式重试，原记录仍在 |
| 组队期间另一端更改草稿 | 初次重现时 F5 仍提交旧修订。现在读取原草稿，保留未发请求，禁止改用另一个同名实例 |
| 网页首次加载时任务链接缺失 | 数据就绪后更新任务链接，浏览器回归覆盖首次加载 |
| 为在途快照子单挂接或拒绝缺员等待 | 保留已经领取的版本，执行结果仍可按原 Run 收尾 |
| 授权过期回收前开启整个项目 | 两条回归覆盖未结束 Run 与仍在构建的快照合成，均需等到收尾后才能开启 |
| 直接复制旧状态到另一目录时工作区绑定不匹配 | 改用兼容版本的备份、核验和隔离还原命令，保留停写标记与完整性检查 |
| 两次转移负责人之间未查看委托记录，旧委托会重新生效 | 在转移事务中关闭旧委托。覆盖无申请、待派遣和已派遣未回复三种情况 |
| 复用编号使新成员继承前任的成功次数和模型实测状态 | [领取时记录身份](../src/store/work/environment.rs)，只按同一人统计。旧运行仍可查阅，缺少身份的记录只用于模型级汇总 |
| 旧会议用例误把 `/rerank` 同时当作网关和操作名 | 在 v0.2.2 和本轮基线均复现。用[完整地址](../tests/e2e/model_meeting.py)核对 `/rerank/v1/models` 与 `/rerank/v1/rerank`，两版均通过原三种决策路径。见 [#102](https://github.com/HaroldZ32/My-Power-Agent/pull/102) |
| 发布构建的迁移进程可能先于测试发出终止信号而退出 | 延后检查 250 毫秒复现 SQLite 写锁冲突。改为持有写锁，明确断言失败原因、各库版本、重复迁移与交接后的证据。连续四轮通过 |

<a id="rerun"></a>
## 复跑

在仓库根目录运行。需要 Bash 5、Git、Rust、Python、pexpect、tmux、jq、curl 和可用的本机套接字与回环网络。浏览器依赖见[本机复测](meetings.zh-CN.md#本机复测)。四个宿主都应在 `PATH` 中，Pi 还需可加载本地 SDK。使用全新的外部临时目录，路径尽量短。旧版源码和构建结果留在该目录内，整个过程不需要传入个人状态或登录材料。

### 构建

```bash
set -euo pipefail
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
cargo build --locked --release --bins
MPA_E2E_BIN_DIR="$(cd "${CARGO_TARGET_DIR:-$PWD/target}/release" && pwd)"
export MPA_E2E_BIN_DIR
lab=$(mktemp -d /var/tmp/mpa.XXXXXXXX)
export TMPDIR="$lab" MPA_E2E_TMPDIR="$lab"
for v in v0.2.0 v0.2.2; do
  mkdir "$lab/$v"
  git archive "$v" | tar -x -C "$lab/$v"
  cargo build --locked --release --bins --manifest-path "$lab/$v/Cargo.toml" \
    --target-dir "$lab/$v/target"
done
old="$lab/v0.2.2/target/release"
older="$lab/v0.2.0/target/release"
mkdir "$old/plugins"
cp -R "$lab/v0.2.2/plugins/pi" "$old/plugins/"
```

### 终端、网页与联合场景

```bash
for case_name in discovery_fallbacks first_project cross_project model_console \
    model_fields model_selection meeting_clients secretary_composer secretary_cards \
    intake_drafts project_staffing staffing_requests goal_grants \
    staffing_recommendations delegated_staffing; do
  python3 -B "tests/e2e/$case_name.py"
done
python3 -B tests/e2e/first_project.py --legacy-bin-dir "$old"
python3 -B tests/e2e/workbench_upgrade.py --legacy-bin-dir "$old"
```

### 四个宿主

```bash
for host in codex pi dsh agy; do
  python3 -B tests/e2e/harness_profiles.py "$host"
  python3 -B tests/e2e/harness_profiles.py "$host" --legacy
  python3 -B tests/e2e/harness_profiles.py "$host" --roles
  python3 -B tests/e2e/harness_profiles.py "$host" --meeting
done
python3 -B tests/e2e/agy_loopback.py
```

### 前序版本与备份

```bash
python3 -B tests/e2e/model_compat.py --legacy-bin-dir "$older" --bin-dir "$MPA_E2E_BIN_DIR"
python3 -B tests/e2e/model_profiles.py --legacy-bin-dir "$older" --bin-dir "$MPA_E2E_BIN_DIR"
python3 -B tests/e2e/model_handover.py --legacy-bin-dir "$older"
python3 -B tests/e2e/model_meeting.py
python3 -B tests/e2e/offline_backup.py --bin-dir "$MPA_E2E_BIN_DIR"
python3 -B tests/e2e/handover.py --trials 9 --bin-dir "$MPA_E2E_BIN_DIR"
```

### 既有离线端到端用例

`tests/e2e/run.sh` 还需 Python 的 `websockets` 与 `requests`。先用 `--dry-run` 检查 224 项登记和覆盖范围，再按[既有的离线范围](plan-m17-m25.zh-CN.md)调用 88 项。实跑 70、10、6、1、1 项，全部通过，无跳过。其他已登记用例仅作静态检查。

```bash
export E2E_TMP_BASE="$lab"
bash tests/e2e/run.sh --bin-dir "$MPA_E2E_BIN_DIR" --dry-run --verify-coverage
for filter in 'T[12]-F0[3-9]-*' 'T[12]-F11-*' 'T3-PW-0[1-59]' 'T3-PW-18' 'T4-SC-01'; do
  bash tests/e2e/run.sh --bin-dir "$MPA_E2E_BIN_DIR" --filter "$filter" --strict
done
```

### 更早版本的连续迁移

在独立临时目录中还用 [v0.1.0](https://github.com/HaroldZ32/My-Power-Agent/releases/tag/v0.1.0) 与 [v0.2.2](https://github.com/HaroldZ32/My-Power-Agent/releases/tag/v0.2.2) 的 Linux x86_64 发布包复核迁移。两包都先对照各自的 SHA-256。H3 也用发布的 v0.2.2 复跑。下面的命令在 Linux 上把 v0.1.0 从同版本源码构建。也可将 `--legacy-bin-dir` 指向已校验并解压的旧版目录。

```bash
mkdir "$lab/v0.1.0"
git archive v0.1.0 | tar -x -C "$lab/v0.1.0"
cargo build --locked --release --manifest-path "$lab/v0.1.0/Cargo.toml" \
  --target-dir "$lab/v0.1.0/target" --bin agent-channel --bin mpa_project
python3 -B tests/e2e/m17_compat.py --legacy-bin-dir "$lab/v0.1.0/target/release" \
  --bin-dir "$MPA_E2E_BIN_DIR" --earlier-writer "$older/agent-channel" \
  --earlier-writer "$old/agent-channel" --migrate-hub
python3 -B tests/e2e/m17_compat.py --legacy-bin-dir "$lab/v0.1.0/target/release" \
  --bin-dir "$MPA_E2E_BIN_DIR" --migrate-hub
```

旧版临时项目含 256 个小文件、一个 8 MiB 二进制文件及一个可执行文件。按 v0.2.0、v0.2.2、本轮程序、本轮程序的顺序离线迁移，观察到状态库最低写版本依次为 25、29、35、35。两个中间版本能只读检查新库，尝试迁移均被拒绝。另一次从 v0.1.0 直接迁移两次，结果为 35、35。两条路径得到同一二进制文件摘要和交付提交。切换快照、服务重启、回放交付回执和退回原 Hub 后，文件内容、权限及原工作区的未提交改动保持。
