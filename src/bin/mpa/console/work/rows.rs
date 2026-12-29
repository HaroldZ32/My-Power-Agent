use super::*;

pub(super) struct Entry {
    pub row: Row,
    pub target: Value,
}

impl Entry {
    fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        detail: impl Into<String>,
        target: Value,
    ) -> Self {
        let row = Row {
            id: id.into(),
            title: view::visible(&title.into()).replace('\n', " "),
            subtitle: view::visible(&subtitle.into()).replace('\n', " "),
            detail: view::visible(&detail.into()),
            ops: vec![],
        };
        Self { row, target }
    }
}

pub(in crate::console) fn label(s: &str) -> &str {
    match s {
        "projects" => tr("Projects", "全部工程"),
        "project" => tr("Overview", "工程概况"),
        "team" => tr("Team", "团队"),
        "groups" => tr("Groups", "小组"),
        "orders" => tr("Tasks", "工单"),
        "order" => tr("Task details", "工单详情"),
        "runs" => tr("Runs", "执行记录"),
        "goals" => tr("Goals", "根目标"),
        "attention" => tr("Issues", "需关注"),
        "decisions" => tr("Your decisions", "待我处理"),
        "meetings" => tr("Meetings", "会议"),
        "deliveries" => tr("Deliveries", "交付"),
        "history" => tr("History", "历史"),
        "question" => tr("Question", "请示"),
        "scope_review" => tr("Review write scope", "追加写入范围"),
        "proposal" => tr("Proposal", "提案"),
        "delivery" => tr("Delivery", "交付"),
        "staffing" => tr("Staffing request", "缺员申请"),
        "event" => tr("Work event", "工单事件"),
        "run" => tr("Run", "执行"),
        "leader" => tr("Leader", "负责人"),
        "member" => tr("Member", "成员"),
        "user" => tr("You", "用户"),
        "dependency" => tr("Wait for upstream", "等上游"),
        "children" => tr("Wait for subtasks", "等子单"),
        "invalid_owner" => tr("Check assignment", "核对责任人"),
        "parent_locked" => tr("Parent on hold", "上级暂停"),
        "on_demand" => tr("On demand", "按需"),
        "resident" => tr("Resident", "常驻"),
        "active" => tr("Active", "正常"),
        "paused" => tr("Paused", "暂停"),
        "ended" => tr("Ended", "已结束"),
        "all" => tr("All", "全部"),
        "run_timeout" => tr("Run timed out", "执行超时"),
        "run_interrupted" => tr(
            "Run interrupted. Inspect work before retrying.",
            "执行中断，请先核对现有工作。",
        ),
        "host_exited" => tr("Host exited before submission", "宿主在提交前退出"),
        "invalid_result" => tr("Result could not be accepted", "结果未通过校验"),
        "invalid_commit" => tr("Invalid commit", "提交版本无效"),
        "incompatible_host" => tr("Incompatible host", "宿主不兼容"),
        "run_failed" => tr(
            "Run failed. Review the original task for details.",
            "执行失败，请到原工程核对工单。",
        ),
        "included" => tr("Subtasks in total", "计入统计的子单"),
        "issue" => tr("Open issue", "未结问题"),
        "missing_snapshot" => tr("Awaiting snapshot", "等待快照"),
        "missing_baseline" => tr("Missing baseline", "缺少基线"),
        "missing_snapshot_base" => tr("Missing task baseline", "缺少工单基线"),
        "submit" => tr("Submitted", "已提交"),
        "accept" => tr("Accepted", "已验收"),
        "PREPARING" => tr("Preparing", "正在准备"),
        "EXCHANGE" => tr("Discussion", "收集意见"),
        "REVIEW" => tr("Review", "归纳复核"),
        "FINALIZING" => tr("Archiving", "正在归档"),
        "CLOSED" => tr("Closed", "已归档"),
        "CANCELLED" => tr("Cancelled", "已取消"),
        "QUEUED" => tr("Queued", "已排队"),
        "ISSUED" => tr("Awaiting receipt", "等待回执"),
        "SUCCEEDED" => tr("Delivered", "交付完成"),
        "FAILED" => tr("Failed", "执行失败"),
        "REVOKED" => tr("Revoked", "已撤权"),
        "UNCERTAIN" => tr("Verify result", "核对结果"),
        "DRIFTED" => tr("Base changed", "基线变化"),
        "WAITING_USER" => tr("Waiting for you", "等你答复"),
        "WAITING_APPROVAL" => tr("Awaiting approval", "等待授权"),
        "" => tr("Work", "工作看板"),
        other => conversation::cards::label(other),
    }
}

