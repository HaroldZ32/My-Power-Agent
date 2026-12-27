use super::*;

fn action(v: &Value) -> &'static str {
    match text(&v["action"]) {
        "open" => tr("Open meeting", "发起会议"),
        "amend" => tr("Replace question", "修订问题"),
        "decide" => tr("Answer meeting", "答复会议"),
        "cancel" => tr("Cancel meeting", "取消会议"),
        "retry" => tr("Retry meeting run", "重试会议运行"),
        "resume" => tr("Resume meeting", "恢复会议"),
        "reopen" => tr("Reopen meeting", "重开会议"),
        "takeover" => tr("Take over meeting", "接管并裁定会议"),
        "speak" => tr("Speak in meeting", "会议补充发言"),
        "policy" => tr("Update meeting policy", "调整会议策略"),
        _ => tr("Meeting", "会议"),
    }
}

fn eligible_state_text(code: &str) -> &'static str {
    match code {
        "preparing_exchange_or_review_with_failed_cell_or_round_stop_under_max_calls" => tr(
            "PREPARING / EXCHANGE / REVIEW (failed cell run or round stop under max_calls)",
            "PREPARING / EXCHANGE / REVIEW（参会单元失败或因超时暂停且未达调用上限）",
        ),
        "preparing_or_exchange_before_round_deadline_with_restored_participant_runtimes" => tr(
            "PREPARING / EXCHANGE (active round before deadline, participant runtimes restored)",
            "PREPARING / EXCHANGE（当前轮未超时、无失败单元，参会运行环境已恢复）",
        ),
        "open_or_unresolved_cancelled_meeting_replacing_frozen_roster" => tr(
            "Open or unresolved CANCELLED meeting (replaces frozen roster with new meeting)",
            "进行中或未办结的已取消会议（按新参会名单冻结生成接续新会议）",
        ),
        "open_stopped_or_unresolved_cancelled_meeting_without_final_minutes" => tr(
            "Open, stopped, or unresolved CANCELLED meeting without final minutes",
            "进行中、已暂停或未办结的已取消会议（尚无正式纪要，由 0 号直接裁定结会）",
        ),
        "open_non_terminal_meeting_matching_question_revision" => tr(
            "Open non-terminal meeting matching current question revision",
            "进行中会议（匹配当前问题修订号）",
        ),
        "open_meeting_with_invited_unanswered_question" => tr(
            "Open meeting with unanswered user question matching revision",
            "进行中且待答复的会议（匹配当前问题修订号）",
        ),
        "open_non_terminal_meeting" => tr("Open non-terminal meeting", "进行中会议"),
        "open_root_goal_with_2_plus_seats" => tr(
            "Open root goal on active work project with ≥ 2 seats",
            "活跃工程未结根目标（至少 2 个有效席位）",
        ),
        "active_or_paused_work_project" => {
            tr("Active or paused work project", "活跃或已暂停的工单工程")
        }
        _ => tr("Active work project", "活跃工程"),
    }
}

