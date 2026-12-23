use super::*;

fn action(v: &Value) -> &'static str {
    match text(&v["action"]) {
        "open" => tr("Open meeting", "发起会议"),
        "amend" => tr("Replace question", "修订问题"),
        "decide" => tr("Answer meeting", "答复会议"),
        "cancel" => tr("Cancel meeting", "取消会议"),
        _ => tr("Meeting", "会议"),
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

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let v = &e["review"];
    let input = &e["input"];
    lines.push(format!(
        "{} · {} · {}",
        action(e),
        label(&e["target"]["project"]),
        label(&v["topic"])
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
            "{} · v{} · {}",
            label(&v["prior"]["id"]),
            v["prior"]["question"]["revision"],
            label(&v["prior"]["phase"])
        ));
    }
    question(lines, v, &v["question"]);
    if let Some(v) = v["prior"]["question"]["decision"]["selection"].as_str() {
        lines.push(format!(
            "{}  {}",
            tr("Previous answer", "原答复"),
            view::visible(v)
        ));
    }
    if e["action"] == "amend" {
        lines.push(
            tr(
                "New question · previous answers expire",
                "新问题 · 原答案与按钮失效",
            )
            .into(),
        );
        question(lines, input, &input["question"]);
    }
    if e["action"] == "decide" {
        lines.push(format!(
            "{}  {}",
            tr("Your answer", "你的决定"),
            label(&v["selection"])
        ));
    }
    if e["action"] == "cancel" {
        lines.push(
            tr(
                "Tasks remain on hold after cancellation",
                "取消后相关任务仍待解决",
            )
            .into(),
        );
    }
    lines.push(
        tr(
            "Frozen roster · share topic, requirements and replies",
            "冻结名单 · 共享议题、关联需求和答复",
        )
        .into(),
    );
    for person in items(&v["participants"])
        .iter()
        .chain(std::iter::once(&v["summarizer"]))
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
        lines.push(format!(
            "{} {} #{} · {} · {} · {}",
            role,
            label(&v["names"][id]),
            view::visible(id),
            label(&seat["harness"]),
            v["accounts"][id]
                .as_str()
                .map(view::visible)
                .unwrap_or_else(|| tr("unavailable", "账号不可用").into()),
            seat["model"]
                .as_str()
                .map(view::visible)
                .unwrap_or_else(|| tr("default", "默认模型").into())
        ));
    }
    if v["reserved"] == true || e["action"] == "amend" {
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
    lines.push(format!(
        "{} {} · {} {} · {} {} s",
        tr("Rounds ≤", "轮数上限"),
        v["policy"]["max_rounds"],
        tr("Calls ≤", "调用上限"),
        v["policy"]["max_calls"],
        tr("Round limit", "每轮时限"),
        v["policy"]["round_seconds"]
    ));
    if v["eligible"] == true && e["action"] != "cancel" {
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
    let mut line = format!(
        "{} · {} · {} · {} v{}",
        action(v),
        label(&v["project"]),
        label(&v["topic"]),
        label(&v["id"]),
        v["revision"]
    );
    if v["selection"].is_string() {
        line.push_str(&format!(
            "\n{} {}",
            tr("Answer", "答复"),
            label(&v["selection"])
        ))
    }
    line
}
