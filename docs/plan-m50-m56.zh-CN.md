# MPA PLAN · M50–M56　以 Agent 对话完成工作

[路线图](roadmap-m50-m56.zh-CN.md) · [首批交付](#start) · [任务依赖](#batches) · [实现约定](#contracts) · [验收矩阵](#verification) · [证据与判定](#evidence) · [升级与回退](#rollout)

**状态　实现与隔离验收已有记录，G2 独立盲测仍待验。** 基线为 [v0.5.0](releases/v0.5.0.md) 合回 `develop` 的 `224869e`。下文保留原计划和验收条件。带行号的源码链接指向该基线，便于对照改动前的行为。勾选表示对应的实现与回归已有证据。各项的实测范围、失败与重试见[验收记录](acceptance-m50-m56.zh-CN.md)。回环模型由脚本控制，不能单独证明模型自主判断。

<a id="start"></a>
## 前三批分别交付一个演示

每次演示都用实际 `mpa` 默认入口。允许测试夹具准备模型、临时身份和项目，禁止在用户发出请求后用管理接口代办。执行中只读观察服务端事实，故障和并发变化由独立的测试参与者注入。

### 1. 先修第一句话 · A1

从 `develop` 开 `feature/secretary-home-chat`。先在 [终端夹具](../tests/e2e/terminal_lab.py) 中重现以下差异，再接通私聊。

| 0.5.0 的实际行为 | 本轮预期 |
|---|---|
| 没有项目时打招呼，弹出添加项目。多个项目先选项目。仅有一个则自动绑定 | 同一套测试跑 0、1、2 个项目。秘书已配置时，首句回车直接有回复，追问能引用第一轮。无选项目、无模式菜单、无管理操作 |
| 在项目内说「你好，秘书」可能先选本机、单次理解、会话理解或项目对话 | 仅使用个人对话配置。普通闲聊不附项目历史、名单、工单、待办或其他人私信，也不申请读取它们 |
| `/ask` 走共享上下文，`/private` 只记录 | 复用本机秘书 `chat` 的无项目模型路径，单独处理历史、流式回复、中断和回执。保留两个显式入口的原语义 |

**基线证据**　本机 0.5.0、Pi 1.10.0、回环模拟模型已在无项目条件下完成两轮本机秘书请求，第二轮收到首轮回复，共享时间线为空。此检查只证明后端可复用。A1 仍需要真实终端端到端测试。

### 2. 再让模型决定是否调工具 · B1、C1、C2、B2

从 `feature/agent-project-lookup` 和 `feature/agent-interaction-requests` 分头实施。在同一线程先闲聊，再问「登录这块现在谁在跟」「他们手上还有多少活」，接着问支付项目。分别用授权充足、缺少一项读取许可、目标重名、已撤权四组环境重放。

1. 验证客户端提交原话和会话引用。模型提交具体工具调用后，平台在读取受限资料前检查权限。仅在许可不足时弹出所缺范围的请求。拒绝后，受限内容在工具结果和模型输入中均为零。
2. 更换当前负责人，再用不同措辞追问。对照当前任职与工具回执。没有依据时给出具体缺口，不从历史编造现状。
3. 移除查询工具，用只输出文本的模型重放。此时不能出现伪造的最新查询依据。只读问题不会产生工单、任命、投递或执行授权。

### 3. 首个完整办理场景 · B3、C3、D1、D2

从 `feature/secretary-hiring-plan` 开始。准备一个有负责人的登录项目、一个空闲候选人、一份可用默认配置。关闭自动执行且不签发单目标授权，模型可读取这次拟办需要的最小资料，预先不授予人员写入权。

> 给登录项目新招两个开发，都用 Codex，其他按默认来。

1. 模型自主解析目标，选择工具查配置并拟办。保留那名空闲候选人。服务器生成两个不同的姓名、稳定的拟建身份引用、职位、账号来源别名、模型与档位，列出对排期和费用的影响。只有一份可执行方案。
2. 分三次独立重跑。**拒绝**后无新人员、实例、凭据或席位。**修改**为一人后旧方案失效，只能按新版批准。**批准**一次后新建两人并入组，不用逐人确认。核对预览、实际身份、配置和最终回执。
3. 在发放身份后、入组前中断，再丢弃最终响应。重启后从原请求恢复，核实已办步骤、未办原因和最终人数，禁止重发凭据、另开审批或盲目重试。若期间负责人或有效配置变化会改变方案，先显示差异。
4. 对照「给我加个新 agent」「新建一个 Agent」「招个新员工」与「把现有空闲同事调一个过来」。再跑无项目、无候选、无默认、两种付费来源和已在自动调度的情况。只有真实差异能增加用户决定次数。

以上三项在同一个主界面复跑。**先交付一条能办完的路径，再扩大业务范围。** 主流程卡在“建议你打开某个页面继续”时，优先修通该路径。

<a id="batches"></a>
## 工作分批与依赖

按[仓库流程](../AGENT.md)从 `develop` 建立独立的 `feature/` 或有复现的 `fix/` 分支，目标为 `develop`。每项对应可演示结果，可按接口和测试拆 PR。批次描述依赖关系，不绑定版本号或日期。

**改动量判断。** 首页回车、清屏和切人能复用现有会话与联系人，适合先交付。鼠标要兼顾流式输出和弹窗焦点，需单独测试。主要工作量集中在个人对话脱离任职、秘书自主调用工具、跨重启续办和四种宿主的请求回传。前三批先验证共用能力，第四批逐项复用已有服务，避免每种业务都重写一套交互。

| 批次 | 并行工作 | 进入下批的可见结果 |
|---|---|---|
| 1　能直接说话 | A1 首页、A2 切人、A4 清屏、B1 工具入口、C1 请求记录、G1 终端记录 | 无项目可聊且可追问。已有联系人可切换，草稿不串。工具事件、权限请求、用户操作均可观察 |
| 2　能查证和提问 | A3 个人会话、A5 鼠标、B2 跨项目查询、C2 交互与许可、D1 人员默认值 | 真正调工具时才询问，选项能续办。无项目拟建人不被姓名或任职拦住 |
| 3　能办完增员 | B3 拟办与回执、C3 方案决定、D2 创建与入组、C4 原有请示、F1 宿主桥接 | 第三个演示通过含拒绝和中断的回归，先跑一次 G2 的增员盲测。A3 与 D2 联合验证新员工能直接聊天 |
| 4　覆盖其他事务 | D3 任命与变更，E1–E5 日常办理，F2–F5 四种宿主分别接入 | 每类事务能从对话完成并回到原线程。各宿主实际支持范围独立记录 |
| 5　整体验收 | G2 全部盲测、G3 升级与联合演练 | 逐项核对验收矩阵和[红线](roadmap-m50-m56.zh-CN.md#gates)，公布实际结果和限制 |

<a id="contracts"></a>
## 共用实现约定

### 对话、项目和模型

- **对话按人保存。** 使用认证双方的不可复用身份和会话编号区分草稿、上下文、未读、进行中的请求与历史。角色入口解析到当前人员及任职。改名不丢记录，换任、删除后复用编号不能继承前人的私聊。角色与本人重合时明确以谁的身份交谈。
- **项目引用按动作解析。** 优先使用本轮明确的对象，其次用本线程可核实的引用和最近明确对象。按项目实例、当前任职与版本重新检查。多个候选影响结果时由服务端提供可选项，选中只解决当前指代。单个已有项目、目录名、旧名称或看板当前筛选都不能隐式授权。
- **区分会话和资料可见性。** 默认一对一，显示对方和使用的模型。个人线程、项目共享消息、角色工作资料、私人笔记分别读取。工具返回资料附来源与范围，跨轮再用前重查许可。撤权后历史对用户可查的部分按原规则保留，不能从上下文、摘要或引用重新外发。跨项目问题只汇总双方和本次模型都可见的字段。
- **基础对话配置独立于席位。** 保留现有用户明确设置的秘书模型。其他人优先使用本人对话配置，其次使用用户已选的组织对话默认。没有可用配置时原地引导一次，允许保留消息。不得从多个任职中任挑账号。工程执行仍用经核准的席位配置。消息、额外唤醒、启动工程 Run 分别计量。

### 工具和服务边界

| 入口 | 变化 | 必须保留的保证 |
|---|---|---|
| [主终端](../src/bin/mpa/console.rs) 与 [AdminClient](../src/admin_client.rs) | 输入原话、显示事件、按请求号提交回答和决定。对话、待处理、回执走共用 `/api/v1` | 不直读库，不在 TUI 重建方案，不拼接模型文本成操作。按协议能力协商，私聊只向有权端开放 |
| [Rust MCP](../src/mcp.rs) 与 [秘书服务](../src/secretary/service.rs) | 按角色发现窄范围工具。覆盖查询、提问、拟办、修订、提交已批准步骤、查询结果、取消与跟进 | 服务按已认证身份、原始用户意图与有效授权复核。模型没有管理令牌，不能填授权人、伪造批准或执行任意管理请求 |
| [已有草案](../src/store/work/secretary/staffing/proposals.rs) 与 [执行计划](../src/store/work/secretary.rs) | 一份方案可包含有依赖的多步。由服务端保存版本、效果、前提与回执 | 预览无业务副作用。执行前复核对象及实质差异。已批准且未改变的步骤可恢复。读写、外发与付费权限分开 |
| [宿主接口](../src/orchestrator/host.rs) 与 [本机管理服务](../src/admin.rs) | 同一请求可由 Agent 工具或宿主发起，路由到被授权的决策者 | 原生请求受宿主能力约束。平台、宿主或工作区硬限制不能被弹窗放开。私有请求不随共享事件广播 |

**调用路径**　用户原话进入当前 Agent，会话按需发现并调用工具。平台验证身份、解析对象和权限，返回已核实的结果或具体待决请求。用户决定后，平台只恢复对应调用或计划。Agent 依据真实回执向用户报告。TUI 和模型都不能通过模拟按键完成授权。

### 请求、审批与恢复

1. **先保存，再通知。** 持久记录请求号、类别、发起身份、可决定者、原会话和调用引用、对象及修订、所需范围、选项、费用与到期条件。正文按受众保存，通知只带可补读的引用。订阅后按游标补读，不轮询 SQLite。事务内不等待人、模型或网络。
2. **分别处理三种决定。** 问题绑定题目版本和可选答案，允许自填。许可绑定身份、会话、工具、资源、操作及上限，按次或在允许的窄范围内本会话有效。人员变更、任命、交付等具体方案绑定服务器签发的核对编号和效果摘要，禁止“今后一律批准”。客户端只提交原请求引用、修订和决定。
3. **区分暂缓、拒绝与过期。** 关闭弹窗只暂缓，待办可找回。拒绝阻止对应动作，Agent 可以缩小方案或解释无法完成的部分。禁止重复请求同一被拒范围。取消、撤权、过期、方案变化后旧按钮失效，普通消息里的“可以”不能替代授权事件。
4. **准确续办。** 决定与回执原子登记，相同请求同参返回原结果，改参或相反决定报冲突。业务步骤按原请求和步骤号幂等。跨文件或外部调用先登记意图，结果不明先查证。续办只执行未完成且仍获授权的步骤，明确列出已发生、待处理或无法撤销的效果。
5. **等待有界。** [当前秘书单轮](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/secretary/service.rs#L508)和临时会话有 120 秒限制，[终端长操作](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console.rs#L1166)有 150 秒超时。待决业务从模型调用中分离，保存停点后释放资源。原生请求只能在原会话仍有效时回传。已经失效则标明终止，支持的业务按原记录重建，禁止重放失效的原生命令。

<a id="m50"></a>
## M50　首页和个人对话

- [x] **A1　首页回车直聊。** 按[首个演示](#start)调整[输入路由](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/composer.rs#L370)、[自动选项目](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/conversation.rs#L346)和[本机会话](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/secretary.rs#L121)。默认普通文字直送秘书。删除首页项目入口和解释模式前置选择。分离[全局历史列表与单线程上下文](../src/store/work/secretary/continuity.rs)，不把所有项目历史传给模型。显式共享操作在操作内确定受众。　[#187](https://github.com/HaroldZ32/My-Power-Agent/pull/187)、[#208](https://github.com/HaroldZ32/My-Power-Agent/pull/208) · [V1](acceptance-m50-m56.zh-CN.md#v1)
- [x] **A2　切换对话对象。** 复用 [Ctrl+D](../src/bin/mpa/console/direct.rs)、[角色寻址](../src/store/work/address.rs)和[搜索菜单](../src/bin/mpa/console/view/composer_view.rs)。首页显示快捷键、当前对象与私聊范围。选择秘书始终返回同一秘书会话，去掉重复的同名私信入口。Enter 发送，无每条 Y 确认。验证重名、改名、换任、草稿和迟到回包。　[#188](https://github.com/HaroldZ32/My-Power-Agent/pull/188)、[#192](https://github.com/HaroldZ32/My-Power-Agent/pull/192) · [V2](acceptance-m50-m56.zh-CN.md#v2)
- [x] **A3　所有长期 Agent 可连续交流。** 接 A2，扩展[单条空闲回复](../src/store/work/direct/dialogue.rs)及[对话运行](../src/orchestrator/work/meeting.rs)。支持无任职、兼任、工作中、空闲和离线。按个人线程送入获准历史和只读工具，收到、已读、排队、回复、失败分别显示。复用席位互斥和预算，避免双开与自动互答。旧私信不自动唤醒、不追溯收费。　[#188](https://github.com/HaroldZ32/My-Power-Agent/pull/188)、[#205](https://github.com/HaroldZ32/My-Power-Agent/pull/205)、[#208](https://github.com/HaroldZ32/My-Power-Agent/pull/208) · [V2](acceptance-m50-m56.zh-CN.md#v2)、[V8](acceptance-m50-m56.zh-CN.md#v8)
- [x] **A4　清屏与待办。** 以会话为单位记录本机可见历史起点，`Ctrl+L` 与 `/clear` 在秘书和其他会话均有效。提供恢复历史入口。重复进度合并，待处理独立补读。刷新、切人、重连后旧动态不刷回。清屏不撤权、不取消任务、不删除记录。　[#187](https://github.com/HaroldZ32/My-Power-Agent/pull/187)、[#192](https://github.com/HaroldZ32/My-Power-Agent/pull/192)、[#209](https://github.com/HaroldZ32/My-Power-Agent/pull/209) · [V3](acceptance-m50-m56.zh-CN.md#v3)、[V4](acceptance-m50-m56.zh-CN.md#v4)
- [x] **A5　鼠标与流式交互。** [终端事件](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console.rs#L1076)统一分发键盘、鼠标、粘贴和调整尺寸事件。替换[生成中独占读键](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/conversation.rs#L933)，按会话和操作号投递消息。优先处理最上层弹窗，支持点击、滚动、中文光标、复制和关闭鼠标捕获，退出恢复终端。先覆盖对话和审批，再覆盖看板、人员、配置等主 TUI 页面。　[#191](https://github.com/HaroldZ32/My-Power-Agent/pull/191) · [V3](acceptance-m50-m56.zh-CN.md#v3)、[V10](acceptance-m50-m56.zh-CN.md#v10)

<a id="m51"></a>
## M51　让秘书拥有普通 Agent 的工具调用能力

- [x] **B1　统一会话执行。** 保留秘书身份，复用宿主会话、工具协商与运行事件。拆开[只读聊天提示](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/secretary/continuity.rs#L170)、[只抽取字段的解释器](../src/secretary/proposal/interpret.rs)和[已授权步骤](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/secretary/service.rs#L315)的适用范围。默认允许模型反复查证、修订、调用下一个获准工具。原有固定解析只服务显式兼容入口和标注的本机降级。给每次模型选用的工具关联来源、调用号、输入版本和结果。　[#189](https://github.com/HaroldZ32/My-Power-Agent/pull/189)、[#209](https://github.com/HaroldZ32/My-Power-Agent/pull/209) · [V1](acceptance-m50-m56.zh-CN.md#v1)、[V4](acceptance-m50-m56.zh-CN.md#v4)、[V11](acceptance-m50-m56.zh-CN.md#v11)
- [x] **B2　查人、查事与跨项目追问。** 接 B1、C1、C2。把[团队与工作事实](../src/store/work/secretary/answers.rs)、任职、工作负载、待决事项、进展与可用配置作为可发现工具。项目在工具调用时解析。返回最小投影、时间与分页依据。切换话题、同名重建、项目暂停、缺权限、空结果分别处理，不把全部目录预送模型。　[#189](https://github.com/HaroldZ32/My-Power-Agent/pull/189)、[#205](https://github.com/HaroldZ32/My-Power-Agent/pull/205) · [V4](acceptance-m50-m56.zh-CN.md#v4)、[V8](acceptance-m50-m56.zh-CN.md#v8)
- [x] **B3　从原话到回执。** 接 B2、C3。提供有类型的拟办、修订、撤回、执行已批方案、查回执和跟进工具。由服务端生成真实方案，保留用户指定值和明确的排除项。模型建议可选、可改，选完直接续办。禁止依赖「只办第二件」等固定口令或把建议复制到输入框再解析。无可用拟办工具时只给建议并解释限制。　[#190](https://github.com/HaroldZ32/My-Power-Agent/pull/190)、[#209](https://github.com/HaroldZ32/My-Power-Agent/pull/209) · [V6](acceptance-m50-m56.zh-CN.md#v6)、[V7](acceptance-m50-m56.zh-CN.md#v7)、[V11](acceptance-m50-m56.zh-CN.md#v11)

<a id="m52"></a>
## M52　Agent 提问、工具权限与业务决定

- [x] **C1　可恢复的请求记录。** 按[共用约定](#contracts)实现请求创建、按受众列出、读取、回答、暂缓、撤销、过期和回执。优先引用已有业务单作为决定依据，避免两份可独立批准的状态。普通成员可发起结构化问题，按职责先由有权负责人处理，需用户决定时送达用户。允许直接向用户澄清个人会话，不要求关联工单。　[#189](https://github.com/HaroldZ32/My-Power-Agent/pull/189)、[#192](https://github.com/HaroldZ32/My-Power-Agent/pull/192)、[#200](https://github.com/HaroldZ32/My-Power-Agent/pull/200) · [V5](acceptance-m50-m56.zh-CN.md#v5)、[V7](acceptance-m50-m56.zh-CN.md#v7)
- [x] **C2　共用交互与按需许可。** 接 C1、A1。支持推荐项、单选、按题目需要多选、自填、数字键、方向键、鼠标、稍后处理。工具执行前检查当前权限，已覆盖直接继续。新增许可说明对象、最小数据、用途、代价、有效期和撤销方法。允许一次、条件允许时会话同类允许、拒绝。把[缺权限跳设置](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/conversation/cards.rs#L327)改为就地决定并接续。　[#189](https://github.com/HaroldZ32/My-Power-Agent/pull/189)、[#191](https://github.com/HaroldZ32/My-Power-Agent/pull/191)、[#206](https://github.com/HaroldZ32/My-Power-Agent/pull/206) · [V5](acceptance-m50-m56.zh-CN.md#v5)、[V8](acceptance-m50-m56.zh-CN.md#v8)、[V10](acceptance-m50-m56.zh-CN.md#v10)
- [x] **C3　一份方案一次决定。** 接 C1、C2。显示拟变更、保持项、默认来源、额外费用与生效时机，可改、可拒。复用[版本重核](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/store/work/secretary/staffing/proposals.rs#L474)。已有明确批准覆盖的子步骤不再弹许可。详情可查看原依据。不同意某个效果时可修改后重审，旧版不得执行。　[#190](https://github.com/HaroldZ32/My-Power-Agent/pull/190)、[#209](https://github.com/HaroldZ32/My-Power-Agent/pull/209) · [V6](acceptance-m50-m56.zh-CN.md#v6)、[V7](acceptance-m50-m56.zh-CN.md#v7)
- [x] **C4　补齐旧入口。** 接 C2、C3。贯通 [ask_human 的选项](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/mcp.rs#L217)、[收件箱投影](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/store/work/director.rs#L477)、[工单问题](../src/store/work/questions.rs)、[追加写入范围](../src/store/work/scope.rs)、会议与交付。保留各自权限和版本规则。兼容旧文本问题，允许成员用受限提问工具发起新问题，无需放开整套管理工具。[“加一个测试”](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/understanding.rs#L577)必须能选、能自填、能接着办。　[#192](https://github.com/HaroldZ32/My-Power-Agent/pull/192)、[#197](https://github.com/HaroldZ32/My-Power-Agent/pull/197)、[#199](https://github.com/HaroldZ32/My-Power-Agent/pull/199) · [V5](acceptance-m50-m56.zh-CN.md#v5)、[V9](acceptance-m50-m56.zh-CN.md#v9)

<a id="m53"></a>
## M53　把新建、调入、分配做成完整方案

- [x] **D1　独立人员与统一默认值。** 拆开个人档案、显示名、对话模型、任职配置与小组关系。复用[姓名词库与避重逻辑](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/store/people.rs#L22)，消除[强制姓名与一次只能建一人](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/store/work/secretary/staffing/proposals/resolve.rs#L670)及[手工表单](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/staffing.rs#L391)中的同类限制。姓名和拟建引用在预览时固定，允许换名。刷新或重试不重新抽取。真正签发凭据只发生在批准之后。　[#188](https://github.com/HaroldZ32/My-Power-Agent/pull/188)、[#190](https://github.com/HaroldZ32/My-Power-Agent/pull/190)、[#204](https://github.com/HaroldZ32/My-Power-Agent/pull/204) · [V6](acceptance-m50-m56.zh-CN.md#v6)
- [x] **D2　多人创建、配置、入组。** 接 D1、B3、C3。扩展[现有推荐](../src/store/work/secretary/staffing/recommend.rs)和[人员办理](../src/store/work/secretary/staffing.rs)。按同一方案展示创建、复用、配置、负责人、入组和明确指定的小组关系。预检整批，记录逐步结果。无项目可只建个人。项目缺负责人时给出完整可行方案，不能擅自升任、换人或多招。确实改变人数或职责时请用户取舍。　[#190](https://github.com/HaroldZ32/My-Power-Agent/pull/190)、[#204](https://github.com/HaroldZ32/My-Power-Agent/pull/204) · [V6](acceptance-m50-m56.zh-CN.md#v6)、[V7](acceptance-m50-m56.zh-CN.md#v7)
- [x] **D3　调人、任命与换模型。** 复用[任期校验](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/store/work/director.rs#L368)、[批量配置](../src/bin/mpa/console/models.rs)和[实例保存](../src/store/work/secretary/staffing/proposals/settings.rs)。唯一匹配人选直接出方案，重名给带角色和编号的候选。任期、项目、授权等级用可读日期和具体影响展示。新建模型实例与分配合并核对，说明共享影响和在途任务何时切换。保留未指定的有效设置。　[#193](https://github.com/HaroldZ32/My-Power-Agent/pull/193) · [V7](acceptance-m50-m56.zh-CN.md#v7)、[V9](acceptance-m50-m56.zh-CN.md#v9)

| 条件 | 拟办规则 |
|---|---|
| 明确新建、只调现有、指定人选或数量 | 作为硬约束。候选不足说明缺口，提交可选择的替代方案。禁止无声改成另一种操作 |
| 只说“补两个人” | 优先核实可调入的现有人员，展示兼任和排期影响。仍缺人时把拟新建人数一并列出，用户能改为全新或全调入 |
| 没给姓名、编号、技术参数 | 平台生成并校验，优先保留自定义名称。批准时冲突则显示受影响的变化，不能悄悄替换已展示的人 |
| 新任职未指定模型 | 依次核对本次明确条件、项目职位默认、本人适用偏好、全局职位默认、已核实的兼容推荐。现任只改一项时保留其余设置。对话模型按个人规则单独解析 |
| 费用或授权不同 | 显示实际账号别名、配置来源、报价是否已知、已有调度或单目标授权可能触发的工作。无适用默认且跨付费来源时才让人选。未知价格不能写成免费，调用次数、Run 数、时限和金额分开 |

<a id="m54"></a>
## M54　把其余日常操作交还给 Agent

每项都从普通对话进入，复用 B3 和 C1–C3。允许查看、修订和取消。用户主动打开高级表单时与秘书共用同一套预览和校验。

- [x] **E1　接入项目与初始组队。** [接入入口](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/intake.rs#L60)统一复用[项目名推导](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/main.rs#L315)。直接粘贴合法目录、自然语言和手动接入产生一致默认值。路径及文件清单由本机处理，模型使用获准引用。展示来源、排除项、未提交差异和快照写入上限。项目接入不会默认授予目录写入或启用付费执行。接入后自动继续已提出的组队需求。　[#194](https://github.com/HaroldZ32/My-Power-Agent/pull/194)、[#204](https://github.com/HaroldZ32/My-Power-Agent/pull/204) · [V9](acceptance-m50-m56.zh-CN.md#v9)
- [x] **E2　目标、验收条件与开工。** 统一[普通派单](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/secretary/intent.rs#L215)和[新项目派单](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/staffing.rs#L596)。Agent 按目标拟出具体可检查的结果、验证方法、最小范围、负责人和费用限制。目标不清且影响验收才提问。区分已登记、排队、已领取和已开工。需额外授权时在原会话显示[单目标授权](../src/bin/mpa/console/grants.rs)，避免用户寻找开关。验收和返工绑定具体成果版本。　[#195](https://github.com/HaroldZ32/My-Power-Agent/pull/195)、[#205](https://github.com/HaroldZ32/My-Power-Agent/pull/205) · [V9](acceptance-m50-m56.zh-CN.md#v9)
- [x] **E3　代问、会议与简报。** 沿用[代问](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/understanding.rs#L385)、[会议表单](../src/bin/mpa/console/conversation/meetings/form.rs)和[简报](../src/bin/mpa/console/briefing.rs)。先核实已有事实，仍缺资料才拟收件人和正文，需要即时付费回复时就地申请。核对后只投一次，原线程标明等谁、回复人和来源。会议拟出议题、影响、候选与参会人，保留冻结名单和问题修订。简报可直接回答、处理或稍后看。　[#196](https://github.com/HaroldZ32/My-Power-Agent/pull/196)、[#197](https://github.com/HaroldZ32/My-Power-Agent/pull/197) · [V5](acceptance-m50-m56.zh-CN.md#v5)、[V9](acceptance-m50-m56.zh-CN.md#v9)、[V11](acceptance-m50-m56.zh-CN.md#v11)
- [x] **E4　资源协调与看板。** [协调结果](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/coordination.rs#L177)和[待办](../src/bin/mpa/console/work.rs)原地选择等待、调序、补员等可行项，展示各自影响。不再要求退出后手输“确认调序第 N 项”。无总经理时可由有权者继续。持有跨项目任职不自动获得跨项目调配权。　[#198](https://github.com/HaroldZ32/My-Power-Agent/pull/198) · [V9](acceptance-m50-m56.zh-CN.md#v9)
- [x] **E5　验收到交付。** 从已验收版本和获准的来源映射核实仓库、分支、基线版本与提交，拟出标题和目标路径，取代[逐项手填](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/conversation/targets.rs#L305)。来源不唯一时只问差异。实际写文件、推送、开 PR 按具体目标和版本核准。明确拒绝、执行结果未知和基线漂移分别处理，禁止默认合并、部署或重复推送。　[#199](https://github.com/HaroldZ32/My-Power-Agent/pull/199) · [V9](acceptance-m50-m56.zh-CN.md#v9)

<a id="m55"></a>
## M55　让宿主请求抵达用户

先完成平台工具的按需审批。原生宿主是否能暂停、是否提供选项、能否回传与恢复，都按实际版本验证。两种来源共用展示，同一调用已有有效决定时不再弹第二次。遇到不同范围或宿主额外限制时按更窄的条件处理。

- [x] **F1　公共请求和回传。** 接 C1、C2，扩展 [HostEvent 与 HarnessHost](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/orchestrator/host.rs#L291)，按宿主、临时会话、Agent、工具调用和原生请求关联。等待中保留事件处理和取消能力，不能阻塞无关 Agent。映射原生可选项，不虚构持久允许。校验重复、乱序、超时、退出、撤权、迟到决定。不能安全判断操作时拒绝并说明原因。　[#200](https://github.com/HaroldZ32/My-Power-Agent/pull/200)、[#206](https://github.com/HaroldZ32/My-Power-Agent/pull/206) · [V8](acceptance-m50-m56.zh-CN.md#v8)、[V10](acceptance-m50-m56.zh-CN.md#v10)
- [x] **F2　Codex。** 检查[固定答复](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/orchestrator/codex.rs#L1335)与所用会话的审批策略。分别覆盖用户问题、工具补充输入、命令、文件和权限请求。可交互时回传真实答案，不可交互时明确说明限制。不能用空答案表示已答。　[#201](https://github.com/HaroldZ32/My-Power-Agent/pull/201) · [V10](acceptance-m50-m56.zh-CN.md#v10)
- [x] **F3　DSH。** 利用[工具通知关联](../src/orchestrator/dsh/permissions.rs)还原当前请求，按实际选项 ID 回传允许一次、拒绝或取消。验证仅有调用号、缺少匹配通知和会话切换。　[#202](https://github.com/HaroldZ32/My-Power-Agent/pull/202)、[#206](https://github.com/HaroldZ32/My-Power-Agent/pull/206) · [V10](acceptance-m50-m56.zh-CN.md#v10)
- [x] **F4　Pi。** 对[当前非交互 UI](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/plugins/pi/host.mjs#L256)逐项核对选择、确认和文本输入可用性，区分 SDK 和命令行模式。验证工具过滤、拒绝、原单续办及只读会话隔离。不能把默认返回值当作用户决定。　[#200](https://github.com/HaroldZ32/My-Power-Agent/pull/200) · [V10](acceptance-m50-m56.zh-CN.md#v10)
- [x] **F5　AGY。** 核对[权限响应](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/orchestrator/agy.rs#L1266)、启动模式与钩子。分别验证有原生请求、只有平台工具、会议和受限角色。只把宿主实际提供且策略允许的请求交给用户，保留受限会话原有边界。　[#203](https://github.com/HaroldZ32/My-Power-Agent/pull/203)、[#206](https://github.com/HaroldZ32/My-Power-Agent/pull/206) · [V10](acceptance-m50-m56.zh-CN.md#v10)

每个适配器提交同一张能力表，列出版本、运行模式、工具发现、认证调用、可转交问题、可转交许可、可用选项、取消、超时与限制。仅平台工具可交互的版本明确标注，不能计为原生转交通关。某一宿主暂缺能力时，其他已验证路径仍可独立发布。

<a id="m56"></a>
## M56　把验收放到开发第一天

- [x] **G1　默认路径回归。** 从 A1 开始，用[隔离环境](../tests/e2e/roadmap_lab.py)、[终端](../tests/e2e/terminal_lab.py)和[回环宿主](../tests/e2e/harness_profiles.py)建立可复跑的终端用例。记录键鼠事件、显示的收件人和按钮、实际工具来源、请求与回执。新增无需外部模型的回归分组接入[现有测试矩阵](../tests/e2e/team_matrix.sh)。把无需外部宿主的关键约束放入默认 Rust 测试。　[#187](https://github.com/HaroldZ32/My-Power-Agent/pull/187)、[#189](https://github.com/HaroldZ32/My-Power-Agent/pull/189)、[#191](https://github.com/HaroldZ32/My-Power-Agent/pull/191)、[#207](https://github.com/HaroldZ32/My-Power-Agent/pull/207) · [V1](acceptance-m50-m56.zh-CN.md#v1)、[V3](acceptance-m50-m56.zh-CN.md#v3)、[V4](acceptance-m50-m56.zh-CN.md#v4)、[V6](acceptance-m50-m56.zh-CN.md#v6)
- [ ] **G2　独立实模盲测。** 在第三批先验证增员，最后验证整条路径。运行者只给目标和约束，另由验收者准备未进入词表、系统提示或示例的口语改写、临时姓名和变化的工作事实。禁止脚本替模型选择工具、手改草案或提供答案。以[下方反证实验](#blind)判定。费用与可见数据事先限定，超限停止并记录未完成项。　[#190](https://github.com/HaroldZ32/My-Power-Agent/pull/190)、[#196](https://github.com/HaroldZ32/My-Power-Agent/pull/196) · [V11](acceptance-m50-m56.zh-CN.md#v11)（三组对照已运行，独立出题及全流程实模待验）
- [x] **G3　联合演练与升级。** 在全新安装和隔离升级副本上分别完成[路线图开篇场景](roadmap-m50-m56.zh-CN.md#scenario)。覆盖常驻、按需、Git、快照、重启、撤权、多人并发与旧客户端。按[上一轮记录方式](acceptance-m43-m49.zh-CN.md)在执行后建本轮验收记录。附版本、可复跑命令、实际通过范围和未通过项。　[#205](https://github.com/HaroldZ32/My-Power-Agent/pull/205)、[#207](https://github.com/HaroldZ32/My-Power-Agent/pull/207)、[#208](https://github.com/HaroldZ32/My-Power-Agent/pull/208)、[#210](https://github.com/HaroldZ32/My-Power-Agent/pull/210)、[#211](https://github.com/HaroldZ32/My-Power-Agent/pull/211) · [V9](acceptance-m50-m56.zh-CN.md#v9)、[V12](acceptance-m50-m56.zh-CN.md#v12)

<a id="verification"></a>
## 验收矩阵

“零额外操作”按完成该场景所需的人为操作计数。常规打字和一次回车属于发送原话。独立计数项目选择、模式选择、补填字段、技术命令、管理页跳转、许可、业务批准和真实澄清。不能用脚本代按、隐藏窗口或预先授予全部权限来减少数字。

| 编号 | 测试条件与动作 | 必须观察到的结果 | 任务 |
|---|---|---|---|
| V1 | 有可用对话配置，0、1、多个项目分别打招呼并追问。另测无模型和离线 | 正常首句一次 Enter，零项目选择、零模式选择、零额外许可、零共享。缺配置时保留原稿并给出唯一必要的下一步 | A1、B1 |
| V2 | 无任职员工、身兼两职的员工与秘书交替对话。生成时切人，重启，换任后复用旧编号 | 各自连续两轮有上下文。每条消息仅发给选定对象，迟到回复不覆盖当前输入。新身份收不到旧草稿或旧权限 | A2、A3 |
| V3 | 纯键盘和纯鼠标分别选择、审批、清屏与恢复，测试窄屏、中文、粘贴和弹窗刷新 | 除文字输入外两种方式均能完成。清屏后新消息正常显示，未决项仍在。粘贴与迟到按键不能确认新弹窗 | A4、A5 |
| V4 | 同一线程从甲问到乙，再问“他们”。同名项目重建，撤销甲的模型读取权 | 明确时零项目选择。确有歧义只问目标。甲已撤权的资料及相关历史摘要不出现在下一次模型请求或乙的记录中 | B1、B2、C2 |
| V5 | 常驻负责人带选项请示、按需成员提问、秘书澄清。回答、补充、自填、暂缓、换题 | 可直接选择并续办。旧答复不覆盖新问题。选择答案不会开工、授权或推送 | C1、C2、C4 |
| V6 | 空闲候选存在，明确新招两人。另测无项目建一人、明确调入、无负责人、保留指定姓名 | 条件齐全时零手填字段、零技术命令、零管理页、一次业务批准。拒绝零业务变更，批准结果与所见一致 | B3、C3、D1、D2 |
| V7 | 修改原方案、审批前换账号或任职、两端同时决定、凭据发放后中断、丢回包 | 过时决定零新增效果。重试不重复创建、收费或分配。部分完成准确报告，恢复只办剩余步骤 | C1、C3、D2、D3 |
| V8 | 已许可和未许可工具各用两次，分别一次允许、同范围会话允许、拒绝、撤销、超时。另测硬性禁止 | 权限不足时，在收到具体调用后、读取或执行前弹窗。一次许可只覆盖该次，同范围会话内不重问，扩大范围重新判断。硬限制不可通过 UI 放行 | C1–C4、F1–F5 |
| V9 | 真实终端接入、派单、跟进、代问、开会、调序、验收、准备交付。另测“先别办”、转述与条件句 | 常规路径零强制表单、零固定口令、零技术编号。未授权外发和写入为零。每项结果能回查真实回执 | D3、E1–E5 |
| V10 | 宿主原生请求与同一平台请求并发，生成中收到待决项，断开后再连接 | 有效请求只决定一次。原生会话失效不能补发批准，业务待办仍能查回。无关任务持续推进 | A5、C1、F1–F5 |
| V11 | 真实模型盲测与禁用关键工具对照，重放未见原话 | 工具调用与结果能证明秘书按事实改变方案。只回文字不能办成，失败样本完整计入 | G1、G2 |
| V12 | 从 0.5.0 副本升级，混用旧客户端，离线恢复并核对历史 | 私聊未被共享，旧私信不触发调用，旧授权无新增效力，未办工作和历史回执可追溯 | G3 |

<a id="blind"></a>
### 三个防止误判的对照实验

1. **拿掉拟办工具。** 对真实模型使用同一句新招请求，在两个独立会话中分别提供和移除拟办能力，不指定模型应答。前者须由秘书身份调用工具，取得可查的服务端方案。后者不能产生有效批准、员工或席位。只调一次身份工具不算完成任务。另用模拟模型返回看似可执行的文字，验证客户端只展示文字。这项异常回归单独记账。
2. **只改变事实。** 保持“找个空闲同事补上，没人合适就提个新招方案”不变，交换随机候选的空闲状态，再令全部不可调入。模型事前拿不到名单。观察它主动查证、使用返回依据、更换人选或提出新建。确定性排序和默认值可由工具返回，验收不规定唯一调用顺序。
3. **只改变是否需要代问。** 同一请求，一组已有可信故障回执，一组缺少原因。前者不投递、不弹代问授权。后者需要时才提出具体收件人、正文和费用影响。拒绝零发送，允许后只发送一次，换任不误投，回复在原线程出现且标明来源。

**旧测试如何保留。** 将[无项目先添加](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/tests/e2e/secretary_composer.py#L56)、[增员不进模型](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/src/bin/mpa/console/composer.rs#L514)、[先选解释模式](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/tests/e2e/secretary_dialogue.py#L74)中的旧行为限定到相应的手动、离线或旧协议场景。新默认入口改验 V1、V4、V6。保留原有的中断、原稿、隐私和未核准零写入断言。[手填组队](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/tests/e2e/first_project.py#L62)、[旧草案分步恢复](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/tests/e2e/secretary_drafts.py#L70)、[已配团队的实模执行](https://github.com/HaroldZ32/My-Power-Agent/blob/224869eed6e20a6058a75a9112ef22cf6eea6386/tests/e2e/live_team.py#L174)继续验证各自范围，不能替代秘书端到端证据。

<a id="evidence"></a>
## 证据与判定

每个涉及本轮用户路径的 PR 对照[路线图红线](roadmap-m50-m56.zh-CN.md#gates)，按以下格式附一条成功路径和一条拒绝、缺工具或异常路径。底层 PR 暂无用户路径时，注明由哪个后续任务完成联验，不能提前宣布用户场景通过。

| 证据 | 应该记录什么 |
|---|---|
| 人的操作 | 场景号、初始权限与配置、脱敏原话、每次按键或点击的作用、各类额外操作次数。注明准备环境与演练本身的分界 |
| Agent 的行为 | 实际宿主和模型、可见工具、发起身份、调用来源、脱敏结果摘要、回答依据、是否由脚本指定了动作 |
| 平台结果 | 方案版本、决定、前后对象差异、执行与最终回执、拒绝或故障分支的零副作用检查。不得收集模型内部推理、凭据或真实私信 |
| 运行条件 | 代码版本、用例种子、耗时、宿主启动与模型请求次数、可获得的用量和费用，未知项标明未知。记录所有失败和重试 |

**分开报告三个结论。** 隔离回归证明状态与边界。真实 CLI 加模拟模型证明连接、发现、认证和交互协议。真实模型盲测才验证自主判断。每个盲测实验至少使用两种由验收者临时给出的不同说法，按实验和变体逐项报告。主流程缺证据标“待验”，触发红线标“失败”，修复后保留原失败记录和复测结果。无可用额度时继续完成回归和回环，不能把盲测改记为通过。

### 开发验证

按[仓库手册](../AGENT.md)执行。手工、宿主和终端演练使用临时 HOME、独立状态、数据和记忆目录、一次性身份、名册和凭据。集成测试需要本机套接字。仓库已有的检查入口如下。

```bash
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo build --locked --release --bins
AGENT_CHANNEL_BIN="${CARGO_TARGET_DIR:-$PWD/target}/release/agent-channel" cargo test --locked --release
```

按改动范围运行[终端和宿主矩阵](../tests/e2e/team_matrix.sh)，记录所用版本。改动宿主时，逐个验证工具发现、认证的 `whoami`、获准调用、越权拒绝和请求续办。实模盲测使用单独授权的临时数据与预算，独立于自动回归。秘书自主拟办可以停在方案阶段，实际执行另用隔离环境验证。

<a id="rollout"></a>
## 升级、兼容与回退

1. **先验证旧数据。** 从 [0.5.0](releases/v0.5.0.md) 的状态库最低写入版本 47、个人与工作记忆 3、共享知识库 2 起步。参考[上轮升级夹具](../tests/e2e/team_050_upgrade.py)用真实 0.5.0 程序生成新基线，旧夹具仍保留 0.4.0 起点。停写并核验备份。改变持久化语义时声明写入版本与旧写入者保护。
2. **增量开放。** 先服务端记录与能力声明，再接工具、终端和适配器。旧私聊、共享消息、旧草案与私信各守原受众。不能确认新私聊能力时保留草稿并说明升级要求，不回退成共享发送。显式 `/project` 只进入管理或指定共享视图，不能重绑首页。保留 `--legacy` 和显式高级入口。
3. **逐项停用。** 对话、拟办、自动续办、宿主转交可分别停止新增调用。出现错投、越权、重复收费或重复执行时立即暂停受影响路径，核对在途步骤、已有凭据与真实外部结果。继续提供只读回执与未决项。撤权后不得借恢复流程重获权限。
4. **隔离还原。** 同版本优先关闭问题能力并修复。跨格式回退在独立目录按[恢复指南](recovery.zh-CN.md)演练，核对备份后的新增动作，再决定接管。禁止旧程序直接写不兼容的新库。最终更新对话、私信、秘书和宿主指南，明确已验证的可用范围。
