use super::*;

fn stale() -> String {
    tr(
        "This item changed. Refresh the original project.",
        "对象已变化，请返回原工程刷新。",
    )
    .into()
}

impl App {
    pub(in crate::console) async fn open_activity(
        &mut self,
        client: &AdminClient,
        link: &Value,
    ) -> Result<()> {
        let name = link["project"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(stale)?;
        let uid = link["instance"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(stale)?;
        let mut ancestor = self.nav.origin.as_deref();
        for _ in 0..7 {
            ancestor = ancestor.and_then(|a| a.nav.origin.as_deref());
        }
        if ancestor.is_some() {
            return Err(tr(
                "Esc to close an earlier review",
                "请先按 Esc 退出先前的核对",
            )
            .into());
        }
        let mut next = App {
            tab: Tab::Conversation,
            ..App::default()
        };
        next.appearance.saved = self.appearance.saved;
        next.load_room(client, name.to_owned(), false).await?;
        if next.project != name
            || next.data["board"]["instance"] != uid
            || !next
                .projects
                .iter()
                .any(|p| p.name == name && matches!(p.status.as_str(), "active" | "paused"))
        {
            return Err(stale());
        }
        match text(&link["view"]) {
            "meeting" => {
                let index = link["id"]
                    .as_str()
                    .map(|id| next.current_meeting(id))
                    .transpose()?
                    .unwrap_or_default();
                next.set_conference(self, index);
                *self = next;
                return Ok(());
            }
            "staff" => {
                let (_, query) = next.start_staffing(Value::Null).ok_or_else(stale)?;
                next.staffing_action(client, &query).await?;
            }
            "arrange" => next
                .composer
                .draft
                .editor
                .insert(tr("Add a project member", "给这个工程加一名成员")),
            "activity" => {
                let id = link["id"].as_str().ok_or_else(stale)?;
                let row_id = match text(&link["kind"]) {
                    "delivery" => {
                        let m = next
                            .room
                            .messages
                            .iter()
                            .rev()
                            .find(|m| m["kind"] == "delivery" && m["body"]["id"] == id)
                            .ok_or_else(stale)?;
                        format!("delivery:{}", text(&m["operation_id"]))
                    }
                    "staffing" => {
                        let m = next
                            .room
                            .messages
                            .iter()
                            .rev()
                            .find(|m| m["kind"] == "staffing" && m["body"]["need"]["id"] == id)
                            .ok_or_else(stale)?;
                        format!("message:{}", m["message_id"])
                    }
                    "question" | "proposal" | "order" => id.into(),
                    _ => return Err(stale()),
                };
                next.selected = next
                    .rows
                    .iter()
                    .enumerate()
                    .position(|(i, r)| {
                        r.id == row_id
                            && match text(&link["kind"]) {
                                "proposal" => r.ops.contains(&Op::Approve),
                                "question" => r.ops.contains(&Op::Reply),
                                "order" => {
                                    next.room
                                        .sections
                                        .iter()
                                        .rev()
                                        .find(|(_, start)| *start <= i)
                                        .is_some_and(|(group, _)| *group == Section::Orders)
                                        && items(&next.data["board"]["orders"])
                                            .iter()
                                            .any(|o| o["id"] == id)
                                }
                                _ => true,
                            }
                    })
                    .ok_or_else(stale)?;
                next.composer.browsing = true;
            }
            _ => return Err(stale()),
        }
        // A linked project gets its own editor. Esc restores the original
        // scope and input even when the two projects have the same name.
        next.nav.origin = Some(Box::new(std::mem::take(self)));
        *self = next;
        Ok(())
    }
}
