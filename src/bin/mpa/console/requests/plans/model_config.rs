use super::*;

fn action_title(action: &str) -> &'static str {
    match action {
        "profile_create" => tr("Create shared model profile", "新建共享模型实例"),
        "profile_edit" => tr("Edit shared model profile", "编辑共享模型实例"),
        "profile_enable" => tr("Enable shared model profile", "启用共享模型实例"),
        "profile_disable" => tr("Disable shared model profile", "停用共享模型实例"),
        "profile_delete" => tr("Delete shared model profile", "删除共享模型实例"),
        "default_set" => tr("Set model default", "设置默认模型"),
        "default_clear" => tr("Clear model default", "清理默认模型"),
        "runtime_clean" => tr("Clean seat runtime setting", "清理席位运行配置"),
        "chat_bind" => tr("Bind personal chat profile", "绑定对话模型实例"),
        "chat_unbind" => tr("Unbind personal chat profile", "解除对话模型绑定"),
        "service_set" => tr("Update service role setting", "更新服务角色配置"),
        _ => tr("Model configuration", "模型配置变更"),
    }
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let act = text(&e["action"]);
    lines.push(action_title(act).into());
    match act {
        "profile_create" | "profile_edit" | "profile_enable" | "profile_disable"
        | "profile_delete" => {
            lines.push(format!(
                "  {} ({}) · v{} · {} · {} · {} · {}",
                label(&e["name"]),
                label(&e["profile_id"]),
                e["revision"],
                label(&e["harness"]),
                label(&e["account"]),
                e["model"].as_str().map(view::visible).unwrap_or_else(|| tr(
                    "default model",
                    "默认模型"
                )
                .into()),
                e["effort"]
                    .as_str()
                    .map(view::visible)
                    .unwrap_or_else(|| tr("default effort", "默认档位").into()),
            ));
            if e["before"].is_object() {
                lines.push(format!(
                    "  {} v{} · {} · {} · {}",
                    tr("Previous", "原配置"),
                    e["before_revision"],
                    label(&e["before"]["account"]),
                    e["before"]["model"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| tr("default model", "默认模型").into()),
                    e["before"]["effort"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| tr("default effort", "默认档位").into()),
                ));
            }
            if e["references"].is_object() {
                let refs = &e["references"];
                lines.push(format!(
                    "  {} {} · {} {}",
                    tr("References", "关联引用数"),
                    refs["total"],
                    tr("active runs in affected projects", "关联工程在途运行"),
                    refs["active_runs_in_affected_projects"],
                ));
                for r in items(&refs["items"]).iter().take(6) {
                    lines.push(format!(
                        "    {} · {} {} · v{}",
                        label(&r["kind"]),
                        label(&r["project"]),
                        label(&r["agent"]),
                        r["revision"]
                    ));
                }
            }
        }
        "default_set" | "default_clear" => {
            let scope_label = e["target"]["project"]
                .as_str()
                .map(|p| format!("{} · {}", view::visible(p), label(&e["role"])))
                .unwrap_or_else(|| tr("Organization global", "组织全局默认").into());
            lines.push(format!("  {scope_label} · {}", label(&e["harness"])));
            if e["before"].is_object() && e["before"]["profile_id"].is_string() {
                lines.push(format!(
                    "  {} {} v{}",
                    tr("Previous default", "原默认值"),
                    label(&e["before"]["profile_id"]),
                    e["before"]["revision"]
                ));
            }
            if e["profile_summary"].is_object() {
                let ps = &e["profile_summary"];
                lines.push(format!(
                    "  → {} ({} v{}) · {} · {}",
                    label(&ps["name"]),
                    label(&ps["profile_id"]),
                    ps["revision"],
                    label(&ps["account"]),
                    ps["model"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| tr("default", "默认").into()),
                ));
            } else if e["target"]["project"].is_string() {
                lines.push(format!(
                    "  → {}",
                    tr(
                        "Fallback to organization or host default",
                        "恢复组织全局或宿主默认继承"
                    )
                ));
            } else {
                lines.push(format!(
                    "  → {}",
                    tr("Fallback to host default", "恢复宿主默认继承")
                ));
            }
        }
        "runtime_clean" => {
            lines.push(format!(
                "  {} · {} #{} · {}",
                label(&e["target"]["project"]),
                label(&e["person"]["name"]),
                label(&e["person"]["id"]),
                label(&e["clean_mode"]),
            ));
            if e["clean_mode"] == "forget_preference" {
                lines.push(format!(
                    "  {} {} ({})",
                    tr("Forget inactive preference", "清理非活动宿主偏好"),
                    label(&e["harness"]),
                    tr(
                        "shared profiles & active seat unchanged",
                        "共享实例与当前席位保持不变"
                    ),
                ));
            } else if e["clean_mode"] == "cancel_pending" {
                lines.push(
                    tr(
                        "  Cancel queued after-run switch · current seat unchanged",
                        "  撤销排队中的运行后切换配置 · 当前席位保持不变",
                    )
                    .into(),
                );
            } else {
                lines.push(format!(
                    "  → {} ({})",
                    label(&e["inherited_source"]),
                    e["inherited_runtime"]["model"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| tr("host default", "宿主默认").into()),
                ));
            }
        }
        "chat_bind" | "chat_unbind" => {
            let target_lbl = if e["chat_scope"] == "person" {
                format!(
                    "{} #{}",
                    label(&e["person"]["name"]),
                    label(&e["person"]["id"])
                )
            } else {
                tr(
                    "Organization chat default (secretary excluded)",
                    "组织个人聊天默认（秘书显式排除）",
                )
                .into()
            };
            lines.push(format!("  {target_lbl}"));
            if e["profile_summary"].is_object() {
                let ps = &e["profile_summary"];
                lines.push(format!(
                    "  → {} ({} v{}) · {} · {}",
                    label(&ps["name"]),
                    label(&ps["profile_id"]),
                    ps["revision"],
                    label(&ps["account"]),
                    ps["model"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| tr("default", "默认").into()),
                ));
            } else {
                lines.push(format!(
                    "  → {} ({})",
                    tr("Unbound", "解除绑定"),
                    label(&e["fallback_after_unbind"]),
                ));
            }
        }
        "service_set" => {
            if let Some(role) = e["service_role"].as_str() {
                let eff = &e["role_effect"];
                lines.push(format!(
                    "  {} {role} · {}",
                    tr("Service role", "服务角色"),
                    tr(
                        "applies on next session without interrupting current turn",
                        "下一次服务会话生效，不中断当前审批轮"
                    ),
                ));
                if eff["new"].is_object() {
                    let acc_text = if let Some(old_acc) = e["before_account"].as_str() {
                        format!(
                            "{} → {}",
                            view::visible(old_acc),
                            e["account"]
                                .as_str()
                                .map(view::visible)
                                .unwrap_or_else(|| "host login".into())
                        )
                    } else {
                        e["account"]
                            .as_str()
                            .map(view::visible)
                            .unwrap_or_else(|| "host login".into())
                    };
                    lines.push(format!(
                        "  → {} · {} / {} / {}",
                        acc_text,
                        label(&eff["new"]["harness"]),
                        eff["new"]["model"]
                            .as_str()
                            .map(view::visible)
                            .unwrap_or_else(|| tr("default", "默认模型").into()),
                        eff["new"]["effort"]
                            .as_str()
                            .map(view::visible)
                            .unwrap_or_else(|| tr("default effort", "默认档位").into()),
                    ));
                } else if eff["source"] == "clear" {
                    if let Some(old_acc) = e["before_account"].as_str() {
                        lines.push(format!(
                            "  → {} ({})",
                            tr("Cleared", "已清空角色宿主绑定"),
                            view::visible(old_acc),
                        ));
                    } else {
                        lines.push(format!("  → {}", tr("Cleared", "已清空角色宿主绑定")));
                    }
                }
            }
            if e["create_profile"].is_object() {
                lines.push(format!(
                    "  {} {} ({})",
                    tr("Save new profile", "新建模型实例"),
                    label(&e["create_profile"]["name"]),
                    label(&e["create_profile"]["profile_id"]),
                ));
            }
            if e["has_timezone_update"] == true {
                lines.push(format!(
                    "  {} {} → {}",
                    tr("Timezone", "时区"),
                    e["before_timezone"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| "UTC".into()),
                    e["timezone"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| "UTC".into()),
                ));
            }
        }
        _ => {}
    }
    lines.push(
        tr(
            "Local-only settings retained: credential source files (`mpa models source import`), `/budget`, `/revoke`",
            "本机保留项：凭据源文件导入（mpa models source import）、/budget、/revoke",
        )
        .into(),
    );
    let t = &e["target"];
    let impact_grant = e["execution_impact"]["active_grants"]
        .as_array()
        .and_then(|a| a.first());
    lines.push(
        if t["automatic"] == true || e["execution_impact"]["automatic_projects"] == true {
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
        } else if let Some(g0) = impact_grant {
            format!(
                "{} ({}) {} · {} {}",
                tr("Existing goal grant", "已有单目标授权"),
                label(&g0["project"]),
                label(&g0["grant"]["goal"]),
                tr("remaining runs", "剩余运行次数"),
                g0["grant"]["remaining"]
            )
        } else {
            tr(
                "No new execution grant · 0 runs",
                "不新增执行授权 · 0 次工程运行",
            )
            .into()
        },
    );
}

pub(super) fn receipt(v: &Value) -> String {
    let title = action_title(text(&v["action"]));
    match text(&v["action"]) {
        "profile_create" | "profile_edit" | "profile_enable" | "profile_disable"
        | "profile_delete" => format!(
            "{title} · {} v{} · catalog v{}",
            label(&v["profile_id"]),
            v["revision"],
            v["catalog_version"]
        ),
        "default_set" | "default_clear" => format!(
            "{title} · {} {}",
            label(&v["project"]),
            label(&v["harness"])
        ),
        "runtime_clean" => format!(
            "{title} · {} #{} · {}",
            label(&v["project"]),
            label(&v["person_id"]),
            label(&v["clean_mode"])
        ),
        "chat_bind" | "chat_unbind" => {
            format!("{title} · {} · v{}", label(&v["chat_scope"]), v["version"])
        }
        "service_set" => format!(
            "{title} · {} · v{} (next_session)",
            label(&v["service_role"]),
            v["service_version"]
        ),
        _ => title.into(),
    }
}
