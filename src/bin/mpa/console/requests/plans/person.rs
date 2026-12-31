use super::*;

fn action_title(action: &str) -> &'static str {
    match action {
        "rename" => tr("Rename person", "修改人员显示名"),
        "leave" => tr("Leave project seat", "退出按需项目席位"),
        "resident_spawn" => tr("Create resident identity", "创建人员档案与常驻身份"),
        "resident_hire" => tr("Hire resident into project", "聘用常驻成员进入工程"),
        "resident_switch" => tr("Switch resident runtime", "切换常驻成员宿主与模型"),
        "resident_fire" => tr("Unassign resident from project", "解聘常驻成员（移出工程）"),
        "resident_stop" => tr("Stop resident host process", "停止常驻成员运行进程"),
        "resident_restart" => tr("Restart resident host process", "重启常驻成员运行进程"),
        "resident_kill" => tr(
            "Delete unassigned identity & history",
            "销毁空闲人员档案与历史",
        ),
        _ => tr("Person & resident management", "人员与常驻管理"),
    }
}

fn person_badge(p: &Value) -> String {
    if p["id"].is_string() {
        format!("{} #{}", label(&p["name"]), label(&p["id"]))
    } else {
        label(&p["name"])
    }
}

fn runtime_brief(rt: &Value) -> String {
    let mut s = format!(
        "{} / {} / {} / {}",
        label(&rt["harness"]),
        rt["account"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("host login", "本机登录").into()),
        rt["model"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("default model", "默认模型").into()),
        rt["effort"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("default effort", "默认档位").into()),
    );
    if rt["profile_id"].is_string() {
        let rev = if rt["profile_revision"].is_number() {
            &rt["profile_revision"]
        } else {
            &rt["revision"]
        };
        s.push_str(&format!(" · {} v{}", label(&rt["profile_id"]), rev));
    }
    s
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let act = text(&e["action"]);
    lines.push(action_title(act).into());
    match act {
        "rename" => {
            let p = &e["person"];
            let ap = &e["appointments"];
            lines.push(format!(
                "  #{} ({}) · v{} · {} → {}",
                label(&p["id"]),
                label(&p["identity"]),
                p["revision"],
                label(&e["before_name"]),
                label(&e["after_name"])
            ));
            lines.push(format!(
                "  {} {} · {} {}",
                tr("Work-board projects", "在任按需项目数"),
                ap["work_projects_count"],
                tr("General manager", "现任总经理"),
                if ap["is_manager"] == true {
                    tr("yes", "是")
                } else {
                    tr("no", "否")
                }
            ));
            if ap["resident"].is_object() {
                lines.push(format!(
                    "  {} {} ({})",
                    tr("Resident project", "在任常驻工程"),
                    label(&ap["resident"]["project"]),
                    label(&ap["resident"]["role"])
                ));
            }
            lines.push(
                tr(
                    "  Immutable identity, credentials, appointments, and history remain unchanged",
                    "  不可变身份标识、凭据、现有全部任职与历史记录均保持不变",
                )
                .into(),
            );
        }
        "leave" => {
            let t = &e["target"];
            let imp = &e["impact"];
            lines.push(format!(
                "  {} · {} ({}) · board v{}",
                person_badge(&e["person"]),
                label(&t["project"]),
                label(&t["instance"]),
                t["version"]
            ));
            lines.push(format!(
                "  {} {} · {} {}",
                tr("Open subtasks on project", "本项目在手子单"),
                imp["open_owned_orders_count"],
                tr("Other project seats preserved", "保留其他项目任职"),
                imp["other_projects_count"]
            ));
            for o in items(&imp["open_owned_orders"]).iter().take(6) {
                lines.push(format!(
                    "    {} ({}) · {}",
                    label(&o["id"]),
                    label(&o["state"]),
                    label(&o["outcome"])
                ));
            }
            lines.push(
                tr(
                    "  Exits only this on-demand project seat · preserves identity, personal chat, and other project appointments",
                    "  仅退出当前按需工程席位 · 保留人员身份、个人对话配置与其他项目任职",
                )
                .into(),
            );
        }
        "resident_spawn" => {
            let p = &e["person"];
            lines.push(format!(
                "  {} #{} ({})",
                label(&p["name"]),
                label(&p["id"]),
                label(&p["identity"])
            ));
            lines.push(
                tr(
                    "  Creates local private credential (mode 0600, hidden from model) · idle, 0 processes started",
                    "  签发本机私密凭据（0600，不向模型暴露）· 初始空闲，不启动进程或任务",
                )
                .into(),
            );
        }
        "resident_hire" => {
            let t = &e["target"];
            let res = &e["resident"];
            let role_label = if res["is_leader"] == true {
                tr("Project leader", "常驻负责人").to_owned()
            } else {
                label(&res["role"])
            };
            lines.push(format!(
                "  {} → {} ({}) · {}",
                person_badge(&e["person"]),
                label(&t["project"]),
                label(&t["instance"]),
                role_label
            ));
            lines.push(format!(
                "  {} {}",
                tr("Runtime", "运行配置"),
                runtime_brief(res)
            ));
            if res["sub_model"].is_string() {
                lines.push(format!(
                    "  {} {}",
                    tr("Subagent model", "子代理模型"),
                    label(&res["sub_model"])
                ));
            }
            lines.push(if e["execution_impact"]["may_start_work"] == true {
                tr(
                    "  Clones managed Git branch and starts resident host process",
                    "  分配独立受管 Git 分支并启动常驻宿主进程",
                )
                .into()
            } else {
                tr(
                    "  Project is paused · assigns resident workspace without starting active turns",
                    "  当前项目处于暂停态 · 分配常驻席位与工作区，恢复前不触发运行",
                )
                .into()
            });
        }
        "resident_switch" => {
            let t = &e["target"];
            let imp = &e["impact"];
            lines.push(format!(
                "  {} · {} ({})",
                person_badge(&e["person"]),
                label(&t["project"]),
                label(&t["instance"])
            ));
            lines.push(format!("  {}", runtime_brief(&e["old_runtime"])));
            lines.push(format!("  → {}", runtime_brief(&e["new_runtime"])));
            if e["old_sub_model"] != e["new_sub_model"]
                || e["old_sub_effort"] != e["new_sub_effort"]
            {
                lines.push(format!(
                    "  {} {} → {}",
                    tr("Subagent", "子代理模型"),
                    e["old_sub_model"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| tr("none", "未启用").into()),
                    e["new_sub_model"]
                        .as_str()
                        .map(view::visible)
                        .unwrap_or_else(|| tr("none", "未启用").into()),
                ));
            }
            lines.push(format!(
                "  {} {} · {} {} · {} {}",
                tr("Status", "当前状态"),
                label(&imp["status"]),
                tr("Active subagents", "在途子代理"),
                imp["active_subagents"],
                tr("Exec jobs", "在途命令"),
                imp["active_exec_jobs"]
            ));
            lines.push(
                if imp["status"] == "stopped" {
                    tr("  Changes configuration only · a manually stopped host needs an explicit restart",
                       "  仅更新配置 · 手动停止的宿主须明确重启，恢复项目时不会启动")
                } else if e["target"]["status"] == "paused" {
                    tr(
                        "  Paused project · changes the runtime and defers startup until resume",
                        "  项目暂停中 · 更新运行配置，恢复时再核对并启动宿主",
                    )
                } else {
                    tr(
                        "  Rotates session credentials and restarts resident host with new runtime",
                        "  轮换会话令牌并按新配置重启常驻宿主",
                    )
                }
                .into(),
            );
        }
        "resident_fire" => {
            let t = &e["target"];
            let imp = &e["impact"];
            lines.push(format!(
                "  {} · {} ({}) · {}",
                person_badge(&e["person"]),
                label(&t["project"]),
                label(&t["instance"]),
                if e["force"] == true {
                    tr("force=true", "强制解聘")
                } else {
                    tr("clean workspace", "工作区已同步")
                }
            ));
            if imp["git_clean"] == false {
                lines.push(
                    tr(
                        "  Warning: force=true discards uncommitted or unmerged workspace changes",
                        "  风险提示：已指定强制解聘，未提交或未合入的工作区改动将不写回主库",
                    )
                    .into(),
                );
            }
            lines.push(
                tr(
                    "  Unassigns from project and stops project host · DOES NOT delete identity, credentials, or history",
                    "  从当前工程解聘并停止其项目宿主 · 保留人员身份、凭据与历史记录（不等同于销毁档案）",
                )
                .into(),
            );
        }
        "resident_stop" => {
            let t = &e["target"];
            let imp = &e["impact"];
            lines.push(format!(
                "  {} · {} ({}) · {} → stopped",
                person_badge(&e["person"]),
                label(&t["project"]),
                label(&t["instance"]),
                label(&e["before_status"])
            ));
            lines.push(format!(
                "  {} {} · {} {}",
                tr("Active subagents cancelled", "将取消在途子代理"),
                imp["active_subagents"],
                tr("Exec jobs killed", "将终止在途命令"),
                imp["active_exec_jobs"]
            ));
            lines.push(
                tr(
                    "  Stops running OS host process and revokes live session nonce · KEEPS project membership, identity, and history (use resident_restart to resume)",
                    "  仅停止常驻宿主进程并吊销当前会话令牌 · 保留工程任职、人员身份与历史记录（可随时重启恢复）",
                )
                .into(),
            );
        }
        "resident_restart" => {
            let t = &e["target"];
            let imp = &e["impact"];
            lines.push(format!(
                "  {} · {} ({}) · {}",
                person_badge(&e["person"]),
                label(&t["project"]),
                label(&t["instance"]),
                label(&e["before_status"])
            ));
            lines.push(format!(
                "  {} {} · {} {}",
                tr("Active subagents", "在途子代理"),
                imp["active_subagents"],
                tr("Exec jobs", "在途命令"),
                imp["active_exec_jobs"]
            ));
            lines.push(if e["execution_impact"]["may_start_work"] == true {
                tr(
                    "  Rotates session nonce and restarts resident host process",
                    "  轮换会话令牌并重启常驻宿主进程",
                )
                .into()
            } else {
                tr(
                    "  Project is paused · resets degraded/stopped state while keeping host parked",
                    "  工程处于暂停态 · 清理异常/停止状态并保持暂停驻留",
                )
                .into()
            });
        }
        "resident_kill" => {
            let p = &e["person"];
            lines.push(format!(
                "  {} #{} ({}) · v{}",
                label(&p["name"]),
                label(&p["id"]),
                label(&p["identity"]),
                p["revision"]
            ));
            lines.push(
                tr(
                    "  High-impact irreversible deletion of idle unassigned agent: deletes profile, credentials, and private memory",
                    "  高风险不可逆销毁（仅限无在岗任职的空闲人员）：永久删除人员档案、本机凭据与私有记忆",
                )
                .into(),
            );
        }
        _ => {}
    }
}

