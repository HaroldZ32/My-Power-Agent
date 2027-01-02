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
        "required_input_review" => tr(
            "Check the required publication on this machine",
            "请在本机复核工单所需的发布版本",
        ),
        "rework_required_input" => tr(
            "Request rework before replacing or removing the required publication",
            "所需版本已失效，请先退回返工，再换版或解除必要条件",
        ),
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

pub(in crate::console) fn order_phase(v: &Value) -> String {
    let phase = label(text(&v["phase"]));
    let suffix = if v["blocked"] == true {
        tr(" · blocked", " · 受阻")
    } else {
        ""
    };
    format!("v{} · {phase}{suffix}", v["version"])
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

impl App {
    pub(in crate::console) async fn inquiry_action(
        &mut self,
        client: &AdminClient,
        value: &str,
        send: bool,
    ) -> Result<()> {
        if !send {
            if let Some((_, prior)) = &self.composer.draft.inquiry {
                if prior["sent"] == true {
                    if prior["project"] != self.project
                        || prior["expected_instance"] != self.data["board"]["instance"]
                    {
                        return Err("inquiry_review_changed".into());
                    }
                    let receipt = client
                        .secretary(json!({"action":"inquiry.recover",
                        "request_id":prior["request_id"],"project":prior["project"],
                        "expected_instance":prior["expected_instance"]}))
                        .await?;
                    if receipt["request_id"] != prior["request_id"]
                        || receipt["project"] != prior["project"]
                        || receipt["instance"] != prior["expected_instance"]
                    {
                        return Err("inquiry_review_changed".into());
                    }
                    if receipt["status"] == "interrupted"
                        && receipt["reason"] == "inquiry_not_reserved"
                    {
                        self.composer.draft.inquiry = None;
                        return Err(tr(
                            "The original key is closed. Review a new inquiry before sending.",
                            "原代问未送达，请求号已关闭。请重新核对后再发送。",
                        )
                        .into());
                    }
                    if !receipt["matter_id"].is_string() || !receipt["summary"].is_string() {
                        return Err("inquiry_review_changed".into());
                    }
                    self.composer.draft.inquiry = None;
                    self.notice = text(&receipt["summary"]).into();
                    return Ok(());
                }
            }
            let mut request = json!({"action":"inquiry.preview","project":self.project,"expected_instance":self.data["board"]["instance"],
                "request_id":mint_random_hex(16).map_err(|e|e.to_string())?,"text":value});
            let view = client.secretary(request.clone()).await.map_err(|e| {
                if e.contains("secretary_authority_changed") {
                    tr(
                        "Allow this project in secretary settings first.",
                        "请先在秘书设置中授权本项目。",
                    )
                    .to_owned()
                } else {
                    e
                }
            })?;
            let target = &view["source"]["leader"];
            let id = text(&target["address"]["id"]);
            if view["status"] != "review"
                || view["source"]["instance"] != request["expected_instance"]
                || !view["review_id"].is_string()
                || id.is_empty()
            {
                return Err("inquiry_review_changed".into());
            }
            let preview = format!(
                "{} · {} #{}\n{}\n\n{}",
                self.project,
                view::visible(text(&target["name"])),
                id,
                view::visible(text(&view["question"])),
                tr(
                    "Send only this question? The leader may reply if authorized.",
                    "仅发送这条问题？获授权的负责人可在空闲时回复。"
                )
            );
            request["action"] = json!("inquiry.send");
            request["confirm"] = json!(true);
            request["review_id"] = view["review_id"].clone();
            self.composer.draft.inquiry = Some((preview.clone(), request));
            self.dialog = Some(Dialog::Confirm(Op::Inquiry(true), preview));
            return Ok(());
        }
        let (old, request) = self
            .composer
            .draft
            .inquiry
            .as_mut()
            .ok_or("inquiry_review_changed")?;
        if value != *old
            || request["project"] != self.project
            || request["expected_instance"] != self.data["board"]["instance"]
        {
            return Err("inquiry_review_changed".into());
        }
        let outbound = request.clone();
        request["sent"] = json!(true);
        let result = client.secretary(outbound).await?;
        self.composer.draft.inquiry = None;
        self.refresh().await?;
        self.notice = text(&result["summary"]).into();
        Ok(())
    }

    pub(in crate::console) async fn availability(&mut self, client: &AdminClient) -> Result<()> {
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
