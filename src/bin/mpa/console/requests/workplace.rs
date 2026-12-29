//! Attach the existing question picker to a project decision. The route
//! comes only from the local action, never from a model or meeting message.
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(in crate::console) enum Subject {
    Resident,
    Order,
}

impl Subject {
    pub(super) fn impact(self) -> &'static str {
        match self {
            Self::Resident=>tr("Reply to this leader only. May wake their client. Grants no Git permissions.",
                "答复当前负责人，可能唤醒其客户端。不授予 Git 权限。"),
            Self::Order=>tr("Returns this order to the queue. Existing scheduling can incur charges. Adds no permissions.",
                "原工单恢复排队。已有调度可能计费。不会增加授权。"),
        }
    }
}

impl Panel {
    fn workplace(
        subject: Subject,
        mut q: Value,
        name: &str,
        agent: &Value,
        options: &Value,
    ) -> Self {
        q["name"] = json!(name);
        q["requester"] = json!({"id":agent});
        for key in ["choices", "multiple", "recommended"] {
            q[key] = options[key].clone();
        }
        let mut panel = Self::new(q);
        panel.subject = Some(subject);
        panel
    }
}

impl App {
    pub(in crate::console) fn open_question(&mut self, op: Op) -> bool {
        let Some(row) = self.rows.get(self.selected) else {
            return false;
        };
        let id = &row.id;
        let (subject, q) = if op == Op::Reply {
            (
                Subject::Resident,
                items(&self.data["questions"])
                    .iter()
                    .find(|q| q["id"] == *id),
            )
        } else {
            let order = items(&self.data["board"]["orders"])
                .iter()
                .find(|o| o["id"] == *id);
            (
                Subject::Order,
                order.and_then(|o| {
                    items(&o["questions"])
                        .last()
                        .filter(|q| q["id"] == o["question_id"])
                }),
            )
        };
        let Some(q) = q.filter(|v| v["options"]["choices"].is_array()) else {
            return false;
        };
        let (title, author, version) = if op == Op::Reply {
            ("prompt", "agent", "revision")
        } else {
            ("question", "asked_by", "version")
        };
        self.personal.panel = Some(Panel::workplace(
            subject,
            json!({"id":q["id"],"revision":q[version],"question":q[title]}),
            &self.project,
            &q[author],
            &q["options"],
        ));
        true
    }

    pub(in crate::console) async fn respond(
        &mut self,
        client: &AdminClient,
        subject: Subject,
        value: &str,
    ) -> Result<()> {
        let r: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
        if r["decision"] != "answer" {
            self.notice = tr("No answer sent", "暂不答复").into();
            return Ok(());
        }
        let mut answer = json!({"question_id":r["id"],"choices":r["choices"]});
        if let Some(s) = r.get("text") {
            answer["text"] = s.clone()
        }
        let mut board = self.data["board"].clone();
        match subject {
            Subject::Resident => {
                answer["action"] = json!("question.respond");
                answer["project"] = json!(self.project);
                answer["revision"] = r["revision"].clone();
                answer["expected_instance"] = board["instance"].clone();
                client.director(answer).await?;
            }
            Subject::Order => {
                let o = items(&board["orders"])
                    .iter()
                    .find(|o| {
                        o["question_id"] == r["id"]
                            && items(&o["questions"])
                                .last()
                                .is_some_and(|q| q["version"] == r["revision"])
                    })
                    .ok_or("stale_child_question")?;
                answer["action"] = json!("answer");
                answer["id"] = o["id"].clone();
                edit(client, &self.project, &mut board, answer).await?;
            }
        }
        self.load_project(client, self.project.clone(), false)
            .await?;
        self.notice = tr("Answer recorded", "答复已登记").into();
        Ok(())
    }
}
