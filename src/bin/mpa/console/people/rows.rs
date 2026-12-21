use super::*;

pub(super) fn row(
    id: impl Into<String>,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    detail: impl Into<String>,
) -> Row {
    Row {
        id: id.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        detail: detail.into(),
        ops: vec![],
    }
}

fn when(v: &Value) -> String {
    v.as_i64()
        .map(conversation::time_label)
        .unwrap_or_else(|| tr("unknown", "未知").into())
}

pub(super) fn role(key: &str) -> &str {
    match key {
        "leader" => tr("Leader", "负责人"),
        "member" => tr("Member", "工程成员"),
        "secretary" => tr("Secretary", "秘书"),
        "manager" => tr("Manager", "总经理"),
        "on_demand" => tr("On demand", "按需"),
        "resident" => tr("Resident", "常驻"),
        "service" => tr("Service", "服务"),
        "idle" => tr("Idle", "空闲"),
        "assigned" => tr("Assigned", "在任"),
        "active" => tr("Active", "执行中"),
        "queued" => tr("Queued", "排队"),
        "waiting" => tr("Waiting", "等待"),
        "review" => tr("Review", "待审"),
        "starting" => tr("Starting", "启动中"),
        "running" => tr("Running", "执行中"),
        "finishing" => tr("Finishing", "收尾中"),
        "unverified" => tr("Unverified", "未核实"),
        "user_review" => tr("Your review", "待用户验收"),
        "leader_review" => tr("Leader review", "待负责人验收"),
        "accepted" => tr("Accepted", "已验收"),
        "cancelled" => tr("Cancelled", "已取消"),
        "draft" => tr("Draft", "草稿"),
        "failed" => tr("Failed", "失败"),
        "RECORDED" => tr("Recorded", "已记录"),
        "UNKNOWN" => tr("Unknown", "未知"),
        "FINISHING" => tr("Finishing", "收尾中"),
        _ => state_label(key),
    }
}

fn counts(c: &Value) -> String {
    [
        ("active", tr("Active", "执行中")),
        ("queued", tr("Queued", "排队")),
        ("waiting", tr("Waiting", "等待")),
        ("review", tr("Review", "待审")),
        ("failed", tr("Failed", "失败")),
        ("accepted", tr("Accepted", "已验收")),
        ("cancelled", tr("Cancelled", "已取消")),
    ]
    .iter()
    .map(|(k, label)| format!("{label} {}", c[*k].as_u64().unwrap_or(0)))
    .collect::<Vec<_>>()
    .join(" · ")
}

pub(super) fn name(p: &Value) -> String {
    format!("{} #{}", text(&p["display_name"]), text(&p["id"]))
}

fn appointment_name(a: &Value) -> String {
    let project = text(&a["project"]);
    let role = role(text(&a["role"]));
    if project.is_empty() {
        role.into()
    } else {
        format!("{project} · {role}")
    }
}

fn report(value: &Value) -> &str {
    value.as_str().unwrap_or(tr("unverified", "未核实"))
}

fn effort_report(r: &Value) -> String {
    let status = match text(&r["effort_status"]) {
        "verified" => tr("verified", "已核实"),
        "mismatch" => tr("mismatch", "不一致"),
        "rejected" => tr("rejected", "已拒绝"),
        _ => tr("unverified", "未核实"),
    };
    format!(
        "{}  {}\n{}  {} · {}  ({status})",
        tr("Sent effort", "下发强度"),
        r["sent_effort"].as_str().unwrap_or("—"),
        tr("Host report", "宿主报告"),
        report(&r["actual"]),
        r["reported_effort"].as_str().unwrap_or("—")
    )
}

fn runtime(a: &Value) -> String {
    let config = &a["runtime"];
    let chosen = if config["harness"].is_string() {
        models::display(config)
    } else {
        tr("Unconfigured", "未配置").into()
    };
    let mut lines = vec![
        format!("{}   {}", appointment_name(a), role(text(&a["mode"]))),
        format!("{}  {chosen}", tr("Selected", "已选")),
        format!(
            "{}  {}",
            tr("Effort", "推理强度"),
            config["effort"].as_str().unwrap_or(tr("default", "默认"))
        ),
        effort_report(config),
    ];
    if let Some(sub) = a["sub_model"].as_str() {
        lines.push(format!("{}  {sub}", tr("Sub-model", "子模型")));
    }
    if let Some(level) = a["sub_effort"].as_str() {
        lines.push(format!(
            "{}  {level}",
            tr("Sub-model effort", "子模型推理强度")
        ));
    }
    for group in items(&a["groups"]) {
        let label = if group["contact"] == true {
            tr("Group contact", "小组联络人")
        } else {
            tr("Group", "小组")
        };
        lines.push(format!(
            "{label}  {} · {}",
            text(&group["name"]),
            text(&group["group_id"])
        ));
    }
    if a["pending"].is_object() {
        lines.push(format!(
            "{}  {} · {}\n{}  {}",
            tr("Pending", "待生效"),
            models::display(&a["pending"]),
            a["pending"]["effort"]
                .as_str()
                .unwrap_or(tr("default", "默认")),
            tr("After Run", "当前执行结束后"),
            text(&a["after_run"])
        ));
    }
    if a["lifecycle"].is_string() {
        lines.push(format!(
            "{}  {}",
            tr("Host state", "宿主状态"),
            text(&a["lifecycle"])
        ));
    }
    if let Some(t) = config["observed_ms"].as_i64() {
        lines.push(format!(
            "{}  {}",
            tr("Last activity", "最近活动"),
            conversation::time_label(t)
        ));
    }
    lines.join("\n")
}

