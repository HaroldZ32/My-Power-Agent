//! Only references enter the local menu. No project data is submitted to
//! a private chat or its model when the operator opens a work decision.
use super::*;

impl App {
    pub(super) async fn project_decisions(
        &mut self,
        client: &AdminClient,
        value: &str,
    ) -> Result<()> {
        let mut req: Value = if value.is_empty() {
            json!({"view":"projects","filter":"decisions"})
        } else {
            serde_json::from_str(value).map_err(|e| e.to_string())?
        };
        if matches!(text(&req["view"]), "meeting" | "activity") {
            self.open_activity(client, &req).await?;
            let row = self.rows.get(self.selected).ok_or("decision_changed")?;
            let id = &req["id"];
            match text(&req["kind"]) {
                "order" => {
                    let Some((i, o)) = items(&self.data["board"]["orders"])
                        .iter()
                        .enumerate()
                        .find(|(_, o)| o["id"] == *id)
                    else {
                        return Err("decision_changed".into());
                    };
                    if o["scope_request"]["status"] == "pending"
                        && o["scope_request"]["requires_user"] == true
                    {
                        self.dialog = Some(Dialog::Pick(
                            vec![Op::Scope(i, true), Op::Scope(i, false)],
                            0,
                        ));
                    } else if row.ops.contains(&Op::Answer) {
                        self.begin(Op::Answer);
                    } else if !row.ops.is_empty() {
                        self.dialog = Some(Dialog::Pick(row.ops.clone(), 0))
                    }
                }
                "question" if row.ops.contains(&Op::Reply) => {
                    self.begin(Op::Reply);
                }
                _ if !row.ops.is_empty() => self.dialog = Some(Dialog::Pick(row.ops.clone(), 0)),
                _ => {}
            }
            return Ok(());
        }
        req["action"] = json!("work.overview");
        let page = client.secretary(req.clone()).await?;
        let mut options = Vec::new();
        for item in items(&page["items"]) {
            let (label, next) = if req["view"] == "projects" {
                (
                    format!(
                        "{} · {} {}",
                        view::visible(text(&item["project"])),
                        item["decisions"],
                        tr("pending", "项待办")
                    ),
                    json!({"view":"decisions","project":item["project"],"instance":item["instance"]}),
                )
            } else {
                let kind = text(&item["kind"]);
                let title = if kind == "order" {
                    text(&item["outcome"])
                } else {
                    text(&item["title"])
                };
                (
                    format!(
                        "{} · {}",
                        work::label(if item["next"] == "scope_review" {
                            "scope_review"
                        } else {
                            kind
                        }),
                        view::visible(title).replace('\n', " ")
                    ),
                    json!({"view":if kind=="meeting"{"meeting"}else{"activity"},"kind":kind,"id":item["id"],
                        "project":req["project"],"instance":req["instance"]}),
                )
            };
            options.push((label, Choice::Personal(Operation::Decisions, next)));
        }
        if page["cursor"].is_object() {
            req["cursor"] = page["cursor"].clone();
            options.push((
                tr("Next page", "下一页").into(),
                Choice::Personal(Operation::Decisions, req),
            ));
        }
        if options.is_empty() {
            self.notice = tr("No pending requests", "暂无待处理请求").into();
        } else {
            self.composer.menu = Some(Search {
                contacts: true,
                mention: false,
                selected: 0,
                query: String::new(),
                options,
            });
        }
        Ok(())
    }
}
