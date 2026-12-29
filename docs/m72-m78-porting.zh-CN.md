# M72–M78 候选差异去向

表中记录移植决策，未标示验证通过。旧 [#282](https://github.com/HaroldZ32/My-Power-Agent/pull/282) 保持独立。路径相对于各自版本，同名路径按来源分别核对。

## 8391c1c4 → e86b86f5

| 路径 | 去向 | 依据 |
|---|---|---|
| `src/store/work/history.rs` | 保留 · 通知 | 复核补读、授权及持久通知，分开模型输入和本机展示 |
| `src/store/work/personal/reports.rs` | 保留 · 通知 | 复核补读、授权及持久通知，分开模型输入和本机展示 |
| `src/store/work/personal/reports/audience.rs` | 保留 · 通知 | 复核补读、授权及持久通知，分开模型输入和本机展示 |
| `src/store/work/personal/reports/parked.rs` | 保留 · 通知 | 复核补读、授权及持久通知，分开模型输入和本机展示 |
| `src/store/work/questions.rs` | 保留 · 通知 | 复核补读、授权及持久通知，分开模型输入和本机展示 |
| `src/memory/config.rs` | 单列 · 记忆 | 检查初始化及恢复，记忆库版本不随邮箱升级 |
| `src/memory/store/batches.rs` | 单列 · 记忆 | 检查初始化及恢复，记忆库版本不随邮箱升级 |
| `src/store/work/personal/intent.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/intent/dispatch.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/intent/investigation.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/intent/scoped.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/requests/plans/delegation/items.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/requests/plans/delegation/items/timing.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/requests/plans/delegation/items/topics.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/requests/plans/manager/report.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/store/work/personal/write_limits.rs` | 废弃 · 语义推断 | 撤销文字分类和原话取参，改由工具参数和已验证引用承接 |
| `src/secretary/personal.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/secretary/personal/prompts.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/director/authority.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/director/coordination/scan.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/catalog.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/catalog/routing.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/dependencies.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/orders.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/recovery.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans/delegation.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans/goal.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans/manager.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans/manager/routing.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans/order.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans/order/controls.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/store/work/personal/requests/plans/project.rs` | 改写 · 交办 | 使用角色能力、按项回执、来源登记和独立续答 |
| `src/storage.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `src/storage/database.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `src/storage/restore/verify.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `src/store.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `src/store/work/migration.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `tests/fixtures/previous_writer.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `tests/storage_preflight.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `tests/work_queue/verification_inventory.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `src/admin.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/admin/activity.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/admin_client.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/composer.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/conversation.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/conversation/cards.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/conversation/targets.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/conversation/tests.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/coordination.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/people/groups/render.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/personal.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/personal/evidence.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/promotion.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/proposals.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/reading.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/requests.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/requests/plans.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/requests/plans/attribution.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/requests/plans/goal.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/requests/plans/order.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/requests/plans/project.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/requests/workplace.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/scope.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/staffing.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/staffing/view.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/understanding.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/view.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/view/composer_view.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/view/matter_progress.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/work/rows.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/console/work/tests.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/desk.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/main.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/memory.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/menu.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/bin/mpa/setup.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/desk.html` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/secretary/staffing.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/cards.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/continuity.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/delegation.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/events.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/followups.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/overview/stages.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/routing.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/routing/scheduling.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/store/work/secretary/staffing.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/tui/probes.rs` | 改写 · 多端 | 保留展示和兼容读路径，切换显式表单、版本及授权校验 |
| `src/orchestrator/host.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/orchestrator/host/native.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/orchestrator/work.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/admission.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/composition.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/environment.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/models.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/planning.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/promotion.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/protocol.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/resident.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/runs.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `src/store/work/workspace/appointments.rs` | 改写 · 执行 | 逐条验证权限、计划、运行、交付边界，禁止引入默认放权 |
| `README.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `README.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/acceptance-m72-m78.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/agent-liveness.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/autonomous-work.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/autonomous-work.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/autonomy-fixtures.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/continuity.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/conversation.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/delivery.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/harnesses.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/local-execution.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/manager-coordination.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/memory-api.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/people.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/plan-m72-m78.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/recovery.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/roadmap-m72-m78.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/roadmap.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/secretary-actions-m64-m70.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/secretary.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/storage-preflight.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/work-interactive.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/work-overview.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/workflows.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `src/store/work/personal/tests/action_matrix.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/order_reports/authorization.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/order_reports/waits.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/dependencies.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/dependencies/english.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/dependencies/ordinals.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/recovery_between_items.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/report_followup.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/scoped_requests.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/scoped_requests/completion_reports.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/write_limits.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/dispatch_replay/write_limits/children.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/order_hold.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `src/store/work/personal/tests/secretary_progress/wording.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/control_plane/conversation.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/cross_harness_switch.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/delivery/plan.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/action_matrix.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/action_matrix_timeout.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/agy_loopback.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/assignment_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/autonomous_journey.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/autonomous_upgrade.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/autonomy_lab_test.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/autonomy_legacy.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/autonomy_notifications.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/autonomy_terminal.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/baseline_r01_r12.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/communication_parity.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/continuity_journey.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/coordination_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/delivery_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/dialogue_journey.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/dispatch_replay.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/empty_catalog_hiring.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/first_project.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/goal_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/hiring_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/home_dependencies.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/home_order_answer.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/home_review.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/intake_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/intent_references_matters_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/legacy_order_result.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/live_home.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/live_team.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/long_order.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/m71_operations.json` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/mail_fairness.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/manager_boundaries.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/manager_handoff.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/manager_routing.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/matter_recovery.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/matter_upgrade.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/meeting_entrypoints.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/meeting_upgrade.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/order_cancel_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/order_dispatch.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/order_results.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/order_scheduling_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/personal_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/plan_lab.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/plan_lab_test.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/publish_goal_parity.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/queue_clear_chat.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/retired_surfaces.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/roadmap_lab.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/secretary_cards.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/secretary_multi_drafts.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/secretary_understanding.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/team_050_upgrade.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/team_060_upgrade.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/team_070_upgrade.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/team_matrix.sh` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/terminal_theme.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/v27_harnesses.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/v27_harnesses_test.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/work_overview.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/workbench_upgrade.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/workspace_journey.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/exec_git_mcp.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/memory/budgets.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/work_queue/dispatch.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/work_queue/meetings.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/work_queue/projects.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/work_queue/scope.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/work_queue/secretary_dispatch.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/work_queue/secretary_dispatch/scheduling.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/work_queue/staffing.rs` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |

## e86b86f5 → 9395cfd4（含合并共九次提交）

| 路径 | 去向 | 依据 |
|---|---|---|
| `src/memory/store.rs` | 单列 · 记忆 | 检查初始化及恢复，记忆库版本不随邮箱升级 |
| `src/memory/store/initialization.rs` | 单列 · 记忆 | 检查初始化及恢复，记忆库版本不随邮箱升级 |
| `src/storage/database.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `tests/storage_preflight.rs` | 改写 · 写入器 | 保留旧单清点与故障证据，替换实验 58 升级链 |
| `AGENT.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/autonomous-work.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/autonomous-work.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `docs/storage-preflight.zh-CN.md` | 改写 · 文档 | 保留原目标及历史，按实际入口和同版证据更新 |
| `tests/e2e/legacy_order_result.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |
| `tests/e2e/secretary_recheck.py` | 改写 · 联合验收 | 保留结构断言和时序检查，固定语句不能作为本机会话证据 |

## 未提交的四组试验

保留原始补丁供审阅，均不直接套用。根树中的规则与修订计划单独同步，原计划和两份路线图与 develop 核对。

### compat @ 00a530b0

改写。显式表单和聊天输入分开，保留操作入口。

- `src/bin/mpa/console.rs`
- `src/bin/mpa/console/answers.rs`
- `src/bin/mpa/console/briefing.rs`
- `src/bin/mpa/console/briefing/actions.rs`
- `src/bin/mpa/console/composer.rs`
- `src/bin/mpa/console/conversation.rs`
- `src/bin/mpa/console/conversation/cards.rs`
- `src/bin/mpa/console/coordination.rs`
- `src/bin/mpa/console/direct.rs`
- `src/bin/mpa/console/intake.rs`
- `src/bin/mpa/console/models/redirect.rs`
- `src/bin/mpa/console/proposals.rs`
- `src/bin/mpa/console/proposals/drafts.rs`
- `src/bin/mpa/console/requests.rs`
- `src/bin/mpa/console/requests/workplace.rs`
- `src/bin/mpa/console/staffing.rs`
- `src/bin/mpa/console/staffing/recommendations.rs`
- `src/bin/mpa/console/view.rs`

### k @ 9395cfd4

改写。按角色与受众提供工程引用，核权不依赖文字分类。

- `src/secretary/personal.rs`
- `src/store/work/director/authority.rs`
- `src/store/work/personal.rs`
- `src/store/work/personal/requests.rs`
- `src/store/work/personal/requests/lookup.rs`

### scope @ 00a530b0

改写。用闭合操作类型和工程实例替代任意 JSON 预览。

- `src/secretary.rs`
- `src/secretary/conversation.rs`
- `src/secretary/intent.rs`
- `src/secretary/intent/follow_up.rs`
- `src/secretary/proposal.rs`
- `src/secretary/proposal/interpret.rs`
- `src/store/work/meetings.rs`
- `src/store/work/protocol.rs`
- `src/store/work/secretary.rs`
- `src/store/work/secretary/cards.rs`
- `src/store/work/secretary/conversation.rs`
- `src/store/work/secretary/delegation.rs`
- `src/store/work/secretary/routing.rs`
- `src/store/work/secretary/routing/scheduling.rs`
- `src/store/work/secretary/staffing/proposals.rs`
- `src/store/work/secretary/staffing/proposals/interpret.rs`
- `src/store/work/secretary/staffing/proposals/resolve.rs`

### wb @ 00a530b0

废弃。移除原文判断时必须补齐业务项与调用来源绑定。

- `src/store/dispatch.rs`
- `src/store/dispatch/tests.rs`
- `src/store/work/personal/requests/plans/delegation.rs`
- `src/store/work/personal/requests/plans/delegation/items.rs`
- `src/store/work/personal/requests/plans/delegation/items/timing.rs`
- `src/store/work/personal/requests/plans/delegation/items/topics.rs`
