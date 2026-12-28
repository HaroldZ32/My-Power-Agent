use super::*;

fn action(item: &Value) -> &'static str {
    match text(&item["action"]) {
        "set" => tr("Briefing recording", "上线简报记录"),
        "subscribe" => tr("Project subscription", "项目订阅"),
        "track" => tr("Add shared tracking", "新增共享跟踪"),
        "track_order" => tr("Track a briefing order", "跟踪简报工单"),
        "revise" => tr("Revise shared tracking", "修订共享跟踪"),
        "cancel" => tr("Cancel tracking only", "仅撤销跟踪"),
        "finish" => tr("Complete tracking only", "仅办结跟踪"),
        _ => tr("Tracking", "跟踪"),
    }
}

fn display_rule(v: &Value) -> String {
    let mode = if v["enabled"] == true {
        tr("on", "开启")
    } else {
        tr("off", "关闭")
    };
    match text(&v["kind"]) {
        "daily" => {
            let minute = v["minute"].as_i64().unwrap_or_default();
            format!(
                "{} {:02}:{:02} {} · {mode}",
                tr("Daily", "日报"),
                minute / 60,
                minute % 60,
                label(&v["timezone"])
            )
        }
        "blocked" => format!("{} · {mode}", tr("Blocked", "阻塞")),
        "failed" => format!("{} · {mode}", tr("Failed", "失败")),
        "accepted" => format!("{} · {mode}", tr("Accepted", "验收")),
        _ => mode.into(),
    }
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let a = &e["input"];
    let old = &e["before"];
    lines.push(format!(
        "{} · {} ({})",
        action(e),
        label(&e["target"]["project"]),
        label(&e["target"]["instance"])
    ));
    if e["audience"] == "project_shared" {
        lines.push(
            tr(
                "Visible in this project's shared conversation after approval.",
                "批准后写入本项目共享对话，授权设备可见。",
            )
            .into(),
        );
    }
    if a["enabled"].is_boolean() {
        lines.push(format!("{} → {}", display_rule(old), display_rule(a)));
        if e["action"] == "set" {
            lines.push(if a["enabled"]==false{
                tr("Deletes retained sources for this project. Reminders and subscriptions continue.","清除本项目已保留的简报依据。跟踪和订阅继续生效。")
            }else{
                tr("Record new events only. Retain sources for 30 days.","仅记录新变化，简报依据保留 30 天。")
            }.into());
        }
    }
    if old["matter_id"].is_string() {
        lines.push(format!(
            "{} v{} · {} · {}",
            label(&old["matter_id"]),
            old["revision"],
            label(&old["state"]),
            label(&old["text"])
        ));
        if old["due_ms"].is_number() {
            lines.push(format!(
                "{} {} {}",
                tr("Previous reminder (ms)", "原提醒时间（毫秒）"),
                old["due_ms"],
                label(&old["timezone"])
            ));
        }
    }
    if e["work_order"].is_object() {
        let o = &e["work_order"];
        lines.push(format!(
            "{} v{} · {} · {}",
            label(&o["id"]),
            o["version"],
            label(&o["state"]),
            label(&o["title"])
        ));
        if e["action"] == "track_order" {
            lines.push(format!(
                "{} {}",
                tr("Briefing", "简报"),
                label(&a["briefing_id"])
            ));
            if old.is_object() {
                lines.push(
                    tr(
                        "Reuse existing tracking and preserve its reminder.",
                        "沿用已有跟踪和提醒时间。",
                    )
                    .into(),
                );
            }
        }
    }
    for (key, title) in [
        ("text", tr("Share subject", "共享内容")),
        ("next", tr("Share next step", "共享下一步")),
        ("waiting_for", tr("Waiting for", "等待")),
        ("timezone", tr("Time zone", "时区")),
    ] {
        if a[key].is_string() && e["action"] != "subscribe" {
            lines.push(format!("{title} · {}", label(&a[key])));
        }
    }
    if a["due_ms"].is_number() {
        lines.push(format!(
            "{} {}",
            tr("Reminder (Unix ms)", "提醒时间（Unix 毫秒）"),
            a["due_ms"]
        ));
    }
    if a["clear_due"] == true || matches!(text(&e["action"]), "cancel" | "finish") {
        lines.push(tr("Clear this reminder.", "清除本次提醒。").into());
    }
    lines.push(
        tr(
            "No order changes, private matter edits, read receipts or project runs.",
            "不更改工单、私聊待办或已读标记，不启动工程运行。",
        )
        .into(),
    );
}

pub(super) fn receipt(item: &Value) -> String {
    let after = &item["after"];
    let detail = if after["enabled"].is_boolean() {
        display_rule(after)
    } else {
        format!(
            "{} v{} · {}",
            label(&item["matter_id"]),
            after["revision"],
            label(&after["state"])
        )
    };
    format!("{} · {} · {detail}", label(&item["project"]), action(item))
}
