use super::*;

fn person(p: &Value) -> String {
    if p["id"].is_string() {
        format!("{} #{}", label(&p["name"]), label(&p["id"]))
    } else {
        tr("vacant", "空缺").into()
    }
}

fn name(action: &Value) -> &'static str {
    match text(action) {
        "leader" => tr("Project lead", "项目负责人"),
        "appoint" => tr("Appoint manager", "任命总经理"),
        "dismiss" => tr("Dismiss manager", "解除总经理"),
        "staffing_delegate" => tr("Allow staffing recommendations", "允许项目补员推荐"),
        "staffing_delegate_stop" => tr("End staffing recommendations", "停止项目补员推荐"),
        "shortage_decline" => tr("Decline staffing request", "驳回项目增员请求"),
        _ => tr("Runtime change", "切换任职模型"),
    }
}

fn policy(policy: &Value, lines: &mut Vec<String>) {
    let scope = if policy["scope"] == "organization" {
        tr(
            "Organization · all current and future projects",
            "全组织 · 所有现有及后续接入的项目",
        )
        .to_owned()
    } else if let Some(projects) = policy["projects"].as_object() {
        let names = projects
            .keys()
            .map(|s| view::visible(s))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{} {names}", tr("Limited to", "仅限"))
    } else {
        return;
    };
    let level = match policy["level"].as_u64() {
        Some(0) => tr("observe only", "仅观察"),
        Some(1) => tr("advise", "建议"),
        Some(2) => tr(
            "schedule and assign work to current members",
            "统筹排期并给现有成员派单",
        ),
        _ => tr("limited issue delegation", "限定议题委托"),
    };
    lines.push(format!("  {scope}"));
    lines.push(format!(
        "  L{} {level} · {}",
        policy["level"],
        policy["expires_ms"]
            .as_i64()
            .map(|t| format!("{} {}", tr("until", "截至"), conversation::time_label(t)))
            .unwrap_or_else(|| tr("Ongoing", "长期任职").into())
    ));
    for (k, description) in [
        ("contact", tr("May contact leads", "可联系负责人")),
        ("watch", tr("Watch enabled", "启用值守")),
    ] {
        if policy[k] == true {
            lines.push(format!("  {description}"));
        }
    }
    if policy["level"] == 2 {
        lines.push(tr("  The manager can dispatch within these projects. You review all membership changes.",
            "  总经理可在上述项目内直接派单，每项任职变动由你决定。").into());
    }
    let d = &policy["delegation"];
    if d.is_object() {
        lines.push(format!(
            "  {} · {} / {}",
            label(&d["relation"]),
            label(&d["provider"]),
            label(&d["category"])
        ))
    }
}

