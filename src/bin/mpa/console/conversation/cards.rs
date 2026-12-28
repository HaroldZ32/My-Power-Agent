//! Project-local projections and immutable action reviews. Only the current
//! editor can open a preview. Neither timeline text nor reports are commands.
use super::*;

pub(in crate::console) fn label(code: &str) -> &str {
    match code {
        "starting" => tr("Starting host", "正在启动宿主"),
        "running" => tr("Running", "执行中"),
        "finishing" => tr("Finishing", "正在收尾"),
        "queued" => tr("Queued", "已排队"),
        "waiting" => tr("Waiting", "等待中"),
        "failed" => tr("Failed", "执行失败"),
        "draft" => tr("Draft · not assigned", "草稿 · 尚未交办"),
        "accepted" => tr("Accepted", "已验收"),
        "cancelled" => tr("Cancelled", "已取消"),
        "user_review" => tr("Awaiting your review", "待用户验收"),
        "leader_review" => tr("Awaiting leader review", "待负责人审核"),
        "unverified" => tr("Status unverified", "状态待核实"),
        "automatic_off" => tr("Auto-run off", "自动执行关闭"),
        "executor_off" => tr("Executor disabled", "执行器关闭"),
        "owner_busy" => tr("Owner busy", "负责人占用中"),
        "project_paused" => tr("Project paused", "项目暂停"),
        "manual" => tr("Manual hold", "人工暂停"),
        "approval" => tr("Approval required", "等待审批"),
        "missing_leader" => tr("Choose a leader", "待选负责人"),
        "model_source_unavailable" => tr("Check model source", "核对模型来源"),
        "claim" => tr("Waiting for a claim", "等待领取"),
        "needs_reassignment" => tr("Handover needed", "待交接"),
        "add_member" => tr("Add a member", "增补成员"),
        "reassign" => tr("Reassign task", "改派工单"),
        "reissue_verification" => tr("Issue a new verification task", "重新发起复验"),
        "resolve_blockers" => tr("Check blockers", "核对阻塞项"),
        "leader_decides" => tr("Leader checks evidence", "负责人核对证据"),
        "review_evidence" => tr(
            "You can accept or request changes",
            "请核对证据后验收或退回",
        ),
        "inspect_retry" => tr("Check failure before retry", "核对失败原因后重试"),
        "check_delivery" => tr("Check delivery separately", "另行核对交付"),
        "meeting" => tr("Open meeting", "进入会议"),
        "wait" => tr("Wait for agent", "等待执行回执"),
        "answer" => tr("Review and reply", "核对问题并答复"),
        "refresh" => tr("Refresh", "刷新"),
        "edit" => tr("Edit requirements", "修改要求"),
        "create" => tr("New goal", "新建目标"),
        "rework" => tr("Request changes", "退回修改"),
        "move" => tr("Change priority", "调整优先级"),
        "automatic" => tr("Project queue", "项目队列"),
        "none" => "",
        other => other,
    }
}

pub(in crate::console) fn progress(v: &Value) -> String {
    let owner = format!("{} #{}", text(&v["display_name"]), text(&v["owner"]));
    progress_with_owner(v, &owner)
}

pub(in crate::console) fn board_progress(board: &Value, v: &Value) -> String {
    // Older services could fill in the card's name by seat number alone.
    let owner = items(&board["orders"])
        .iter()
        .find(|o| o["id"] == v["id"] && o["owner"] == v["owner"])
        .map(|o| order_owner(board, o))
        .unwrap_or_else(|| format!("#{}", text(&v["owner"])));
    progress_with_owner(v, &owner)
}

fn progress_with_owner(v: &Value, owner: &str) -> String {
    let mut out = format!(
        "{}  {}  {owner}  {}/{} {}",
        text(&v["id"]),
        label(text(&v["phase"])),
        v["accepted"],
        v["children"],
        tr("subtasks accepted", "子单已验收")
    );
    for blocker in items(&v["blockers"]) {
        out.push_str(&format!(" · {}", label(text(blocker))));
    }
    out.push_str(&format!(
        "\n{}  {}",
        label(text(&v["next"])),
        time_label(v["updated_ms"].as_i64().unwrap_or_default())
    ));
    out
}

