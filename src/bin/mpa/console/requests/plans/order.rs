use super::*;

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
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
