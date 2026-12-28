use super::*;

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let audience = text(&e["audience"]);
    if audience == "project" {
        let rec = &e["recipients"][0];
        lines.push(format!(
            "{} · {} · {} #{}",
            tr("Send to shared project channel", "发送到共享工程频道"),
            label(&e["target"]["project"]),
            label(&rec["name"]),
            label(&rec["id"]),
        ));
        lines.push(
            tr(
                "Shared audience · visible to project mailbox and resident leader",
                "共享受众 · 进入工程共享信箱并唤醒常驻负责人",
            )
            .into(),
        );
    } else {
        let recs = items(&e["recipients"]);
        let who = recs
            .iter()
            .map(|r| {
                format!(
                    "{} #{} ({})",
                    label(&r["name"]),
                    label(&r["id"]),
                    label(&r["role"])
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "{} · {}",
            tr("Send private direct message", "代拟发送私信"),
            who,
        ));
        if e["target"]["project"].is_string() {
            lines.push(format!(
                "{}  {}",
                tr("Project context", "关联工程"),
                label(&e["target"]["project"]),
            ));
        }
        if e["order_brief"].is_object() {
            lines.push(format!(
                "{}  {} · {} ({})",
                tr("Referenced order", "引用工单"),
                label(&e["order_brief"]["order_id"]),
                label(&e["order_brief"]["outcome"]),
                label(&e["order_brief"]["state"]),
            ));
        }
        lines.push(
            tr(
                "Private audience · sent as 0 · replies stay in your /dm inbox (not read by secretary)",
                "私信受众 · 以 0 号身份发出 · 回复仅进你的 /dm 收件箱（秘书不读取私信正文）",
            )
            .into(),
        );
    }

    lines.push(format!(
        "{}\n{}",
        tr("Message body", "消息正文"),
        view::visible(text(&e["text"])),
    ));

    if audience == "project" {
        if e["execution_impact"]["may_trigger_paid_runs"] == true {
            lines.push(
                tr(
                    "Wakes resident leader host · may incur charges · price unknown",
                    "唤醒常驻负责人宿主 · 可能产生运行费用 · 金额未知",
                )
                .into(),
            );
        } else {
            lines.push(
                tr(
                    "Project paused · queued in project mailbox without starting runs",
                    "工程已暂停 · 消息入队但不触发运行",
                )
                .into(),
            );
        }
    } else if e["immediate"] == true {
        let seat = &e["scope"]["seat"];
        lines.push(format!(
            "{} · {} · {} · {}",
            tr("Up to one paid reply", "最多一次付费回复"),
            label(&seat["harness"]),
            label(&e["account"]),
            seat["model"]
                .as_str()
                .map(view::visible)
                .unwrap_or_else(|| tr("Default model", "默认模型").to_owned()),
        ));
        lines.push(format!(
            "{} {} · {}",
            tr("Valid until", "有效期至"),
            conversation::time_label(e["deadline_ms"].as_i64().unwrap_or_default()),
            tr(
                "Price unknown · /revoke cancels unstarted reply grant",
                "金额未知 · /revoke 可撤销未启动的回复许可"
            ),
        ));
    } else {
        lines.push(
            tr(
                "Delivery only · no paid reply authorization",
                "仅投递 · 不授权付费回复",
            )
            .into(),
        );
    }

    lines.push(
        tr(
            "Note · message delivery does not formally answer WAITING orders, project questions, or meetings",
            "提示 · 消息投递不代替正式答复等待工单、项目问题或会议决定",
        )
        .into(),
    );
}

pub(super) fn receipt(item: &Value) -> String {
    if item["audience"] == "project" {
        format!(
            "{} · {} · {} #{} · {} #{}",
            tr("Delivered to project channel", "已投递至工程频道"),
            label(&item["project"]),
            label(&item["recipient_name"]),
            label(&item["recipient"]),
            tr("Message", "消息"),
            label(&item["message_id"]),
        )
    } else {
        let count = item["recipients_count"].as_u64().unwrap_or(1);
        let who = if count > 1 {
            format!(
                "{} #{} (+{})",
                label(&item["recipient_name"]),
                label(&item["recipient"]),
                count - 1
            )
        } else {
            format!(
                "{} #{}",
                label(&item["recipient_name"]),
                label(&item["recipient"])
            )
        };
        format!(
            "{} · {who} · {}\n{} {}",
            tr("Delivered direct message", "私信已投递"),
            if item["immediate"] == true {
                tr(
                    "1 reply run authorized · awaiting reply",
                    "已授权单次回复 · 待对方回复",
                )
            } else {
                tr("delivery only · no reply run", "仅投递 · 未授权付费回复")
            },
            tr("Message", "消息"),
            label(&item["message_id"]),
        )
    }
}