fn next_responsible_text(nr: &Value, names: &Value) -> String {
    let role = text(&nr["role"]);
    let step = text(&nr["step"]);
    let who = items(&nr["agents"])
        .iter()
        .map(|a| {
            let id = text(a);
            if id == "0" {
                tr("You (#0)", "你（0 号）").to_owned()
            } else if id == "secretary" {
                tr("Secretary summarizer", "秘书汇总").to_owned()
            } else if let Some(nm) = names[id].as_str() {
                format!("{} #{}", view::visible(nm), view::visible(id))
            } else {
                format!("#{}", view::visible(id))
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let step_label = match step {
        "ready" => tr("participant attendance", "冻结参会人签到准备"),
        "opinion" => tr("participant opinions", "冻结参会人提交意见"),
        "summary" => tr("secretary draft summary", "秘书汇总意见草案"),
        "leader_review" => tr("leader review & conclusion", "工程负责人审阅并结会"),
        "decision" => tr("your decision", "等待你的决定"),
        "goal_queue_resumes" => tr(
            "held goal released to project leader",
            "解除会议挂起，交回工程负责人",
        ),
        "reopen_or_resolve" => tr(
            "reopen or take over resolution",
            "待你或负责人重开/接管解决",
        ),
        "retry_takeover_or_cancel" => tr("retry, take over, or cancel", "待你重试、接管或取消"),
        "applies_to_subsequent_meetings" => tr(
            "applies to subsequent new/reopened meetings",
            "后续新开或重开会议生效",
        ),
        _ => tr("follow-up handling", "后续推进"),
    };
    let role_label = match role {
        "participants" => tr("Frozen participants", "冻结参会人"),
        "leader" => tr("Project leader", "工程负责人"),
        "secretary" => tr("Secretary", "秘书服务"),
        "user" => tr("You (#0)", "你（0 号）"),
        "user_or_leader" => tr("You (#0) or leader", "你（0 号）或工程负责人"),
        _ => tr("System", "系统"),
    };
    if who.is_empty() {
        format!("{role_label} · {step_label}")
    } else {
        format!("{role_label} ({who}) · {step_label}")
    }
}

fn question(lines: &mut Vec<String>, q: &Value, body: &Value) {
    lines.push(format!(
        "{}  {}",
        tr("Question", "问题"),
        view::visible(text(body))
    ));
    lines.push(format!(
        "{}  {}",
        tr("Impact", "影响"),
        view::visible(text(&q["impact"]))
    ));
    for (i, option) in items(&q["options"]).iter().enumerate() {
        lines.push(format!("  {}  {}", i + 1, label(option)));
    }
}

fn render_roster(lines: &mut Vec<String>, roster_block: &Value) {
    for person in items(&roster_block["participants"])
        .iter()
        .chain(std::iter::once(&roster_block["summarizer"]))
        .filter(|p| p.is_object())
    {
        let id = text(&person["agent"]);
        let seat = &person["runtime"];
        let role = match text(&person["role"]) {
            "manager" => tr("Manager", "总经理"),
            "leader" => tr("Leader", "负责人"),
            "secretary" => tr("Summarizer only", "秘书仅汇总"),
            _ => tr("Member", "成员"),
        };
        let harness_lbl = if seat.is_object() {
            label(&seat["harness"])
        } else {
            label(&person["unavailable"])
        };
        lines.push(format!(
            "{} {} #{} · {} · {} · {}",
            role,
            label(&roster_block["names"][id]),
            view::visible(id),
            harness_lbl,
            roster_block["accounts"][id]
                .as_str()
                .map(view::visible)
                .unwrap_or_else(|| tr("unavailable", "账号不可用").into()),
            seat["model"]
                .as_str()
                .map(view::visible)
                .unwrap_or_else(|| tr("default", "默认模型").into())
        ));
    }
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let v = &e["review"];
    let input = &e["input"];
    let op = text(&e["action"]);

    if op == "policy" {
        let prior = &v["prior_policy"];
        let next = &v["policy"];
        lines.push(format!(
            "{} · {}",
            action(e),
            label(&e["target"]["project"]),
        ));
        lines.push(format!(
            "{}  {}",
            tr("Eligible state", "可用状态"),
            eligible_state_text(text(&v["eligible_state"])),
        ));
        lines.push(format!(
            "{}  enabled={} → {} · max_rounds={} → {} · max_calls={} → {} · round_seconds={}s → {}s · timeout={}s → {}s",
            tr("Policy diff", "策略变更"),
            prior["enabled"],
            next["enabled"],
            prior["max_rounds"],
            next["max_rounds"],
            prior["max_calls"],
            next["max_calls"],
            prior["round_seconds"],
            next["round_seconds"],
            prior["timeout_seconds"],
            next["timeout_seconds"],
        ));
        lines.push(format!(
            "{}  {}",
            tr("Next responsible", "后续责任人"),
            next_responsible_text(&v["next_responsible"], &Value::Null),
        ));
        lines.push(tr("No new execution authority", "不新增运行授权").into());
        return;
    }

    let header_topic = if op == "reopen" && v["replacement"]["topic"].is_string() {
        &v["replacement"]["topic"]
    } else {
        &v["topic"]
    };
    lines.push(format!(
        "{} · {} · {}",
        action(e),
        label(&e["target"]["project"]),
        label(header_topic)
    ));
    if let Some(targets) = v["targets"].as_object() {
        for target in targets.values() {
            lines.push(format!(
                "{}  {}",
                tr("Held task", "关联等待任务"),
                label(&target["requirement"]["outcome"])
            ));
        }
    }
    if v["prior"].is_object() {
        lines.push(format!(
            "{} · rev {} · q-v{} · {}",
            label(&v["prior"]["id"]),
            v["prior"]["revision"],
            v["prior"]["question"]["revision"],
            label(&v["prior"]["phase"])
        ));
    }
    if matches!(op, "retry" | "resume" | "reopen" | "takeover" | "speak") {
        lines.push(format!(
            "{}  {}",
            tr("Eligible state", "可用状态"),
            eligible_state_text(text(&v["eligible_state"])),
        ));
    }
    question(lines, v, &v["question"]);
    if let Some(prev_ans) = v["prior"]["question"]["decision"]["selection"].as_str() {
        lines.push(format!(
            "{}  {}",
            tr("Previous answer", "原答复"),
            view::visible(prev_ans)
        ));
    }
    if op == "amend" {
        lines.push(
            tr(
                "New question · previous answers expire",
                "新问题 · 原答案与按钮失效",
            )
            .into(),
        );
        question(lines, input, &input["question"]);
    }
    if op == "decide" {
        lines.push(format!(
            "{}  {}",
            tr("Your answer", "你的决定"),
            label(&v["selection"])
        ));
    }
    if op == "cancel" {
        lines.push(
            tr(
                "Tasks remain on hold after cancellation",
                "取消后相关任务仍待解决",
            )
            .into(),
        );
    }
    if op == "retry" {
        if let Some(run_id) = input["run"].as_str() {
            lines.push(format!(
                "{}  {}",
                tr("Retry failed run", "重试失败单元"),
                view::visible(run_id),
            ));
        } else if let Some(stop_reason) = v["prior"]["stopped"].as_str() {
            lines.push(format!(
                "{}  {}",
                tr("Clear stop reason", "解除暂停原因"),
                view::visible(stop_reason),
            ));
        }
    }
    if op == "takeover" {
        lines.push(format!(
            "{}  {}",
            tr("Conclusion", "直接裁定结论"),
            view::visible(text(&input["conclusion"])),
        ));
        lines.push(format!(
            "{}  {}",
            tr("Basis", "裁定依据"),
            view::visible(text(&input["basis"])),
        ));
        lines.push(format!(
            "{}  {}",
            tr("Conditions", "执行条件"),
            view::visible(text(&input["conditions"])),
        ));
    }
    if op == "speak" {
        lines.push(format!(
            "{} ({})  {}",
            tr("Speech", "发言内容"),
            view::visible(input["kind"].as_str().unwrap_or("comment")),
            view::visible(text(&input["text"])),
        ));
    }
    if op == "reopen" && v["replacement"].is_object() {
        let rep = &v["replacement"];
        if input["question"].is_string()
            || input["options"].is_array()
            || input["impact"].is_string()
        {
            lines.push(
                tr(
                    "Replacement question · old meeting redirects to new frozen session",
                    "重开问题 · 原会议重定向至新冻结会话",
                )
                .into(),
            );
            question(lines, rep, &rep["question"]);
        }
        lines.push(
            tr(
                "Replacement frozen roster · share topic, requirements and replies",
                "新冻结名单 · 共享议题、关联需求和答复",
            )
            .into(),
        );
        render_roster(lines, rep);
    } else {
        lines.push(
            tr(
                "Frozen roster · share topic, requirements and replies",
                "冻结名单 · 共享议题、关联需求和答复",
            )
            .into(),
        );
        render_roster(lines, v);
    }

    let names_for_nr = if op == "reopen" && v["replacement"]["names"].is_object() {
        &v["replacement"]["names"]
    } else {
        &v["names"]
    };
    if v["next_responsible"].is_object() {
        lines.push(format!(
            "{}  {}",
            tr("Next responsible", "后续责任人"),
            next_responsible_text(&v["next_responsible"], names_for_nr),
        ));
    }

    let effective_reserved = if op == "reopen" && v["replacement"].is_object() {
        v["replacement"]["reserved"] == true
    } else {
        v["reserved"] == true
    };
    if effective_reserved || op == "amend" {
        lines.push(tr("Decision reserved to you", "决定权保留给你").into());
    } else {
        lines.push(
            tr(
                "Manager may decide technical questions under current authority",
                "总经理可按现有权限作技术决定",
            )
            .into(),
        );
    }
    let pol = if op == "reopen" && v["replacement"]["policy"].is_object() {
        &v["replacement"]["policy"]
    } else {
        &v["policy"]
    };
    lines.push(format!(
        "{} {} · {} {} · {} {} s",
        tr("Rounds ≤", "轮数上限"),
        pol["max_rounds"],
        tr("Calls ≤", "调用上限"),
        pol["max_calls"],
        tr("Round limit", "每轮时限"),
        pol["round_seconds"]
    ));
    if v["eligible"] == true && !matches!(op, "cancel" | "takeover") {
        lines.push(
            tr(
                "Current authorization may incur charges · price unknown",
                "已有授权可能触发付费运行 · 金额未知",
            )
            .into(),
        );
        if v["grant"].is_object() {
            lines.push(format!(
                "{} {} · {}",
                tr("Grant remaining", "授权剩余"),
                v["grant"]["remaining"],
                conversation::time_label(v["grant"]["deadline_ms"].as_i64().unwrap_or_default())
            ));
        }
    } else {
        lines.push(tr("No new execution authority", "不新增运行授权").into());
    }
}

pub(super) fn receipt(v: &Value) -> String {
    if v["action"] == "policy" {
        let p = &v["policy"];
        return format!(
            "{} · {} · enabled={} · max_rounds={} · max_calls={} · round_seconds={}s",
            action(v),
            label(&v["project"]),
            p["enabled"],
            p["max_rounds"],
            p["max_calls"],
            p["round_seconds"],
        );
    }
    let mut line = format!(
        "{} · {} · {} · {} v{}",
        action(v),
        label(&v["project"]),
        label(&v["topic"]),
        label(&v["id"]),
        v["revision"]
    );
    if let Some(prev) = v["previous_meeting"].as_str() {
        line.push_str(&format!(
            " ({} {})",
            tr("replaces", "接替"),
            view::visible(prev),
        ));
    }
    if v["selection"].is_string() {
        line.push_str(&format!(
            "\n{} {}",
            tr("Answer", "答复"),
            label(&v["selection"])
        ));
    }
    if v["next_responsible"].is_object() {
        line.push_str(&format!(
            "\n{} {}",
            tr("Next responsible", "后续责任人"),
            next_responsible_text(&v["next_responsible"], &v["participants"]),
        ));
    }
    line
}
