use super::*;
use std::fmt::Write;
use Meet::*;

pub(super) fn stage(m: &Value) -> &str {
    match text(&m["phase"]) {
        "PREPARING" => tr("Checking in", "准备报到"),
        "EXCHANGE" => tr("Discussion", "收集意见"),
        "REVIEW" => tr("Review", "归纳复核"),
        "WAITING_USER" if m["question"]["legacy_review"] == true => tr("Needs review", "待核对"),
        "WAITING_USER" => tr("Waiting for you", "等你决定"),
        "FINALIZING" => tr("Archiving", "正在归档"),
        "CLOSED" => tr("Closed", "已归档"),
        "CANCELLED" => tr("Cancelled", "已取消"),
        other => other,
    }
}
fn next(m: &Value) -> &str {
    match text(&m["next"]) {
        "ready" => tr("Check in", "等待报到"),
        "opinion" => tr("Give an opinion", "等待发言"),
        "summary" => tr("Secretary summary", "秘书归纳"),
        "leader_review" => tr("Leader review", "Leader 复核"),
        "decision" => tr("User decision", "用户决定"),
        "review_legacy_invitation" => tr("Check the old invitation", "核对旧版邀请"),
        "reopen_or_resolve" => tr("Reopen or take over", "重开或接手"),
        "verify_or_resume_meeting" => tr(
            "Verify the receipt, recover or cancel",
            "核对回执、恢复或取消",
        ),
        "manager_review" => tr("Manager review", "总经理协调资源"),
        "archive" if m["redirect"].is_string() => tr("See linked meeting", "查看关联会议"),
        "archive" => tr("View records", "查阅记录"),
        other => other,
    }
}
fn progress(m: &Value) -> String {
    format!(
        "{} · {} {}/{} · {} {}/{}",
        stage(m),
        tr("Ready", "报到"),
        m["ready"],
        m["participants"],
        tr("Opinions", "意见"),
        m["opinions"],
        m["participants"]
    )
}

fn role(name: &str) -> &str {
    match name {
        "leader" => tr("Chair", "主持人"),
        "member" => tr("Member", "成员"),
        "manager" => tr("Manager", "总经理"),
        "secretary" => tr("Secretary", "秘书"),
        "user" => tr("User", "用户"),
        "system" => tr("System", "系统"),
        other => other,
    }
}

fn question(out: &mut String, q: &Value) {
    let _ = writeln!(
        out,
        "\n{} · v{}\n{}\n{} · {}",
        tr("Question", "问题"),
        q["revision"],
        text(&q["text"]),
        tr("Acceptance impact", "验收影响"),
        text(&q["impact"])
    );
    options(out, &q["options"]);
    let answer = &q["decision"];
    if let Some(pick) = answer["selection"].as_str() {
        let _ = writeln!(
            out,
            "{} · {}  #{}\n{}",
            tr("User decision", "用户决定"),
            pick,
            answer["message_id"],
            text(&answer["text"])
        );
    }
}
fn options(out: &mut String, opts: &Value) {
    for (i, opt) in items(opts).iter().enumerate() {
        let _ = writeln!(out, "{} · {}", (b'A' + i as u8) as char, text(opt));
    }
}

fn target_status(t: &Value) -> String {
    let phase = if t["claimable"] == true {
        tr("Eligible to start", "可领取")
    } else {
        match text(&t["phase"]) {
            "queued" => tr("Queued", "已排队"),
            "starting" => tr("Starting", "正在启动"),
            "running" => tr("Running", "执行中"),
            "finishing" => tr("Finishing", "正在收尾"),
            "waiting" => tr("Waiting", "等待中"),
            "user_review" => tr("Review due", "待验收"),
            "leader_review" => tr("Leader review", "待 Leader 复核"),
            "draft" => tr("Draft", "草稿"),
            "accepted" => tr("Accepted", "已验收"),
            "failed" => tr("Failed", "失败"),
            "cancelled" => tr("Cancelled", "已取消"),
            _ => tr("Refresh to check", "刷新核对"),
        }
    };
    let mut parts = vec![phase];
    if t["released"] == true {
        parts.push(tr("Meeting hold released", "已解除本会等待"));
    }
    for b in items(&t["blockers"]) {
        parts.push(match text(b) {
            "project_stopped" => tr("New claims paused", "项目已停止领取"),
            "executor_off" => tr("Executor off", "执行器关闭"),
            "manual" => tr("Manual hold", "人工暂停"),
            "approval" => tr("Awaiting approval", "等待审批"),
            "owner_busy" => tr("Owner busy", "负责人忙碌"),
            "project_paused" => tr("Project paused", "项目暂停"),
            code => code,
        });
    }
    let mut label = parts.join(" · ");
    if let Some(n) = t["more_blockers"].as_u64().filter(|n| *n > 0) {
        let _ = write!(label, " · +{n}");
    }
    label
}

