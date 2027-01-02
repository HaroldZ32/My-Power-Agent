//! Render only durable facts from the current user's thread. Elapsed time
//! is a local display estimate. The service alone owns timers and retries.
use super::*;
use crate::language::msg;
use agent_channel::secretary::{PROBE_AFTER, STALL_AFTER};
use std::time::{SystemTime, UNIX_EPOCH};

/// Home-only projection from the original receipt. Never render arbitrary
/// strings from a newer server as instructions or infer success from a claim.
pub(super) fn execution(status: &Value) -> &'static str {
    if status["needs_reconciliation"] == true {
        return match text(&status["phase"]) {
            "cancelled" => tr(
                "Cancelled · check prior outcome",
                "已取消，原执行结果仍需核查",
            ),
            "failed" => tr(
                "Failed · check prior outcome",
                "执行失败，原执行结果仍需核查",
            ),
            "accepted" => tr(
                "Accepted · check prior outcome",
                "已验收，原执行结果仍需核查",
            ),
            "decision" => tr(
                "Decision and outcome check needed",
                "待你决定，另有执行结果需核查",
            ),
            _ => tr("Execution unverified", "执行情况无法核对"),
        };
    }
    match text(&status["phase"]) {
        "queued" => tr("Queued", "排队中"),
        "claimed" => tr("Claimed · starting", "已领取，正在启动"),
        "running" => tr("Team working", "团队执行中"),
        "meeting" => tr("Awaiting meeting outcome", "等待会议结果"),
        "waiting" => tr("Team waiting", "团队等待中"),
        "decision" => tr("Decision needed · check the order", "待你决定，请查看工单"),
        "blocked" if status["meeting"].is_object() => meeting_stop(&status["meeting"]),
        "blocked" => tr("Blocked · check the order", "执行受阻，请查看工单"),
        "reconcile" => tr(
            "Unknown outcome · check before retrying",
            "结果未知，需核查原执行",
        ),
        "submitted" => tr("Submitted · F6 to review", "已提交，F6 核对验收"),
        "rework" => tr("Returned for changes", "已退回修改"),
        "failed" => tr("Failed · check the order", "执行失败，请查看工单"),
        "accepted" => tr("Order accepted", "工单已验收"),
        "cancelled" => tr("Order cancelled", "工单已取消"),
        _ => tr("Execution unverified", "执行情况无法核对"),
    }
}

fn meeting_stop(meeting: &Value) -> &'static str {
    match (text(&meeting["stage"]), text(&meeting["reason"])) {
        ("review", "invalid_meeting_text") => tr(
            "Meeting review stopped · invalid reply text · check the meeting room",
            "会议复核已停止，回复文本不符合要求。请到会议室核对",
        ),
        ("review", "owner_review_needed") => tr(
            "Meeting review stopped · unresolved issue · check the meeting room",
            "会议复核仍有未决事项，请到会议室核对",
        ),
        ("review", "no_new_material") => tr(
            "Meeting review stopped · add evidence in the meeting room",
            "会议复核缺少新材料，请到会议室补充",
        ),
        (_, "meeting_receipt_check_required") => tr(
            "Meeting outcome unknown · verify the receipt in the meeting room",
            "会议回执待核查，请到会议室确认原执行结果",
        ),
        (_, "user_deadline") => tr(
            "Meeting deadline reached · check the meeting room",
            "会议已到截止时间，请到会议室核对",
        ),
        ("review", _) => tr(
            "Meeting review stopped · check the meeting room",
            "会议复核已停止，请到会议室核对",
        ),
        _ => tr(
            "Meeting stopped · check the meeting room",
            "会议已停止，请到会议室核对",
        ),
    }
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub(super) fn acknowledgement(turn: &Value) -> Option<&'static str> {
    (turn["source"] == "local_human_composer"
        && turn["request_id"].is_string()
        && turn["seq"].as_i64().is_some_and(|n| n > 0)
        && matches!(turn["status"].as_str(), Some("queued" | "generating"))
        && turn["cancelling"] != true
        && turn["result_event"].is_null()
        && turn["resume_id"].is_null()
        && turn["order_receipt"].is_null()
        && turn["business"].is_null()
        && items(&turn["followups"]).is_empty()
        && items(&turn["calls"]).is_empty()
        && turn["answer"].is_null())
    .then(|| tr("Received. You can keep typing.", "收到了，你可以继续说。"))
}