fn order_phase(o: &Value) -> &str {
    role(o["phase"].as_str().unwrap_or_else(|| text(&o["state"])))
}

fn order_description(o: &Value) -> String {
    let relation = if o["relation"] == "participant" {
        tr("Participated", "历史参与")
    } else {
        tr("Responsible", "负责")
    };
    let mut lines = vec![
        format!("{} · {} · {relation}", text(&o["project"]), order_phase(o)),
        text(&o["outcome"]).into(),
        text(&o["order_id"]).into(),
    ];
    if let Some(parent) = o["parent"].as_str() {
        lines.push(format!("{}  {parent}", tr("Parent", "上级目标")));
    }
    if o["owner"].is_string() {
        lines.push(format!("{}  #{}", tr("Owner", "责任人"), text(&o["owner"])));
    }
    for reason in items(&o["blockers"]) {
        lines.push(format!(
            "{}  {}",
            tr("Blocked by", "等待条件"),
            text(reason)
        ));
    }
    lines.push(format!(
        "{}  {}",
        tr("Updated", "更新"),
        when(&o["updated_ms"])
    ));
    if !items(&o["milestones"]).is_empty() {
        lines.push(tr("Latest state changes", "各状态最近记录").into());
        for event in items(&o["milestones"]) {
            lines.push(format!(
                "{}  {}",
                when(&event["at_ms"]),
                role(text(&event["state"]))
            ));
        }
    }
    lines.join("\n")
}

fn staff_hint() -> &'static str {
    tr("Local Chat · /staff to add", "在本机对话输入 /staff 增员")
}

fn overview(data: &Value, directory: bool) -> String {
    let mut lines = Vec::new();
    if items(&data["appointments"]).is_empty() {
        lines.push(staff_hint().into());
    }
    if directory {
        lines.push(name(data));
    }
    lines.push(counts(&data["counts"]));
    if data["current"].is_object() {
        lines.push(order_description(&data["current"]));
    } else {
        lines.push(tr("No current orders.", "暂无当前工单。").into());
    }
    for a in items(&data["appointments"]) {
        lines.push(runtime(a));
    }
    for r in items(&data["reports"]) {
        lines.push(format!(
            "{} · {} #{} · {}",
            text(&r["project"]),
            tr("Report", "工作汇报"),
            r["submission_id"],
            when(&r["created_ms"])
        ));
    }
    lines.join("\n\n")
}

fn person_row(p: &Value) -> Row {
    let appointments = items(&p["appointments"]);
    let role = appointments
        .first()
        .map(appointment_name)
        .unwrap_or_else(|| tr("No appointment", "暂无任职").into());
    let extra = appointments.len().saturating_sub(1);
    let subtitle = if extra > 0 {
        format!("{role} +{extra}")
    } else {
        role
    };
    row(
        format!("person:{}", text(&p["identity"])),
        name(p),
        subtitle,
        overview(p, true),
    )
}

fn order_row(o: &Value) -> Row {
    row(
        format!("order:{}:{}", text(&o["instance"]), text(&o["order_id"])),
        text(&o["outcome"]),
        format!("{} · {}", text(&o["project"]), order_phase(o)),
        order_description(o),
    )
}