pub(super) fn detail(v: &Value) -> String {
    let c = &v["card"];
    let action = label(text(&c["action"]));
    let scope = if c["action"] == "automatic" {
        if c["on"] == true {
            tr(
                "Enable the entire project queue. Other ready work can start too.",
                "开启整个项目队列。其他就绪任务也可能开始执行。",
            )
        } else {
            tr(
                "Stop new claims. Active work continues.",
                "暂停新领取。已经开始的工作继续。",
            )
        }
    } else if c["mode"] == "resident" {
        tr(
            "Resident team. Confirmation can notify the owner and start work immediately.",
            "常驻团队。确认后可能立即通知负责人并开始工作。",
        )
    } else if c["automatic"] == true {
        tr(
            "After confirmation, this project can claim work immediately.",
            "确认后本项目可以立即领取。",
        )
    } else {
        tr(
            "Auto-run off. New orders stay queued.",
            "自动执行关闭。新建的工单将保持排队。",
        )
    };
    let mut lines = vec![
        format!(
            "{} · {} · v{} · {}",
            text(&v["project"]),
            action,
            v["version"],
            text(&c["id"])
        ),
        format!("{} · {} {}", scope, c["queued"], tr("ready", "张就绪")),
    ];
    if c["may_start_work"] == true {
        lines.push(
            tr(
                "Existing scheduling may start work.",
                "现有调度可能启动工作。",
            )
            .into(),
        );
    }
    if c["executor"] == false {
        lines.push(label("executor_off").into());
    }
    for (k, name) in [
        ("outcome", tr("Goal", "目标")),
        ("scope", tr("Scope", "范围")),
        ("acceptance", tr("Acceptance", "验收")),
        ("note", tr("Message", "答复或说明")),
        ("question_id", tr("Question", "问题")),
        ("owner", tr("Owner", "负责人")),
    ] {
        if let Some(value) = c[k].as_str() {
            lines.push(format!("{name}  {value}"))
        }
    }
    if c["action"] == "create" {
        lines.push(scope::description(&c["write_paths"], text(&c["outcome"])));
        if c["mode"] != "resident" {
            lines.push(scope::hint().into());
        }
    }
    for member in items(&c["members"]) {
        let role = if member["leader"] == true {
            tr("Leader", "负责人")
        } else {
            tr("Member", "成员")
        };
        lines.push(format!(
            "{role}  {} #{} · {} {}",
            text(&member["display_name"]),
            text(&member["id"]),
            text(&member["harness"]),
            member["model"]
                .as_str()
                .unwrap_or(tr("host default", "宿主默认"))
        ));
    }
    if !c["follow_up"].is_null() {
        lines.push(format!(
            "{}  {}",
            tr(
                "Follow-ups · delivery requires separate approval",
                "后续事项 · 交付另行批准"
            ),
            c["follow_up"]
        ));
    }
    lines.push(format!(
        "{}  {} · {}  {}",
        tr("Instance", "项目实例"),
        text(&v["instance"]),
        tr("Policy", "策略"),
        v["policy_version"]
    ));
    lines.push(format!(
        "{}  {}",
        tr(
            "Share these words with project readers",
            "确认后向项目读者共享原话"
        ),
        text(&v["text"])
    ));
    lines.join("\n")
}

fn summary(view: &Value) -> String {
    let mut rows = vec![];
    if let Some(note) = view["summary"].as_str() {
        rows.push(note.to_owned());
    }
    for item in items(&view["choices"]) {
        rows.push(format!("{}  {}", text(&item["id"]), text(&item["outcome"])));
    }
    for item in items(&view["cards"]) {
        rows.push(format!("{}\n{}", text(&item["outcome"]), progress(item)));
    }
    if rows.is_empty() {
        rows.push(tr("No matching tasks", "暂无匹配工单").into());
    }
    rows.join("\n\n")
}

