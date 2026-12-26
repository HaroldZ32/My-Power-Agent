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
        _ => tr("Runtime change", "切换任职模型"),
    }
}

fn policy(policy: &Value, lines: &mut Vec<String>) {
    let Some(projects) = policy["projects"].as_object() else {
        return;
    };
    let scope = projects
        .keys()
        .map(|s| view::visible(s))
        .collect::<Vec<_>>()
        .join(", ");
    let level = match policy["level"].as_u64() {
        Some(0) => tr("observe only", "仅观察"),
        Some(1) => tr("advise", "建议"),
        Some(2) => tr("reorder ready work in project", "可调整项目内就绪顺序"),
        _ => tr("limited issue delegation", "限定议题委托"),
    };
    lines.push(format!(
        "  {scope} · L{} {level} · {} {}",
        policy["level"],
        tr("until", "截至"),
        conversation::time_label(policy["expires_ms"].as_i64().unwrap_or_default())
    ));
    for (k, description) in [
        ("contact", tr("May contact leads", "可联系负责人")),
        ("watch", tr("Watch enabled", "启用值守")),
        (
            "meeting_technical",
            tr("Technical meeting authority", "可作会议技术决定"),
        ),
    ] {
        if policy[k] == true {
            lines.push(format!("  {description}"));
        }
    }
    let d = &policy["delegation"];
    if d.is_object() {
        lines.push(format!(
            "  {} · {} / {} · {} {}",
            label(&d["relation"]),
            label(&d["provider"]),
            label(&d["category"]),
            tr("remaining", "剩余次数"),
            d["remaining"]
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
    lines.push(format!("{}  {}", name(&e["action"]), label(&t["project"])));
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
        lines.push(format!(
            "{} {} · {} {}",
            tr("Open goals", "未结目标"),
            e["roots"],
            tr("Handover required", "需交接子任务"),
            items(&e["handover"]).len()
        ));
        for task in items(&e["handover"]) {
            lines.push(format!(
                "  {} · {} · {}",
                label(&task["id"]),
                label(&task["state"]),
                label(&task["action"])
            ))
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
    lines.push(if t["automatic"] == true {
        tr(
            "Existing scheduling may run paid work",
            "已有自动调度可能触发付费运行",
        )
        .into()
    } else if t["grant"].is_object() {
        format!(
            "{} {} · {} {}",
            tr("Existing goal grant", "已有单目标授权"),
            label(&t["grant"]["goal"]),
            tr("remaining runs", "剩余运行次数"),
            t["grant"]["remaining"]
        )
    } else {
        tr(
            "No new execution grant · 0 runs",
            "不新增执行授权 · 0 次工程运行",
        )
        .into()
    })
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
    let mut result = format!("{action} {} #{}", label(&v["project"]), label(&v["agent"]));
    if let Some(end) = v["expires_ms"].as_i64() {
        result.push_str(&format!(
            " · {} {}",
            tr("until", "截至"),
            conversation::time_label(end)
        ));
    }
    result
}
