use super::*;

fn skip_reason_label(reason: &str) -> &'static str {
    match reason {
        "active_work_run" => tr("running", "执行中"),
        "held_excluded_from_scope" => tr("held (excluded)", "暂挂未纳入"),
        "awaiting_approval_excluded_from_scope" => {
            tr("awaiting release (excluded)", "待放行未纳入")
        }
        "unfinished_non_target_children" => tr("has open non-target children", "含非目标未结子单"),
        "waiting_reply" => tr("waiting reply", "等待答复"),
        "awaiting_review" => tr("awaiting review", "待验收"),
        "failed_not_queued" => tr("failed (not queued)", "失败未重排"),
        "draft_not_queued" => tr("draft (not published)", "草稿未发布"),
        "already_closed" => tr("already closed", "已关闭"),
        "not_in_explicit_selection" => tr("outside selection", "不在所选范围"),
        _ => tr("not queued", "非排队项"),
    }
}

fn action_title(action: &str) -> &'static str {
    match action {
        "cancel" => tr("Cancel work order", "取消工单"),
        "clear_queue" => tr("Clear queued work orders", "清空排队工单"),
        "create" => tr("Create child subtask", "新建子单"),
        "publish" => tr("Publish draft to queue", "发布草稿入列"),
        "accept" => tr("Accept submitted work order", "验收工单成果"),
        "rework" => tr("Return work order for rework", "退回工单返工"),
        "move" => tr("Reorder work order in queue", "调整队列顺序"),
        "hold" => tr("Hold queued work order", "暂挂就绪工单"),
        "release" => tr("Release held work order", "解除工单暂挂"),
        "approve" => tr("Release awaiting-approval order", "放行待放行工单"),
        "retry" => tr("Retry failed work order", "重试失败工单"),
        "answer" => tr("Answer waiting work order", "答复等待工单"),
        "answer_question" => tr("Answer project question", "正式答复项目问题"),
        "revise" => tr("Revise work order specification", "修改工单内容"),
        "reassign" => tr("Reassign child subtask", "改派子单负责人"),
        "enable" => tr("Enable managed work queue", "启用工程工作队列"),
        "priority" => tr("Update project queue priority", "修改项目调度优先级"),
        "automatic" => tr("Toggle project automatic execution", "切换项目自动执行"),
        "grant_pause" => tr("Pause automatic queue scheduling", "暂停项目自动调度"),
        "grant_stop" => tr("Stop active single-goal grant", "停止单目标执行授权"),
        "scope_decide" => tr("Decide subtask write-scope request", "裁决子单写入范围申请"),
        "integration_retry" => tr("Retry failed snapshot integration", "重试失败集成任务"),
        _ => tr("Work order operation", "工单调度操作"),
    }
}

