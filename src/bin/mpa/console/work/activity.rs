use super::*;

fn stale() -> String {
    tr(
        "This item changed. Refresh the original project.",
        "对象已变化，请返回原工程刷新。",
    )
    .into()
}

#[cfg(test)]
#[test]
fn tray_order_activity_checks_the_version_on_the_fresh_room_board() {
    let id = mint_random_hex(12).unwrap();
    let board = json!({"orders":[{"id":id,"version":4}]});
    assert!(check_order_link(&board, &json!({"id":id,"order_version":4})).is_ok());
    assert!(check_order_link(&board, &json!({"id":id,"order_version":3})).is_err());
    assert!(check_order_link(&board, &json!({"id":id,"order_version":null})).is_err());
}

fn check_order_link(board: &Value, link: &Value) -> Result<()> {
    if let Some(version) = link.get("order_version") {
        if !version.is_u64()
            || !items(&board["orders"])
                .iter()
                .any(|o| o["id"] == link["id"] && o["version"] == *version)
        {
            return Err(stale());
        }
    }
    Ok(())
}

impl App {
    // An overview decision may be older than the inbox's first page. Resolve
    // its stable ID once, without walking all intervening pages or reusing
    // another project's messages. The caller verifies the actionable row.
    pub(in crate::console) async fn focus_decision(
        client: &AdminClient,
        project: &str,
        data: &mut Value,
        kind: &str,
        id: &str,
    ) -> Result<()> {
        let board = &data["board"];
        let mut request = json!({"action":"inbox","project":project,
            "expected_instance":board["instance"]});
        let key = match kind {
            "question" => {
                if items(&data["questions"]).iter().any(|q| q["id"] == id) {
                    return Ok(());
                }
                request["focus_question"] = json!(id);
                "questions"
            }
            "proposal" => {
                let seq = id
                    .parse::<i64>()
                    .ok()
                    .filter(|v| *v > 0)
                    .ok_or_else(stale)?;
                if items(&data["entries"]).iter().any(|v| v["seq"] == seq) {
                    return Ok(());
                }
                request["after_entry"] = json!(seq - 1);
                "entries"
            }
            _ => return Ok(()),
        };
        let response = client.director(request).await?;
        if response["board"]["instance"] != board["instance"]
            || response["board"]["version"] != board["version"]
        {
            return Err(stale());
        }
        data[key] = response[key].clone();
        if key == "entries" {
            data["has_more"] =
                json!(items(&data["entries"]).len() == 50 || items(&data["reports"]).len() == 50);
        }
        Ok(())
    }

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
        let mut ancestor = self.earlier();
        for _ in 0..7 {
            ancestor = ancestor.and_then(App::earlier);
        }
        if ancestor.is_some() {
            return Err(tr(
                "Esc to close an earlier review",
                "请先按 Esc 退出先前的核对",
            )
            .into());
        }
        if link["view"] == "ask" {
            return self.ask_about(client, link).await;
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
                if link["kind"] == "order" {
                    check_order_link(&next.data["board"], link)?;
                }
                Self::focus_decision(client, name, &mut next.data, text(&link["kind"]), id).await?;
                if link["kind"] == "matter"
                    && !next.room.matters.iter().any(|m| m["matter_id"] == id)
                {
                    let page=client.conversation(json!({"action":"matters","project":name,"expected_instance":uid,"matter_id":id})).await?;
                    let matter = items(&page["matters"])
                        .iter()
                        .find(|m| {
                            m["instance"] == uid
                                && m["matter_id"] == id
                                && !matches!(m["state"].as_str(), Some("cancelled" | "done"))
                        })
                        .ok_or_else(stale)?;
                    next.room.matters.push(matter.clone());
                }
                next.reset();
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
                    "matter" => format!("matter:{id}"),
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