fn run_row(r: &Value) -> Row {
    let state = role(text(&r["state"]));
    let start = when(&r["started_ms"]);
    let mut lines = vec![
        format!("{} · {state}", text(&r["project"])),
        format!("Run  {}", text(&r["run"])),
        format!("{}  {}", tr("Order", "工单"), text(&r["order_id"])),
        format!("{}  {start}", tr("Start", "开始")),
        format!("{}  {}", tr("End", "结束"), when(&r["ended_ms"])),
        format!(
            "{}  {} · {} · {}",
            tr("Requested", "已请求"),
            text(&r["harness"]),
            report(&r["requested"]),
            report(&r["effort"])
        ),
        effort_report(r),
    ];
    if let Some(id) = r["meeting_id"].as_str() {
        lines.push(format!(
            "{}  {id} · {}",
            tr("Meeting", "会议"),
            text(&r["stage"])
        ));
    }
    if r["state"] == "FAILED" {
        lines.push(format!(
            "{}  {}",
            tr("Reason", "原因"),
            report(&r["reason"])
        ));
    }
    if let Some(commit) = r["commit"].as_str() {
        lines.push(format!("{}  {commit}", tr("Commit", "提交版本")));
    }
    if r["evidence"] == true {
        lines.push(
            tr(
                "Evidence submitted · Enter to open the order.",
                "已有交付证据 · Enter 打开工单。",
            )
            .into(),
        );
    }
    row(
        format!("run:{}", text(&r["run"])),
        format!("{state} · {start}"),
        text(&r["project"]),
        lines.join("\n"),
    )
}

impl Panel {
    pub(super) fn rows(&self) -> Vec<Row> {
        if let Some(groups) = &self.groups {
            return groups.rows();
        }
        let data = &self.data;
        if let Some(editor) = &self.editor {
            let value = format!(
                "{}▏{}",
                &editor.text[..editor.cursor],
                &editor.text[editor.cursor..]
            );
            return vec![row("search", &value, tr("Search", "搜索"), value.clone())];
        }
        if let Some(chooser) = &self.chooser {
            return chooser
                .options
                .iter()
                .enumerate()
                .map(|(i, (label, _))| {
                    row(
                        format!("choice:{i}"),
                        label,
                        &chooser.title,
                        tr("Enter to select · Esc to cancel", "Enter 选用 · Esc 取消"),
                    )
                })
                .collect();
        }
        let mut rows = match self.section() {
            "directory" => items(&data["items"]).iter().map(person_row).collect(),
            "orders" => items(&data["items"]).iter().map(order_row).collect(),
            "runs" => items(&data["items"]).iter().map(run_row).collect(),
            "appointments" | "configuration" => items(&data["appointments"])
                .iter()
                .map(|a| {
                    let hint = if self.section() == "appointments" {
                        tr("Enter to focus this assignment", "Enter 查看该任职")
                    } else {
                        tr(
                            "Enter to choose a model for this assignment",
                            "Enter 修改该任职的运行配置",
                        )
                    };
                    row(
                        format!(
                            "appointment:{}:{}",
                            text(&a["instance"]),
                            text(&a["appointment"])
                        ),
                        appointment_name(a),
                        role(text(&a["mode"])),
                        format!("{}\n\n{hint}", runtime(a)),
                    )
                })
                .collect(),
            _ => {
                let mut rows = vec![row(
                    "summary",
                    data["current"]["outcome"]
                        .as_str()
                        .unwrap_or(section_label("summary")),
                    name(&data["person"]),
                    overview(data, false),
                )];
                for section in &SECTIONS[1..] {
                    let detail = match *section {
                        "orders" => counts(&data["counts"]),
                        "runs" => tr(
                            "Inspect start times, results and host observations.",
                            "查看执行起止、结果与宿主报告。",
                        )
                        .into(),
                        _ if items(&data["appointments"]).is_empty() => {
                            format!("{}\n{}", tr("No appointment", "暂无任职"), staff_hint())
                        }
                        _ => items(&data["appointments"])
                            .iter()
                            .map(runtime)
                            .collect::<Vec<_>>()
                            .join("\n\n"),
                    };
                    rows.push(row(
                        *section,
                        section_label(section),
                        name(&data["person"]),
                        detail,
                    ));
                }
                rows
            }
        };
        if rows.is_empty() {
            let empty = match self.section() {
                "directory" => tr("No matches", "未找到人员"),
                "configuration" | "appointments" => tr("No appointment", "暂无任职"),
                "runs" => tr(
                    "No verified Runs in this scope.",
                    "此范围内暂无可核实的执行记录。",
                ),
                _ => tr("No orders in this scope.", "此范围内暂无工单。"),
            };
            let filters = tr(
                "P Scope · X Clear filters · R Refresh",
                "P 范围 · X 清除筛选 · R 刷新",
            );
            let detail = match self.section() {
                "directory" | "configuration" | "appointments" => {
                    format!("{}\n{filters}", staff_hint())
                }
                _ => format!("{empty}\n{filters}"),
            };
            rows.push(row("empty", empty, section_label(self.section()), detail));
        }
        if data["next_cursor"].is_string() {
            rows.push(row(
                "next",
                tr("Next page", "下一页"),
                "",
                tr("Esc returns to this page.", "Esc 可返回本页。"),
            ));
        }
        let observed = when(&data["observed_ms"]);
        let meta = format!("{}  {observed}", tr("Observed", "观察时间"));
        for row in &mut rows {
            row.detail.push_str(&format!("\n\n{meta}"));
        }
        rows
    }
}