pub(super) fn label(turn: &Value, active: bool, secretary: bool) -> &'static str {
    let wait = &turn["progress"]["wait"]["kind"];
    match text(&turn["status"]) {
        "waiting" if wait == "manager" || turn["manager_consulting"] == true => {
            if active {
                tr(
                    "Consulting manager · Esc to stop",
                    "总经理拟案中 · Esc 中断",
                )
            } else {
                tr("Consulting manager", "总经理拟案中")
            }
        }
        "waiting" if wait == "operation" => tr("Waiting for receipt", "等待办理回执"),
        "waiting" => tr("Waiting · Ctrl+O", "待决定 · Ctrl+O"),
        "queued" if active => tr(
            "Received · queued · Esc to interrupt",
            "已收到 · 排队中 · Esc 中断",
        ),
        "queued" => tr("Received · queued", "已收到 · 排队中"),
        "generating" if active => tr("Responding · Esc to interrupt", "正在回复 · Esc 中断"),
        "generating" => tr("Responding", "正在回复"),
        "interrupted" if turn["reason"] == "message_withdrawn" => tr("Withdrawn", "已撤回"),
        "interrupted" => tr("Interrupted", "已中断"),
        "done"
            if secretary
                && turn["answer"].is_string()
                && (!items(&turn["dispatch_updates"]).is_empty()
                    || items(&turn["assignment_handoffs"])
                        .iter()
                        .any(|h| h["order_id"].is_string())) =>
        {
            tr("Secretary · original reply", "秘书 · 当时的答复")
        }
        _ if secretary => tr("Secretary", "秘书"),
        _ => tr("Reply", "回复"),
    }
}

fn elapsed(now: i64, start: i64) -> i64 {
    now.saturating_sub(start).max(0) / 1000
}

fn until(now: i64, at: &Value) -> i64 {
    at.as_i64()
        .unwrap_or(now)
        .saturating_sub(now)
        .max(0)
        .saturating_add(999)
        / 1000
}

fn evidence(t: &Value, p: &Value) -> String {
    match text(&p["last_kind"]) {
        "verified" => {
            let action = tr("Verified", "已核实");
            if let Some(call) = items(&t["calls"])
                .iter()
                .find(|c| c["call_id"] == p["reference"])
            {
                let source = &call["source"];
                let view = visible(requests::topic(text(&source["view"])));
                let project = visible(text(&source["project"]));
                return format!("{action} {project} {view}").trim_end().to_owned();
            }
            action.to_owned()
        }
        "submitted" => tr("Request submitted", "已提交请求").to_owned(),
        "accepted" if p["wait"]["kind"] == "manager" && p["wait"]["sent_ms"].is_number() => {
            tr("Sent to manager", "已交总经理").to_owned()
        }
        "accepted" => tr("Request accepted", "请求已受理").to_owned(),
        "order" => tr("Order verified", "已核对工单").to_owned(),
        "receipt" => tr("Receipt saved", "回执已保存").to_owned(),
        "done" => tr("Step complete", "已完成一步").to_owned(),
        "answered" => tr("Answer received", "已收到答复").to_owned(),
        _ => tr("Message received", "已收到消息").to_owned(),
    }
}

fn thinking(idle: i64, sent: bool) -> String {
    let probe = PROBE_AFTER.as_secs() as i64;
    let stop = STALL_AFTER.as_secs() as i64;
    if !sent {
        tr("Starting the host", "正在启动宿主").to_owned()
    } else if idle < probe {
        let s = probe - idle;
        msg!(
            "Check connection in {s}s if still waiting",
            "若仍无进展，{s} 秒后探测连接"
        )
    } else if idle < stop {
        let s = stop - idle;
        msg!(
            "Slow response · check receipt in {s}s if still waiting",
            "响应较慢 · 若无进展，{s} 秒后核对回执"
        )
    } else {
        tr(
            "No progress · checking the original request",
            "长时间无进展 · 正在核对原请求",
        )
        .to_owned()
    }
}

