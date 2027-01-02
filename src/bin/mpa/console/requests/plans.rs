//! Render only the service's signed-off effects. The client never constructs
//! an operation from labels, user edits or the provider's response.
use super::*;
mod assignment;
mod briefing;
mod delivery;
mod goal;
mod governance;
mod group;
mod inquiry;
mod meeting;
mod message;
mod model_config;
mod order;
mod person;
mod project;

fn label(value: &Value) -> String {
    view::visible(text(value)).replace('\n', " ")
}

fn origin(v: &Value) -> &'static str {
    match text(v) {
        "explicit" => tr("specified", "指定"),
        "new_profile" => tr("new profile", "新建实例"),
        "project_default" => tr("project default", "项目默认"),
        "global_default" => tr("global default", "全局默认"),
        "person" => tr("personal", "个人"),
        "organization" => tr("organization default", "组织默认"),
        _ => tr("compatible profile", "兼容推荐"),
    }
}

pub(super) fn effort(v: &Value) -> String {
    if let Some(level) = v["effort"].as_str() {
        return view::visible(level);
    }
    if v["harness"] == "agy" && v["model"].is_string() {
        return tr("Native model ID", "按完整型号运行").into();
    }
    tr("default effort", "默认档位").into()
}

fn runtime(v: &Value) -> String {
    format!(
        "{} · {} · {} · {} · {} / {} v{}",
        label(&v["harness"]),
        label(v.get("account_alias").unwrap_or(&v["account"])),
        v["model"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| tr("default", "默认模型").into()),
        effort(v),
        origin(&v["origin"]),
        label(&v["binding"]["profile_id"]),
        v["binding"]["revision"]
    )
}

fn title(v: &Value) -> &'static str {
    match v.as_str() {
        Some("leader") => tr("Leader", "负责人"),
        Some("person" | "contact") => tr("Personal", "个人"),
        Some("member") => tr("Member", "成员"),
        _ => tr("No appointment", "未任职"),
    }
}