pub(super) fn return_line(m: &Value) -> String {
    let receipt = &m["return_receipt"];
    if receipt["minutes"].is_number() {
        let t = items(&receipt["targets"])
            .iter()
            .find(|v| v["id"] == receipt["goal"]);
        if let Some(t) = t {
            return format!("{} · {}", target_status(t), text(&receipt["goal"]));
        }
    }
    format!("{} · {} · {}", stage(m), next(m), text(&m["goal"]))
}

fn return_text(r: &Value) -> String {
    let mut out = String::new();
    if let Some(rev) = r["minutes"].as_i64() {
        let _ = writeln!(
            out,
            "{} v{rev} · #{} · {} @{}\n{}\n{} · {}",
            tr("Archived", "已归档"),
            r["source"],
            tr("Decided by", "决定人"),
            text(&r["decided_by"]),
            text(&r["conclusion"]),
            tr("Conditions", "实施条件"),
            text(&r["conditions"])
        );
        if let Some(seq) = r["decision_source"].as_i64() {
            let _ = writeln!(out, "{} #{seq}", tr("Decision", "决定来源"));
        }
    } else if r["pending"].is_object() {
        let _ = writeln!(
            out,
            "{} · {}",
            tr("Unresolved", "未决事项"),
            text(&r["pending"]["question"])
        );
    }
    for t in items(&r["targets"]) {
        let _ = writeln!(out, "{} · {}", text(&t["id"]), target_status(t));
    }
    let n = r["affected"].as_u64().unwrap_or_default();
    if n > items(&r["targets"]).len() as u64 {
        let _ = writeln!(
            out,
            "{} {n} · {}",
            tr("Affected", "受影响工单"),
            tr("Inspect for details", "进度与汇总查看详情")
        );
    }
    out
}