pub(super) fn details(t: &Value, now: i64) -> String {
    let p = &t["progress"];
    if !p.is_object() {
        return String::new();
    }
    let mut lines = Vec::new();
    if p["local_report"] == true {
        lines.push(
            tr(
                "Original receipt recovered · no resubmission",
                "已找回原回执 · 未重复办理",
            )
            .to_owned(),
        );
    }
    let status = text(&t["status"]);
    if !matches!(status, "queued" | "waiting" | "generating") {
        if status == "interrupted" {
            if p["last_kind"].is_string() {
                lines.push(evidence(t, p));
            }
            if matches!(
                t["reason"].as_str(),
                Some("personal_result_unknown" | "manager_result_unknown" | "empty_service_reply")
            ) {
                let id = if t["reason"] == "manager_result_unknown" {
                    t["business"]["id"].as_str()
                } else {
                    None
                }
                .unwrap_or_else(|| text(&t["request_id"]));
                if !id.is_empty() {
                    lines.push(format!(
                        "{} · {}",
                        tr("Local request", "本机请求"),
                        visible(id)
                    ));
                }
            }
            if let Some(code) = p["failure_code"]
                .as_str()
                .filter(|_| t["reason"] == "secretary_no_progress_loop")
            {
                let guidance = match code {
                    "outside_appointment" | "permission_denied" | "access_denied" => {
                        tr("Check the current authorization", "请核对当前授权范围")
                    }
                    "project_reference_required" | "narrow_project_reference" => {
                        tr("Specify one project", "请指定一个明确的工程")
                    }
                    _ => tr("Check the request and permissions", "请核对输入和授权"),
                };
                lines.push(format!("{guidance} · {}", visible(code)));
            }
        }
        return lines.join("\n");
    }
    if t["cancelling"] == true {
        return tr("Stopping the host", "正在停止宿主").to_owned();
    }
    let wait = &p["wait"];
    let kind = text(&wait["kind"]);
    let stage = text(&p["stage"]);
    let last = p["last_progress_ms"].as_i64().unwrap_or(now);
    let since = wait["since_ms"].as_i64().unwrap_or_else(|| {
        last.max(p["started_ms"].as_i64().unwrap_or(last))
            .max(p["dispatch"]["sent_ms"].as_i64().unwrap_or(last))
    });
    let waited = elapsed(now, since);
    let age = elapsed(now, last);
    let fact = evidence(t, p);
    lines.push(msg!("{fact} · {age}s ago", "{fact} · {age} 秒前"));
    if let Some(action) = match stage {
        "remind" => Some(tr(
            "Repeated results · reusing evidence",
            "结果重复 · 正在复用已核实的资料",
        )),
        "correct" => Some(tr(
            "No new facts · changing approach",
            "没有新资料 · 正在调整查法",
        )),
        "rebuild" => Some(tr(
            "No progress · checking receipts",
            "仍无进展 · 正在核对回执",
        )),
        "rebuilding" => Some(tr("Resuming the original request", "正在接续原事项")),
        _ => None,
    } {
        lines.push(action.to_owned());
    }
    let s = until(now, &wait["check_ms"]);
    let next = match kind {
        "backoff" => msg!("Retry in {s}s after checks", "核对后 {s} 秒再试"),
        "queue" => tr("Start when available", "空闲后自动开始").to_owned(),
        "manager" if stage == "reconcile" => msg!(
            "Waiting for manager reply · recheck in {s}s",
            "等待总经理原答复 · {s} 秒后核对"
        ),
        "manager" | "operation" if p["wake"].is_string() => {
            msg!("Check original receipt in {s}s", "{s} 秒后核对原回执")
        }
        "manager" => thinking(
            elapsed(now, wait["sent_ms"].as_i64().unwrap_or(since)),
            wait["sent_ms"].is_number(),
        ),
        "operation" => tr("Resume on receipt", "收到办理回执后自动接续").to_owned(),
        "plan" => tr(
            "Review the plan before execution",
            "等待你审核完整方案，批准后才办理",
        )
        .to_owned(),
        "question" => tr("Answer the question to proceed", "等待你回答问题后接续").to_owned(),
        "permission" => tr("Review read access", "等待你决定是否允许读取").to_owned(),
        _ if status == "generating" => thinking(waited, p["dispatch"]["sent_ms"].is_number()),
        _ => tr("Waiting for your decision", "等待你的决定").to_owned(),
    };
    lines.push(msg!(
        "Waited {waited}s · {next}",
        "已等 {waited} 秒 · {next}"
    ));
    lines.join("\n")
}

