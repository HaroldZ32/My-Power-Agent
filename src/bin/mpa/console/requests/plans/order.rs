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
            "{}  {}",
            tr("Active goal grant", "关联单目标授权"),
            label(&impact["active_goal_grant"]["id"]),
        ));
    }
    if let Some(n) = e["note"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("{}  {}", tr("Note", "备注"), view::visible(n)));
    }
    lines.push(
        tr(
            "Single-project atomic commit · 0 new paid runs · keeps scheduling & residents intact · history preserved",
            "单工程原子提交 · 0 次新增付费运行 · 不停用调度或常驻进程 · 保留完整历史记录",
        )
        .into(),
    );
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    if e["action"] == "clear_queue" {
        review_clear_queue(e, lines);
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
            "{}  {}",
            tr("Active goal grant", "关联单目标授权"),
            label(&impact["active_goal_grant"]["id"]),
        ));
    }
    if let Some(n) = e["note"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("{}  {}", tr("Note", "备注"), view::visible(n)));
    }
    lines.push(
        tr(
            "Cancels only this verified work order · 0 new paid runs · history preserved",
            "批准后仅取消该已核验工单 · 0 次新增付费运行 · 保留完整历史记录",
        )
        .into(),
    );
}

pub(super) fn receipt(item: &Value) -> String {
    if item["action"] == "clear_queue" {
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
    format!(
        "{} {} · {} ({} → {}) · v{} · {} v{}",
        tr("Cancelled order", "已取消工单"),
        label(&item["project"]),
        label(&item["id"]),
        label(&item["before_state"]),
        label(&item["state"]),
        item["order_version"],
        tr("Board", "看板"),
        item["board_version"],
    )
}
