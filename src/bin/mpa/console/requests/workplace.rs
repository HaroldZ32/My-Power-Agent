//! Attach the existing question picker to a project decision. The route
//! comes only from the local action, never from a model or meeting message.
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(in crate::console) enum Subject {
    Resident,
    Order,
    ReportedOrder(u64),
}

impl Subject {
    pub(super) fn impact(self) -> &'static str {
        match self {
            Self::Resident=>tr("Reply to this leader only. May wake their client. Grants no Git permissions.",
                "答复当前负责人，可能唤醒其客户端。不授予 Git 权限。"),
            Self::Order|Self::ReportedOrder(_)=>tr("Returns this order to the queue. Existing scheduling can incur charges. Adds no permissions.",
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

fn reported_order_question<'a>(board: &'a Value, receipt: &Value) -> Result<&'a Value> {
    items(&board["orders"])
        .iter()
        .find(|o| {
            board["instance"] == receipt["instance"]
                && o["id"] == receipt["order_id"]
                && o["version"] == receipt["version"]
                && o["parent"].is_null()
                && o["state"] == "WAITING"
                && o["question_id"] == receipt["object"]
        })
        .and_then(|o| items(&o["questions"]).last())
        .filter(|q| {
            q["id"] == receipt["object"]
                && q["version"] == receipt["revision"]
                && q["answer"].is_null()
                && q["internal"] != true
        })
        .ok_or_else(|| "stale_child_question".into())
}

impl App {
    // Keep the report identity and the board version shown to the user.
    // A later question on the same order must never receive this answer.
    async fn reported_question(&self, client: &AdminClient, key: &Value) -> Result<Value> {
        if !self.personal_home()
            || !self
                .personal
                .order_questions()
                .any(|t| t["request_id"] == *key)
        {
            return Err("stale_child_question".into());
        }
        let turn = client
            .secretary(json!({"action":"personal.receipt","request_id":key}))
            .await?;
        let receipt = &turn["order_receipt"];
        if turn["source"] != "order_result"
            || turn["to"]["identity"] != self.personal.peer["address"]["identity"]
            || receipt["status"] != "current"
            || receipt["kind"] != "root_question"
        {
            return Err(tr("Report unavailable", "报告已不可用").into());
        }
        Ok(receipt.clone())
    }

    pub(in crate::console) async fn open_order_answer(
        &mut self,
        client: &AdminClient,
        value: &str,
    ) -> Result<()> {
        let key: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
        let receipt = self.reported_question(client, &key).await?;
        let project = text(&receipt["project"]);
        let board = read_board(client, project).await?;
        let q = reported_order_question(&board, &receipt)?;
        self.personal.panel = Some(Panel::workplace(
            Subject::ReportedOrder(board["version"].as_u64().ok_or("stale_work_version")?),
            json!({"id":key,"revision":q["version"],"question":q["question"]}),
            &format!("{project} · {}", text(&receipt["order_id"])),
            &q["asked_by"],
            &q["options"],
        ));
        Ok(())
    }

    async fn answer_order(&mut self, client: &AdminClient, version: u64, r: &Value) -> Result<()> {
        let receipt = self.reported_question(client, &r["id"]).await?;
        let mut board = json!({"version":version,"instance":receipt["instance"]});
        let mut req = json!({"action":"answer","id":receipt["order_id"],
            "question_id":receipt["object"],"question_revision":r["revision"],"order_report":r["id"]});
        if items(&r["choices"]).is_empty() {
            req["note"] = r["text"].clone();
        } else {
            req["choices"] = r["choices"].clone();
            if let Some(t) = r.get("text") {
                req["text"] = t.clone();
            }
        }
        self.pointer.check_interrupt()?;
        edit(client, text(&receipt["project"]), &mut board, req).await?;
        Ok(())
    }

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
            Subject::ReportedOrder(version) => {
                let result = self.answer_order(client, version, &r).await;
                self.load_personal(client, false).await?;
                result?;
                self.notice = tr("Answer recorded", "答复已登记").into();
                return Ok(());
            }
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

#[test]
fn m76_report_panel_rejects_a_replaced_or_internal_question() {
    let receipt = json!({"instance":"i","order_id":"o","version":4,"object":"q","revision":3});
    let board = json!({"instance":"i","orders":[{"id":"o","version":4,"state":"WAITING","question_id":"q",
       "questions":[{"id":"q","version":3,"asked_by":"8191","internal":false}]}]});
    assert_eq!(
        reported_order_question(&board, &receipt).unwrap()["id"],
        "q"
    );
    for path in [
        "/instance",
        "/orders/0/id",
        "/orders/0/version",
        "/orders/0/question_id",
        "/orders/0/questions/0/version",
        "/orders/0/questions/0/internal",
    ] {
        let mut replaced = board.clone();
        *replaced.pointer_mut(path).unwrap() = json!(true);
        assert!(
            reported_order_question(&replaced, &receipt).is_err(),
            "{path}"
        );
    }
}