pub(super) fn reason(code: &str) -> &str {
    match code {
        "empty_service_reply" => tr(
            "The host finished without a reply. No retry.",
            "宿主已结束本轮，未返回答复。未重发。",
        ),
        "personal_result_unknown" => tr(
            "Check the original receipt. Reply unknown, request not resent.",
            "待核对 · 答复未知。请核对原始回执，未重发。",
        ),
        "assignment_board_approval_required" | "board_approval_required" => tr(
            "Enable this project's board before staffing.",
            "配队前需另行启用此项目看板。",
        ),
        "creation_stopped" => tr("Project creation stopped.", "建项已停止。"),
        "invalid_write_scope" => tr(
            "Check the file scope. A text reply needs no file changes. For edits, specify which project files or folders may change and which to exclude.",
            "请核对文件写入范围。只需文字答复时，无需写文件。需要修改文件时，请确认项目内允许改动或需要排除的文件和目录。",
        ),
        "assignment_outcome_too_long" => tr(
            "The goal and constraints together exceed 4096 UTF-8 bytes. Shorten the wording while keeping every requirement.",
            "目标和约束合并后超过了 4096 个 UTF-8 字节。请精简措辞，保留全部要求和限制。",
        ),
        "manager_offline" => tr(
            "Manager offline. The reservation remains queued.",
            "总经理离线，原预约保留。",
        ),
        "manual" => tr("On hold until released.", "已暂停，等待放行。"),
        "waiting_for_dependency" => tr(
            "Waiting for a prerequisite receipt.",
            "等待前置事项的回执。",
        ),
        "project_stopped" | "manager_project_paused" => {
            tr("The project is paused.", "工程已暂停。")
        }
        "manager_service_changed" | "manager_context_changed" => tr(
            "Check the manager's runtime and the current project version.",
            "请核对总经理配置和工程版本。",
        ),
        "manager_result_unknown" | "manager_reply_unknown" => tr(
            "Check the manager's original request. No repeat consultation.",
            "待核对 · 总经理答复未知，请核对原委托。未再次咨询。",
        ),
        "stale_project_instance" | "inactive_project" => tr(
            "Project changed or inactive. Check the project before proceeding.",
            "工程已替换或停用，请核对当前工程。",
        ),
        "service_probe_failed" | "service_timeout" => tr(
            "Host unresponsive. Check earlier receipts.",
            "宿主无响应，请核对已有回执。",
        ),
        "personal_queue_timeout" => tr(
            "An earlier client stopped this request while queued.",
            "旧版本在排队期间停止了这次请求。",
        ),
        "appointment_changed" | "outside_appointment" | "manager_request_expired" => tr(
            "Check the current manager, term and project permissions.",
            "请核对总经理任期与工程权限。",
        ),
        "contact_changed" | "personal_model_changed" => tr(
            "The contact or model changed. Check the current profile.",
            "联系人或模型已变化，请核对当前配置。",
        ),
        "denied" => tr(
            "Request declined. No further work.",
            "本次申请未获批准，已停止办理。",
        ),
        "request_expired" | "expired" => tr(
            "The request expired. Review current permissions.",
            "请求已过期，请核对当前授权。",
        ),
        "chat_session_revoked" | "revoked" => tr(
            "Access revoked. Automatic work stopped.",
            "授权已撤销，自动办理已停止。",
        ),
        "message_withdrawn" => tr("Withdrawn before dispatch", "已在派发前撤回"),
        "resume_reconcile" => tr(
            "Check the saved receipt · no automatic replay",
            "请核实已存回执，不会自动重发",
        ),
        "cancelled" | "service_interrupted" => tr("Stopped", "已停止"),
        _ => code,
    }
}

