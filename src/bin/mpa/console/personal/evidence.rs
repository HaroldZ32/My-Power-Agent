//! A history viewer has no approval or resume path. A fresh lookup would
//! need the original human's explicit consent again.
use super::*;

fn when(ms: &Value) -> String {
    ms.as_i64()
        .map(conversation::time_label)
        .unwrap_or_default()
}

fn status(code: &str) -> &str {
    match code {
        "verified" => tr("Verified", "已核实"),
        "registered" => tr("Registered", "已登记"),
        "revised" => tr("Revised", "已修订"),
        "withdrawn" => tr("Withdrawn", "已撤回"),
        "already_issued" => tr("Already issued", "已签发"),
        "waiting" => tr("Decision record", "请求记录"),
        "pending" => tr("Pending", "待处理"),
        "deferred" => tr("Deferred", "已暂缓"),
        "denied" => tr("Declined", "已拒绝"),
        "cancelled" => tr("Cancelled", "已取消"),
        "allowed_once" => tr("Allowed once", "已允许一次"),
        "allowed_session" => tr("Allowed in this chat", "会话内允许"),
        "answered" => tr("Answered", "已答复"),
        "done" => tr("Completed", "已完成"),
        "expired" => tr("Expired", "已过期"),
        "revoked" => tr("Revoked", "已撤权"),
        "executing" => tr("In progress", "执行中"),
        "permission" => tr("Permission", "读取许可"),
        "question" => tr("Question", "问题"),
        "plan" => tr("Proposal", "方案"),
        "approve" => tr("Approve", "批准"),
        "edit" => tr("Revise", "修改"),
        "deny" => tr("Decline", "拒绝"),
        "cancel" => tr("Cancel", "取消"),
        "answer" => tr("Answer", "回答"),
        "once" => tr("Allow once", "允许一次"),
        "session" => tr("Allow in this chat", "会话内允许"),
        _ => code,
    }
}

fn format_event(turn: &Value, event: &Value) -> String {
    let description = if event["native"] == true {
        tr("Host", "宿主")
    } else {
        requests::topic(text(&event["source"]["view"]))
    };
    let excerpt = view::visible(text(&turn["text"]))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{} · {} · {} · {} · {}",
        when(&event["observed_ms"]),
        text(&event["tool"]),
        status(event["state"].as_str().unwrap_or(text(&event["kind"]))),
        description,
        excerpt.chars().take(56).collect::<String>()
    )
}

fn explain(report: &Value) -> String {
    let event = &report["call"];
    let request = &report["request"];
    let result = &report["result"];
    let mut lines = vec![
        tr("Saved at the time · no new call", "当时记录 · 不发起新调用").to_string(),
        format!(
            "{} #{} · {} {} · {}",
            text(&report["name"]),
            text(&report["to"]["id"]),
            text(&report["harness"]),
            report["model"].as_str().unwrap_or(tr("default", "默认")),
            when(&event["observed_ms"])
        ),
        format!(
            "{} · {}",
            tr("Original message", "原话"),
            text(&report["message"])
        ),
        format!(
            "{} · {} · {}",
            tr("Tool", "工具"),
            text(&event["tool"]),
            text(&event["call_id"])
        ),
    ];
    if let Some(starts) = report["starts"].as_u64() {
        lines.push(format!(
            "{} {starts}",
            tr("Host starts for this message", "本条已启动轮次")
        ));
    }
    if let Some(number) = event["input_version"].as_u64() {
        lines.push(format!("{} {number}", tr("Input version", "输入版本")));
    }
    if request.is_object() {
        let cat = requests::category_label(request);
        let uni = request["unified_state"]
            .as_str()
            .map(requests::unified_state_label)
            .unwrap_or_else(|| status(text(&request["state"])));
        lines.push(format!(
            "{} v{} · {cat} · {uni} ({}) · {}",
            tr("Request", "请求"),
            request["revision"],
            status(text(&request["state"])),
            text(&request["id"])
        ));
        if request["live_status"].is_object() {
            let live = &request["live_status"];
            if live["changed"] == true {
                let reasons = items(&live["reasons"])
                    .iter()
                    .map(text)
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "{} · {reasons}",
                    tr(
                        "Current status · changed since receipt",
                        "当前状态 · 回执后已变化"
                    )
                ));
            } else {
                lines.push(
                    tr(
                        "Current status · unchanged since receipt",
                        "当前状态 · 回执后未变化",
                    )
                    .to_owned(),
                );
            }
        }
        if let Some(s) = request["question"].as_str() {
            lines.push(s.to_owned());
        }
        for (i, choice) in items(&request["choices"]).iter().enumerate() {
            lines.push(format!("{} · {}", i + 1, text(choice)));
        }
        if request["decision"].is_object() {
            let decision = &request["decision"];
            let mut label = status(text(&decision["decision"])).to_owned();
            if let Some(s) = decision["text"].as_str() {
                label.push_str(&format!(" · {s}"));
            }
            for answer in items(&decision["choices"]) {
                if let Some(i) = answer.as_u64().and_then(|n| n.checked_sub(1)) {
                    label.push_str(&format!(" · {}", text(&request["choices"][i as usize])));
                }
            }
            lines.push(format!(
                "{} · {}",
                tr("Recorded decision", "当时决定"),
                label
            ));
        }
        if request["kind"] == "plan" {
            lines.push(tr("At review time", "当时核对内容").to_owned());
            lines.push(requests::recorded_plan(request));
        }
    }
    if let Some(path) = report["local_destination"].as_str() {
        lines.push(format!("{} · {path}", tr("Delivered to", "交付路径")));
    }
    if let Some(fields) = result.as_object() {
        let source = &result["source"];
        lines.push(format!(
            "{} {} · {} {} · {}",
            tr("Saved result", "已保存结果"),
            status(text(&result["state"])),
            text(&source["project"]),
            requests::topic(text(&source["view"])),
            when(&result["observed_ms"])
        ));
        if let Some(n) = result["total"].as_u64() {
            lines.push(format!("{} {n}", tr("Total at the time", "当时共计")));
        }
        // Show the recorded user-facing summary before hashes and raw fields
        // on narrow screens. Never reload current project data here.
        let mut fields = fields.iter().collect::<Vec<_>>();
        fields.sort_by_key(|(key, _)| match key.as_str() {
            "lines" => 0,
            "orders" | "items" => 1,
            _ => 2,
        });
        for (key, value) in fields {
            if !matches!(
                key.as_str(),
                "call_id" | "tool" | "source" | "input_version" | "observed_ms" | "state" | "total"
            ) {
                if let Some(rows) = value.as_array() {
                    lines.push(format!("{key} · {}", rows.len()));
                    for (i, item) in rows.iter().enumerate() {
                        if let Some(values) = item.as_object() {
                            let label = ["name", "project", "title", "id"]
                                .iter()
                                .find_map(|key| item[*key].as_str())
                                .unwrap_or(key);
                            lines.push(format!("{} · {}", i + 1, label));
                            for (field, data) in values {
                                lines.push(format!("  {field} · {data}"));
                            }
                        } else {
                            lines.push(format!("{} · {}", i + 1, item));
                        }
                    }
                } else {
                    lines.push(format!("{key} · {value}"));
                }
            }
        }
    }
    view::visible(&lines.join("\n"))
}