fn seat(v: &Value, account: &Value) -> String {
    let mut result = format!(
        "{} / {} / {} / {}",
        label(&v["harness"]),
        account
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("unavailable", "不可用").into()),
        v["model"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("default model", "默认模型").into()),
        v["effort"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("default effort", "默认档位").into())
    );
    if v["profile_id"].is_string() {
        result.push_str(&format!(
            " · {} v{}",
            label(&v["profile_id"]),
            v["revision"]
        ));
    }
    result
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let t = &e["target"];
    let act = text(&e["action"]);
    if matches!(act, "appoint" | "dismiss") {
        lines.push(name(&e["action"]).into());
    } else {
        lines.push(format!("{}  {}", name(&e["action"]), label(&t["project"])));
    }
    if act == "staffing_delegate" {
        let d = &e["delegation"];
        lines.push(format!(
            "  {} {} (v{})",
            tr("Manager", "总经理"),
            person(&e["person"]),
            d["epoch"]
        ));
        let roles_str = items(&d["roles"])
            .iter()
            .map(label)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("  {} {roles_str}", tr("Roles", "允许岗位")));
        for p in items(&e["people"]) {
            lines.push(format!(
                "  {} {}",
                tr("Candidate pool", "候选池"),
                person(p)
            ));
        }
        lines.push(
            tr(
                "  The manager may recommend candidates. You decide each membership change.",
                "  负责人申请补员时，总经理可推荐候选人。每项任职变动由你决定。",
            )
            .into(),
        );
        return;
    }
    if act == "staffing_delegate_stop" {
        let d = &e["delegation"];
        lines.push(format!(
            "  {} {} · {} {}",
            tr("Recommendation authority", "补员推荐授权"),
            label(&d["delegation_id"]),
            tr("Manager", "总经理"),
            person(&e["person"])
        ));
        lines.push(
            tr(
                "  Revokes active mandate and returns pending shortage checks to manual review",
                "  立即停止推荐，未完结申请由你决定",
            )
            .into(),
        );
        return;
    }
    if act == "shortage_decline" {
        let sh = &e["shortage"];
        lines.push(format!(
            "  {} {} · {} {} ×{}",
            tr("Shortage need", "缺人请求"),
            label(&sh["need_id"]),
            tr("Role", "岗位"),
            label(&sh["role"]),
            sh["remaining"]
        ));
        return;
    }
    if e["action"] != "runtime" {
        lines.push(format!(
            "{} → {}",
            person(&e["current"]),
            person(&e["person"])
        ));
    }
    if e["before"].is_object() {
        if e["current"].is_object() {
            lines.push(tr("Previous scope", "原任期和权限").into());
            policy(&e["before"]["policy"], lines)
        }
        if e["person"].is_object() {
            lines.push(tr("New scope", "新任期和权限").into());
            policy(&e["policy"], lines)
        }
        lines.push(format!(
            "{} {} · {}",
            tr("Revoke pending proposals", "撤销旧待审建议"),
            e["revoked"],
            tr(
                "Prior delegations expire on approval",
                "批准即生效，旧委托失效"
            )
        ));
        return;
    }
    if e["action"] == "leader" {
        if e["resident_mode"] == true {
            lines.push(
                tr(
                    "  Resident project leader handover · restarts resident host sessions with updated role permissions",
                    "  常驻工程负责人切换 · 将按新角色权限重启常驻宿主会话",
                )
                .into(),
            );
        } else {
            lines.push(format!(
                "{} {} · {} {}",
                tr("Open goals", "未结目标"),
                e["roots"],
                tr("Handover required", "需交接子任务"),
                items(&e["handover"]).len()
            ));
            for trf in items(&e["planned_transfers"]) {
                lines.push(format!(
                    "  {} {} ({}) → {}",
                    tr("Transfer subtask", "同步改派子单"),
                    label(&trf["id"]),
                    label(&trf["state"]),
                    person(&trf["to"])
                ));
            }
            let shown_handover = if e["remaining_handover"].is_array()
                && !items(&e["planned_transfers"]).is_empty()
            {
                items(&e["remaining_handover"])
            } else {
                items(&e["handover"])
            };
            for task in shown_handover {
                lines.push(format!(
                    "  {} · {} · {}",
                    label(&task["id"]),
                    label(&task["state"]),
                    label(&task["action"])
                ))
            }
        }
    } else {
        for profile in items(&e["create"]) {
            lines.push(format!(
                "{} {} · {}",
                tr("Save new profile", "新建模型实例"),
                label(&profile["name"]),
                label(&profile["profile_id"])
            ));
        }
        lines.push(
            tr(
                "Keep shared profiles, other seats and personal settings",
                "共享实例、其他席位和个人配置保持不变",
            )
            .into(),
        );
        for change in items(&e["seats"]) {
            let when = if change["after_run"].is_string() {
                format!(
                    "{} {}",
                    tr("after current run", "当前运行结束后切换"),
                    label(&change["after_run"])
                )
            } else {
                tr("on approval", "批准后切换").into()
            };
            lines.push(format!("{} · {when}", person(&change["person"])));
            lines.push(format!(
                "  {}",
                seat(&change["old"], &change["old_account"])
            ));
            if change["pending"].is_object() {
                lines.push(format!(
                    "  {} {}",
                    tr("Replace queued change", "覆盖待切换配置"),
                    seat(&change["pending"], &change["pending_account"])
                ));
            }
            lines.push(format!("  → {}", seat(&change["new"], &change["account"])));
            let diffs = items(&change["changed_fields"]);
            if !diffs.is_empty() {
                let summary = diffs
                    .iter()
                    .map(|d| {
                        format!(
                            "{}: {}→{}",
                            label(&d["field"]),
                            d["before"]
                                .as_str()
                                .map(view::visible)
                                .unwrap_or_else(|| tr("default", "默认").into()),
                            d["after"]
                                .as_str()
                                .map(view::visible)
                                .unwrap_or_else(|| tr("default", "默认").into()),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!("  {} {summary}", tr("Diff", "变更字段")));
            }
            let kept = items(&change["inherited"]);
            if !kept.is_empty() {
                let kept_summary = kept
                    .iter()
                    .filter(|k| k["field"] != "resolution_source")
                    .map(|k| {
                        format!(
                            "{}={}",
                            label(&k["field"]),
                            k["value"]
                                .as_str()
                                .map(view::visible)
                                .unwrap_or_else(|| tr("default", "默认").into()),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                if !kept_summary.is_empty() {
                    lines.push(format!("  {} {kept_summary}", tr("Preserved", "保留继承")));
                }
            }
        }
    }
    if t["automatic"] == true {
        lines.push(
            tr(
                "Project scheduling may start work.",
                "项目自动调度可能启动工作。",
            )
            .into(),
        );
    }
    if let Some(count) = t["active_dispatch"]["count"].as_u64() {
        lines.push(format!(
            "{}  {count}",
            tr(
                "Dispatched goals that may resume",
                "可能恢复执行的已派发目标"
            )
        ));
    }
}
pub(super) fn receipt(v: &Value) -> String {
    let action = name(&v["action"]);
    if v["action"] == "runtime" {
        return format!(
            "{action} {} · {} {} · {} {} · {} {}",
            label(&v["project"]),
            tr("seats", "席位"),
            v["count"],
            tr("profiles saved", "新建实例"),
            v["created_profiles"],
            tr("after run", "运行结束后生效"),
            v["after_run"]
        );
    }
    if v["action"] == "dismiss" {
        return format!("{action} · v{}", v["epoch"]);
    }
    if v["action"] == "staffing_delegate" {
        return format!(
            "{action} {} · {}",
            label(&v["project"]),
            label(&v["delegation_id"])
        );
    }
    if v["action"] == "staffing_delegate_stop" {
        return format!(
            "{action} {} · {} ({})",
            label(&v["project"]),
            label(&v["delegation_id"]),
            label(&v["delegation_state"])
        );
    }
    if v["action"] == "shortage_decline" {
        return format!(
            "{action} {} · {}",
            label(&v["project"]),
            label(&v["need_id"])
        );
    }
    let mut result = if v["action"] == "appoint" {
        let scope = if v["scope"] == "organization" {
            tr("Organization", "全组织")
        } else {
            tr("Selected projects", "限定项目")
        };
        format!(
            "{action} #{} · {scope} · v{}",
            label(&v["agent"]),
            v["epoch"]
        )
    } else {
        format!("{action} {} #{}", label(&v["project"]), label(&v["agent"]))
    };
    if v["transferred_subtasks"].as_u64().unwrap_or(0) > 0 {
        result.push_str(&format!(
            " · {} {}",
            tr("transferred subtasks", "已改派子单"),
            v["transferred_subtasks"]
        ));
    }
    if let Some(end) = v["expires_ms"].as_i64() {
        result.push_str(&format!(
            " · {} {}",
            tr("until", "截至"),
            conversation::time_label(end)
        ));
    }
    result
}

pub(super) fn execution_review(e: &Value, lines: &mut Vec<String>) {
    let previous = match text(&e["prior"]) {
        "team_only" => tr("team only", "仅组队"),
        "defer" => tr("defer execution", "暂缓执行"),
        "record" => tr("record only", "仅登记"),
        _ => tr("unavailable", "无法核实"),
    };
    lines.extend([
        format!("{} · {previous}",tr("Prior choice","此前决定")),
        tr("Keep the existing team. Allow the manager to decide on this work under its original limits. All holds remain.", "不变更现有人员。允许总经理按原范围决定是否派发此项工作。项目暂停与工单限制继续有效。").to_owned(),
        format!("{} · {} v{} · UID {}",tr("Local assignment","本人本机交办"),label(&e["assignment_ref"]),e["assignment_revision"],label(&e["project_ref"])),
        format!("{} {} · {} {}",tr("Operation","目标操作"),label(&e["operation_id"]),tr("Appointment","任命"),label(&e["appointment"])),
        format!("{} {} · v{} · {}",tr("Staffing operation, draft and review","配队操作、草案与核对号"),label(&e["staffing_operation"]),e["draft_revision"],label(&e["staffing_review"])),
        format!("{} · {}",tr("Goal","原目标"),view::visible(text(&e["goal"]))),
        format!("{} · {}",tr("Restrictions","限制"),view::visible(&e["limits"].to_string())),
        format!("{} · {}",tr("Project paths","项目路径上限"),view::visible(&e["inbound"].to_string())),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dismissal_receipt_shows_the_new_epoch_without_a_project_or_agent() {
        let result =
            receipt(&serde_json::json!({"action":"dismiss","epoch":3,"agent":null,"project":null}));
        assert_eq!(
            result,
            format!("{} · v3", tr("Dismiss manager", "解除总经理"))
        );
    }

    #[test]
    fn manager_review_shows_future_projects_before_approval() {
        let mut lines = Vec::new();
        policy(
            &serde_json::json!({"scope":"organization","level":2}),
            &mut lines,
        );
        assert!(lines[0].contains(tr("future projects", "后续接入")));
        let result = receipt(
            &serde_json::json!({"action":"appoint","scope":"organization","epoch":2,"agent":"8921"}),
        );
        assert!(result.contains(tr("Organization", "全组织")));
        assert!(result.contains("#8921"));
    }
}