pub(super) fn receipt(v: &Value) -> String {
    let act = text(&v["action"]);
    let title = action_title(act);
    match act {
        "rename" => format!(
            "{title} · #{} · {} → {} (v{})",
            label(&v["agent"]),
            label(&v["before_name"]),
            label(&v["name"]),
            v["revision"]
        ),
        "leave" => format!(
            "{title} · {} #{} · {} · board v{}",
            label(&v["name"]),
            label(&v["agent"]),
            label(&v["project"]),
            v["board_version"]
        ),
        "resident_spawn" => format!(
            "{title} · {} #{} ({})",
            label(&v["name"]),
            label(&v["agent"]),
            label(&v["identity"])
        ),
        "resident_hire" => format!(
            "{title} · {} #{} → {} · {} ({})",
            label(&v["name"]),
            label(&v["agent"]),
            label(&v["project"]),
            label(&v["harness"]),
            label(&v["status"])
        ),
        "resident_switch" => format!(
            "{title} · {} #{} · {} · {} ({})",
            label(&v["name"]),
            label(&v["agent"]),
            label(&v["project"]),
            label(&v["harness"]),
            label(&v["switch_result"])
        ),
        "resident_fire" => format!(
            "{title} · {} #{} · {} · {}",
            label(&v["name"]),
            label(&v["agent"]),
            label(&v["project"]),
            tr("identity & history preserved", "已保留身份与历史")
        ),
        "resident_stop" | "resident_restart" => format!(
            "{title} · {} #{} · {} · {}",
            label(&v["name"]),
            label(&v["agent"]),
            label(&v["project"]),
            label(&v["status"])
        ),
        "resident_kill" => format!(
            "{title} · {} #{} · {}",
            label(&v["name"]),
            label(&v["agent"]),
            tr("deleted", "已销毁")
        ),
        _ => format!("{title} · #{}", label(&v["agent"])),
    }
}