#[test]
fn only_committed_unanswered_human_messages_show_receipt() {
    let item =
        json!({"source":"local_human_composer","request_id":"r","seq":1,"status":"generating"});
    assert!(acknowledgement(&item).is_some());
    for (k, v) in [
        ("status", json!("done")),
        ("seq", Value::Null),
        ("result_event", json!(1)),
        ("resume_id", json!("r")),
        ("answer", json!("x")),
        ("calls", json!([{}])),
        ("business", json!({})),
        ("cancelling", json!(true)),
    ] {
        let mut t = item.clone();
        t[k] = v;
        assert!(acknowledgement(&t).is_none(), "{k}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignment_meeting_labels_distinguish_a_stopped_review() {
        assert_eq!(
            execution(&json!({"phase":"meeting"})),
            tr("Awaiting meeting outcome", "等待会议结果")
        );
        let stopped =
            json!({"phase":"blocked","meeting":{"stage":"review","reason":"invalid_meeting_text"}});
        assert_eq!(
            execution(&stopped),
            tr(
                "Meeting review stopped · invalid reply text · check the meeting room",
                "会议复核已停止，回复文本不符合要求。请到会议室核对"
            )
        );
        assert_eq!(
            execution(&json!({"phase":"blocked"})),
            tr("Blocked · check the order", "执行受阻，请查看工单")
        );
    }

    #[test]
    fn slow_clock_follows_verified_facts_and_the_current_attempt() {
        let mut turn = json!({"status":"generating","text":"not-a-fact","starts":2,
            "progress":{"attempt":2,"last_progress_ms":20_000,"last_activity_ms":249_900,
              "started_ms":110_000,"dispatch":{"sent_ms":130_000},"stage":"rebuilding"}});
        let first = details(&turn, 249_999);
        assert!(
            first.contains(tr("Check connection in 1s", "1 秒后探测连接")),
            "{first}"
        );
        let observed = details(&turn, 250_000);
        assert!(observed.contains(tr("Slow response", "响应较慢")));
        assert!(observed.contains(tr("Waited 120s", "已等 120 秒")));
        assert!(observed.contains(tr("230s ago", "230 秒前")));
        assert!(observed.contains(tr("Resuming", "正在接续")));
        assert!(!observed.contains("not-a-fact"));
        assert!(details(&turn, 430_000).contains(tr("checking the original", "核对原请求")));
        turn["calls"] = json!([{"call_id":"v","source":{"view":"progress","project":"clock"}}]);
        turn["progress"]["last_progress_ms"] = json!(270_000);
        turn["progress"]["last_kind"] = json!("verified");
        turn["progress"]["reference"] = json!("v");
        turn["progress"]["stage"] = json!("observing");
        let fresh = details(&turn, 277_000);
        assert!(fresh.contains("clock") && fresh.contains("113"));
        assert!(!fresh.contains(tr("Slow response", "响应较慢")));
    }

    #[test]
    fn original_manager_check_and_expired_attempts_are_distinct_from_user_decisions() {
        let mut t = json!({"status":"waiting","progress":{"last_progress_ms":1000,
            "last_kind":"accepted","stage":"reconcile","wait":{"kind":"manager","sent_ms":1200,
                "since_ms":1000,"check_ms":61_000,"id":"not-a-prompt"}}});
        let view = details(&t, 44_500);
        assert!(view.contains(tr("Waited 43s", "已等 43 秒")));
        assert!(view.contains(tr("recheck in 17s", "17 秒后核对")));
        assert!(!view.contains("not-a-prompt"));
        assert!(label(&t, true, true).contains("Esc"));
        assert!(!label(&t, false, true).contains("Esc"));
        t["status"] = json!("interrupted");
        assert!(!details(&t, 61_000).contains(tr("recheck in", "秒后核对")));
        t["reason"] = json!("manager_result_unknown");
        t["business"] = json!({"id":"original-manager-request"});
        assert!(details(&t, 61_000).contains("original-manager-request"));
        t["request_id"] = json!("secretary-request");
        t["reason"] = json!("personal_result_unknown");
        let secretarial = details(&t, 61_000);
        assert!(secretarial.contains("secretary-request"));
        assert!(!secretarial.contains("original-manager-request"));
        assert!(reason("empty_service_reply").contains(tr("without a reply", "未返回答复")));
        assert!(reason("empty_service_reply").contains(tr("No retry", "未重发")));
        assert_ne!(reason("denied"), "denied");
        let expired = reason("personal_queue_timeout");
        assert!(expired.contains(tr("while queued", "排队期间")));
        let queued = json!({"status":"queued","progress":{"wait":{"kind":"queue","check_ms":1}}});
        assert!(details(&queued, 90_000).contains(tr("Start when available", "空闲后自动开始")));
        t["reason"] = json!("secretary_no_progress_loop");
        t["progress"]["failure_code"] = json!("outside_appointment");
        let report = details(&t, 61_000);
        assert!(report.contains(tr("current authorization", "当前授权范围")));
        assert!(reason("manager_result_unknown").contains(tr("original request", "原委托")));
        assert!(reason("personal_result_unknown").contains(tr("not resent", "未重发")));
        t["status"] = json!("waiting");
        t["progress"]["wait"]["kind"] = json!("plan");
        assert!(label(&t, false, true).contains("Ctrl+O"));
        assert!(details(&t, 400_000).contains(tr("Review the plan", "审核完整方案")));
        assert!(details(&json!({"status":"waiting"}), 400_000).is_empty());
    }
}