pub(super) fn card(m: &Value) -> String {
    let q = &m["question"];
    let mut out = format!(
        "{}\n{}\n{} · {}\n",
        text(&m["topic"]),
        progress(m),
        tr("Next", "下一步"),
        next(m)
    );
    if m["return_receipt"].is_object() {
        out.push_str(&return_text(&m["return_receipt"]));
    }
    if !ended(m) {
        let _ = writeln!(out, "{} {}", tr("Round", "轮次"), m["round"]);
        if m["project_paused"] == true || m["project_status"] == "paused" {
            let _ = writeln!(out, "{}", tr("Project paused", "项目已暂停"));
        } else if m["dispatched"] == false {
            let _ = writeln!(
                out,
                "{}",
                tr("Check the related order's status", "查看关联工单的阻塞原因")
            );
        }
        if let Some(t) = m["deadline_ms"].as_i64() {
            let _ = writeln!(
                out,
                "{} {}",
                tr("User deadline", "用户指定期限"),
                super::super::time_label(t)
            );
        }
    }
    if !items(&m["waiting_for"]).is_empty() {
        let _ = writeln!(
            out,
            "{} · {}",
            tr("Waiting for", "等待"),
            str_list(&m["waiting_for"])
        );
    }
    for seat in items(&m["roster"]) {
        let _ = writeln!(
            out,
            "{} · {}",
            person(m, text(&seat["agent"])),
            role(text(&seat["role"]))
        );
    }
    if can_decide(m) {
        let hint = if q["legacy_review"] == true {
            tr(
                "An older release may have requested a decision automatically. Check the discussion first.",
                "旧版可能自动要求你决定。请先核对原讨论。",
            )
        } else {
            tr("Your decision is needed", "需要你决定")
        };
        let _ = writeln!(out, "{hint}");
    }
    for f in items(&m["failures"]) {
        let _ = writeln!(
            out,
            "{} #{} · {}",
            tr("Failed", "失败"),
            text(&f["agent"]),
            text(&f["run"])
        );
        if let Some(why) = f["reason"].as_str() {
            let _ = writeln!(out, "{why}");
        }
    }
    for key in ["stopped", "cancelled_for", "redirect"] {
        if let Some(v) = m[key].as_str() {
            let _ = writeln!(out, "{v}");
        }
    }
    question(&mut out, q);
    let _ = writeln!(
        out,
        "\n{} · #{} · {}\n{}\n{}\n{}",
        tr("Leader", "主持人"),
        text(&m["leader"]),
        text(&m["goal"]),
        text(&m["meeting_id"]),
        text(&q["question_id"]),
        timestamp(m["updated_ms"].as_i64().unwrap_or_default())
    );
    out
}
pub(super) fn detail(v: &Value) -> String {
    let mut out = if v["phase"].is_string() {
        card(v)
    } else {
        let mut s = format!(
            "{} v{} · {}\n",
            tr("Minutes", "纪要"),
            v["revision"],
            text(&v["topic"])
        );
        question(&mut s, &v["question"]);
        s
    };
    let excerpt = &v["excerpt"];
    if excerpt.is_object() {
        let _ = writeln!(
            out,
            "{}\n{} · {}",
            text(&excerpt["conclusion"]),
            tr("Conditions", "实施条件"),
            text(&excerpt["conditions"])
        );
    }
    if v["unavailable"].as_object().is_some_and(|o| !o.is_empty()) {
        let _ = writeln!(
            out,
            "{} · {}",
            tr("Unavailable", "运行异常"),
            v["unavailable"]
        );
    }
    for c in items(&v["cells"]) {
        let _ = writeln!(
            out,
            "{} {} · {} {} · {} {}",
            role(text(&c["role"])),
            person(v, text(&c["agent"])),
            tr("Ready", "报到"),
            c["ready"],
            tr("Opinion", "发言"),
            c["opinion"]
        );
    }
    let d = &v["draft"];
    if d.is_object() {
        if d["needs_verification"] == true {
            out.push_str(tr(
                "\nDraft · verify the original sources\n",
                "\n草稿 · 需核对原文\n",
            ));
        }
        let _ = writeln!(out, "{} [{}]", text(&d["summary"]), d["event"]);
        if let Some(reason) = d["fallback"].as_str() {
            let _ = writeln!(
                out,
                "{} · {reason}",
                tr("Verify fallback", "请核对后备汇总")
            );
        }
        for fact in items(&d["facts"]) {
            let _ = writeln!(
                out,
                "{} · {} · {} · {} [{}]",
                tr("Fact", "事实"),
                person(v, text(&fact["agent"])),
                text(&fact["fact"]),
                text(&fact["basis"]),
                fact["source"]
            );
        }
        for (key, label) in [
            ("alternatives", tr("Disagreement", "分歧")),
            ("consensus", tr("Consensus", "共识")),
        ] {
            for item in items(&d[key]) {
                let _ = writeln!(
                    out,
                    "{label} · {} {}",
                    text(&item["position"]),
                    item["sources"]
                );
            }
        }
        for a in items(&d["assumptions"]) {
            let _ = writeln!(
                out,
                "{} #{} · {}",
                tr("Assumption", "假设"),
                a["source"],
                text(&a["assumption"])
            );
        }
        for item in items(&d["unresolved"]) {
            let _ = writeln!(
                out,
                "{} #{} · {} · {} · {}",
                tr("Unverified", "待核实"),
                item["source"],
                text(&item["question"]),
                tr("Acceptance impact", "验收影响"),
                text(&item["impact"])
            );
        }
        if let Some(follow) = d["followup"]["question"].as_str() {
            let _ = writeln!(out, "{} · {follow}", tr("Follow up", "追问"));
        }
    }
    let _ = writeln!(out, "\n{}\n{v:#}", tr("Source record", "原始记录"));
    out
}
pub(super) fn events(rows: &[Value]) -> String {
    let mut out = String::new();
    for r in rows {
        let _ = writeln!(
            out,
            "#{} · {} {} · {} · {} · {}\n{}\n",
            r["seq"],
            tr("Round", "轮次"),
            r["round"],
            if let Some(name) = r["display_name"].as_str() {
                format!("{name} #{}", text(&r["actor"]))
            } else {
                text(&r["actor"]).to_owned()
            },
            role(text(&r["role"])),
            text(&r["kind"]),
            r["body"]
        );
    }
    out
}
pub(super) fn proposal(p: &Value) -> String {
    let mut out = String::new();
    let r = &p["request"];
    if r["action"] != "meeting.open" {
        return format!("{r:#}");
    }
    let v = &p["preview"];
    let _ = writeln!(
        out,
        "{}\n{}\n{}\n{}",
        text(&r["goal"]),
        text(&r["topic"]),
        text(&r["question"]),
        text(&r["impact"])
    );
    options(&mut out, &r["options"]);
    let _ = writeln!(
        out,
        "{}",
        if v["reserved"] == true {
            tr("User decision reserved", "保留用户决定")
        } else if v["coordination"] == true {
            tr("Manager coordinates resources", "总经理协调资源")
        } else {
            tr(
                "The Leader reviews the discussion",
                "项目负责人审阅讨论结果",
            )
        }
    );
    for row in items(&v["participants"]) {
        let seat = &row["runtime"];
        let _ = writeln!(
            out,
            "#{} · {} · {} {} {} {}",
            text(&row["agent"]),
            text(&row["role"]),
            text(&seat["harness"]),
            text(&seat["model"]),
            text(&seat["profile_id"]),
            text(&row["unavailable"])
        );
    }
    if let Some(summary) = v.get("summarizer") {
        let _ = writeln!(
            out,
            "{} · #{} · {}",
            tr("Possible secretary summary", "可能调用秘书归纳"),
            text(&summary["agent"]),
            crate::console::models::display(&summary["runtime"])
        );
    }
    let _ = writeln!(
        out,
        "\n{}\n{v:#}",
        tr("Roster and affected work", "名单及受影响工单")
    );
    out
}

