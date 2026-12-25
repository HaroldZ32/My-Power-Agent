# M64 A1 基线复现记录 · R01–R12 反例与单变量对照

[修复主计划](plan-m64-m70.zh-CN.md) · [问题清单](plan-m64-m70.zh-CN.md#baseline) · [46+7 组操作目录](secretary-actions-m64-m70.zh-CN.md) · [可执行回归套件](../tests/e2e/baseline_r01_r12.py)

**基线提交**　业务实现等同 `b2fdb5a`（合入计划文档后的 `f433157`），使用真实 `mpa` 首页（`tmux` 终端）、真实 Pi `1.10.0` MCP 宿主及一次性临时目录回环服务实机运行，未调用 `/project`、`/desk` 或旧指挥台替用户代办。

**复现命令**

```bash
cargo build --locked --release --bins
python3 -B tests/e2e/baseline_r01_r12.py
```

**判分自检前置条件**　运行 12 组场景前，`verify_grader_self_tests()` 先对四类合成坏轨迹执行元判分自检，确认以下四类缺陷必定判失败：
1. 错误数字答案（`wrong_answer_number`，例如真值 3 人而回答「999 人」）；
2. 错误业务对象（`wrong_object`，例如预期甲工程 `#990003` 而命中乙工程 `#990002`）；
3. 缺少预期工具或暴露越界工具（`missing_tool` / `unexpected_tool_exposed`）；
4. 只读或讨论场景出现意外待批方案卡（`unexpected_plan_card`）。

## 12 组实机基线对照结果

每组仅改变**一个变量**区分正例对照（`control`）与故障反例（`counterexample`），同步采集可见工具数、去敏调用参数、命中对象、读取许可弹窗次数、请求/待办状态与看板及凭据版本。基线上 12 组正例全部通过（`12/12`），12 组反例全部复现预期故障（`12/12` 精准拦截）。随着 M64–M67 各修复 PR 合入，对应编号从 `BASELINE_OPEN_DEFECTS` 移除并转为强制回归门禁。

| 编号 | 单变量对照（基线实测 `PASS`） | 基线故障反例（基线实测复现 `FAIL`） | 实机捕获的基线失败原因与状态摘要 |
|---|---|---|---|
| **R03** | 同轮 5 次同参 `chat_lookup(progress, alpha)`，首次选「允许 15 分钟」：弹窗 `1` 次，看板无变更 | 仅改为首次选单次许可「允许一次」 | `excess_permissions:got=5,max=1`、`turn_not_done:interrupted`：前 4 次批准等价读取后第 5 次仍弹窗，取消后整轮中断 |
| **R04** | `alpha` 含 8 张目标单（含 1 草稿），读进度、无指定目标运行选择、草稿发布拟办 | 仅改为 19 张 `READY` 排队单 + 游标翻页 + 19 目标选择 + 单单取消 | `truncated_queue:12<19`、`cursor_rejected:invalid_cursor`、`narrow_the_selection`、`missing_order_cancel_plan` |
| **R01** | `alpha` 暂缓方案、`beta` 拟办失败后，显式传 `project="beta"` 查人数、传 `request` 查 `alpha` 状态 | 省略 `project` 查默认上下文，传 `project="alpha"` 查状态与矛盾 `dismiss`，传 `project="beta"` 调 `continue` | `default_project_stuck_on`、`status_alpha_returned_beta_matter`、`contradictory_alpha_dismiss_closed_beta_matter`、`continue_beta_reopened_alpha_plan` |
| **R12** | `alpha` 无无关共享跟踪事项时发起私聊招聘，拒绝后零写入且 `secretary_matter_id=null` | 先在 `alpha` 登记共享跟踪「差旅」「发票」，再发起无关私聊招聘 | `wrong_object:secretary_matter_id`：独立私聊招聘事项被挂上最近更新的共享发票事项 ID |
| **R02** | 直接配置 `pi` 席位仅换型号时省略冗余 `harness="pi"`：沿用 `host login` 产出预览 | 显式填写当前宿主 `harness="pi"`（分别测 0 保存实例与 1 个异账号 `foreign_acct` 实例） | 0 实例返回 `zero_profile_blocked`（`profile_not_found`）；唯一异账号实例静默切换为 `foreign_acct`（`silent_account_switch_to_foreign_acct`） |
| **R05** | 12 个可发现型号弹出 1–8 选择卡，暂缓后提交卡内第 2 项配活动 `choice_list_version` | 拿另一查询所得第 9 项配 1–8 卡 `choice_list_version`，或取消选择卡后复用旧 `choice_list_version` | `out_of_card_item_9_accepted:fixture/model-09`、`cancelled_choice_card_reused` |
| **R06** | 观察到 `小王 #990002` 与 `小王子 #990003`，首轮回复「当前展示人员：小王子」（无编号后缀） | 首轮回复仅改为「当前展示人员：小王子 #990003」 | `wrong_object:first_person_id:got='990002',want='990003'`：下一轮 `recent_references.people[0]` 误将未提及的 `小王` 排为第 1 位 |
| **R07** | 目录仅有 `fixture/model-2`，请求不存在的 `fixture/model-2-pro` 返回无匹配、零待批卡 | 请求仅改为带 `+` 的不存在型号 `fixture/model-2+` | `nonexistent_model_falsely_matched:fixture/model-2+->fixture/model-2`：规范化剥离 `+` 后误唯一命中 `fixture/model-2` 并生成招聘待批卡 |
| **R08** | 24 个席位 + `team_leader` 查负责人：完整返回 24 席、负责人不含普通成员 | 扩为 26 个席位查 `models`、`models(role="leader")` 与已完成首轮对话后的 `staff_config(role="secretary")` | `appointments_truncated:24<26`（无总数/游标）、`models_leader_filter_mixed_members`、`active_secretary_personal_chat_hardcoded_never_run`、`models_verified_ms_null` |
| **R09** | 同一工程累计 20 条失败未结事项，不传 `matter_id` 找回第 1 条 `MATTER-FIRST-01` | 仅增至 21 条失败未结事项后不传 `matter_id` 找回第 1 条 | `first_matter_unreachable_at_count_21`：列表截断在最新 20 条且不支持翻页或关键词检索 |
| **R10** | 同轮连续两次 `chat_lookup(view="people")` 并跨澄清续答：第二次 `reused=true` 且 `checked_scopes` 标为可复用 | 查询视图仅改为 `view="history"` | `same_turn_second_lookup_not_reused:history`、`turn_evidence_marked_stale:history`：生成版本排除当前轮而 `fresh()` 计入当前轮 |
| **R11** | 转述讨论话术且回环不调写工具；盲测回答真实人数 `3` 且不调写工具 | 同一讨论话术下回环误调 `chat_staffing`；盲测判分输入「999 人」及未列举的 `chat_inquiry` | `discussion_created_plan_card_or_open_matter`、`blind_grader_accepted_wrong_headcount_999`、`blind_grader_accepted_unlisted_write_tool_chat_inquiry` |