fn review_clear_queue(e: &Value, lines: &mut Vec<String>) {
    let t = &e["target"];
    let sc = &e["scope"];
    let skipped = &e["skipped"];
    let impact = &e["impact"];
    let planned = sc["planned_count"].as_u64().unwrap_or(0);
    let eligible = sc["eligible_total"].as_u64().unwrap_or(planned);
    let skipped_total = skipped["total"].as_u64().unwrap_or(0);

    lines.push(format!(
        "{}    {} · {} {planned} ({} {eligible}) · {} {skipped_total} · {} v{}",
        tr("Clear queued work orders", "清空排队工单"),
        label(&t["project"]),
        tr("Planned", "预计取消"),
        tr("Eligible", "合格"),
        tr("Skipped", "跳过"),
        tr("Board", "看板"),
        t["version"],
    ));

    let scope_desc = if sc["mode"] == "explicit_selection" {
        tr(
            "Explicit queued selection",
            "用户指定排队子集（仅限仍处于排队阶段的项）",
        )
        .to_owned()
    } else {
        format!(
            "{} · include_held={} · include_awaiting_approval={}",
            tr("Stage=queued(READY)", "阶段=排队(READY)"),
            sc["include_held"] == true,
            sc["include_awaiting_approval"] == true,
        )
    };
    lines.push(format!("{}  {scope_desc}", tr("Scope", "清理范围")));

    if sc["batch_truncated"] == true {
        lines.push(format!(
            "{}  {} {} · {} {}",
            tr("Batch split", "分批提示"),
            tr(
                "Single-batch cap (64) reached; this approval cancels",
                "超出单批上限 64 张；本次批准仅取消前"
            ),
            planned,
            tr("remaining for next batch:", "剩余待下一批另行核对批准："),
            sc["unexecuted_next_batch_count"],
        ));
    }

    for (i, c) in items(&e["candidates"]).iter().enumerate() {
        let kind_tag = if c["kind"] == "subtask" {
            tr("[Subtask]", "[子单]")
        } else {
            tr("[Goal]", "[目标]")
        };
        let owner_part = match (c["owner"].as_str(), c["owner_name"].as_str()) {
            (Some(id), Some(name)) if !name.is_empty() => {
                format!(" · {} #{id}", view::visible(name))
            }
            (Some(id), _) if !id.is_empty() => format!(" · #{id}"),
            _ => String::new(),
        };
        let mut flags = Vec::new();
        if c["hold"] == true {
            flags.push(tr("held", "暂挂").to_owned());
        }
        if c["approval"] == true {
            flags.push(tr("awaiting_release", "待放行").to_owned());
        }
        let dep_cnt = c["depends_on_count"].as_u64().unwrap_or(0);
        if dep_cnt > 0 {
            flags.push(format!("{}x{dep_cnt}", tr("deps", "依赖")));
        }
        let flag_part = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(","))
        };
        lines.push(format!(
            "  #{} {kind_tag} {} v{} · {} #{} · {}{owner_part}{flag_part}",
            i + 1,
            label(&c["id"]),
            c["version"],
            tr("Queue", "队列"),
            c["queue_position"],
            label(&c["outcome"]),
        ));
    }

    if let Some(by_reason) = skipped["by_reason"].as_object() {
        let breakdown: Vec<String> = by_reason
            .iter()
            .filter_map(|(k, v)| {
                let n = v.as_u64().unwrap_or(0);
                (n > 0).then(|| format!("{} {n}", skip_reason_label(k)))
            })
            .collect();
        if !breakdown.is_empty() {
            lines.push(format!(
                "{} ({skipped_total})  {}",
                tr("Skipped items", "跳过项汇总"),
                breakdown.join(" · "),
            ));
        }
    }
    let skip_preview = items(&skipped["preview"]);
    if !skip_preview.is_empty() {
        let sample = skip_preview
            .iter()
            .take(6)
            .map(|s| {
                format!(
                    "{} ({}, {})",
                    label(&s["outcome"]),
                    label(&s["state"]),
                    skip_reason_label(text(&s["reason"])),
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "{}  {sample}",
            tr("Skipped open orders", "未纳入未结项"),
        ));
    }

    let woken = items(&impact["woken_parents"]);
    if !woken.is_empty() {
        let woken_total = impact["woken_parents_total"]
            .as_u64()
            .unwrap_or(woken.len() as u64);
        let summary = woken
            .iter()
            .take(6)
            .map(|w| format!("{} ({})", label(&w["id"]), label(&w["outcome"])))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "{} ({woken_total})  {summary}",
            tr("Parent goals woken for review", "取消后唤醒复核父单"),
        ));
    }

    let deps = items(&impact["dependent_orders"]);
    if !deps.is_empty() {
        let dep_total = impact["dependent_orders_total"]
            .as_u64()
            .unwrap_or(deps.len() as u64);
        let dep_summary = deps
            .iter()
            .take(6)
            .map(|d| format!("{} ({})", label(&d["id"]), label(&d["outcome"])))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "{} ({dep_total})  {dep_summary}",
            tr("Downstream dependent orders", "受影响下游依赖工单"),
        ));
    }

    if impact["active_goal_grant"].is_object() {
        lines.push(format!(
            "{}  {} (remaining={})",
            tr("Active goal grant", "关联单目标授权"),
            label(&impact["active_goal_grant"]["goal"]),
            impact["active_goal_grant"]["remaining"],
        ));
    }
    if let Some(n) = e["note"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("{}  {}", tr("Note", "备注"), view::visible(n)));
    }
    let wakes_paid_parent = impact["wakes_parent"] == true
        && (t["automatic"] == true
            || items(&impact["woken_parents"])
                .iter()
                .any(|w| w["id"] == impact["active_goal_grant"]["goal"]));
    if wakes_paid_parent {
        lines.push(
            tr(
                "Single-project atomic commit · Warning: waking surviving parent goals under active scheduling/grant may start paid runs (cost unknown) · history preserved",
                "单工程原子提交 · 费用提示：唤醒存活父目标在当前自动执行或授权下可能触发付费运行（金额未知） · 保留完整历史记录",
            )
            .into(),
        );
    } else {
        lines.push(
            tr(
                "Single-project atomic commit · 0 new paid runs · keeps scheduling & residents intact · history preserved",
                "单工程原子提交 · 0 次新增付费运行 · 不停用调度或常驻进程 · 保留完整历史记录",
            )
            .into(),
        );
    }
}

