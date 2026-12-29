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
            if page["current"]["draft_id"] == current["draft_id"]
                && page["current"]["revision"] == current["revision"]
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