fn display(person: &Value) -> String {
    match person["agent_id"].as_str() {
        Some(id) => format!("{} #{id}", text(&person["display_name"])),
        None => tr("Unassigned", "未指派").into(),
    }
}

fn time(ms: &Value) -> String {
    ms.as_i64()
        .map(conversation::time_label)
        .unwrap_or_else(|| tr("Unknown", "未知").into())
}

fn person(scope: &Value, p: &Value) -> Value {
    let mut req = request("person", scope);
    req["agent_id"] = p["agent_id"].clone();
    req["identity"] = p["identity"].clone();
    req
}

fn order(scope: &Value, id: &Value) -> Value {
    let mut req = request("order", scope);
    req["order_id"] = id.clone();
    req
}

fn activity(scope: &Value, kind: &str, id: &Value) -> Value {
    let mut req = request(
        if kind == "meeting" {
            "meeting"
        } else {
            "activity"
        },
        scope,
    );
    req["kind"] = json!(kind);
    req["id"] = id.clone();
    req
}

fn counter(goal: &Value) -> String {
    format!(
        "{} {} / {} · {} {}",
        label("accepted"),
        goal["accepted"],
        goal["children"],
        label("cancelled"),
        goal["cancelled"]
    )
}

fn actor(item: &Value) -> String {
    match text(&item["actor"]) {
        "" => "—".into(),
        a if a.chars().all(|c| c.is_ascii_digit()) => format!("#{a}"),
        a => label(a).into(),
    }
}

pub(in crate::console) fn reason(raw: &str) -> String {
    match raw.split_once(':') {
        Some((kind, id)) => format!("{} {id}", label(kind)),
        None => label(raw).into(),
    }
}

fn owner(item: &Value) -> String {
    owner_caption(item, text(&item["display_name"]))
}

fn card(item: &Value) -> String {
    let mut lines = vec![
        format!("{}  {}", text(&item["id"]), text(&item["outcome"])),
        format!(
            "{} · {} · {}",
            label(text(&item["phase"])),
            label(text(&item["next"])),
            actor(item)
        ),
    ];
    if item["owner"].is_string() {
        lines.push(format!("{}  {}", tr("Owner", "责任人"), owner(item)));
    }
    if item["children"].as_u64().is_some_and(|n| n > 0)
        || item["cancelled"].as_u64().is_some_and(|n| n > 0)
    {
        lines.push(counter(item));
    }
    if let Some(reason) = item["failure"].as_str() {
        lines.push(label(reason).into());
    }
    for blocker in items(&item["blockers"]) {
        lines.push(reason(text(blocker)));
    }
    for (key, name) in [
        ("scope", tr("Scope", "范围")),
        ("acceptance", tr("Acceptance criteria", "验收标准")),
        (
            "note",
            if item["state"] == "SUBMITTED" {
                tr("Earlier note", "此前记录")
            } else {
                tr("Note", "说明")
            },
        ),
        ("evidence", tr("Evidence", "交付证据")),
        ("commit", tr("Commit", "提交版本")),
        ("artifact_id", tr("Artifact", "制品")),
    ] {
        if let Some(s) = item[key].as_str().filter(|s| !s.is_empty()) {
            lines.push(format!("{name}  {s}"));
        }
    }
    if let Some(rev) = item["revision"].as_i64() {
        lines.push(format!("{} v{rev}", tr("Accepted version", "正式版本")));
    }
    lines.push(format!(
        "{}  {}",
        tr("Updated", "更新"),
        time(&item["updated_ms"])
    ));
    lines.join("\n")
}

#[test]
fn held_goals_still_count_toward_the_project_total() {
    let mut project = serde_json::json!({"project":"Fern", "version":12, "mode":"on_demand",
        "goals":2, "active_dispatch":{"count":1}});
    for active in [1, 0] {
        let text = overview(&project);
        assert!(
            text.contains(&format!("{} 2", tr("Total goals", "目标总数"))),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "{} {active}",
                tr("Active dispatches", "当前有效派发")
            )),
            "{text}"
        );
        project["active_dispatch"] = Value::Null;
    }
}