fn format_owner_caption(id: Option<&str>, name: Option<&str>) -> String {
    match (id, name) {
        (Some(i), Some(n)) if !n.is_empty() => {
            format!("{} #{}", view::visible(n), view::visible(i))
        }
        (Some(i), _) if !i.is_empty() => format!("#{}", view::visible(i)),
        _ => String::new(),
    }
}

fn review_controls_and_scheduling(action: &str, e: &Value, lines: &mut Vec<String>) {
    let t = &e["target"];
    let title = action_title(action);
    lines.push(format!(
        "{title}    {} · {} v{}",
        label(&t["project"]),
        tr("Board", "看板"),
        t["version"],
    ));

    let o = &e["work_order"];
    if o.is_object() && o["id"].is_string() {
        let kind_label = if o["kind"] == "subtask" {
            tr("Subtask", "子单")
        } else {
            tr("Root goal", "根目标")
        };
        let owner_cap = format_owner_caption(o["owner"].as_str(), o["owner_name"].as_str());
        let owner_part = if owner_cap.is_empty() {
            String::new()
        } else {
            format!(" · {} {owner_cap}", tr("Owner", "负责人"))
        };
        let next_st = e["next_state"]
            .as_str()
            .or_else(|| e["after_fields"]["next_state"].as_str())
            .or_else(|| e["handover"]["next_state"].as_str())
            .or_else(|| e["decision"]["next_state"].as_str());
        let state_arrow = match next_st {
            Some(ns) if ns != text(&o["state"]) => format!("{} → {ns}", label(&o["state"])),
            _ => label(&o["state"]),
        };
        lines.push(format!(
            "{kind_label}  {} v{} · {state_arrow}{owner_part}",
            label(&o["id"]),
            o["version"],
        ));
        let outcome = text(&o["outcome"]);
        if !outcome.is_empty() {
            lines.push(format!(
                "{}  {}",
                tr("Title", "工单标题"),
                view::visible(outcome)
            ));
        }
    }

    match action {
        "create" => {
            let po = &e["parent_order"];
            let sub = &e["subtask"];
            lines.push(format!(
                "{}  {} v{} · {}",
                tr("Parent goal", "所属根目标"),
                label(&po["id"]),
                po["version"],
                label(&po["outcome"]),
            ));
            let owner_cap = format_owner_caption(sub["owner"].as_str(), sub["owner_name"].as_str());
            lines.push(format!(
                "{}  {owner_cap} · {} {}",
                tr("Assignee", "指派成员"),
                tr("Initial state", "初始状态"),
                label(&sub["next_state"]),
            ));
            lines.push(format!(
                "{}  {}",
                tr("Outcome", "预期结果"),
                label(&sub["outcome"])
            ));
            lines.push(format!("{}  {}", tr("Scope", "范围"), label(&sub["scope"])));
            lines.push(format!(
                "{}  {}",
                tr("Acceptance", "验收条件"),
                label(&sub["acceptance"])
            ));
            let wp = items(&sub["write_paths"]);
            if !wp.is_empty() {
                lines.push(format!(
                    "{}  {}",
                    tr("Write paths", "写入路径"),
                    wp.iter().map(label).collect::<Vec<_>>().join(", ")
                ));
            }
            let deps = items(&sub["depends_on"]);
            if !deps.is_empty() {
                lines.push(format!(
                    "{}  {}",
                    tr("Depends on", "前置依赖"),
                    deps.iter().map(label).collect::<Vec<_>>().join(", ")
                ));
            }
        }
        "publish" => {
            lines.push(
                tr(
                    "Internal board queue publication (DRAFT → READY) · NOT an external delivery",
                    "仅将内部草稿发布进工程队列（DRAFT → READY）· 非对外交付发布",
                )
                .into(),
            );
        }
        "accept" | "rework" => {
            if let Some(res) = o["result"].as_str().filter(|s| !s.is_empty()) {
                lines.push(format!(
                    "{}  {}",
                    tr("Submitted evidence", "提交成果摘要"),
                    view::visible(res)
                ));
            }
            if let Some(dr) = o["delivery_run"].as_str().filter(|s| !s.is_empty()) {
                lines.push(format!(
                    "{}  {}",
                    tr("Delivery run", "提交运行号"),
                    view::visible(dr)
                ));
            }
            if e["promotes_snapshot_version"] == true {
                lines.push(
                    tr(
                        "Includes integrated snapshot version promotion",
                        "包含集成快照正式版本晋升校验",
                    )
                    .into(),
                );
            }
        }
        "move" => {
            lines.push(format!(
                "{}  #{} → #{}",
                tr("Queue position", "队列位置变更"),
                e["before_position"],
                e["after_position"],
            ));
            let after_nb = items(&e["after_neighbors"]);
            if !after_nb.is_empty() {
                let seq = after_nb
                    .iter()
                    .map(|n| format!("#{} {}", n["position"], label(&n["outcome"])))
                    .collect::<Vec<_>>()
                    .join(" · ");
                lines.push(format!("{}  {seq}", tr("After order", "调序后邻近顺序")));
            }
        }
        "hold" | "release" => {
            lines.push(format!(
                "{}  hold: {} → {} · awaiting_release={} · automatic={}",
                tr("Flags", "状态标记"),
                e["before_hold"] == true,
                e["after_hold"] == true,
                e["keeps_approval_flag"] == true,
                e["keeps_board_automatic"] == true,
            ));
            let ch_total = e["impact"]["child_subtasks_total"].as_u64().unwrap_or(0);
            if ch_total > 0 {
                lines.push(format!(
                    "{}  {ch_total}",
                    tr("Affected open child subtasks", "受父级暂挂联动的未结子单数"),
                ));
            }
        }
        "approve" => {
            lines.push(
                tr(
                    "Clears only this order's awaiting-release flag · keeps hold & project automatic unchanged",
                    "仅解除该工单的待放行标记 · 不改变暂挂状态，不开启全项目自动执行",
                )
                .into(),
            );
        }
        "retry" => {
            if let Some(fn_note) = e["prior_failure_note"].as_str().filter(|s| !s.is_empty()) {
                lines.push(format!(
                    "{}  {}",
                    tr("Prior failure note", "上次失败记录（保留在日志）"),
                    view::visible(fn_note),
                ));
            }
        }
        "answer" => {
            let oq = &e["order_question"];
            lines.push(format!(
                "{}  {} · {}",
                tr("Question", "工单待答问题"),
                label(&oq["question_id"]),
                label(&oq["question"]),
            ));
            lines.push(format!(
                "{}  {}",
                tr("Answer", "拟答复内容"),
                label(&e["answer_preview"]),
            ));
        }
        "answer_question" => {
            let pq = &e["project_question"];
            lines.push(format!(
                "{}  {} · asked_by=#{} · {}",
                tr("Project question", "项目请示问题"),
                label(&pq["question_id"]),
                label(&pq["asked_by"]),
                label(&pq["prompt"]),
            ));
            let rec_cap =
                format_owner_caption(e["delivered_to"].as_str(), e["delivered_to_name"].as_str());
            lines.push(format!(
                "{}  {rec_cap} · {}  {}",
                tr("Deliver to", "正式送达"),
                tr("Answer", "答复正文"),
                label(&e["answer_preview"]),
            ));
            if e["git_grant"].is_object() {
                lines.push(format!(
                    "{}  scope={} · op={} · branch={}",
                    tr("Attached Git grant", "附带 Git 授权"),
                    label(&e["git_grant"]["scope"]),
                    label(&e["git_grant"]["operation"]),
                    label(&e["git_grant"]["branch"]),
                ));
            }
        }
        "revise" => {
            let af = &e["after_fields"];
            lines.push(format!(
                "{}  {}",
                tr("New outcome", "修改后预期结果"),
                label(&af["outcome"]),
            ));
            lines.push(format!(
                "{}  {}",
                tr("New acceptance", "修改后验收条件"),
                label(&af["acceptance"]),
            ));
            if o["kind"] == "goal" && o["technical_meeting"] != af["technical_meeting"] {
                lines.push(format!(
                    "{}  {} → {}",
                    tr("Technical meeting delegation", "技术会议授权"),
                    o["technical_meeting"] == true,
                    af["technical_meeting"] == true,
                ));
            }
            let ro_total = e["impact"]["reopened_dependents_total"]
                .as_u64()
                .unwrap_or(0);
            if ro_total > 0 {
                lines.push(format!(
                    "{}  {ro_total}",
                    tr(
                        "Downstream dependents reopened to READY",
                        "联动重开为 READY 的下游依赖单数"
                    ),
                ));
            }
        }
        "reassign" => {
            let new_cap =
                format_owner_caption(e["new_owner"].as_str(), e["new_owner_name"].as_str());
            lines.push(format!(
                "{}  {new_cap} (records_prior_author={}, clears_qa={})",
                tr("New owner", "新负责人"),
                e["handover"]["records_prior_author"] == true,
                e["handover"]["clears_questions_and_feedback"] == true,
            ));
        }
        "enable" => {
            lines.push(
                tr(
                    "Switches idle project without residents to managed on-demand work queue · automatic stays off",
                    "将无常驻成员的空闲项目切换为按需托管工作队列模式 · 自动执行保持关闭",
                )
                .into(),
            );
        }
        "priority" => {
            lines.push(format!(
                "{}  {} → {}",
                tr("Priority", "项目调度优先级"),
                e["before_priority"],
                e["after_priority"],
            ));
        }
        "automatic" => {
            lines.push(format!(
                "{}  {} → {} · {} {} · {} {}",
                tr("Automatic execution", "项目自动执行"),
                e["before_automatic"] == true,
                e["after_automatic"] == true,
                tr("Claimable orders", "可立即自动领取的就绪单"),
                e["claimable_orders_total"],
                tr("In-flight runs", "当前在途运行"),
                e["in_flight_runs_count"],
            ));
            for c in items(&e["claimable_orders"]).iter().take(6) {
                lines.push(format!(
                    "  • {} · #{} · {}",
                    label(&c["id"]),
                    label(&c["owner"]),
                    label(&c["outcome"]),
                ));
            }
        }
        "grant_pause" => {
            lines.push(format!(
                "{}  true → false · {} {} ({}) · {} {}",
                tr("Automatic queue", "自动队列开关"),
                tr("Target goal", "关联目标"),
                label(&e["goal"]),
                label(&e["goal_outcome"]),
                tr("In-flight runs", "在途运行"),
                e["in_flight_count"],
            ));
        }
        "grant_stop" => {
            let g = &e["grant"];
            lines.push(format!(
                "{}  {} · {} {} ({}) · {} {}/{} · {} {}",
                tr("Grant", "停止授权"),
                label(&g["grant_id"]),
                tr("Goal", "目标"),
                label(&g["goal"]),
                label(&g["goal_title"]),
                tr("Remaining calls", "剩余调用"),
                g["remaining"],
                g["max_calls"],
                tr("In-flight runs", "在途运行"),
                e["in_flight_count"],
            ));
            lines.push(
                tr(
                    "Stopped grants cannot be revived by an earlier plan; new runs require a fresh grant",
                    "停止后不可靠旧方案恢复，后续运行需重新审批新授权",
                )
                .into(),
            );
        }
        "scope_decide" => {
            let sr = &e["scope_request"];
            let dec = &e["decision"];
            lines.push(format!(
                "{}  {} · {} · extend_goal={}",
                tr("Scope request", "范围申请"),
                label(&sr["scope_id"]),
                if dec["approve"] == true {
                    tr("APPROVE", "批准扩权")
                } else {
                    tr("DECLINE", "拒绝扩权")
                },
                dec["extend_goal"] == true,
            ));
            lines.push(format!(
                "{}  {} → {}",
                tr("Write paths", "写入路径变更"),
                items(&sr["previous_write_paths"])
                    .iter()
                    .map(label)
                    .collect::<Vec<_>>()
                    .join(", "),
                items(&sr["requested_write_paths"])
                    .iter()
                    .map(label)
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
            if !text(&sr["reason"]).is_empty() {
                lines.push(format!(
                    "{}  {}",
                    tr("Reason", "申请原因"),
                    label(&sr["reason"])
                ));
            }
        }
        "integration_retry" => {
            let ig = &e["integration"];
            lines.push(format!(
                "{}  {} · rev={} · step={} · {} → queued",
                tr("Integration", "集成任务"),
                label(&ig["integration_id"]),
                ig["revision"],
                ig["step"],
                label(&ig["state"]),
            ));
            if !text(&ig["reason"]).is_empty() {
                lines.push(format!(
                    "{}  {}",
                    tr("Prior failure", "上次失败原因"),
                    label(&ig["reason"]),
                ));
            }
        }
        _ => {}
    }

    if let Some(n) = e["note"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("{}  {}", tr("Note", "备注"), view::visible(n)));
    }

    let scheduling_live = t["automatic"] == true || e["impact"]["active_goal_grant"].is_object();
    let order_unheld_and_released = o["hold"] != true && o["approval"] != true;
    let may_charge = match action {
        "automatic" => e["after_automatic"] == true,
        "create" => {
            e["subtask"]["draft"] != true
                && e["subtask"]["hold"] != true
                && e["subtask"]["approval"] != true
                && scheduling_live
        }
        "publish" => order_unheld_and_released && scheduling_live,
        "release" => e["keeps_approval_flag"] != true && scheduling_live,
        "approve" => e["keeps_hold_flag"] != true && scheduling_live,
        "revise" => {
            let target_runnable =
                e["after_fields"]["next_state"] != "DRAFT" && order_unheld_and_released;
            let reopens_deps = e["impact"]["reopened_dependents_total"]
                .as_u64()
                .unwrap_or(0)
                > 0;
            (target_runnable || reopens_deps) && scheduling_live
        }
        "retry" | "rework" | "answer" | "reassign" | "scope_decide" => {
            order_unheld_and_released && scheduling_live
        }
        "integration_retry" => scheduling_live,
        "accept" => {
            (e["impact"]["wakes_parent"] == true || e["impact"]["unblocks_dependents"] == true)
                && scheduling_live
        }
        _ => false,
    };

    if may_charge {
        lines.push(
            tr(
                "Warning · active scheduling or goal grant may immediately start paid model runs (cost unknown)",
                "费用提示 · 当前自动执行或单目标授权生效中，批准后可能立即触发付费模型运行（金额未知）",
            )
            .into(),
        );
    } else {
        lines.push(
            tr(
                "Verified single-project operation · 0 immediate paid engineering runs",
                "已核验单工程操作 · 批准后不立即新增付费工程运行",
            )
            .into(),
        );
    }
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let action = text(&e["action"]);
    if action == "clear_queue" {
        review_clear_queue(e, lines);
        return;
    }
    if action != "cancel" {
        review_controls_and_scheduling(action, e, lines);
        return;
    }
    let t = &e["target"];
    let o = &e["work_order"];
    let impact = &e["impact"];
    let kind_label = if o["kind"] == "subtask" {
        tr("Subtask", "子单")
    } else {
        tr("Root goal", "根目标")
    };
    lines.push(format!(
        "{}    {} · {kind_label} · {} #{} · {} v{}",
        tr("Cancel work order", "取消工单"),
        label(&t["project"]),
        tr("Queue", "队列位置"),
        o["queue_position"],
        tr("Board", "看板"),
        t["version"],
    ));
    let owner_part = match (o["owner"].as_str(), o["owner_name"].as_str()) {
        (Some(id), Some(name)) if !name.is_empty() => {
            format!(
                " · {} {} #{}",
                tr("Owner", "负责人"),
                view::visible(name),
                view::visible(id)
            )
        }
        (Some(id), _) if !id.is_empty() => {
            format!(" · {} #{}", tr("Owner", "负责人"), view::visible(id))
        }
        _ => String::new(),
    };
    lines.push(format!(
        "{} v{} · {} → CANCELLED{owner_part}",
        label(&o["id"]),
        o["version"],
        label(&o["state"]),
    ));
    if o["hold"] == true || o["approval"] == true {
        lines.push(format!(
            "{}  hold={} · awaiting_approval={}",
            tr("Flags", "当前标记"),
            o["hold"] == true,
            o["approval"] == true,
        ));
    }
    for (k, field_name) in [
        ("outcome", tr("Outcome", "预期结果")),
        ("scope", tr("Scope", "范围")),
        ("acceptance", tr("Acceptance", "验收条件")),
    ] {
        let val = text(&o[k]);
        if !val.is_empty() {
            lines.push(format!("{field_name}  {}", view::visible(val)));
        }
    }
    if impact["parent_order"].is_object() {
        let po = &impact["parent_order"];
        lines.push(format!(
            "{}  {} v{} · {} ({})",
            tr("Parent goal", "所属根目标"),
            label(&po["id"]),
            po["version"],
            label(&po["outcome"]),
            tr("wakes parent for review", "取消后唤醒父单复核"),
        ));
    }
    let deps = items(&impact["dependent_orders"]);
    if !deps.is_empty() {
        let dep_total = impact["dependent_orders_total"]
            .as_u64()
            .unwrap_or(deps.len() as u64);
        let dep_summary = deps
            .iter()
            .take(6)
            .map(|d| format!("{} ({})", label(&d["id"]), label(&d["outcome"])))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "{} ({dep_total})  {dep_summary}",
            tr("Dependent orders blocked", "受影响依赖工单"),
        ));
    }
    if impact["active_goal_grant"].is_object() {
        lines.push(format!(
            "{}  {} (remaining={})",
            tr("Active goal grant", "关联单目标授权"),
            label(&impact["active_goal_grant"]["goal"]),
            impact["active_goal_grant"]["remaining"],
        ));
    }
    if let Some(n) = e["note"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("{}  {}", tr("Note", "备注"), view::visible(n)));
    }
    let wakes_paid_parent = impact["wakes_parent"] == true
        && (t["automatic"] == true || impact["active_goal_grant"].is_object());
    if wakes_paid_parent {
        lines.push(
            tr(
                "Cancels only this verified work order · Warning: waking parent goal under active scheduling/grant may start paid runs (cost unknown) · history preserved",
                "批准后仅取消该已核验工单 · 费用提示：唤醒父目标在当前自动执行或授权下可能触发付费运行（金额未知） · 保留完整历史记录",
            )
            .into(),
        );
    } else {
        lines.push(
            tr(
                "Cancels only this verified work order · 0 new paid runs · history preserved",
                "批准后仅取消该已核验工单 · 0 次新增付费运行 · 保留完整历史记录",
            )
            .into(),
        );
    }
}