impl App {
    pub(super) fn receipt_menu(&mut self) {
        let mut options = Vec::new();
        for turn in self.personal.turns.iter().rev() {
            let mut seen = BTreeSet::new();
            let mut calls = items(&turn["calls"])
                .iter()
                .chain(items(&turn["host_records"]))
                .rev()
                .collect::<Vec<_>>();
            calls.sort_by_key(|c| std::cmp::Reverse(c["observed_ms"].as_i64().unwrap_or_default()));
            for call in calls {
                if !seen.insert(text(&call["call_id"])) {
                    continue;
                }
                let query = json!({"action":"personal.evidence","to":self.personal.peer["address"],
                    "request_id":turn["request_id"],"call_id":call["call_id"]});
                options.push((
                    format_event(turn, call),
                    Choice::Personal(Operation::Evidence, query),
                ));
            }
        }
        if self.personal.next.is_some() {
            options.push((
                tr("Load earlier receipts", "加载更早的回执").into(),
                Choice::Personal(Operation::MoreRecords, Value::Null),
            ));
        }
        if options.is_empty() {
            self.notice = tr(
                "No tools or decisions in this chat",
                "本会话暂无工具调用和决定",
            )
            .into();
        } else {
            self.composer.menu = Some(Search {
                contacts: true,
                mention: false,
                selected: 0,
                query: String::new(),
                options,
            });
        }
    }

    pub(super) async fn view_evidence(&mut self, client: &AdminClient, value: &str) -> Result<()> {
        let query: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
        if query["action"] != "personal.evidence" || query["to"] != self.personal.peer["address"] {
            return Err("receipt_recipient_changed".into());
        }
        let report = client.secretary(query.clone()).await?;
        if report["to"]["identity"] != self.personal.identity()
            || report["turn"] != query["request_id"]
            || report["call"]["call_id"] != query["call_id"]
        {
            return Err("receipt_call_changed".into());
        }
        self.popup_scroll = 0;
        self.dialog = Some(Dialog::Receipt(explain(&report)));
        Ok(())
    }
}

#[test]
fn local_delivery_path_is_visible_only_in_the_local_receipt() {
    let mut report =
        json!({"result":{"state":"done","result":{"full_path_in_local_receipt":true}}});
    let label = tr("Delivered to", "交付路径");
    assert!(!explain(&report).contains(label));
    report["local_destination"] = json!("/local/dir/saved file");
    assert!(explain(&report).contains(&format!("{label} · /local/dir/saved file")));
    report["local_destination"] = json!("/local/\u{1b}[2J");
    assert!(!explain(&report).contains('\u{1b}'));
}