fn overview(p: &Value) -> String {
    let mut lines = vec![
        format!(
            "{} · {} · {} · v{}",
            text(&p["project"]),
            label(text(&p["mode"])),
            label(text(&p["status"])),
            p["version"]
        ),
        format!(
            "{}  {} · {} {}",
            label("leader"),
            display(&p["leader"]),
            p["members"],
            tr("people", "人")
        ),
        format!(
            "{} {} · {} {}",
            label("attention"),
            p["attention"],
            label("decisions"),
            p["decisions"]
        ),
    ];
    if p["mode"] == "on_demand" {
        if p["stopped"] == true {
            lines.push(
                tr(
                    "Project stopped · resume to allow new claims",
                    "工程已停止 · 恢复后才可领取",
                )
                .into(),
            );
        } else {
            lines.push(format!(
                "{} {} · {} {}",
                tr("Total goals", "目标总数"),
                p["goals"].as_u64().unwrap_or_default(),
                tr("Active dispatches", "当前有效派发"),
                p["active_dispatch"]["count"].as_u64().unwrap_or_default()
            ));
        }
        if p["executor"] == false {
            lines.push(label("executor_off").into());
        }
    }
    if let Some(counts) = p["counts"].as_object() {
        lines.push(
            counts
                .iter()
                .map(|(key, count)| format!("{} {count}", label(key)))
                .collect::<Vec<_>>()
                .join(" · "),
        );
    }
    if p["goal"].is_object() {
        lines.push(format!(
            "{}  {}\n{}",
            label("goals"),
            text(&p["goal"]["outcome"]),
            counter(&p["goal"])
        ));
    }
    if p["highlight"].is_object() {
        let h = &p["highlight"];
        let why = if h["blocker"].is_string() {
            reason(text(&h["blocker"]))
        } else {
            label(text(&h["next"])).to_owned()
        };
        lines.push(format!(
            "{} · {} · {}\n{}",
            label(text(&h["phase"])),
            actor(h),
            why,
            text(&h["outcome"])
        ));
    }
    lines.push(format!(
        "{}  {}",
        tr("Updated", "更新"),
        time(&p["updated_ms"])
    ));
    lines.join("\n")
}