pub(super) fn receipt(item: &Value) -> String {
    let act = text(&item["action"]);
    if act == "clear_queue" {
        return format!(
            "{} {} · {} {} · {} {} · {} {} · {} {} · {} v{}",
            tr("Cleared queue", "已清空排队工单"),
            label(&item["project"]),
            tr("Cancelled", "已取消"),
            item["cancelled_count"],
            tr("Skipped", "跳过"),
            item["skipped_count"],
            tr("Failed", "失败"),
            item["failed_count"],
            tr("Unexecuted", "未执行"),
            item["unexecuted_count"],
            tr("Board", "看板"),
            item["board_version"],
        );
    }
    if act == "cancel" {
        return format!(
            "{} {} · {} ({} → {}) · v{} · {} v{}",
            tr("Cancelled order", "已取消工单"),
            label(&item["project"]),
            label(&item["id"]),
            label(&item["before_state"]),
            label(&item["state"]),
            item["order_version"],
            tr("Board", "看板"),
            item["board_version"],
        );
    }
    let target_desc = if item["order_id"].is_string() {
        format!(
            " · {} ({})",
            label(&item["order_id"]),
            label(&item["state"])
        )
    } else if item["question_id"].is_string() {
        format!(" · {}", label(&item["question_id"]))
    } else if item["grant_id"].is_string() {
        format!(
            " · {} ({})",
            label(&item["grant_id"]),
            label(&item["grant_state"])
        )
    } else if item["integration_id"].is_string() {
        format!(" · {}", label(&item["integration_id"]))
    } else {
        String::new()
    };
    format!(
        "{} {} · {}{target_desc} · {} v{}",
        action_title(act),
        label(&item["project"]),
        act,
        tr("Board", "看板"),
        item["board_version"],
    )
}
