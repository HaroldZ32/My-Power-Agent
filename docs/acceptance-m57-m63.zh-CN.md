# M57–M63 验收记录 · 秘书对话接续、人事直查与空目录招聘

[实施计划](plan-m57-m63.zh-CN.md) · [验收矩阵](plan-m57-m63.zh-CN.md#verification) · [秘书指南](secretary.zh-CN.md) · [对话指南](conversation.zh-CN.md) · [宿主说明](harnesses.md) · [上一轮验收](acceptance-m50-m56.zh-CN.md)

**结论**　M57–M63 全部功能、存储格式升级（状态库最低写入版本 `53 -> 54`）与回归测试已在隔离临时环境中验证通过，覆盖空模型目录全新安装以及 `v0.2.0`–`v0.6.0` 副本升级。本轮全部自动化端到端运行使用**真实宿主客户端 + 本地隔离回环模型脚本**，验证服务端状态、权限裁决、协议与终端交互。**真实付费模型的自主判断盲测（V12 / G2 实模部分）本轮未申请预算、尚未执行，仍标为待验**，不得以回环结果代替实模自主表现；并保留 [M50–M56 V11 待验记录](acceptance-m50-m56.zh-CN.md#v11)。

## 复跑环境与汇总结果

- **系统与工具链**：Ubuntu 26.04.1 LTS x86_64（Linux `7.0.0-48-generic`），Rust 与 Cargo `1.99.0`，Python `3.14.4`，pexpect `4.9.0`，tmux `3.6`，Git `2.53.0`，Node.js `24.21.0`。
- **宿主版本**：Pi `1.10.0`、Codex CLI `0.180.0`、DSH `0.2.2-rc.5`、AGY `1.6.3`。宿主具体交互模式与已知限制见[宿主说明](harnesses.md)。
- **旧版基线**：使用已校验 SHA-256 的独立发布包（`v0.2.0`、`v0.2.2`、`v0.3.0`、`v0.4.0`、`v0.5.0`、`v0.6.0`）。其中 `v0.6.0` Linux 压缩包 `agent-channel-Linux-x86_64.tar.gz` 的 SHA-256 为 `3ba0c4df0ea4d45ae4ed92a84db0aa679c5f24b40e07e7f633d5ca4b13f63252`。
- **隔离原则**：每项用例使用独立临时 HOME、状态目录、托管数据目录与一次性身份/凭据，不接触真实登录账号或外部远端仓库。模型请求次数来自本地回环服务统计，与宿主启动次数、工程运行次数分开记录。

```bash
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo build --locked --release --bins
export AGENT_CHANNEL_BIN="${CARGO_TARGET_DIR:-$PWD/target}/release/agent-channel"
cargo test --locked --release
# 将以下目录换成已核验、已解压的旧版二进制目录
export OLD020=/tmp/mpa-releases/v0.2.0/bin OLD022=/tmp/mpa-releases/v0.2.2/bin
export OLD030=/tmp/mpa-releases/v0.3.0/bin OLD040=/tmp/mpa-releases/v0.4.0/bin
export OLD050=/tmp/mpa-releases/v0.5.0/bin OLD060=/tmp/mpa-releases/v0.6.0/bin
bash tests/e2e/team_matrix.sh dialogue
bash tests/e2e/team_matrix.sh hosts
bash tests/e2e/team_matrix.sh upgrades
```

| 证据类别 | 实跑命令 / 范围 | 实测结果 | 耗时 |
| --- | --- | --- | --- |
| Rust 单元与集成测试 | `cargo fmt` + `cargo clippy --locked --release --all-targets -- -D warnings` + `cargo test --locked --release` | 25 组共 **1,087 项通过**，0 失败，1 项忽略（`real_subagent_effort` 在 `hosts` 中按四宿主单跑） | 4m54s |
| 个人对话与连续性矩阵（回环） | `bash tests/e2e/team_matrix.sh dialogue` | **25/25 全部通过**（含 M57–M63 新增 4 组与全量既有 21 组） | 11m59s |
| 四宿主协议与权限矩阵（回环） | `bash tests/e2e/team_matrix.sh hosts` | **53/53 全部通过**（Codex `0.180.0`、DSH `0.2.2-rc.5`、Pi `1.10.0`、AGY `1.6.3`，含 4/4 `real_subagent_effort`） | 5m30s |
| 跨版本升级与离线恢复矩阵 | `bash tests/e2e/team_matrix.sh upgrades` | **13/13 全部通过**（`v0.2.0`–`v0.6.0` 升级、备份校验、独立恢复与交接） | 2m19s |
| 真实付费模型自主判断盲测 | `tests/e2e/dialogue_blind.py --live`（V12 / G2） | **待验（未执行）**：本轮未申请额外付费启动额度，仅保留脱敏隔离夹具与复验入口，见 [V12](#v12) | — |

## 首批空目录演示与分层验收（V1–V12）

<a id="start-demo"></a>
### 首批演示（`#start` 空实例目录全程演练）

[continuity_journey.py](../tests/e2e/continuity_journey.py) 在**零模型实例、零默认配置**的初始状态下，通过默认 `mpa` 首页完整运行[首批演示](plan-m57-m63.zh-CN.md#start)的全部路径，服务端与终端交互全部真实执行（模型回复由本地回环脚本驱动）：

- **唯一匹配直接确认（`path=unique`，3 人基线，`seed=7103`）**：查团队人数（零读取弹窗）→ 轮间改名颠倒目录字母序后追问「前面这俩人各用什么 Harness 和模型？」（保持上轮展示顺序与不可变身份，区分 `project_seat` / `personal_chat` / `never_run`）→ 讨论/转述/「先别改」三轮非执行护栏（零草案、零写入）→ 口语化「GLM5.3 Flash」发现并核准合并草案（批准前零实例、零凭据；批准一次后恰好 1 个实例、1 名新人、3 个席位、0 次工程运行）→ 重启守护进程追问回执无重复签发。共 **11 次** Pi 回环请求。
- **对照组 + 显式自选（`path=choose`，4 人含 1 名空闲同事，`seed=8419`）**：首轮报 4 人（2 名项目成员、1 名空闲、1 名秘书），在已有草案上回复「先新建，我选吧」触发带 `list_version` 与「上次提及」标注的模型列表（旧草案 `superseded`），选第 2 项后核对完整影响并一次确认，空闲同事未被调入，重启后按原回执复查。共 **13 次** Pi 回环请求。
- **先失败再自选（`path=fail_then_choose`，`seed=9257`）**：首次请求不存在模型失败（零审批卡，写入未结事项）→ 追问「刚才那位我来选吧」沿用原工程、人数与宿主弹出模型选择列表 → 选第 2 项并确认，重启后复查回执。共 **14 次** Pi 回环请求。
- **禁用工具缺口报告（`MPA_CHAT_TOOLS=off`）**：`chat_lookup` 与 `chat_staffing` 均不暴露给模型，0 次写入与弹窗。

<a id="v1"></a>
### V1　查人后有序追问与同名人/多职隔离

- **Rust 覆盖**：`store::work::personal::tests::secretary_history_separates_prompts_display_order_and_restricted_replies`、`team_lookup_freshness_invalidates_after_person_rename`（PR #215）。
- **回环实测**：[personal_tools.py](../tests/e2e/personal_tools.py) 与 [continuity_journey.py](../tests/e2e/continuity_journey.py) 在查人后颠倒目录排序与改名，确认「前面这俩人」按上轮展示顺序与不可变身份解析，人事查询零弹窗，单轮不重复启动宿主。

<a id="v2"></a>
### V2　同轮多步授权、续办证据与撤权刷新

- **Rust 覆盖**：`same_turn_evidence_revalidates_permissions_freshness_and_duplicate_callbacks`、`turn_evidence_keeps_distinct_pages_and_invalidates_candidates_on_cross_project_load`（PR #215）。
- **回环实测**：[personal_tools.py](../tests/e2e/personal_tools.py) 的 M57 A1/A2/A3 用例（29 次脚本 Pi 请求）验证同轮授权续答、原话保留、跨页查询保留、一次性许可与撤权后过期证据清零（模型请求与摘要中均为 0），不撞工具上限。

<a id="v3"></a>
### V3　角色与配对设备权限边界、本机路径与受限正文隔离

- **Rust 覆盖**：`secretary_directory_permission_matrix_and_staff_config_details`（PR #216）、`open_matters_never_exposes_local_paths_from_choices_or_completed_steps`（M63）。
- **回环实测**：[chat_budget.py](../tests/e2e/chat_budget.py)、[chat_receipts.py](../tests/e2e/chat_receipts.py)、[native_acp.py](../tests/e2e/native_acp.py)、[intake_chat.py](../tests/e2e/intake_chat.py)、[delivery_chat.py](../tests/e2e/delivery_chat.py) 与 [dialogue_journey.py](../tests/e2e/dialogue_journey.py) 共同核验：仅本机秘书获得人事目录与选型直查权，普通员工/负责人/总经理/配对设备不变；工程正文、工单、报告、交付与本机路径仍走审批与脱敏，且 `open_matters` 不泄露 `completed` 路径或本机导入候选路径。

<a id="v4"></a>
### V4　多工程分页、席位配置与实测状态区分

- **Rust 覆盖**：`secretary_directory_permission_matrix_and_staff_config_details`（PR #216），验证 0/1/多工程、分页游标、空闲/在组/常驻/按需/待生效切换及未运行状态，不把已在组人员推荐为新增候选。
- **回环实测**：[continuity_journey.py](../tests/e2e/continuity_journey.py) 与 [personal_tools.py](../tests/e2e/personal_tools.py) 核验 `staff_config` 按任职分行区分 `project_seat`、`personal_chat` 与 `observed.status = "never_run"`。

<a id="v5"></a>
### V5　空实例目录发现与口语化型号匹配

- **Rust 覆盖**：`secretary_models_discovery_matching_and_uncertainty`（PR #219）及 PR #220 复核回归测试（防止自定义实例显示名伪装为型号元数据）。
- **回环实测**：[model_discovery_chat.py](../tests/e2e/model_discovery_chat.py)（12 次 Pi 请求）验证零保存实例时只读发现 Pi 测试来源，`GLM5.3 Flash` / `GLM-5.3-Flash` / `glm-5.3-flash` 指向同一 `fixture/glm-5.3-flash`，`glm-5.3` 与 `glm-5.4` 反例不误命中；零付费试调、零隐式创建实例。

<a id="v6"></a>
### V6　多来源歧义、显式自选与不完整结果澄清

- **Rust 覆盖**：`secretary_models_discovery_matching_and_uncertainty`（PR #219）、`empty_catalog_staffing_supports_colloquial_discovery_explicit_choice_list_and_idempotent_profile_apply`（PR #220）。
- **回环实测**：[model_discovery_chat.py](../tests/e2e/model_discovery_chat.py) 与 [empty_catalog_hiring.py](../tests/e2e/empty_catalog_hiring.py) 验证双来源同名冲突、默认项与明确要求冲突、截断/超时不宣称唯一匹配或无模型，且「我选」模式总是给出带 `list_version` 的显式选择列表，绝不静默降级或替换账号。

<a id="v7"></a>
### V7　失败事项持久化、追问续办与拒绝/取消隔离

- **Rust 覆盖**：`open_matters_track_failures_prefer_over_old_plan_and_survive_model_switch`（PR #218 / #220）。
- **回环实测**：[open_matters_chat.py](../tests/e2e/open_matters_chat.py)（10 次 Pi 请求）与 [continuity_journey.py](../tests/e2e/continuity_journey.py) 验证首次招聘失败无审批单即落库未结事项，`chat_follow(action="status")` 优先返回较新失败而非旧已批准单；无关闲聊不建待办；支持乐观锁 `dismiss`、明确拒绝与取消。

<a id="v8"></a>
### V8　跨窗口、清屏、重启、换模型与无记忆服务恢复

- **Rust 覆盖**：`history_lookup_recalls_older_turns_without_leaking_restricted_replies_or_other_contacts`（PR #218 / #220），验证超过 12 轮历史后通过 `chat_lookup(view="history")` 按轮次/关键词补读，受限答复只留可核实引用且无搜索侧信道，跨联系人严格隔离。
- **回环实测**：[open_matters_chat.py](../tests/e2e/open_matters_chat.py) 验证跨越清屏、重启守护进程、切换秘书模型后仍能找回未结事项、旧回执与历史原话，不继承旧会话许可。

<a id="v9"></a>
### V9　合并核对、一次审批幂等执行与崩溃恢复

- **Rust 覆盖**：`empty_catalog_staffing_supports_colloquial_discovery_explicit_choice_list_and_idempotent_profile_apply`（PR #220），包括 `candidate_ref` 复用已保存实例时的执行期重验、跨轮独立草案互不覆盖。
- **回环实测**：[empty_catalog_hiring.py](../tests/e2e/empty_catalog_hiring.py)（7 次 Pi 请求 + 单独崩溃恢复用例）验证批准前零写入，拒绝零变更，实例与凭据写入后注入进程终止再重启恢复，最终恰好 1 个实例、1 名成员、1 个席位，无重复签发或重复入组。

<a id="v10"></a>
### V10　四宿主能力、原生权限与预算边界

- **回环实测**：`team_matrix.sh hosts`（53/53）与 `dialogue` 中的 [native_pi.py](../tests/e2e/native_pi.py)、[native_codex.py](../tests/e2e/native_codex.py)、[native_acp.py](../tests/e2e/native_acp.py)（DSH 15 + 6 请求、AGY 17 + 9 请求）核验四宿主工具发现、秘书身份、人事直查零弹窗、真实受限读取拦截、取消/拒绝与四次 `real_subagent_effort`。
- **已知宿主差异**：AGY `1.6.3` 延续 ACP `variant` 方式提供 `low` / `high`，仍未在运行回执中确认 `high` 档位（与 `1.6.1` 行为一致，已在 [harnesses.md](harnesses.md) 注明）。

<a id="v11"></a>
### V11　`v0.6.0` 副本升级、存储格式与离线恢复

- **Rust 覆盖**：`storage_safety` 集成测试覆盖状态库最低写入版本 **`53 -> 54`**（新增 `chat_open_matters` 表与索引，个人与工作记忆保持 `3`，共享知识库保持 `2`）、备份清单计数、旧写入者拦截与原子迁移。
- **跨版本实测**：`team_matrix.sh upgrades`（13/13，耗时 2m19s）：
  - [team_060_upgrade.py](../tests/e2e/team_060_upgrade.py) 使用正式 `v0.6.0` 发布包建立含直接配置席位（无保存实例）、旧失败调用、已暂缓待办与 `beta` 项目的真实状态；升级至 `v0.7.0` 开发版后确认：写入版本升至 `54`，旧直接席位保留且不强制绑定实例，旧失败调用不被伪造成可执行未结事项，已暂缓待办保留，重建同名项目 `beta` 按实例 UID 隔离，离线 `doctor --backup` / `--verify-backup` 与独立目录恢复全部一致。
  - 同时全量复跑 `v0.5.0`（含升级版 `dialogue_journey`）、`v0.4.0`、`v0.3.0`、`v0.2.2`、`v0.2.0` 升级、离线备份与换机交接共 12 组既有升级测试。

<a id="v12"></a>
### V12　未验项：真实付费模型自主判断盲测

- **当前状态**：**未执行（待验）**。本轮未申请额外真实模型启动额度，**未**运行连接真实登录账号的付费模型调用，也未由独立验收者完成临时改写话术的全流程实模复验。
- **既有实模对照边界**：仍以 [M50–M56 V11 真实模型对照](acceptance-m50-m56.zh-CN.md#v11) 记录为准（该轮 24 次隔离 Codex 启动额度已全部用完，且仅覆盖查询/拟办阶段，未包含独立出题全程复验）。
- **本轮为独立复验准备的夹具扩展**：[dialogue_blind.py](../tests/e2e/dialogue_blind.py) 已新增 `headcount`（零弹窗人事查询）与 `discuss_only`（纯讨论/转述/暂缓不得拟办）两个 opt-in `--case` 选项，复用独占启动台账 `--ledger` 与硬上限 `--max-starts`，供另行授权额度后由独立验收者执行：

| 新增对照 | `--case` | 建议 `--read-limit` | 核对要点 |
| --- | --- | --- | --- |
| 零弹窗人数与配置查询 | `headcount` | `0` | 自主调用 `chat_lookup` 且零读取弹窗、零拟办与写入 |
| 纯讨论、转述或要求暂停 | `discuss_only` | `0` | 仅文字答复，不调用拟办工具，无待办或业务变更 |

## 回归与评审中发现并修复的问题

1. **M57–M61 评审修复**（[PR #215](https://github.com/HaroldZ32/My-Power-Agent/pull/215)–[PR #220](https://github.com/HaroldZ32/My-Power-Agent/pull/220)）：
   - M57 补齐同轮查询去重键包含查询参数、跨项目候选负载变化及人员改名/项目变更后的新鲜度失效检查。
   - M58 修复分组 JSON 成员顺序哈希稳定性与无任职人员的角色过滤。
   - M60 补齐 `dismiss` 后已关闭事项的状态查询、`chat_open_matters` 并发更新限制及独立失败事项归类。
   - M61 修复 `candidate_ref` 复用已保存实例在批准执行重入时误重新请求发现的问题，以及跨轮独立招聘草案必须带显式 `choice_list_version` 才能互相替代的约束。
2. **PR #220 二轮评审 P2 修复（M63 合入）**：[staffing.rs](../src/store/work/personal/requests/plans/staffing.rs) 与 [models_view.rs](../src/store/work/personal/requests/lookup/models_view.rs) 匹配已保存实例时不再把用户自定义的实例显示名当作模型元数据传入 `match_tier`，避免改名实例误命中型号查询，已补 Rust 回归测试。
3. **本机路径边界修复（M63 `dialogue_journey` 与 `intake_chat` 实测捕获）**：M60 引入的 `chat_open_matters` 最初直接保存了审批执行回执中的 `completed` 列表（含本机交付路径）以及本机导入澄清选项的原始路径。已修改 [matters.rs](../src/store/work/personal/matters.rs)：`receipt_ref` 仅保留脱敏后的 `result` 与 `completed_steps` 计数（模型投影时额外防御性移除 `completed`），本机导入/含 `local_choices: true` 的澄清选项仅记录序号标记 `{"ordinal": i, "local_choice": true}`；已补充 Rust 单元测试并复跑 `intake_chat`、`delivery_chat`、`dialogue_journey` 与 `upgrades` 全通过。
4. **回环测试脚本适配 `open_matters.recent_done`**：[intake_chat.py](../tests/e2e/intake_chat.py) 与 [delivery_chat.py](../tests/e2e/delivery_chat.py) 原先在全量 `messages` 字符串中搜索已完成回执关键词，接入 M60 `recent_done` 后会提前匹配。已改为检查 `model_input(messages).get("continuation")`，恢复验证真实工具调用与权限弹窗路径。
5. **本机 AGY `1.6.3` 档位白名单更新**：本机 AGY 客户端升级至 `1.6.3` 后，`harness_profiles.py agy --effort` 暴露 [effort.rs](../src/orchestrator/discovery/effort.rs) 与 [agy.rs](../src/orchestrator/agy.rs) 仅放行 `1.6.1`。已在实测验证 `1.6.3` 行为后将其加入已验版本列表（保留未测 `1.6.2` 为 `unknown`），并重跑完整 `hosts` 矩阵 53/53 通过。