impl App {
    pub(in crate::console) async fn preview_message(
        &mut self,
        client: &AdminClient,
        value: String,
        terminal: &mut ConsoleTerminal,
    ) -> Result<()> {
        if self.pending_dialogue(&value).is_some() {
            return self.dialogue_turn(client, value, terminal).await;
        }
        let literal = value.trim_end_matches(['？', '?', '。']).trim();
        if let Some(name) = literal
            .strip_prefix("切到")
            .or_else(|| literal.strip_prefix("switch to "))
        {
            let name = name.trim();
            if self.projects.iter().any(|p| p.name == name) {
                self.composer.draft.sent(Action::Write, &value);
                return self.load_room(client, name.to_owned(), false).await;
            }
            self.choose_project();
            return Ok(());
        }
        if let Some(who) = literal
            .strip_prefix('给')
            .and_then(|v| v.strip_suffix("换模型"))
        {
            return self.requested_models(client, who.trim(), "").await;
        }
        if let Some(model) = literal.strip_prefix("把工程成员换到") {
            return self.requested_models(client, "工程成员", model).await;
        }
        match literal {
            "谁有空" | "谁可以安排" | "who is free" => {
                return self.availability(client).await
            }
            "模型" | "换模型" | "model" => {
                return self.model_action(client, "").await;
            }
            "开启设置" | "设置" | "设置权限" | "改权限" => {
                self.switch(Tab::Settings);
                return Ok(());
            }
            "打开会议" | "会议" => {
                return self.handle_meeting(client, Meet::Center, "").await;
            }
            "申请交付" | "核对交付" => {
                self.jump(Section::Deliveries);
                return Ok(());
            }
            _ => {}
        }
        if self.data["cards_supported"] != true {
            self.dialog = Some(Dialog::Notice(tr(
                "No review support on this server. Your draft is kept. Upgrade the server or use /staff or /model.",
                "当前服务不支持核对，原稿已保留。请升级服务或用 /staff、/model 打开表单。",
            ).into()));
            return Ok(());
        }
        let mut req = self.make_request(Action::Write, &value)?;
        req["action"] = json!("preview");
        req.as_object_mut().unwrap().remove("review_id");
        let result = client.conversation(req.clone()).await;
        let view = match result {
            Ok(view) => view,
            Err(e) if e.contains("request_id_conflict") => {
                let receipt=client.conversation(json!({"action":"receipt","request_id":req["request_id"],"project":self.project,
                    "expected_instance":req["expected_instance"]})).await?;
                self.room.retry = None;
                self.composer.draft.sent(Action::Write, &value);
                self.dialog = Some(Dialog::Notice(format!(
                    "{}\n{}",
                    tr("Existing receipt", "已有回执"),
                    text(&receipt["summary"])
                )));
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if view["instance"].is_string() && view["instance"] != req["expected_instance"] {
            return Err("secretary_project_changed".into());
        }
        match text(&view["status"]) {
            "review" if view["review_id"].is_string() && view["text"] == value => {
                self.room.action_card = Some(view);
                self.dialog = Some(Dialog::Confirm(Op::Talk(Action::Write), value));
            }
            "done" => {
                self.room.retry = None;
                self.composer.draft.sent(Action::Write, &value);
                let mut note = summary(&view);
                if view["cards"].is_array() && self.capability("work.links.v1") {
                    self.data["local_answer"] = json!({"reason":"progress","status":"answer","instance":view["instance"],"project":view["project"],"cards":view["cards"]});
                    note.push_str(tr(
                        "\nEsc then Ctrl+O Open related work",
                        "\n按 Esc 再按 Ctrl+O 打开关联工作",
                    ));
                }
                self.dialog = Some(Dialog::Notice(note));
            }
            "clarify" if view["reason"] == "not_understood" => {
                if self.dialogue_permitted()
                    && agent_channel::secretary::proposal::interpret::eligible(
                        &value,
                        self.proposal_active(),
                    )
                {
                    return self.dialogue_turn(client, value, terminal).await;
                }
                self.room.retry = None;
                return self.offer_interpretation(client, &value).await;
            }
            "needs_access" => {
                self.room.retry = None;
                self.switch(Tab::Settings);
                self.dialog=Some(Dialog::Notice(tr("Check this project's secretary access. Your draft stays in Conversation. Review it again after granting access.","请核对当前项目的秘书权限。原话已保留在对话输入框，授权后请重新核对。").into()));
            }
            _ => {
                self.room.retry = None;
                self.dialog = Some(Dialog::Notice(format!(
                    "{}\n\n{}",
                    summary(&view),
                    tr(
                        "Draft kept. /chat shares a note. /ask reviews what to send to the model.",
                        "已保留草稿。/chat 共享消息，/ask 核对后发送给模型。"
                    )
                )));
            }
        }
        Ok(())
    }

    pub(super) async fn changed_review(
        &mut self,
        client: &AdminClient,
        mut req: Value,
    ) -> Result<()> {
        let old = self
            .room
            .action_card
            .take()
            .ok_or("missing_action_review")?;
        req["action"] = json!("preview");
        req.as_object_mut().unwrap().remove("review_id");
        let new = client.conversation(req).await?;
        let mut lines = vec![tr(
            "action_review_changed · Nothing submitted. Review again.",
            "action_review_changed · 尚未提交，请重新核对。",
        )
        .to_owned()];
        if new["status"] == "review" {
            lines.push(format!(
                "{}  v{} → v{}",
                tr("Board", "任务板"),
                old["version"],
                new["version"]
            ));
            for k in [
                "queued",
                "leader",
                "members",
                "automatic",
                "executor",
                "order_version",
                "scope",
                "acceptance",
                "may_start_work",
            ] {
                let before = &old["card"][k];
                let after = &new["card"][k];
                if before != after {
                    lines.push(format!("{k}  {before} → {after}"));
                }
            }
        } else {
            lines.push(summary(&new));
        }
        self.dialog = Some(Dialog::Notice(lines.join("\n")));
        Ok(())
    }

    async fn availability(&mut self, client: &AdminClient) -> Result<()> {
        let people = client.people(json!({"action":"availability"})).await?;
        let mut lines = vec![tr(
            "People · local only · observed workload",
            "人员 · 仅本机可见 · 当前负载",
        )
        .to_string()];
        for person in items(&people["people"]) {
            let state = match text(&person["availability"]) {
                "idle" => tr("Idle", "空闲"),
                "shareable" => tr("Can share", "可兼任"),
                "scheduled" => tr("Scheduled", "已有排期"),
                "running" => tr("Working", "执行中"),
                _ => tr("Unavailable", "不可安排"),
            };
            lines.push(format!(
                "{} #{}  {state} · {}\n{} {}  {} {}  {} {}  {} {}",
                text(&person["display_name"]),
                text(&person["id"]),
                text(&person["reason"]),
                tr("Active", "活动"),
                person["active"],
                tr("Queued", "排队"),
                person["queued"],
                tr("Waiting", "等待"),
                person["waiting"],
                tr("Blocked", "阻塞"),
                person["blocked"]
            ));
        }
        if let Some(observed) = people["observed_ms"].as_i64() {
            lines.insert(1, time_label(observed));
        }
        self.dialog = Some(Dialog::Notice(lines.join("\n\n")));
        Ok(())
    }
}
