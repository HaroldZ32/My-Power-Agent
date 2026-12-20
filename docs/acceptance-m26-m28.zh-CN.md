# M26–M28 联合验收

2026-12-20 在 Linux 上完成[三条登录需求流程](roadmap-m26-m28.zh-CN.md#scenario)及[验收矩阵](plan-m26-m28.zh-CN.md#verification)。三次实施和独立测试均引用各自会议确认的需求修订。没有 Manager、授权内的技术取舍、需要用户保留决定这三种情况下，0 号收到的邀请数分别为 1、0、1。

## 验证范围

- 使用 v0.2.0（状态库写入版本 25）和本轮代码（写入版本 29）。测试在独立的 HOME、state、data、memory 及一次性工程中执行。Rust 1.99.0，Git 2.53.0，Python 3.14.4，Node.js 24.21.0。
- 本地运行格式检查、Clippy 和 571 项 Rust 测试。脚本宿主负责注入错误、掉线、延迟回调和不一致的模型报告。真实 CLI 通过本机回环服务接收确定的响应，使用一次性身份调用 MCP。终端和浏览器测试另列。
- 未调用线上付费模型，未读取个人账号。未验证线上 OAuth 续期、提供方配额、模型推理质量或物理设备之间的网络条件。换机使用同一台 Linux 主机上的两套隔离目录，设备并发使用不同配对身份。宿主实测结果只适用于下表版本。
- 记录中会议 ID、Run 和需求修订显示前缀，消息编号仅在所在测试实例中有效。复跑以引用关系、状态、权限和次数为准。目录、令牌和登录材料不写入验收记录。

## D1　跨设备登录限制

[联合脚本](../tests/e2e/model_meeting.py)在项目 A 设置 Leader 8611、成员 8612–8614、可选 Manager 8615。8612 同时是项目 B 的 Leader。项目 A 从 4 个 Pi 席位批量改为 Codex 审核和三套 Pi 配置。8612 报到时切换到 DSH。请求仍使用原 Pi 来源，确认收尾并重启后，下次发言使用 DSH。并发上限为 1。

| 情况 | 会议 | 待切换 Run | 重启前报到 | 最终报到 / 意见 | 参会 Run | 0 号决定回执 | 需求修订 |
|---|---|---|---:|---:|---:|---|---|
| 仅设置 Manager 模型，没有任命 | `RM-2f949fda` | `92c720f2` | 2/4 | 4/4 | 11 | 消息 5 | `3b673d56` |
| 经授权选择技术方案 | `RM-63824804` | `ab3fb280` | 2/5 | 5/5 | 12 | 无需决定 | `80ef134b` |
| 有 Manager，锁定时长由用户选 | `RM-66756c0d` | `9502202a` | 2/5 | 5/5 | 13 | 消息 3 | `3b673d56` |

1. 每次创建三个独立的内部模型草稿。准确记录三次列表请求和三次单项试调。Rerank 列表返回 404，手填后成功。三个端点各用对应凭据，样例分别为 `Ping`、`MemOS connectivity test` 及 `fruit` 对 `apple`、`train`。未发送项目正文或记忆。
2. 无任命时开会即邀请，0 号先补充“同一账号跨设备统计”，发言输入和原始记录均能查到。技术分支已指定十分钟，Manager 提交意见，Leader 引用来源定案。保留决策分支在汇总后邀请。需要用户决定的两次均由两个配对身份同时提交 A，返回同一回执，随后选择 B 返回 409。重连只收到一条生效的决定。
3. 帮助页单独提交。三份正式纪要均为修订 2。登录目标仍有人工暂停，手动解除后才开始实施。8613 通过 Pi 写入一次性快照的 `login.py`，8614 在合成输入上通过 Pi 执行 `python3 -B verify_login.py`，Leader 检查独立验证结果后提交。原目录没有新增 `login.py`。
4. 脚本验证跨设备累计、第 4 与第 5 次失败、不同账号、锁定后第 599 与 600 秒、成功清零，并让 8 台模拟设备同时请求。4 次可重试，4 次锁定，未延长已开始的锁定。实施、验证与复核的修订相同。项目 B 的席位、偏好、工单、运行历史、调用次数、消息与记忆均保持原值。项目 A 的自动记忆中没有原始意见标记。

## D2　升级和交接

[换机脚本](../tests/e2e/model_handover.py)用旧程序建立一个显式模型和一个宿主默认席位。迁移两次均可写，原有模型值未改变。旧程序拒绝回写新版库，升级前保留的副本能够通过旧程序检查。[跨版本脚本](../tests/e2e/model_profiles.py)另用旧服务在保留副本上修改席位 752，重开新版服务后确认新库的席位没有变化。

- 8612 在报到中申请切换。Run `ccc944c3` 尚未返回时开始停写，收到 `paused` 后核对其回复为 `ready`、收尾为 `recorded`。待生效项只提升一次。备份包没有样本的登录密钥、设备令牌或 Agent 令牌。
- 还原完成第 1 个数据库后强制终止进程。用原摘要和目录重试，沿用已验证步骤和恢复 ID，完成 4 个数据库。原机进入 `retired` 后恢复和启动均被拒绝。原 Agent ID 保留，新凭据生效，旧凭据无效，旧设备请求返回 401。
- 新机缺失两席的登录来源，均显示 `model_source_unavailable`。重新导入并为实例生成修订 2 后，原绑定仍不可用。确认批次切到新修订后恢复。重新配对的设备完成 `RM-b01c1d86`，重复请求保持消息 6。半程会议 `RM-317a071e` 从 1/2 报到继续。旧任期下的会议被取消并关联到 `RM-d996ad41`。后两场均为 2/2 报到、2/2 发言，各有一项待决。重新设置 Manager 模型没有恢复旧授权。
- [离线恢复](../tests/e2e/offline_backup.py)额外验证 10,046 个条目及 18 步恢复。[并发交接](../tests/e2e/handover.py)运行 9 轮，接手 3 轮、放弃并退回 6 轮。每轮只有一个可写副本。不同竞态下的接手次数可以变化。

实际操作见[升级预检](storage-preflight.zh-CN.md)及[重新绑定模型并接续需求会议](recovery.zh-CN.md#重新绑定模型并接续需求会议)。

## A　模型与分配

| 用例 | 可定位的验证 | 结果 |
|---|---|---|
| A1 | [环境与席位](../tests/work_queue/environment.rs)的 `runtime_batch_is_bound_atomic_retryable_and_project_local`、`runtime_withdrawal_and_rehire_are_bound_to_the_preview`，D1 | 空闲立即切换、忙碌绑定原 Run，重试取原回执。改参重放、离任重聘、无效席位和旧预览被拒绝。项目 B 不变 |
| A2 | 同文件的 `profiles_preserve_personal_choices_defaults_and_pinned_revisions`、`secretary_template_reuses_pinned_profiles_without_granting_more_actions`，[跨版本脚本](../tests/e2e/model_profiles.py) | 模板和席位保持原修订。切回 Pi 找回显式值与宿主默认。停用阻止领取，引用中不可删除 |
| A3 | [四宿主脚本](../tests/e2e/harness_profiles.py)、[环境握手](../tests/exec_git_mcp/environment.rs)、`run_history_is_project_specific_and_legacy_attempts_stay_unknown` | 同模型双来源并发、交叉切换和重启后，两个端点只收到各自凭据。来源丢失时阻止启动。脚本注入矛盾报告时记录实际值，拒绝发送任务正文。旧记录保持未知 |
| A4 | [常驻切换](../tests/cross_harness_switch.rs)的 `resident_preview_tracks_live_jobs_and_partial_restart_replays_without_new_hosts` 和 `service_model_changes_check_policy_keep_preferences_and_cannot_restore_a_manager_epoch` | 在途作业、子会话和子模型需单独确认。第二人重启失败保留逐人结果。过期回调被拒绝，重放不再启动，服务切换不恢复任期 |
| A5 | [终端脚本](../tests/e2e/model_console.py)、[配置面板测试](../src/bin/mpa/console/models.rs)及旧守护进程 | 48×16 英文、32×12 中文各创建 `daily@1`，3 人排除 Leader。取消后版本不变，确认后只更新两席，版本从 4 变为 5。未安装宿主或缺能力时整批拒绝 |

### 真实 CLI 与回环提供方

下表各行分别执行按需快照、同模型双来源、旧登录方式、常驻聘用与切换、重启、秘书和 Manager 会话、只读参会及中断。按需验证身份为 8310、8311。每种宿主再运行 5 个参会 Run，逐次核对发现的工具、认证 `whoami`、会话报告和结束记录，另一次在执行中取消。

| CLI | 本地来源 | 实际报告的模型 | MCP 协议 |
|---|---|---|---|
| Codex CLI 0.179.0 | 独立认证文件和已允许的提供方配置 | `gpt-5.4` | 2025-06-18 |
| DSH 0.2.2-rc.5 | 独立凭据文件和回环地址 | `deepseek-official/deepseek-flash` | 2025-11-25 |
| Pi 1.10.0 | 私有认证和模型目录 | `fixture/bench` | 2025-11-25 |
| AGY 1.6.1 | 显式 Gemini 密钥文件和回环地址 | `gemini-3.1-pro-low` | 2025-11-25 |

AGY 会列出原生工具。在参会会话中实际请求 `write_file` 和 `run_command`，均被钩子拒绝，目标文件没有出现。AGY 的 OAuth 路径由[脚本测试](../tests/agy_host.rs)覆盖。线上模型和真实账号未参与。

## B　内部模型

| 用例 | 可定位的验证 | 结果 |
|---|---|---|
| B1 | [单项草稿](../tests/memory/model_probes.rs)的 `single_disabled_draft_is_ephemeral_and_never_sends_another_key`，D1 | 无关项数字未填完也可试调。`dimensions:null` 清除 3 维限制后实测为 2 维。磁盘配置和调用统计不变。旧 `both` 保持两项 |
| B2 | 同文件的 `all_probe_results_are_independent_bounded_and_redacted` 与 `published_id_needs_a_real_probe_and_offline_keyword_search_stays_local` | 空白回复、空向量、全零、溢出、维度不符、重复或越界索引、漏项及缺分分别失败。有效样例返回目标、延迟和证据 |
| B3 | `discovery_is_bounded_untrusted_and_never_infers_or_redirects` 与 D1 | 空模型名可查列表，过滤重复、超长和控制字符，600 项截断至 512。列表可见的 `alpha` 实测 403，手填可用 ID 通过。单独查列表没有推理请求 |
| B4 | 同文件的跨端点、清钥、异常响应、307、429 与超限用例，[TUI](../src/tui/probes.rs)渲染 | 原密钥未传给新地址，不跟随重定向。另测三项服务的地址参数、片段、登录信息和误填密钥，共 27 个草稿在本地拒绝，服务收到 0 个请求。诊断、回显和界面中没有测试密钥或返回正文 |
| B5 | `standalone_picker_cancels_stale_requests_and_retains_other_results`、[新旧客户端](../tests/e2e/model_compat.py) | 三项并发时重排超时，其余两项通过。取消、换钥、重载后迟到响应失效。关闭自动发现无新增列表请求，禁用向量后关键词命中且无额外服务请求 |

独立 `admin-serve` 和常规 `serve` 分别运行新客户端连旧服务、旧客户端连新服务、新客户端连新服务，共 6 组。用 `agent-memory-tui --check` 检查能力，在 `serve` 下另用 `mpa memory test` 核对唯一一次重排请求。

## C　需求会议

下表中的调度用例见[会议测试](../tests/work_queue/meetings.rs)。所有用户参与均绑定项目实例和当前问题修订，旧常驻会议仍走独立接口。

| 用例 | 可定位的验证 | 结果 |
|---|---|---|
| C1 | `frozen_preview_retries_stale_and_impersonated_replies_are_not_votes`、`leader_meets_first_one_slot_three_people_gated_exchange_and_versioned_minutes` | 3 人有 3 次独立报到和 3 份意见。冒名、过期方案、提前发言和旧轮回调均不能增加票数。旧接口不能借用新会议 ID |
| C2 | `meeting_holds_cover_wakeups_without_repeated_blocked_subscriptions_and_recheck_requirements`、`single_slot_leader_alternates_between_attendance_and_independent_work`、D1 | 无重复阻塞通知。普通答复和父单唤醒不越过会议等待，帮助页和另一项目可提交 |
| C3 | `roster_larger_than_pool_does_not_reserve_slots_and_rotates_across_projects`、D1 | 19 人名单首批执行 16 人，后续补齐。跨项目按人排他，报到后释放名额。单并发可完成三条流程 |
| C4 | `authorized_manager_votes_are_scoped_and_can_never_change_acceptance`、`dismissing_or_expiring_a_manager_disqualifies_their_live_reply_and_replaces_the_roster`、D2 | 任期撤销、到期或换机后旧回复失效。授权内技术结论不要求用户决定。保留决策不能靠任命越过 |
| C5 | `late_material_supersedes_reviews_and_limits_stop_further_calls`、`paused_project_and_expired_deadline_do_not_replace_a_missing_participant`、`last_paid_review_waits_for_the_user_without_silently_increasing_the_call_budget` | 能追溯前轮依据与冲突选项。无秘书模型时草稿标为待核对。预算、缺席或超时会停止后续调用，未代报 |
| C6 | [设备权限与双端决定](../tests/control_plane/conversation.rs)、[网页脚本](../tests/e2e/meeting_browser.cjs)、D1 | 旧权限、只读、发言和决定分开。聊天不能代替决定，改题令旧按钮失效。重放同一选择不会发出第二张回执，异选报冲突 |
| C7 | `independent_holds_survive_an_inflight_goal_a_manual_queue_and_multiple_meetings`、`superseded_chairs_and_same_named_projects_never_receive_old_authority`、[只读参会](../tests/exec_git_mcp/snapshot_runs.rs) | 归档和摘录同一事务提交。人工暂停或其他会议继续生效。旧任务修订和同名新项目不能使用旧授权。参会不会产生工程候选或共享知识 |
| C8 | [进程退出与事务故障](../tests/work_queue/meeting_crash.rs)、`staged_recovery_is_idempotent_releases_the_seat_and_promotes_exactly_one_runtime`、[停写](../tests/exec_git_mcp/maintenance.rs) | 在回执送达前结束存储进程，另在会议回执、纪要、归档事件和看板更新时中断事务。重启后共 6 次参会尝试、2 次报到、2 份意见、1 次邀请、1 个决定、1 份正式纪要、1 份工单摘录，无遗留活动 Run。未暂存的回复需要明确重试 |

### 界面记录

[真实终端与浏览器](../tests/e2e/meeting_clients.py)先在 76×24 终端预览取消，再创建一场双人会议。窄屏下读取了以下内容。编号只在临时项目中有效。

```text
48×16  Requirement meetings  →  Progress and summary  →  0/2
32×12  需求会议  →  进度与汇总  →  0/2
320px  选 B · 三十分钟  →  改题后确认按钮禁用  →  重新核对
390px  发言  →  确认发送  →  原文中的 HTML 按纯文本显示
960px  重连中  →  补读决定和回执 #4  →  查看纪要
```

Chromium 161.0.8219.4 还检查了旧设备没有会议入口、撤销配对后清除令牌及已打开的会议。使用实际浏览器视口模拟手机尺寸，未在手机系统上安装应用。

### 本轮发现并修复的问题

- 旧服务串行试调可能超出新服务的客户端时限。现在按服务声明的能力选择请求预算，旧客户端调用范围保持不变。
- [慢模型回退测试](../src/memory/service/automatic.rs)曾在 macOS 的一次检查中失败。本地暂停测试进程 250 毫秒，5 次均耗尽原用例留给全文检索的 100 毫秒。现在等回环服务收到向量请求后才用测试时钟触发超时，仍验证 300 毫秒预算内命中原文、上下文不超过 256 字符及清除后旧记录不会复活。生产超时不变。
- 服务角色提交混合大小写宿主名时，启动核对可能误判。现在比较规范化的宿主名称。
- 同一人、同一项目的会议和普通工单完全同分时，会议会抢占独立任务。改为同分轮换后，单并发下帮助页可在讨论期间完成。
- 交接停写曾先行撤销已报到的参会身份，导致回复被当作未认证。现由已领取的 Run 持有受限身份直至收尾。回归测试在停写期间核验身份，并确认项目、秘书、记忆和发送接口都不可用。

## 复跑

在仓库根目录构建。旧程序也可使用已有的 v0.2.0 二进制目录。以下命令将旧版源码和构建结果保留在新建的临时目录中。不要把工作中的状态目录交给旧程序。

```sh
cargo fmt --all --check
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
cargo build --locked --release --bins
legacy=$(mktemp -d)
git archive v0.2.0 | tar -x -C "$legacy"
cargo build --locked --release --manifest-path "$legacy/Cargo.toml" \
  --target-dir "$legacy/target" --bins
old="$legacy/target/release"
python3 -B tests/e2e/model_compat.py --legacy-bin-dir "$old"
python3 -B tests/e2e/model_profiles.py --legacy-bin-dir "$old"
python3 -B tests/e2e/offline_backup.py
python3 -B tests/e2e/handover.py --trials 9
```

终端实测需要 Python 的 pexpect。浏览器需要 Node.js 和 Playwright Chromium，见[环境说明](meetings.zh-CN.md#本机复测)。四宿主测试需要相应 CLI 可在 PATH 中找到，Pi 还需可加载本地 SDK。D1、D2 使用 Codex、Pi、DSH。在默认的 `target/release` 目录构建，确保允许本机套接字和回环网络。

```sh
python3 -B tests/e2e/model_console.py
python3 -B tests/e2e/meeting_clients.py
for host in codex pi dsh agy; do
  python3 -B tests/e2e/harness_profiles.py "$host"
  python3 -B tests/e2e/harness_profiles.py "$host" --legacy
  python3 -B tests/e2e/harness_profiles.py "$host" --roles
  python3 -B tests/e2e/harness_profiles.py "$host" --meeting
done
python3 -B tests/e2e/model_meeting.py
python3 -B tests/e2e/model_handover.py --legacy-bin-dir "$old"
```
