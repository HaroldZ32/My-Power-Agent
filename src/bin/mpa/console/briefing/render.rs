use super::*;

fn category(v: &Value) -> usize {
    match v["category"].as_str() {
        Some("decision") => 0,
        Some("complete") => 1,
        Some("unread") => 3,
        _ => 2,
    }
}

fn phase(raw: &str) -> &str {
    match raw {
        "waiting_member" => tr("Awaiting team", "待成员跟进"),
        "waiting_user" => tr("Awaiting you", "等你答复"),
        "done" => tr("Done", "已办结"),
        "review" => tr("Follow up", "待跟进"),
        "scope_review" => tr("Review write scope", "核对写入范围"),
        "unavailable" => tr("Unavailable", "事项已失效"),
        other => work::label(other),
    }
}

fn summary(row: &Value) -> String {
    let current = &row["current"];
    match text(&row["kind"]) {
        "unread" => {
            return format!(
                "{} × {}",
                tr("Unread private messages", "未读私信"),
                row["pending"]
            )
        }
        "report" if current["question_id"].is_string() => {
            return format!(
                "{} · {}",
                tr("Question", "请示"),
                phase(text(&current["phase"]))
            )
        }
        "report" => return tr("Report received", "收到报告").into(),
        _ => {}
    }
    let mut parts = vec![
        view::visible(text(&current["outcome"])),
        phase(text(&current["phase"])).to_owned(),
    ];
    let actor = text(&current["actor"]);
    if !actor.is_empty() {
        let name = current["actor_name"]
            .as_str()
            .map(view::visible)
            .unwrap_or_else(|| phase(actor).to_owned());
        parts.push(format!("{} {name}", tr("Next", "下一步由")));
    }
    let next = phase(text(&current["next"]));
    if !next.is_empty() && row["category"] != "complete" {
        parts.push(view::visible(next));
    }
    if row["changed_since"] == true {
        parts.push(tr("Updated since return", "回归后有更新").into());
    }
    parts.join(" · ")
}

pub(super) fn page(b: &mut Value) -> String {
    let mut lines = vec![
        format!("{} · {}", tr("Briefing", "上线简报"), text(&b["id"])),
        tr(
            "Esc · Ask with “briefing 1” or open with “handle 1”",
            "Esc 返回 · 输入「简报第1条」追问或「办理第1条」打开原事项",
        )
        .into(),
    ];
    if b["next"].is_number() {
        lines.push(
            tr(
                "Esc then Ctrl+B for the next page.",
                "按 Esc 返回，再按 Ctrl+B 查看下一页。",
            )
            .into(),
        );
    }
    let headings = [
        tr("Your decisions", "等你决定"),
        tr("Completed", "已完成"),
        tr("Risks and progress", "风险与进展"),
        tr("Unread", "未读提醒"),
    ];
    let mut previous = None;
    if let Some(rows) = b["items"].as_array_mut() {
        rows.sort_by_key(category);
        for (i, row) in rows.iter().enumerate() {
            let key = category(row);
            if previous != Some(key) {
                lines.push(format!("\n【{}】", headings[key]));
                previous = Some(key);
            }
            let time = conversation::time_label(row["created_ms"].as_i64().unwrap_or_default());
            let source = if key == 3 {
                tr("Private inbox", "私信箱")
            } else {
                text(&row["object"])
            };
            lines.push(format!(
                "{}. {}  {}\n   {} · {}",
                i + 1,
                view::visible(text(&row["project"])),
                summary(row),
                time,
                view::visible(source)
            ));
        }
    }
    if b["next"].is_number() {
        lines.push(tr("Next page · “more briefing”", "下一页 · 输入「更多简报」").into());
    }
    lines.join("\n")
}