impl App {
    pub(in crate::console) fn meeting_rows(&self) -> Vec<Row> {
        let book = &self.room.meetings;
        book.cards
            .iter()
            .map(|m| {
                let mut ops = vec![Inspect, Events];
                if self.conference.is_none() {
                    ops.insert(0, Center);
                }
                if m["redirect"].is_string() {
                    ops.insert(0, Locate);
                }
                if m["draft_ready"] == true
                    || m["minutes"].is_u64()
                    || m["round"].as_u64().is_some_and(|n| n > 1)
                {
                    ops.extend([Minutes, Version]);
                }
                if !ended(m) {
                    if book.speak {
                        ops.extend([Speak("comment"), Speak("clarify")]);
                        if can_decide(m) {
                            ops.push(Speak("defer"));
                        }
                        if matches!(text(&m["phase"]), "REVIEW" | "WAITING_USER") {
                            ops.push(Speak("round"));
                        }
                    }
                    if book.decide && can_decide(m) {
                        for i in 0..items(&m["question"]["options"]).len().min(12) {
                            ops.push(Choose(i as u8));
                        }
                        ops.push(Custom);
                    }
                    if book.manage && m["next"] == "verify_or_resume_meeting" {
                        if items(&m["failures"]).is_empty() {
                            ops.push(Retry(None));
                        } else {
                            ops.extend((0..items(&m["failures"]).len()).map(|i| Retry(Some(i))));
                        }
                    }
                    if book.manage {
                        if matches!(text(&m["phase"]), "PREPARING" | "EXCHANGE")
                            && m["stopped"].is_null()
                            && items(&m["failures"]).is_empty()
                        {
                            ops.push(RestoreRuntime);
                        }
                        ops.extend([Amend, Cancel]);
                    }
                }
                if book.manage && (!ended(m) || m["next"] == "reopen_or_resolve") {
                    ops.extend([Takeover, Reopen]);
                }
                let mut title = short(text(&m["topic"]));
                if can_decide(m) {
                    title = format!("{} · {title}", tr("Decide", "待决定"));
                }
                shared(
                    &title,
                    &progress(m),
                    card(m),
                    format!("meeting:{}", text(&m["meeting_id"])),
                    ops.into_iter().map(Action::Meeting).collect(),
                )
            })
            .collect()
    }

