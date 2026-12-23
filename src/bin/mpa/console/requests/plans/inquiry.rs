use super::*;

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let leader = &e["source"]["leader"];
    lines.push(format!(
        "{} · {} · {} #{}",
        tr("Ask the project leader privately", "向现任负责人私下代问"),
        label(&e["target"]["project"]),
        label(&leader["name"]),
        label(&leader["address"]["id"])
    ));
    lines.push(format!(
        "{} · v{} · {}",
        tr("Verified board", "已核实看板"),
        e["source"]["version"],
        conversation::time_label(e["checked"].as_i64().unwrap_or_default())
    ));
    lines.push(view::visible(text(&e["question"])));
    lines.push(
        tr(
            "Send once · only this message · show the reply here",
            "仅投递一次以上正文 · 只向本会话转交答复",
        )
        .into(),
    );
    if e["immediate"] == true {
        let seat = &e["scope"]["seat"];
        lines.push(format!(
            "{} · {} · {} · {}",
            tr("Up to one paid reply", "最多一次付费回复"),
            label(&seat["harness"]),
            label(&e["account"]),
            seat["model"]
                .as_str()
                .map(view::visible)
                .unwrap_or_else(|| tr("Default model", "默认模型").to_owned())
        ));
        lines.push(format!(
            "{} {} · {}",
            tr("Valid until", "有效期至"),
            conversation::time_label(e["deadline_ms"].as_i64().unwrap_or_default()),
            tr(
                "Price unknown · /revoke to cancel the reply",
                "金额未知 · /revoke 可撤销回复许可"
            )
        ));
    } else {
        lines.push(
            tr(
                "Send only · no paid reply authorization",
                "仅投递 · 不授权付费回复",
            )
            .into(),
        );
    }
    lines.push(
        tr(
            "No standing permission or engineering run",
            "不更改常设权限，不启动工程任务",
        )
        .into(),
    );
}

pub(super) fn receipt(item: &Value) -> String {
    format!(
        "{} · {} · {} #{}\n{} {}",
        tr(
            "Sent · awaiting the leader at dispatch",
            "已投递 · 投递时等待负责人回复"
        ),
        label(&item["project"]),
        label(&item["name"]),
        label(&item["leader"]),
        tr("Message", "消息"),
        label(&item["message"])
    )
}
