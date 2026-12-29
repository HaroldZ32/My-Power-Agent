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
        if current["status"] == "choose"
            && current["instance"] == self.data["board"]["instance"]
            && current["project"] == self.project
            && current["draft_id"].is_string()
            && current["revision"].is_u64()
            && page["status"] != "drafts"
        {
            for (index, choice) in items(&current["choices"]).iter().enumerate() {
                if let Some(reference) = choice["candidate_ref"].as_str().filter(|v| !v.is_empty())
                {
                    add(
                        format!(
                            "{} {} · {}",
                            tr("Choose", "选择"),
                            index + 1,
                            view::visible(&choice_label(choice)).replace(['\n', '\r'], " ")
                        ),
                        json!({"step":"pick","candidate_ref":reference}),
                    );
                }
            }
        }
        if self.proposal_active() && current["can_undo"] == true {
            add(
                tr("Undo last change", "撤回上一步").into(),
                json!({"step":"undo"}),
            );
        }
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

#[test]
fn draft_choices_use_scoped_candidate_references_and_keep_labels_for_display_only() {
    let mut app = App {
        project: "p".into(),
        data: json!({"board":{"instance":"i"},"proposal":{"status":"choose","project":"p","instance":"i",
        "draft_id":"d","revision":9,"choices":[
        {"name":"same","id":"1","identity":"i1","candidate_ref":"person-a"},
        {"name":"same","id":"2","identity":"i2","candidate_ref":"person-b"},
        {"name":"alias","runtime":{"harness":"pi","source_ref":{"source_id":"s","revision":9}},"candidate_ref":"login"},
        {"runtime":{"harness":"pi","model":"a/b"},"candidate_ref":"model"},
        {"name":"stale"}]}}),
        ..Default::default()
    };
    app.room.status = json!({"capabilities":["secretary.drafts.multiple.v1"]});
    let picks = |app: &App| {
        app.draft_choices()
            .into_iter()
            .filter_map(|(label, choice)| match choice {
                composer::Choice::Related(Op::Proposal, req) if req["step"] == "pick" => {
                    Some((label, req))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let menu = picks(&app);
    assert_eq!(menu.len(), 4);
    assert!(menu[0].0.contains("same #1") && menu[1].0.contains("same #2"));
    assert!(menu[2].0.contains("s r9") && menu[3].0.contains("a/b"));
    for ((_, request), reference) in menu.iter().zip(["person-a", "person-b", "login", "model"]) {
        assert_eq!(
            *request,
            json!({"step":"pick","candidate_ref":reference,"project":"p","expected_instance":"i","draft_id":"d","revision":9})
        );
    }
    app.data["board"]["instance"] = json!("new");
    assert!(picks(&app).is_empty());
}
