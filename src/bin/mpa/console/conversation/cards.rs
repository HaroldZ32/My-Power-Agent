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
        "project_stopped" => tr("New claims paused", "项目已停止领取"),
        "historical_hold" => tr("Old order held for review", "旧工单暂缓"),
        "pending_reconciliation" => tr("Receipt unknown", "原回执待核对"),
        "write_conflict" => tr("Overlapping writes", "写入范围冲突"),
        "verification_requires_coordination" => {
            tr("Independent reviewer required", "缺少独立验证人")
        }
        "reconcile" => tr(
            "Check the original attempt and its effects",
            "核对原尝试、回执和已发生的操作",
        ),
        "review_history" => tr(
            "Check this order before resuming it",
            "核对该旧工单后单独恢复",
        ),
        "resume_project" => tr("Resume new claims for this project", "恢复本项目的新领取"),
        "release_hold" => tr("Release this order's hold", "解除这张工单的暂缓"),
        "check_parent" => tr("Check the parent order's locks", "核对上级工单的锁定原因"),
        "appoint_leader" => tr("Choose a project leader", "为项目指定负责人"),
        "restore_executor" => tr(
            "Restore the host and model connection",
            "恢复宿主与模型连接",
        ),
        "wait_for_resource" => tr("Starts when the resource is free", "资源释放后自动领取"),
        "review_queue" => tr("Review queued work", "核对待执行任务"),
        "host_unavailable" => tr("Host not installed", "宿主未安装"),
        "write_permission_changed" => tr("Project permission changed", "工程权限已变更"),
        "check_permission" => tr(
            "Check the permitted paths for this order",
            "核对工单的可写路径",
        ),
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
        out.push_str(&format!(
            " · {}",
            crate::console::work::reason(text(blocker))
        ));
    }
    let actor = text(&v["actor"]);
    if !actor.is_empty() {
        let who = if actor.bytes().all(|c| c.is_ascii_digit()) {
            format!("#{actor}")
        } else {
            crate::console::work::label(actor).to_owned()
        };
        out.push_str(&format!(" · {} {who}", tr("Next up", "待处理人")));
    }
    out.push_str(&format!(
        "\n{}  {}",
        crate::console::work::label(text(&v["next"])),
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
                "Resume new claims. Drafts and orders on hold stay locked.",
                "恢复新领取。草稿和暂缓的工单继续保持锁定。",
            )
        } else {
            tr(
                "Stop new claims. Active work continues.",
                "暂停新领取。已经开始的工作继续。",
            )
        }
    } else if c["mode"] == "resident" && c["may_start"] == true {
        tr(
            "Resident team. Confirmation can notify the owner and start work immediately.",
            "常驻团队。确认后可能立即通知负责人并开始工作。",
        )
    } else if c["may_start"] == true {
        tr(
            "After confirmation, this order can be claimed.",
            "确认后这张工单可被领取。",
        )
    } else {
        tr("No new claims for this order.", "暂不领取这张工单。")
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
        // The editor cannot infer a destination or issue a local operation.
        // Resolve an outstanding request before any new authority is used.
        if self.pending_dialogue().is_some() || self.dialogue_permitted() {
            return self.dialogue_turn(client, value, terminal).await;
        }
        self.offer_interpretation(client, &value).await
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
                "may_start",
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
}