    pub(in crate::console::conversation) fn meeting_order_rows(&self) -> Vec<Row> {
        let mut rows = self.legacy_rows(Tab::Tasks);
        for row in &mut rows {
            if let Some(v) = items(&self.data["progress"]["cards"])
                .iter()
                .find(|v| v["id"] == row.id)
            {
                let status =
                    crate::console::conversation::cards::board_progress(&self.data["board"], v);
                row.detail = format!("{status}\n\n{}", row.detail);
                row.subtitle = status.lines().next().unwrap_or_default().into();
            }
        }
        if self.room.meetings.read {
            for row in &mut rows {
                let Some(o) = items(&self.data["board"]["orders"])
                    .iter()
                    .find(|o| o["id"] == row.id)
                else {
                    continue;
                };
                if self
                    .room
                    .meetings
                    .cards
                    .iter()
                    .any(|m| m["goal"] == o["id"] || items(&m["affected"]).contains(&o["id"]))
                {
                    row.ops.push(Op::Talk(Action::Meeting(Goal)));
                }
                if self.room.meetings.manage
                    && o["parent"].is_null()
                    && !matches!(text(&o["state"]), "ACCEPTED" | "CANCELLED" | "SUBMITTED")
                    && o["verifying"].is_null()
                    && o["resolution"].is_null()
                    && o["integration_check"].is_null()
                {
                    row.ops.push(Op::Talk(Action::Meeting(Start)));
                }
                for e in items(&o["decisions"]) {
                    let _ = writeln!(
                        row.detail,
                        "\n{} · {}\n{}\n{}",
                        tr("Decision", "决议"),
                        text(&e["meeting_id"]),
                        text(&e["conclusion"]),
                        text(&e["conditions"])
                    );
                }
            }
        }
        rows
    }
}

pub(in crate::console::conversation) fn message(m: &Value) -> Row {
    let b = &m["body"];
    let data = &b["data"];
    let event = match text(&b["event"]) {
        "invitation" => tr("Meeting invitation", "会议邀请"),
        "decision" => tr("Decision receipt", "决定回执"),
        "closed" => tr("Meeting receipt", "会议回执"),
        "user" => tr("User contribution", "用户发言"),
        "deferred" => tr("Deferred", "暂缓决定"),
        "unresolved" => tr("Unresolved", "仍待解决"),
        _ => tr("Meeting update", "会议进展"),
    };
    let body = [
        &data["selection"],
        &data["text"],
        &data["question"]["text"],
        &data["topic"],
        &data["conclusion"],
        &b["meeting_id"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .unwrap_or_default();
    shared(
        &format!("{event} · {}", short(body)),
        &format!("{} #{}", text(&m["project"]), m["message_id"]),
        if data["return_receipt"].is_object() {
            format!(
                "{}\n{}",
                tr(
                    "At archive · reopen for current status",
                    "归档时状态 · 进入会议查看最新进度"
                ),
                return_text(&data["return_receipt"])
            )
        } else {
            format!("{body}\n\n{b:#}")
        },
        format!("message:{}", m["message_id"]),
        vec![Action::Meeting(Locate), Action::Inspect],
    )
}

#[test]
fn meeting_summary_and_timeline_keep_author_role_evidence_and_open_issues_visible() {
    let line = events(&[json!({"seq":33,"round":2,"actor":"22","role":"member",
        "display_name":"雨","kind":"opinion","body":{"opinion":"B"}})]);
    for text in ["雨 #22", "#33", tr("Member", "成员")] {
        assert!(line.contains(text), "{line}");
    }
    let v = json!({"draft":{"facts":[{"source":33,"fact":"retry","agent":"22","basis":"log"}],
        "assumptions":[{"source":33,"assumption":"claim"}],"unresolved":[{"source":33,"question":"which","impact":"deadline"}],
        "alternatives":[{"position":"choice","sources":[33]}],"needs_verification":true,"fallback":"missing_host"}});
    let summary = detail(&v);
    let body = summary
        .split(tr("Source record", "原始记录"))
        .next()
        .unwrap();
    for label in ["retry", "choice", "deadline", "claim", "missing_host"] {
        assert!(body.contains(label), "{body}");
    }
}

#[test]
fn archived_status_retains_the_source_and_separates_release_from_eligibility() {
    let mut r = json!({"goal":"WO-main","phase":"CLOSED","minutes":3,"source":19,"decided_by":"0",
        "conditions":"only after tests","conclusion":"use UTC","affected":2,
        "targets":[{"id":"WO-main","phase":"queued","claimable":false,"released":true,
        "blockers":["manual","dependency:WO-b"]}]});
    let status = return_text(&r);
    for piece in [
        "#19",
        "@0",
        "only after tests",
        "dependency:WO-b",
        "WO-main",
        tr("Manual hold", "人工暂停"),
    ] {
        assert!(status.contains(piece), "{status}");
    }
    assert!(!status.contains(tr("Eligible to start", "可领取")));
    r["targets"][0]["blockers"] = json!([]);
    r["targets"][0]["claimable"] = json!(true);
    assert!(return_line(&json!({"return_receipt":r})).contains(tr("Eligible to start", "可领取")));
}
