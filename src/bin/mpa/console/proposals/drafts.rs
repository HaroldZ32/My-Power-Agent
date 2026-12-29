//! Local controls retain the exact ID and revision shown to the user.
use super::*;

impl App {
    pub(in crate::console) fn draft_choices(&self) -> Vec<(String, composer::Choice)> {
        let mut choices = vec![];
        if self.project.is_empty()
            || !self.capability("secretary.drafts.multiple.v1")
            || !self.data["board"]["instance"].is_string()
        {
            return choices;
        }
        let current = &self.data["proposal"];
        let page = &self.data["local_answer"];
        let mut add = |label: String, mut value: Value| {
            value["project"] = json!(self.project);
            value["expected_instance"] = self.data["board"]["instance"].clone();
            if self.proposal_active() && value["step"] != "list" {
                value["draft_id"] = current["draft_id"].clone();
                value["revision"] = current["revision"].clone();
            }
            choices.push((label, composer::Choice::Related(Op::Proposal, value)));
        };
        add(
            tr("Deferred drafts", "暂缓草案").into(),
            json!({"step":"list","offset":0}),
        );
        if self.proposal_active() {
            add(
                tr("Defer current draft", "暂缓当前草案").into(),
                json!({"step":"defer"}),
            );
            add(
                format!(
                    "{} {} r{}",
                    tr("Cancel draft", "取消草案"),
                    text(&current["draft_id"]),
                    current["revision"]
                ),
                json!({"step":"cancel"}),
            );
            add(
                tr("Refresh current draft", "复核当前草案").into(),
                json!({"step":"refresh"}),
            );
        }
        if page["status"] == "drafts"
            && page["project"] == self.project
            && page["instance"] == self.data["board"]["instance"]
        {
            if page["next"].is_u64() {
                add(
                    tr("Next page", "下一页").into(),
                    json!({"step":"list","offset":page["next"]}),
                );
            }
            if let Some(offset) = page["offset"].as_u64().filter(|n| *n > 0) {
                add(
                    tr("Previous page", "上一页").into(),
                    json!({"step":"list","offset":offset.saturating_sub(6)}),
                );
            }
            if (!self.proposal_active() && page["current"].is_null())
                || (self.proposal_active()
                    && page["current"]["draft_id"] == current["draft_id"]
                    && page["current"]["revision"] == current["revision"])
            {
                for item in items(&page["items"]) {
                    if !item["draft_id"].is_string() || !item["revision"].is_u64() {
                        continue;
                    }
                    add(
                        format!(
                            "{} {} r{} · {:.48}",
                            tr("Resume", "恢复"),
                            text(&item["draft_id"]),
                            item["revision"],
                            view::visible(text(&item["original"]))
                        ),
                        json!({"step":"select","selected_id":item["draft_id"],"selected_revision":item["revision"]}),
                    );
                }
            }
        }
        choices
    }
}

pub(super) fn display(page: &Value) -> String {
    let mut lines = vec![format!(
        "{} · {}",
        tr("Deferred drafts", "已暂缓草案"),
        page["total"]
    )];
    for (i, d) in items(&page["items"]).iter().enumerate() {
        lines.push(format!(
            "{} · {:.8} r{} · {:.48}",
            i + 1,
            text(&d["draft_id"]),
            d["revision"],
            view::visible(&text(&d["original"]).replace(['\n', '\r'], " "))
        ));
    }
    lines.push(tr("Ctrl+K · Choose a draft or page", "Ctrl+K · 选择草案或翻页").into());
    if page["current"].is_object() {
        lines.push(
            tr(
                "Ctrl+Y returns to the current draft. Choosing another draft parks it.",
                "Ctrl+Y 返回当前草案。恢复其他草案时，当前草案自动暂缓。",
            )
            .into(),
        );
    }
    lines.join("\n")
}

#[test]
fn draft_menu_uses_visible_keys_and_revisions_even_for_identical_labels() {
    let mut app = App {
        project: "p".into(),
        data: json!({"board":{"instance":"i"},"proposal":{"status":"review","draft_id":"d","revision":7},
        "local_answer":{"status":"drafts","project":"p","instance":"i","next":6,"offset":0,
            "current":{"draft_id":"d","revision":7},"items":[
            {"draft_id":"a","revision":9,"original":"x"},
            {"draft_id":"b","revision":2,"original":"x"}
        ]}}),
        ..Default::default()
    };
    app.room.status = json!({"capabilities":["secretary.drafts.multiple.v1"]});
    let picks = |app: &App| {
        app.draft_choices()
            .into_iter()
            .filter_map(|(_, choice)| match choice {
                composer::Choice::Related(Op::Proposal, r) if r["step"] == "select" => Some(r),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let choices = picks(&app);
    assert_eq!(choices.len(), 2);
    assert_eq!(
        choices[1],
        json!({"project":"p","expected_instance":"i","step":"select","selected_id":"b","selected_revision":2,"draft_id":"d","revision":7})
    );
    app.data["proposal"]["revision"] = json!(8);
    assert!(picks(&app).is_empty());
    app.data["proposal"]["status"] = json!("done");
    app.data["local_answer"]["current"] = Value::Null;
    assert_eq!(picks(&app).len(), 2);
    app.data["board"]["instance"] = json!("new");
    assert!(picks(&app).is_empty());
}