impl Panel {
    pub(super) fn entries(&self, app: &App) -> Vec<Entry> {
        let s = &self.snapshot;
        let mut list = Vec::new();
        match self.view() {
            "project" => project(&mut list, s, app),
            "order" => detail(&mut list, s, app),
            "projects" => {
                for p in items(&s["items"]) {
                    let view = match self.open {
                        Some(Section::Orders) => "orders",
                        Some(Section::Team) => "team",
                        Some(Section::Meetings) => "meeting",
                        _ => match text(&self.request["filter"]) {
                            "attention" => "orders",
                            "decisions" => "decisions",
                            _ => "project",
                        },
                    };
                    let mut target = request(view, p);
                    if view == "orders" && self.open.is_none() {
                        target["filter"] = json!("attention");
                    }
                    let tag = if p["decisions"] != 0 {
                        format!("◆ {}  ", p["decisions"])
                    } else if p["attention"] != 0 {
                        format!("! {}  ", p["attention"])
                    } else {
                        String::new()
                    };
                    list.push(Entry::new(
                        text(&p["instance"]),
                        format!("{tag}{}", text(&p["project"])),
                        format!(
                            "{} · {} {}",
                            display(&p["leader"]),
                            p["members"],
                            tr("people", "人")
                        ),
                        overview(p),
                        target,
                    ));
                }
            }
            "team" => {
                for p in items(&s["items"]) {
                    let current = &p["current"];
                    let detail = if current.is_object() {
                        card(current)
                    } else {
                        tr("No current task", "暂无当前工单").into()
                    };
                    let target = if app.capability("people.workspace.v1") {
                        person(s, p)
                    } else {
                        let mut q = request("orders", s);
                        q["owner"] = p["agent_id"].clone();
                        q["identity"] = p["identity"].clone();
                        q
                    };
                    list.push(Entry::new(
                        text(&p["identity"]),
                        display(p),
                        format!(
                            "{} · {} {}",
                            label(text(&p["role"])),
                            p["work"],
                            label("orders")
                        ),
                        detail,
                        target,
                    ));
                }
                if self.can_staff() {
                    list.push(Entry::new(
                        "arrange",
                        tr("+ Add via secretary", "+ 增员 · 请秘书安排"),
                        if list.is_empty() {
                            tr("No team yet", "未组队")
                        } else {
                            tr("Unsent draft", "仅起草")
                        },
                        tr(
                            "Open a draft without sending or hiring.",
                            "打开草稿，不发送、不增员。",
                        ),
                        request("arrange", s),
                    ));
                    if app.staffing_supported() {
                        list.push(Entry::new(
                            "staff",
                            tr("M Pick people manually", "M 手选成员"),
                            label("team"),
                            tr(
                                "Choose people and review before applying.",
                                "手动选择人员并在提交前核对。",
                            ),
                            request("staff", s),
                        ));
                    }
                }
                if app.capability("work.groups.v1") {
                    list.push(Entry::new(
                        "groups",
                        label("groups"),
                        "G",
                        text(&s["project"]),
                        request("groups", s),
                    ));
                }
            }
            "" => list.push(Entry::new(
                "unavailable",
                tr("Work overview unavailable", "工作看板不可用"),
                tr("R Refresh", "R 刷新"),
                tr(
                    "Update the local daemon or use Conversation and mpa --legacy.",
                    "请更新本机服务，或用对话页与 mpa --legacy 查看。",
                ),
                Value::Null,
            )),
            _ => {
                for item in items(&s["items"]) {
                    let kind = text(&item["kind"]);
                    let key = text(&item["id"]);
                    let (title, sub, detail, target) = match kind {
                        "order" => (
                            text(&item["outcome"]).into(),
                            format!("{} · {key}", label(text(&item["phase"]))),
                            card(item),
                            order(s, &item["id"]),
                        ),
                        "run" => {
                            let state = match text(&item["state"]) {
                                "wait" => label("waiting"),
                                "unknown" => tr("Unknown", "未知"),
                                value => label(value),
                            };
                            let model = |key: &str| {
                                item[key].as_str().unwrap_or(tr("Unverified", "未核实"))
                            };
                            let info = format!(
                                "{key} · {}\n{} — {}\n{} · {}\n{}  {} / {}\n{}  {}\n{}  {} / {} · {}",
                                owner(item),
                                time(&item["started_ms"]),
                                time(&item["ended_ms"]),
                                state,
                                text(&item["harness"]),
                                tr("Requested", "请求"),
                                model("requested"),
                                model("effort"),
                                tr("Sent effort", "传递强度"),
                                model("sent_effort"),
                                tr("Reported", "报告"),
                                model("reported"),
                                model("reported_effort"),
                                models::effort_status(&item["effort_status"], &item["reported_effort"])
                            );
                            (time(&item["started_ms"]), state.into(), info, Value::Null)
                        }
                        _ => {
                            let target = if kind == "event" {
                                if item["order_id"]
                                    .as_str()
                                    .is_some_and(|id| id.starts_with("WO-"))
                                {
                                    order(s, &item["order_id"])
                                } else {
                                    Value::Null
                                }
                            } else {
                                activity(s, kind, &item["id"])
                            };
                            let title = text(&item["title"]);
                            let phase = item["state"].as_str().map(label).unwrap_or_default();
                            (
                                title.into(),
                                format!("{} · {phase}", label(kind)),
                                format!("{title}\n{key}\n{phase}\n{}", time(&item["updated_ms"])),
                                target,
                            )
                        }
                    };
                    list.push(Entry::new(
                        format!("{kind}:{key}"),
                        title,
                        sub,
                        detail,
                        target,
                    ));
                }
            }
        }
        if let Some(next) = self.next() {
            list.push(Entry::new(
                "next",
                tr("Next page", "下一页"),
                "→",
                tr("Esc returns to this page.", "Esc 返回当前页。"),
                next,
            ));
        }
        if list.is_empty() {
            let hint = if self.view() == "projects" {
                tr(
                    "Clear the filter or open /new in Conversation.",
                    "清除筛选，或在秘书对话用 /new 接入项目。",
                )
            } else {
                tr(
                    "Clear the filter, refresh or press Esc to go back.",
                    "清除筛选、刷新或按 Esc 返回。",
                )
            };
            list.push(Entry::new(
                "empty",
                tr("No results", "暂无记录"),
                tr("R Refresh", "R 刷新"),
                hint,
                Value::Null,
            ));
        }
        list
    }
}

fn project(list: &mut Vec<Entry>, s: &Value, app: &App) {
    let summary = overview(s);
    for (kind, key) in [
        ("decisions", "decisions"),
        ("attention", "attention"),
        ("team", "members"),
        ("orders", "total"),
        ("goals", "goals"),
        ("meetings", ""),
        ("deliveries", ""),
        ("history", ""),
    ] {
        if matches!(kind, "decisions" | "attention" | "goals") && s[key] == 0 {
            continue;
        }
        let mut target = request(
            if matches!(kind, "goals" | "attention") {
                "orders"
            } else {
                kind
            },
            s,
        );
        if kind != target["view"] {
            target["filter"] = json!(kind);
        }
        let count = if key.is_empty() {
            String::new()
        } else {
            format!("  {}", s[key])
        };
        list.push(Entry::new(
            kind,
            format!("{}{count}", label(kind)),
            text(&s["project"]),
            &summary,
            target,
        ));
        if kind == "team" && app.capability("work.groups.v1") {
            list.push(Entry::new(
                "groups",
                label("groups"),
                "G",
                &summary,
                request("groups", s),
            ));
        }
    }
    if let Some(counts) = s["counts"].as_object() {
        for (key, n) in counts {
            let mut target = request("orders", s);
            target["filter"] = json!(key);
            list.push(Entry::new(
                format!("count:{key}"),
                format!("{}  {n}", label(key)),
                label("orders"),
                &summary,
                target,
            ));
        }
    }
}

