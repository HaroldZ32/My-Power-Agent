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
        "staffing_delegate" => tr("Grant staffing delegation", "授予项目常设增员委托"),
        "staffing_delegate_stop" => tr("Revoke staffing delegation", "停止项目常设增员委托"),
        "shortage_decline" => tr("Decline staffing request", "驳回项目增员请求"),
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
        Some(2) => tr(
            "manage project work and assign idle members",
            "项目内排期、派单和调入空闲人员",
        ),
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
    if policy["advice_per_matter"] == true {
        lines.push(tr("  One automatic paid consultation per authorized user request. No term cap. Charges may continue until expiry. Price unknown.",
            "  每项授权委托最多自动咨询一次，任内不设总次数上限。到期前可能持续产生费用，金额未知。").into());
        lines.push(tr("  Shares the brief, candidates and relevant work. Set 0 calls for per-call approval. Hiring, removal and new run grants require review.",
            "  转交委托、人员候选和相关工单。设为 0 次可逐次确认。增删人员和新增开工授权仍需审批。").into());
    } else if let Some(n) = policy["advice_calls"].as_u64() {
        lines.push(format!(
            "  {} {n} {}",
            tr("Automatic manager advice up to", "任内自动咨询总经理最多"),
            tr(
                "paid calls across these projects (price unknown)",
                "次，以上项目共用，金额未知"
            )
        ));
        if let Some(used) = policy["advice_used"].as_u64() {
            lines.push(format!(
                "  {} {used} · {} {}",
                tr("Used", "已用"),
                tr("Remaining", "剩余"),
                n.saturating_sub(used)
            ));
        }
        lines.push(tr("  Sends the brief, roster, candidates and relevant task to the configured manager. Set 0 to ask before each call.",
            "  当前委托、人员候选和相关工单发给所配总经理。设为 0 可逐次确认咨询费用。").into());
        if policy["level"] == 2 {
            lines.push(tr("  In this scope the manager may assign idle members and organize work directly. Hiring, removal and new run grants require your approval.",
            "  授权范围内，总经理可直接安排任务、调入空闲成员。新招、删人和新增开工授权需你批准。").into());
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
    let act = text(&e["action"]);
    lines.push(format!("{}  {}", name(&e["action"]), label(&t["project"])));
    if act == "staffing_delegate" {
        let d = &e["delegation"];
        lines.push(format!(
            "  {} {} (epoch v{}) · {} {}",
            tr("Manager", "总经理"),
            person(&e["person"]),
            d["epoch"],
            tr("until", "截至"),
            conversation::time_label(d["deadline_ms"].as_i64().unwrap_or_default())
        ));
        let roles_str = items(&d["roles"])
            .iter()
            .map(label)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "  {} {roles_str} · {} {} · {} {}",
            tr("Roles", "允许岗位"),
            tr("People limit", "人数上限"),
            d["max_people"],
            tr("Manager calls", "调用预算"),
            d["max_calls"]
        ));
        for p in items(&e["people"]) {
            lines.push(format!(
                "  {} {}",
                tr("Candidate pool", "候选池"),
                person(p)
            ));
        }
        lines.push(
            tr(
                "  Standing mandate may charge manager calls when leader requests staffing",
                "  负责人提出缺人请求时可能自动触发总经理计费评估",
            )
            .into(),
        );
        return;
    }
    if act == "staffing_delegate_stop" {
        let d = &e["delegation"];
        lines.push(format!(
            "  {} {} · {} {} · {} {} / {} {}",
            tr("Delegation", "委托编号"),
            label(&d["delegation_id"]),
            tr("Manager", "总经理"),
            person(&e["person"]),
            tr("used people", "已补人数"),
            d["people_used"],
            tr("calls", "已调用"),
            d["calls_used"]
        ));
        lines.push(
            tr(
                "  Revokes active mandate and returns pending shortage checks to manual review",
                "  立即收回增员委托，在途裁决转为人工审核",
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
    if v["action"] == "staffing_delegate" {
        return format!(
            "{action} {} · {} · {} {} / {} {}",
            label(&v["project"]),
            label(&v["delegation_id"]),
            tr("max people", "人数上限"),
            v["max_people"],
            tr("calls", "调用"),
            v["max_calls"]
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
    let mut result = format!("{action} {} #{}", label(&v["project"]), label(&v["agent"]));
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