pub(super) fn picker_roster(rows: &[Value]) -> String {
    let mut lines = vec![if rows.len() > 1 {
        crate::language::msg!(
            "Shared settings for all {} people",
            "以下 {} 人共用本次选择",
            rows.len()
        )
    } else {
        tr("Settings for", "本次配置对象").to_owned()
    }];
    for p in rows {
        let mut line = format!(
            "{} · {} · {}",
            title(&p["role"]),
            label(&p["name"]),
            if p["create"] == true {
                tr("New hire", "新招")
            } else {
                tr("Transfer", "调入")
            }
        );
        if p["position"].is_string()
            && p["position"] != p["role"]
            && !(p["role"] == "person" && p["position"] == "member")
        {
            line.push_str(&format!(" · {}", label(&p["position"])));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn staffing(e: &Value, lines: &mut Vec<String>) {
    let t = &e["target"];
    let proposal = &e["proposal"];
    if proposal.is_object() {
        lines.push(format!(
            "{} #{} / {} · {} v{} · {} v{} · {} v{}",
            tr("Manager", "总经理"),
            label(&proposal["manager"]),
            proposal["manager_epoch"],
            label(&proposal["assignment_ref"]),
            proposal["assignment_revision"],
            tr("Proposal", "提案"),
            proposal["proposal_revision"],
            tr("Draft", "草案"),
            e["draft_revision"]
        ));
        lines.push(format!(
            "{} · {} · {}",
            label(&proposal["project_ref"]),
            label(&proposal["goal"]),
            view::visible(&proposal["limits"].to_string())
        ));
        if proposal.get("execution").is_some() {
            lines.push(tr("Check each seat, then choose separately whether to allow work. Only after all appointments are verified can the manager decide. Holds, scope and delivery restrictions still apply.",
                "请逐席勾选，再单独选择是否允许开工。全部真实就任后仍由总经理决定。保留暂停、范围和交付限制。").into());
        } else {
            lines.push(tr("Review each seat with Enter, then approve. Changes to scope or headcount need a revised assignment. No work will be issued.","按 Enter 逐席勾选后批准。调整范围或人数请修订原交办。此次不派工。").into());
        }
    }
    let changes = items(&e["personnel_changes"])
        .iter()
        .filter_map(|change| Some((change["id"].as_str()?, change)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let role_change = |change: &Value| {
        let before = title(&change["before"]["role"]);
        let after = title(&change["after"]["role"]);
        format!("{before} → {after}")
    };
    let project = t["project"].as_str().map(view::visible).unwrap_or_else(|| {
        tr(
            "No project · personal chat only",
            "无项目 · 仅建立个人档案和对话配置",
        )
        .into()
    });
    lines.push(format!(
        "{project}   {} {} · {} {}",
        tr("Hire", "新建"),
        e["create"],
        tr("Transfer", "调入"),
        e["transfer"]
    ));
    for change in items(&e["seat_changes"])
        .iter()
        .chain(items(&e["drift_diff"]))
    {
        let display = |v: &Value| match v {
            Value::Object(_) if v["profile_id"].is_string() => format!(
                "{} v{}",
                label(&v["profile_id"]),
                v["revision"].as_u64().unwrap_or_default()
            ),
            Value::Object(_) => [
                "name",
                "role",
                "title",
                "policy",
                "harness",
                "account_alias",
                "model",
                "effort",
                "profile_id",
            ]
            .iter()
            .filter_map(|k| v[*k].as_str())
            .map(view::visible)
            .collect::<Vec<_>>()
            .join(" · "),
            Value::String(_) => label(v),
            Value::Number(_) | Value::Bool(_) => v.to_string(),
            _ => "—".into(),
        };
        lines.push(format!(
            "{} · {} {} · {} {} → {}",
            label(&change["name"]),
            label(&change["seat_ref"]),
            label(&change["op"]),
            label(&change["field"]),
            display(&change["before"]),
            display(&change["after"])
        ));
    }
    let pages = items(&e["review_pages"]);
    if !pages.is_empty() {
        let total = items(&e["people"]).len();
        let count = pages.len();
        lines.push(
            tr(
                &format!("One approval for all {total} people · {count} review pages"),
                &format!("一次审批全部 {total} 人 · 分 {count} 页核对"),
            )
            .to_owned(),
        );
    }
    if e["batch_split"].is_object() {
        let sp = &e["batch_split"];
        lines.push(format!(
            "{} {}/{} · {} {} / {} · {} {} ({})",
            tr("Split batch", "拆批办理"),
            sp["batch_index"],
            sp["total_batches"],
            tr("approving", "本批审批"),
            sp["current_batch"],
            sp["requested_total"],
            tr("remaining preserved", "剩余已保留待下批审批"),
            sp["remaining_count"],
            tr("0 dropped", "不丢人"),
        ));
    }
    for prof in items(&e["create_profiles"]) {
        lines.push(format!(
            "{} {} ({}) · {} · {} · {} · {}",
            tr("New model profile", "新建模型实例"),
            label(&prof["name"]),
            label(&prof["profile_id"]),
            label(&prof["harness"]),
            label(&prof["account"]),
            label(&prof["model"]),
            effort(prof),
        ));
    }
    if t.is_object() {
        lines.push(format!(
            "{} {} #{} · {} v{}",
            if t["keep"].is_object() {
                tr("Keep leader", "保留负责人")
            } else {
                tr("Appoint leader", "任命负责人")
            },
            label(if t["keep"].is_object() {
                &t["keep"]["name"]
            } else {
                &t["appoint"]["name"]
            }),
            label(&t["leader"]),
            tr("Team", "团队"),
            t["version"]
        ));
        if let Some(change) = changes
            .get(text(&t["leader"]))
            .filter(|d| d["before"]["role"] == "member")
        {
            lines.push(format!("  {}", role_change(change)));
        }
        if t["group"].is_object() {
            let group = &t["group"];
            let name = label(&group["name"]);
            lines.push(if group["id"].is_string() {
                format!(
                    "{} {name} ({})",
                    tr("Add to group", "加入小组"),
                    label(&group["id"])
                )
            } else {
                format!("{} {name}", tr("Create group", "新建小组"))
            });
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
    let mut ranges = pages.iter().peekable();
    for (index, p) in items(&e["people"]).iter().enumerate() {
        if let Some(page) = ranges.next_if(|r| r["first"] == index + 1) {
            lines.push(format!(
                "{} {}–{}",
                tr("People", "人员"),
                page["first"],
                page["last"]
            ));
        }
        let mode = if p["create"] == true {
            tr("New", "新建")
        } else {
            tr("Existing", "调入")
        };
        let role = changes.get(text(&p["id"])).map_or_else(
            || title(&p["role"]).to_owned(),
            |change| role_change(change),
        );
        lines.push(format!(
            "{mode}  {} #{} · {role} · {}",
            label(&p["name"]),
            label(&p["id"]),
            label(&p["position"])
        ));
        if t.is_object() {
            lines.push(format!("  {}", runtime(&p["runtime"])))
        }
        if p["create"] == true {
            lines.push(format!("  {}  {}", tr("Chat", "对话"), runtime(&p["chat"])));
        } else {
            lines.push(format!(
                "  {} {} · {} {} · {}",
                tr("Other roles", "现有任职"),
                p["appointments"],
                tr("Queued", "排队"),
                p["queued"],
                tr("Keep chat settings", "保留个人配置")
            ));
        }
    }
    if !items(&e["exclude"]).is_empty() {
        lines.push(format!(
            "{} {}",
            tr("Excluded", "排除"),
            items(&e["exclude"])
                .iter()
                .map(label)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

fn effects(e: &Value, lines: &mut Vec<String>) {
    if e["kind"] == "goal" && e["action"] == "create" && e["input"]["item"].is_number() {
        let input = &e["input"];
        lines.push(format!(
            "{} {} · {} · {}",
            tr("Project", "项目"),
            label(&e["target"]["project"]),
            label(&e["target"]["instance"]),
            input["item"]
        ));
        for prerequisite in items(&input["after"]) {
            lines.push(format!(
                "{} · {}",
                tr("Required receipt", "前置回执"),
                view::visible(&prerequisite.to_string())
            ));
        }
        if e["secretary_direct"] == true {
            lines.push(
                tr(
                    "Approve this one direct dispatch by the secretary without the manager?",
                    "是否批准秘书本次直接派单，不经总经理？",
                )
                .into(),
            );
            if let Some(id) = e["assignee"].as_str() {
                lines.push(format!("{} #{}", tr("Assigned member", "指定成员"), id));
            }
        }
        lines.push(format!(
            "{} #{}",
            tr("Leader", "负责人"),
            label(&e["leader"])
        ));
        if e["dispatcher"].is_string() {
            lines.push(format!(
                "{} #{}",
                tr("Manager", "总经理"),
                label(&e["dispatcher"])
            ));
        }
        for (key, en, zh) in [
            ("outcome", "Outcome", "成果"),
            ("scope", "Scope", "范围"),
            ("acceptance", "Acceptance", "验收"),
            ("verification", "Verification", "验证"),
            ("work_kind", "Kind", "任务类型"),
            ("dispatch", "Dispatch", "派发"),
            ("meeting_when", "Meeting", "会议"),
            ("delivery", "Delivery", "交付"),
            ("assignee_ref", "Assignee reference", "经办人引用"),
        ] {
            if input[key].is_string() {
                lines.push(format!("{} · {}", tr(en, zh), label(&input[key])));
            }
        }
        for (key, en, zh) in [
            ("allow", "Allowed", "允许写入"),
            ("exclude", "Excluded", "排除路径"),
        ] {
            for path in items(&input["write_scope"][key]) {
                lines.push(format!("{} · {}", tr(en, zh), label(path)));
            }
        }
        for (key, description) in [
            ("reserve_decision", tr("Reserve the decision", "由用户拍板")),
            ("require_independent", goal::independent_review()),
            ("no_reply", tr("No follow-up", "无需续答")),
        ] {
            if input[key] == true {
                lines.push(description.into());
            }
        }
        return;
    }
    let manager = &e["manager"];
    if e["action"] == "consult_manager" {
        let profile = &manager["profile"];
        lines.push(format!(
            "{} #{} · {} · {} / {} · {}",
            tr("Consult manager", "请总经理拟方案"),
            label(&manager["agent"]),
            label(&e["target"]["project"]),
            label(&profile["harness"]),
            label(&profile["profile_id"]),
            label(&manager["account"])
        ));
        lines.push(
            tr(
                "Ask the manager for advice. Work waits for a separate decision.",
                "请总经理提供建议 · 暂不开工，收到建议后另行核对",
            )
            .into(),
        );
        lines.push(tr("Data sent to the manager", "发给总经理的内容").into());
        let c = &e["context"];
        let intent = match text(&c["task"]) {
            "staffing" => format!(
                "{} {} · {}",
                tr("Team size", "新增人数"),
                c["count"],
                if c["needs_leader"] == true {
                    tr("Leader needed", "需指定负责人")
                } else {
                    tr("Keep leader", "保留现任负责人")
                }
            ),
            "order" => tr("Assign project work", "安排项目工单").into(),
            _ => tr("Organize a project goal", "协调项目目标").into(),
        };
        lines.push(format!(
            "{intent} · {}",
            tr(
                "Your original request above and these project records",
                "上方原话和以下项目资料"
            )
        ));
        if c["change"].is_string() {
            lines.push(format!(
                "{} · {}",
                tr("Your amendment", "你的修改"),
                label(&c["change"])
            ));
        }
        for row in items(&c["members"]) {
            let role = if row["role"] == "leader" {
                tr("Leader", "负责人")
            } else {
                tr("Member", "成员")
            };
            lines.push(format!(
                "{role}  {} #{}  {}",
                label(&row["name"]),
                label(&row["id"]),
                label(&row["position"])
            ));
        }
        for row in items(&c["candidates"]) {
            lines.push(format!(
                "{}  {} #{} · {} · {} {} · {} {}",
                tr("Candidate", "候选人"),
                label(&row["name"]),
                label(&row["id"]),
                label(&row["availability"]),
                tr("Queued", "排队"),
                row["queued"],
                tr("Waiting", "等待"),
                row["waiting"]
            ));
        }
        let selected = &c["selected_order"];
        if selected.is_object() {
            lines.push(format!(
                "{} · {} #{} · {} · {}",
                tr("Selected order", "选定工单"),
                label(&selected["id"]),
                label(&selected["owner"]),
                label(&selected["state"]),
                label(&selected["outcome"])
            ));
            lines.push(format!(
                "{} · {}",
                label(&selected["scope"]),
                label(&selected["acceptance"])
            ));
            for path in items(&selected["write_paths"]) {
                lines.push(format!(
                    "{} · {}",
                    tr("Write scope", "写入范围"),
                    label(path)
                ));
            }
        }
        return;
    }
    if e["action"] == "confirm_secretary" {
        lines.push(format!(
            "{} · {}",
            tr(
                "Use the secretary for this suggestion instead of the manager?",
                "这一次指定秘书提建议，跳过总经理？"
            ),
            label(&e["target"]["project"])
        ));
        lines.push(
            tr(
                "Only for this request. Review the proposed changes separately.",
                "仅限本次，尚未派单或招人，具体方案另行核对。",
            )
            .into(),
        );
        return;
    }
    if let Some(source) = e["coordination"]["source"].as_str() {
        lines.push(if source == "manager" {
            format!(
                "{} #{}",
                tr("Manager proposal", "总经理建议"),
                label(&e["coordination"]["binding"]["manager"]["agent"])
            )
        } else if source == "secretary" {
            tr(
                "Secretary plan · manager call allowance spent, no additional call",
                "秘书拟案 · 总经理的任内咨询已用完，本次不再额外调用",
            )
            .into()
        } else {
            tr(
                "Secretary suggestion requested by you",
                "按你的指定由秘书提名",
            )
            .to_owned()
        });
    }
    let rec = &e["coordination"]["recommendation"];
    if rec.is_object() {
        lines.push(format!(
            "{} · {}",
            label(&rec["reason"]),
            label(&rec["impact"])
        ));
        lines.push(format!(
            "{} {} · {} {}",
            tr("Alternatives", "备选"),
            items(&rec["alternatives"])
                .iter()
                .map(label)
                .collect::<Vec<_>>()
                .join(", "),
            tr("Vacancies to hire", "待新招"),
            rec["openings"]
        ));
    }
    match text(&e["kind"]) {
        "execution_review" => assignment::execution_review(e, lines),
        "matter_dismiss" => {
            lines.push(format!(
                "{} {} · v{}",
                tr("Close private matter", "关闭私人待办"),
                label(&e["matter_id"]),
                e["revision"]
            ));
            if e["project"].is_string() {
                lines.push(format!(
                    "{} · {}",
                    label(&e["project"]),
                    label(&e["instance"])
                ));
            }
            lines.push(label(&e["goal"]));
            lines.push(
                tr(
                    "The local matter will close. Work orders and active decisions stay unchanged.",
                    "仅关闭这条本地待办，工单和待审批决定保持不变。",
                )
                .into(),
            );
        }
        "briefing" => briefing::review(e, lines),
        "inquiry" => inquiry::review(e, lines),
        "message" => message::review(e, lines),
        "meeting" => meeting::review(e, lines),
        "nomination" => lines.push(format!(
            "{} · {} {} #{} · {}",
            label(&e["target"]["project"]),
            tr("Staffing recommendation", "补员推荐"),
            label(&e["candidate"]["name"]),
            label(&e["candidate"]["id"]),
            tr(
                "Record this recommendation only. No appointment changes.",
                "只记录推荐，不改变任职。"
            )
        )),
        "coordination" => lines.extend(coordination::impact(&e["review"], text(&e["action"]))),
        "delivery" => delivery::review(e, lines),
        "governance" => governance::review(e, lines),
        "goal" => goal::review(e, lines),
        "group_plan" => group::review(e, lines),
        "order" => order::review(e, lines),
        "person" => person::review(e, lines),
        "project" => project::review(e, lines),
        "assignment" => assignment::review(e, lines),
        "model_config" => model_config::review(e, lines),
        "intake" => {
            lines.push(
                tr(
                    "Local import · no checkout writes or work starts",
                    "本机接入 · 不写源目录，不启动执行",
                )
                .into(),
            );
            lines.push(
                tr(
                    "Share project name after approval · file list stays local",
                    "批准后仅向秘书提供项目名，文件清单留在本机",
                )
                .into(),
            );
            lines.push(view::visible(&intake::describe(e)));
        }
        _ => {
            if e["coordination"].is_object() {
                lines.extend(coordination::impact(&e["coordination"], "staff"));
            }
            staffing(e, lines)
        }
    }
}

pub(super) fn review(r: &Value) -> String {
    describe(r, true)
}

pub(in crate::console) fn recorded_plan(r: &Value) -> String {
    describe(r, false)
}

fn describe(r: &Value, actionable: bool) -> String {
    let cat = super::category_label(r);
    let uni = super::unified_state_label(r["unified_state"].as_str().unwrap_or(
        if r["state"] == "done" {
            "completed"
        } else {
            "pending"
        },
    ));
    let mut lines = vec![
        format!("{cat} · {uni}"),
        format!("{}  {}", tr("Request", "原话"), label(&r["original"])),
    ];
    let effect = &r["effect"];
    if effect["proposal"].get("execution").is_some() {
        let p = &effect["proposal"];
        let x = &p["execution"];
        if let Some(decision) = appointment_decision(r, ExecutionChoice::TeamOnly) {
            lines.push(format!(
                "{} {} · {} {}",
                tr("Local user", "本人本机交办"),
                label(&x["origin_turn"]),
                tr("Goal operation", "目标操作"),
                label(&x["operation_id"])
            ));
            lines.push(format!(
                "{} {} · {} {} v{}",
                tr("Staffing operation", "配队操作"),
                label(&r["operation_id"]),
                tr("Draft", "草案"),
                label(&r["draft_ref"]),
                r["draft_revision"]
            ));
            lines.push(format!(
                "{} {} #{} · {}",
                tr("Proposed leader seat", "拟任负责人席位"),
                label(&decision["leader_seat"]),
                label(&effect["target"]["leader"]),
                if p["limits"]["work_kind"] == "read_only" {
                    tr("Read only", "只读")
                } else {
                    tr("File changes within scope", "按所列范围写入")
                }
            ));
            lines.push(format!(
                "{} · {}",
                tr("Project path limit", "项目路径上限"),
                view::visible(&x["inbound"].to_string())
            ));
            if let Ok(choice) = serde_json::from_value(r["decision"]["execution"]["choice"].clone())
            {
                lines.push(format!(
                    "{} · {}",
                    tr("Recorded choice", "已记录的选择"),
                    roster::execution_label(choice)
                ));
            }
        } else {
            lines.push(
                tr(
                    "Incomplete execution review · approval unavailable",
                    "执行许可信息不全，无法批准",
                )
                .into(),
            );
        }
    }
    if effect["secretary_direct"] == true {
        let route = if effect["bypassed_manager"].is_string() {
            format!(
                "{} #{} · {} {}",
                tr("Bypass manager", "绕过总经理"),
                label(&effect["bypassed_manager"]),
                tr("Term", "任期"),
                effect["manager_epoch"]
            )
        } else {
            tr("Direct dispatch", "秘书直派").to_owned()
        };
        let member = if effect["assignee"].is_string() {
            format!(
                " · {} #{}",
                tr("Assigned member", "指定成员"),
                label(&effect["assignee"])
            )
        } else {
            String::new()
        };
        if r["assignment_ref"].is_string() {
            lines.push(format!(
                "{} {} v{} · {} {} · {} {}",
                tr("Local assignment", "本人本机交办"),
                label(&r["assignment_ref"]),
                r["assignment_revision"],
                tr("Operation", "操作"),
                label(&r["operation_id"]),
                tr("Appointment", "任命"),
                label(&effect["appointment"])
            ));
            lines.push(format!(
                "{} · {}",
                tr("Project paths", "项目路径上限"),
                view::visible(&effect["inbound"].to_string())
            ));
            if effect["vacancy_epoch"].is_i64() {
                lines.push(format!(
                    "{} · {}",
                    tr("No manager appointed", "总经理空缺"),
                    effect["vacancy_epoch"]
                ));
            }
        }
        let start = match effect["input"]["dispatch"].as_str() {
            Some("execute") if !items(&effect["input"]["after"]).is_empty() => {
                tr("Wait for prerequisite receipts", "等待前置回执后方可派单")
            }
            Some("execute") => tr("May start work", "获批后可开工"),
            Some("hold") => tr("Held until release", "暂停，解除后才可开工"),
            Some("register") => tr("Draft only", "仅草稿，不开工"),
            _ => tr("Check dispatch mode", "请核对派发方式"),
        };
        lines.insert(
            0,
            format!(
                "{route} · {} · {} #{}{member} · {start}",
                label(&effect["target"]["project"]),
                tr("Leader", "负责人"),
                label(&effect["leader"]),
            ),
        );
    }
    if effect["kind"] == "execution_review" {
        lines.insert(
            0,
            format!(
                "{} · {} · {} #{} / {} · {} #{}",
                tr("Authorize the original work", "补充原目标开工许可"),
                label(&effect["project"]),
                tr("Manager", "总经理"),
                label(&effect["manager"]),
                effect["manager_epoch"],
                tr("Leader", "负责人"),
                label(&effect["leader"])
            ),
        );
    }
    if r["assignment_ref"].is_string()
        && effect["kind"] == "goal"
        && effect["secretary_direct"] != true
    {
        let e = &r["effect"];
        let owner = if e["assignee"].is_string() {
            &e["assignee"]
        } else {
            &e["leader"]
        };
        let route = match text(&e["manager_state"]) {
            "reserved" => tr("Send to manager for decision", "转交总经理决定"),
            "completed" => tr("Manager requested review", "总经理提请复核"),
            _ => tr("Dispatch assignment", "交办派发"),
        };
        lines.insert(
            0,
            format!(
                "{} v{} · {} · {} #{} / {} · {} #{}",
                route,
                r["assignment_revision"],
                label(&e["target"]["project"]),
                tr("Manager", "总经理"),
                label(&e["dispatcher"]),
                e["manager_epoch"],
                tr("Recipient", "经办人"),
                label(owner)
            ),
        );
        if actionable && e["manager_state"] == "reserved" {
            lines.insert(1, tr(
                "Approval sends this proposal to the manager. An order still requires the manager's decision.",
                "批准后将此交办转给总经理。总经理作出决定后，系统才能签发工单。",
            ).into());
        }
    }
    if r["assignment_ref"].is_string() {
        for source in items(&r["review_sources"]) {
            lines.push(format!(
                "{} · {} · {}",
                tr("External reference", "外来材料"),
                label(&source["view"]),
                label(&source["call_id"])
            ));
        }
    }
    if r["envelope"]["review"] == "before_dispatch" {
        lines.push(
            tr(
                "Review the effect below after reading external content",
                "本次读取过外部正文，请核对下方实际变更",
            )
            .into(),
        );
        for source in items(&r["envelope"]["review_sources"]) {
            lines.push(format!(
                "  {} · {} · {} {} {}",
                label(&source["view"]),
                label(&source["project"]),
                label(&source["order_id"]),
                label(&source["report_ref"]),
                label(&source["call_id"])
            ));
        }
    }
    if actionable {
        lines.push(
            tr(
                "Return this operation’s result to the secretary",
                "本次操作的结果将告知秘书",
            )
            .into(),
        );
    }
    if r["previous_effect"].is_object() && !r["effect"]["coordination"].is_object() {
        lines.push(tr("Revised · prior approval invalid", "新版 · 旧版已失效").into())
    }
    if r["drift_diff"]["has_drift"] == true {
        let dd = &r["drift_diff"];
        let added = items(&dd["added"]);
        if !added.is_empty() {
            let sample = added
                .iter()
                .take(6)
                .map(|x| format!("{} ({})", label(&x["id"]), label(&x["outcome"])))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "{} ({})  {sample}",
                tr("Drift · newly added items", "并发变更 · 新增排队项"),
                dd["added_total"],
            ));
        }
        let removed = items(&dd["removed"]);
        if !removed.is_empty() {
            let sample = removed
                .iter()
                .take(6)
                .map(|x| format!("{} ({})", label(&x["id"]), label(&x["outcome"])))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "{} ({})  {sample}",
                tr(
                    "Drift · removed or claimed items",
                    "并发变更 · 移出或已领取项"
                ),
                dd["removed_total"],
            ));
        }
        let ver_changed = items(&dd["version_changed"]);
        if !ver_changed.is_empty() {
            let sample = ver_changed
                .iter()
                .take(6)
                .map(|x| {
                    format!(
                        "{} (v{}→v{})",
                        label(&x["id"]),
                        x["before_version"],
                        x["version"]
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "{} ({})  {sample}",
                tr("Drift · version-changed items", "并发变更 · 版本变化项"),
                dd["version_changed_total"],
            ));
        }
    }
    if r["receipt"].is_object() {
        lines.push(receipt(&r["receipt"]))
    }
    for diff in r["effect"]["reference_diff"]
        .as_object()
        .map(|_| std::slice::from_ref(&r["effect"]["reference_diff"]))
        .unwrap_or_else(|| items(&r["effect"]["reference_diffs"]))
    {
        if diff["renamed"] == true {
            lines.push(format!(
                "{} {} #{}",
                tr("Note · person renamed to", "提示 · 人员已改名为"),
                label(&diff["current_name"]),
                label(&diff["id"])
            ));
        }
    }
    effects(&r["effect"], &mut lines);
    if r["previous_effect"].is_object() && r["previous_effect"]["action"] != "consult_manager" {
        lines.push(tr("Previous effects", "变更前").into());
        effects(&r["previous_effect"], &mut lines);
    }
    lines.push(format!(
        "{} {}",
        tr("Review", "核对编号"),
        label(&r["review_id"])
    ));
    lines.join("\n")
}

pub(in crate::console) fn receipt(b: &Value) -> String {
    let state_display = b["unified_state"]
        .as_str()
        .map(super::unified_state_label)
        .unwrap_or_else(|| text(&b["state"]));
    let mut lines = vec![format!(
        "{}  v{} · {} · {} ({})",
        tr("Service receipt", "平台回执"),
        b["revision"],
        label(&b["id"]),
        state_display,
        label(&b["state"])
    )];
    if b["matter_id"].is_string() && b["matter_revision"].is_number() && b["status"] == "cancelled"
    {
        lines.push(format!(
            "{} {} · v{}",
            tr("Private matter closed", "私人待办已关闭"),
            label(&b["matter_id"]),
            b["matter_revision"]
        ));
    }
    if let Some(manager) = b["result"]["managed_by"]["agent"].as_str() {
        lines.push(format!(
            "{} #{} · {}",
            tr("Handled by manager", "总经理已办理"),
            view::visible(manager),
            if b["result"]["kind"] == "staffing" {
                tr("Idle members transferred", "已调入空闲成员")
            } else {
                tr("Project work assigned", "项目任务已安排")
            }
        ));
    }
    if b["reconcile_required"] == true {
        lines.push(
            tr(
                "External response uncertain · reconcile by operation ID before any retry",
                "外部响应未知 · 请先按原标识对账，核实前禁止重发或宣称成功",
            )
            .into(),
        );
    }
    for item in items(&b["completed"]) {
        match text(&item["kind"]) {
            "delivery" | "delivery_pending" => lines.push(delivery::receipt(item)),
            "goal" => lines.push(goal::receipt(item)),
            "briefing" => lines.push(briefing::receipt(item)),
            "governance" => lines.push(governance::receipt(item)),
            "group_plan" => lines.push(group::receipt(item)),
            "order" => lines.push(order::receipt(item)),
            "person" => lines.push(person::receipt(item)),
            "project" => lines.push(project::receipt(item)),
            "inquiry" => lines.push(inquiry::receipt(item)),
            "message" => lines.push(message::receipt(item)),
            "meeting" => lines.push(meeting::receipt(item)),
            "coordination" => lines.push(coordination::result(item)),
            "assignment" => lines.push(assignment::receipt(item)),
            "model_config" => lines.push(model_config::receipt(item)),
            "directory" => lines.push(format!(
                "{} {}",
                tr("Directory created", "已创建目录"),
                label(&item["project"])
            )),
            "imported" => lines.push(format!(
                "{} {} · {} {}",
                tr("Imported", "已接入"),
                label(&item["project"]),
                tr("Snapshot", "快照"),
                label(&item["snapshot_id"])
            )),
            "profile" => lines.push(format!(
                "{} {} ({}) · {} · {}",
                tr("Saved profile", "已保存实例"),
                label(&item["profile_id"]),
                label(&item["account"]),
                label(&item["harness"]),
                label(&item["model"])
            )),
            "created" => lines.push(format!(
                "{} {} #{}",
                tr("Created", "已创建"),
                label(&item["name"]),
                label(&item["id"])
            )),
            "joined" => lines.push(format!(
                "{} {} · {} {} · v{}",
                tr("Joined", "已入组"),
                label(&item["project"]),
                items(&item["added"]).len(),
                tr("people", "人"),
                item["version"]
            )),
            "group" => lines.push(format!(
                "{} {}",
                tr("Group", "小组"),
                label(&item["group_id"])
            )),
            _ => {}
        }
    }
    if b["state"] == "obsolete" && b["reason"].is_string() {
        lines.push(format!(
            "{} ({}) · {}",
            tr("Plan invalidated before execution", "方案执行前已失效"),
            label(&b["reason"]),
            tr("0 work orders changed", "0 张工单变更"),
        ));
    } else if b["reason"].is_string() {
        lines.push(format!(
            "{} {} · Ctrl+O",
            tr("Paused", "暂停原因"),
            label(&b["reason"])
        ))
    }
    lines.join("\n")
}

#[test]
fn v2_matter_dismiss_displays_the_local_effect_and_distinct_versions() {
    let target = serde_json::json!({"kind":"matter_dismiss","matter_id":"CM-01","revision":7,
        "project":"scope","instance":"uid-1","goal":"goal-1"});
    let panel = review(
        &serde_json::json!({"kind":"plan","revision":1,"review_id":"review-1","effect":target}),
    );
    for field in ["CM-01", "v7", "scope", "uid-1", "goal-1", "review-1"] {
        assert!(panel.contains(field), "{panel}");
    }
    let done = receipt(&serde_json::json!({"id":"card","state":"done","revision":1,
        "matter_id":"CM-01","status":"cancelled","matter_revision":8}));
    assert!(done.contains("CM-01") && done.contains("v8"), "{done}");
}

#[test]
fn v2_direct_review_leads_with_the_frozen_dispatch_effect() {
    for (dispatch, summary) in [
        ("execute", tr("May start work", "获批后可开工")),
        ("hold", tr("Held until release", "暂停，解除后才可开工")),
        ("register", tr("Draft only", "仅草稿，不开工")),
    ] {
        let mut r = serde_json::json!({"kind":"plan","original":"x".repeat(2000),
            "effect":{"kind":"goal","action":"create","secretary_direct":true,
            "leader":"8381","assignee":"8382","input":{"item":1,"dispatch":dispatch},
            "target":{"project":"delta","instance":"uid-1"}}});
        for manager in [false, true] {
            if manager {
                r["effect"]["bypassed_manager"] = serde_json::json!("8390");
                r["effect"]["manager_epoch"] = serde_json::json!(31);
            }
            let panel = review(&r);
            let first = panel.lines().next().unwrap();
            assert_eq!(first.contains("#8390"), manager);
            for detail in [summary, "#8381", "#8382", "delta"] {
                assert!(first.contains(detail), "{first}");
            }
        }
    }
}

#[test]
fn v2_direct_review_names_the_route_and_recipient() {
    let effect = serde_json::json!({"kind":"goal","action":"create","secretary_direct":true,
      "leader":"8381","assignee":"8382","input":{"item":1,"outcome":"O-1"},
      "target":{"project":"delta","instance":"uid-1"}});
    let panel = review(
        &serde_json::json!({"kind":"plan","revision":1,"review_id":"review-1","effect":effect}),
    );
    for field in [
        "#8381",
        "#8382",
        "delta",
        "uid-1",
        "O-1",
        tr("direct dispatch", "直接派单"),
    ] {
        assert!(panel.contains(field), "{panel}");
    }
}

#[test]
fn v2_direct_review_distinguishes_a_required_independent_verifier() {
    for required in [Value::Null, Value::Bool(false), Value::Bool(true)] {
        let card = serde_json::json!({"kind":"plan",
            "effect":{"kind":"goal","action":"create","secretary_direct":true,
                "leader":"8381","assignee":"8382","target":{"project":"delta","instance":"uid-1"},
                "input":{"item":1,"work_kind":"read_only","require_independent":required}}});
        assert_eq!(
            review(&card).contains(goal::independent_review()),
            required == true
        );
    }
}

#[test]
fn staffing_review_distinguishes_groups_with_the_same_display_name() {
    let render = |id: Value| {
        review(&serde_json::json!({
            "kind":"plan","revision":1,"review_id":"review-1",
            "effect":{"kind":"staffing","create":0,"transfer":1,
                "target":{"project":"alpha","leader":"1111","version":3,
                    "group":{"name":"Review","id":id}}}
        }))
    };
    for id in ["G-0000000000000001", "G-0000000000000002"] {
        let card = render(Value::from(id));
        assert!(card.contains(&format!("Review ({id})")), "{card}");
    }
    let new_group = render(Value::Null);
    assert!(new_group.contains(&format!("{} Review", tr("Create group", "新建小组"))));
    assert!(!new_group.contains("Review ("));
}