fn detail(list: &mut Vec<Entry>, s: &Value, app: &App) {
    let o = &s["order"];
    let id = &o["id"];
    let title = text(&o["outcome"]).chars().take(120).collect::<String>();
    list.push(Entry::new(
        "detail",
        &title,
        label(text(&o["phase"])),
        card(o),
        Value::Null,
    ));
    // A task may depend on hundreds of other tasks. The evidence belongs
    // to its own detail row, not every link in the list.
    let context = format!("{}  {title}", text(id));
    let mut add = |key: &str, title: String, sub: &str, target: Value| {
        let hint = if key == "review" {
            tr(
                "Enter opens the original review. Check the action before confirming.",
                "按 Enter 进入原工程。核对操作后再确认。",
            )
        } else {
            tr(
                "Enter opens this item. Esc returns here.",
                "按 Enter 查看所选项，Esc 返回。",
            )
        };
        list.push(Entry::new(
            key,
            title,
            sub,
            format!("{context}\n{hint}"),
            target,
        ));
    };
    for dep in items(&o["dependencies"]) {
        add(
            &format!("dep:{dep}"),
            format!("{}  {}", tr("Upstream", "上游工单"), text(dep)),
            label("dependency"),
            order(s, dep),
        );
    }
    if s["historical"] == true {
        if o["parent"].is_string() {
            add(
                "parent",
                text(&o["parent"]).into(),
                tr("Parent goal", "上级目标"),
                order(s, &o["parent"]),
            );
        }
        let mut q = request("runs", s);
        q["order_id"] = id.clone();
        add("runs", label("runs").into(), text(id), q);
        return;
    }
    for meeting in items(&o["meetings"]) {
        add(
            &format!("meeting:{meeting}"),
            text(meeting).into(),
            label("meeting"),
            activity(s, "meeting", meeting),
        );
    }
    for need in items(&o["staffing"]) {
        add(
            &format!("staff:{need}"),
            text(need).into(),
            label("staffing"),
            activity(s, "staffing", need),
        );
    }
    if o["owner_verified"] == true
        && !text(&o["owner"]).trim().is_empty()
        && o["person"]["agent_id"] == o["owner"]
        && !text(&o["person"]["identity"]).trim().is_empty()
        && app.capability("people.workspace.v1")
    {
        add(
            "owner",
            display(&o["person"]),
            tr("Owner", "责任人"),
            person(s, &o["person"]),
        );
    }
    if o["parent"].is_string() {
        add(
            "parent",
            text(&o["parent"]).into(),
            tr("Parent goal", "上级目标"),
            order(s, &o["parent"]),
        );
    } else {
        for key in ["children", "accepted", "cancelled"] {
            if o[key] == 0 {
                continue;
            }
            let mut q = request("orders", s);
            q["parent"] = id.clone();
            if key != "children" {
                q["filter"] = json!(key);
            } else {
                q["filter"] = json!("included");
            }
            let title = if key == "children" {
                tr("Subtasks", "子单")
            } else {
                label(key)
            };
            add(key, format!("{title}  {}", o[key]), &counter(o), q);
        }
        let mut q = request("team", s);
        q["goal"] = id.clone();
        add(
            "participants",
            tr("People by goal", "按目标看参与者").into(),
            label("team"),
            q,
        );
    }
    for view in ["runs", "meetings", "deliveries"] {
        let mut q = request(view, s);
        q["order_id"] = id.clone();
        add(view, label(view).into(), text(id), q);
    }
    if app.capability("work.groups.v1") {
        let mut q = request("groups", s);
        q["order_id"] = id.clone();
        add("groups", label("groups").into(), "G", q);
    }
    add(
        "review",
        tr("Review in project", "在工程中核对").into(),
        tr(
            "Pause, resume, reply, review or retry",
            "暂停、恢复、答复、验收或重试",
        ),
        activity(s, "order", id),
    );
}
