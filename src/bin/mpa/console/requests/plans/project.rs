use super::*;

fn action_title(action: &str) -> &'static str {
    match action {
        "create" => tr("Create project", "创建项目"),
        "pause" => tr("Pause project", "暂停项目"),
        "resume" => tr("Resume project", "恢复项目"),
        "abort" => tr("Abort project", "中止项目"),
        "delete" => tr("Delete project", "删除项目"),
        "git_apply" => tr("Apply project Git branch", "执行项目 Git 分支操作"),
        "git_revoke" => tr("Revoke project Git operation", "撤回项目 Git 操作授权"),
        "git_reconcile" => tr("Reconcile project Git operation", "核对项目 Git 操作状态"),
        "version_restore" => tr("Restore project formal version", "恢复项目正式快照版本"),
        _ => tr("Project lifecycle", "项目生命周期"),
    }
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let act = text(&e["action"]);
    lines.push(action_title(act).into());
    match act {
        "create" => {
            let mode_label = if e["workspace_mode"] == "local_git_hub" {
                tr("Local Git repository hub", "本机 Git 仓库接入")
            } else if e["workspace_mode"] == "managed_snapshot" {
                tr("Empty snapshot project", "空白快照项目")
            } else {
                tr(
                    "Managed empty workspace (no external path)",
                    "受管空白工作区（无外部目录依赖）",
                )
            };
            lines.push(format!(
                "  {} {} · {}",
                tr("Project", "项目"),
                label(&e["project"]),
                mode_label
            ));
            if e["assignment_ref"].is_string() {
                lines.push(format!(
                    "  {} {} · v{} · {}",
                    tr("Assignment", "交办"),
                    label(&e["assignment_ref"]),
                    e["assignment_revision"],
                    match text(&e["assignment_intent"]) {
                        "staff" => tr("Team planning", "团队规划").into(),
                        "create" => tr("Create only", "仅建项").into(),
                        "execute" => tr("Execution requested", "请求执行").into(),
                        _ => label(&e["assignment_intent"]),
                    }
                ));
                lines.push(format!(
                    "  {} {}",
                    tr("Goal", "目标"),
                    label(&e["assignment_goal"])
                ));
                lines.push(format!(
                    "  {} {}",
                    tr("Limits", "约束"),
                    match e["assignment_limits"].as_object() {
                        Some(limits) if limits.is_empty() => tr("None", "无").into(),
                        Some(limits)
                            if limits.len() == 1 && limits.contains_key("restrictions") =>
                        {
                            label(&e["assignment_limits"]["restrictions"])
                        }
                        _ => view::visible(&e["assignment_limits"].to_string()),
                    }
                ));
                if e["manager"].is_string() {
                    lines.push(format!(
                        "  {} {} · {} {}",
                        tr("Planning recipient", "可接收规划的经理"),
                        label(&e["manager"]),
                        tr("term", "任期"),
                        e["manager_epoch"]
                    ));
                }
                lines.push(
                    if e["board_mode"] == "included" {
                        tr(
                            "  Includes a board. No hiring or work starts here.",
                            "  建项时自带看板。此处不批准聘用或开工。",
                        )
                    } else {
                        tr(
                            "  Board optional. No hiring or work starts here.",
                            "  看板需单独选择。此处不批准聘用或开工。",
                        )
                    }
                    .into(),
                );
            }
            if let Some(loc) = e["location"].as_str() {
                lines.push(format!(
                    "  {} {}",
                    tr("Local source", "本机来源"),
                    view::visible(loc)
                ));
                if e["source_summary"]["writes_source"] == true {
                    lines.push(
                        tr(
                            "  Warning: --snapshot enabled; may initialize/commit local source files",
                            "  风险提示：已启用 --snapshot，可能初始化并提交源目录文件",
                        )
                        .into(),
                    );
                } else {
                    lines.push(
                        tr(
                            "  Read-only source clone · no source writes or auto-run",
                            "  仅克隆已提交 HEAD · 不写回源目录，不默认开工",
                        )
                        .into(),
                    );
                }
            } else if e["workspace_mode"] == "managed_snapshot" {
                lines.push(tr(
                    "  Empty baseline · no work starts · review local export after version acceptance",
                    "  空白基线 · 不开工 · 验收正式版本后另行核对本机导出",
                ).into());
            } else {
                lines.push(
                    tr(
                        "  Creates isolated managed repository · no work starts on approval",
                        "  仅建立受管空白仓库与队列底座 · 批准时不开工",
                    )
                    .into(),
                );
            }
            if e["pending_staffing"].is_object() {
                lines.push(
                    tr(
                        "  Team staffing request preserved for continuation after project creation",
                        "  已保留后续组队条件，项目创建完成后接续办理",
                    )
                    .into(),
                );
            }
        }
        "pause" | "resume" | "abort" => {
            let t = &e["target"];
            let imp = &e["impact"];
            lines.push(format!(
                "  {} {} ({}) · {} → {} · board v{}",
                tr("Project", "项目"),
                label(&t["project"]),
                label(&t["instance"]),
                label(&e["before_status"]),
                label(&e["after_status"]),
                t["version"]
            ));
            lines.push(format!(
                "  {} {} · {} {} · {} {} · {} {}",
                tr("Active runs", "在途运行"),
                imp["active_runs_count"],
                tr("Open orders", "未结工单"),
                imp["open_orders_count"],
                tr("Queued READY", "排队待领"),
                imp["ready_orders_count"],
                tr("Residents", "常驻成员"),
                imp["resident_members_count"]
            ));
            if act == "abort" {
                lines.push(format!(
                    "  {} ({} {})",
                    tr(
                        "High-impact irreversible abort: stops residents, revokes session nonces, disables auto-run, and cancels unstarted open orders",
                        "高风险不可逆中止：停止常驻进程、吊销会话凭证、关闭自动调度并取消未开始工单"
                    ),
                    tr("cancels", "预计取消工单数"),
                    imp["cancels_unstarted_orders_count"]
                ));
            } else if act == "pause" {
                lines.push(
                    tr(
                        "  Pauses the project and its resident hosts",
                        "  暂停整个项目与常驻宿主",
                    )
                    .into(),
                );
            } else if e["execution_impact"]["may_start_work"] == true {
                lines.push(
                    tr(
                        "  Eligible orders and resident work may resume",
                        "  恢复后，符合条件的工单和常驻任务可继续执行",
                    )
                    .into(),
                );
            }
        }
        "delete" => {
            let t = &e["target"];
            let imp = &e["impact"];
            lines.push(format!(
                "  {} {} ({}) · {} · board v{} · {}",
                tr("Project", "项目"),
                label(&t["project"]),
                label(&t["instance"]),
                label(&t["status"]),
                t["version"],
                if e["force"] == true {
                    tr("force=true", "强制删除")
                } else {
                    tr("idle delete", "常规删除")
                }
            ));
            lines.push(format!(
                "  {} {} · {} {} · {} {}",
                tr("Open orders", "未结工单"),
                imp["open_orders_count"],
                tr("Seated members", "看板席位"),
                imp["seated_members_count"],
                tr("Residents", "常驻成员"),
                imp["resident_members_count"]
            ));
            lines.push(
                tr(
                    "  Irreversible: removes project board & managed workspace, preserves agent identities, and invalidates all old instance approvals on same-name recreation",
                    "  不可逆删除：移除项目看板与受管工作区，保留人员身份档案；同名重建将生成新实例并使旧批准全部失效",
                )
                .into(),
            );
        }
        "git_apply" => {
            let t = &e["target"];
            let g = &e["git"];
            lines.push(format!(
                "  {} {} ({}) · {}",
                tr("Project", "项目"),
                label(&t["project"]),
                label(&t["instance"]),
                label(&g["git_mode"])
            ));
            lines.push(format!(
                "  {} {} ({}) → {} ({})",
                tr("Branch", "源分支"),
                label(&g["branch"]),
                label(&g["source_commit"]),
                label(&g["target_ref"]),
                g["expected_old"]
                    .as_str()
                    .map(view::visible)
                    .unwrap_or_else(|| tr("new branch", "新建分支").into())
            ));
            lines.push(format!(
                "  {} {} ({}) · {} {}",
                tr("Checkout", "当前检出"),
                label(&g["checkout"]),
                label(&g["checkout_commit"]),
                tr("Digest", "绑定摘要"),
                label(&g["digest"])
            ));
        }
        "git_revoke" | "git_reconcile" => {
            let t = &e["target"];
            let g = &e["git"];
            lines.push(format!(
                "  {} {} ({}) · {} {} · {}",
                tr("Project", "项目"),
                label(&t["project"]),
                label(&t["instance"]),
                tr("Operation", "操作编号"),
                label(&g["operation_id"]),
                label(&g["state"])
            ));
            lines.push(format!(
                "  {} → {}",
                label(&g["branch"]),
                label(&g["target_ref"])
            ));
        }
        "version_restore" => {
            let t = &e["target"];
            let rs = &e["restore"];
            lines.push(format!(
                "  {} {} ({}) · board v{}",
                tr("Project", "项目"),
                label(&t["project"]),
                label(&t["instance"]),
                t["version"]
            ));
            lines.push(format!(
                "  {} v{} → v{} ({} v{})",
                tr("Formal revision", "正式版本"),
                rs["current_revision"],
                rs["new_revision"],
                tr("restoring", "恢复自"),
                rs["target_revision"]
            ));
            lines.push(format!(
                "  {} {} → {}",
                tr("Snapshot", "快照"),
                label(&rs["from_snapshot_id"]),
                label(&rs["to_snapshot_id"])
            ));
            lines.push(format!("  {} {}", tr("Note", "备注"), label(&rs["note"])));
        }
        _ => {}
    }
}

pub(super) fn receipt(v: &Value) -> String {
    let act = text(&v["action"]);
    let title = action_title(act);
    match act {
        "create" => format!(
            "{title} · {} ({}) · {}",
            label(&v["project"]),
            label(&v["instance"]),
            label(&v["workspace_mode"])
        ),
        "pause" | "resume" | "abort" => format!(
            "{title} · {} ({}) · {} → {} · board v{}",
            label(&v["project"]),
            label(&v["instance"]),
            label(&v["before_status"]),
            label(&v["status"]),
            v["board_version"]
        ),
        "delete" => format!(
            "{title} · {} ({}) · {}",
            label(&v["project"]),
            label(&v["instance"]),
            tr("deleted", "已删除")
        ),
        "git_apply" | "git_revoke" | "git_reconcile" => format!(
            "{title} · {} · {} · {}",
            label(&v["project"]),
            label(&v["operation_id"]),
            label(&v["git_state"])
        ),
        "version_restore" => format!(
            "{title} · {} · v{} ({} v{}) · {}",
            label(&v["project"]),
            v["revision"],
            tr("from", "源自"),
            v["target_revision"],
            label(&v["snapshot_id"])
        ),
        _ => format!("{title} · {}", label(&v["project"])),
    }
}
