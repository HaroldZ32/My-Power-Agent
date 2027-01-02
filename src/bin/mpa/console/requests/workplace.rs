//! Attach the existing question picker to a project decision. The route
//! comes only from the local action, never from a model or meeting message.
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(in crate::console) enum Subject {
    Resident,
    Order,
    ReportedOrder(u64),
    ReviewedOrder,
}

impl Subject {
    pub(super) fn impact(self) -> &'static str {
        match self {
            Self::Resident=>tr("Reply to this leader only. May wake their client. Grants no Git permissions.",
                "答复当前负责人，可能唤醒其客户端。不授予 Git 权限。"),
            Self::Order|Self::ReportedOrder(_)|Self::ReviewedOrder=>tr("Returns this order to the queue. Existing scheduling can incur charges. Adds no permissions.",
                "原工单恢复排队。已有调度可能计费。不会增加授权。"),
        }
    }
}

// The home epoch rotates for unrelated board writes too. Carry only the
// user's draft and an opaque binding through a reset. Rebuild the whole
// panel from an authorized page, never from yesterday's question.
pub(in crate::console) struct QuestionDraft {
    fingerprint: String,
    selection: Option<usize>,
    picked: BTreeSet<usize>,
    custom: Option<Editor>,
    scroll: u16,
}

impl QuestionDraft {
    fn fingerprint(panel: &Panel, session: &Value) -> String {
        sha256_hex(&json!([session, panel.request]).to_string())
    }

    pub(in crate::console) fn capture(panel: Panel, session: &Value) -> Option<Self> {
        if panel.subject != Some(Subject::ReviewedOrder) {
            return None;
        }
        Some(Self {
            fingerprint: Self::fingerprint(&panel, session),
            selection: panel.selection,
            picked: panel.picked,
            custom: panel.custom,
            scroll: panel.scroll,
        })
    }

    pub(in crate::console) fn restore(
        self,
        thread: &personal::Thread,
        session: &Value,
    ) -> Option<Panel> {
        let mut panel = Panel::reviewed_questions(thread)
            .find(|p| Self::fingerprint(p, session) == self.fingerprint)?;
        panel.selection = self.selection;
        panel.picked = self.picked;
        panel.custom = self.custom;
        panel.scroll = self.scroll;
        Some(panel)
    }
}

impl Panel {
    fn reviewed_questions(thread: &personal::Thread) -> impl Iterator<Item = Panel> + '_ {
        let recipient = &thread.peer["address"]["identity"];
        thread.order_questions().filter_map(move |turn| {
            if turn["to"]["identity"] != *recipient {
                return None;
            }
            Self::reviewed_order(&turn["request_id"], &turn["order_receipt"], recipient).ok()
        })
    }

    pub(in crate::console) fn reviewed_current(&self, thread: &personal::Thread) -> Option<bool> {
        (self.subject == Some(Subject::ReviewedOrder))
            .then(|| Self::reviewed_questions(thread).any(|p| p.request == self.request))
    }

    pub(in crate::console) fn reviewed_order(
        key: &Value,
        receipt: &Value,
        recipient: &Value,
    ) -> Result<Self> {
        let review = &receipt["answer_review"];
        if text(recipient).is_empty()
            || text(key).is_empty()
            || receipt["status"] != "current"
            || !matches!(text(&receipt["kind"]), "root_question" | "member_question")
            || (receipt["kind"] == "member_question"
                && (text(&receipt["root_order_id"]).is_empty()
                    || text(&receipt["forwarded_by"]).is_empty()
                    || receipt["target"] != receipt["order_id"]
                    || receipt["owner"] == receipt["forwarded_by"]))
            || text(&review["review_id"]).is_empty()
            || text(&review["asked_by"]).is_empty()
            || text(&review["instance"]).is_empty()
            || text(&review["order_id"]).is_empty()
            || text(&review["question_id"]).is_empty()
            || !review["order_version"].is_u64()
            || !review["revision"].is_u64()
            || review["instance"] != receipt["instance"]
            || review["order_id"] != receipt["order_id"]
            || review["order_version"] != receipt["version"]
            || review["question_id"] != receipt["object"]
            || review["revision"] != receipt["revision"]
            || review["asked_by"] != receipt["owner"]
        {
            return Err("stale_child_question".into());
        }
        Ok(Self::workplace(
            Subject::ReviewedOrder,
            json!({"id":key,"revision":review["revision"],"question":receipt["question"],
                "review":review,"recipient":recipient}),
            &format!(
                "{} · {}",
                text(&receipt["project"]),
                text(&receipt["order_id"])
            ),
            &review["asked_by"],
            &receipt["options"],
        ))
    }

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
        let Some(shown) = self
            .personal
            .order_questions()
            .find(|t| t["request_id"] == *key)
        else {
            return Err("stale_child_question".into());
        };
        if !self.personal_home() {
            return Err("stale_child_question".into());
        }
        let turn = client
            .secretary(json!({"action":"personal.receipt","request_id":key}))
            .await?;
        let receipt = &turn["order_receipt"];
        if turn["request_id"] != *key
            || turn["source"] != "order_result"
            || turn["to"]["identity"] != self.personal.peer["address"]["identity"]
            || receipt["status"] != "current"
            || (receipt["kind"] != "root_question"
                && !(receipt["kind"] == "member_question" && receipt["answer_review"].is_object()))
            || shown["order_receipt"]["kind"] != receipt["kind"]
            || shown["order_receipt"]["answer_review"] != receipt["answer_review"]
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
        if receipt.get("answer_review").is_some() {
            // Show the same projection as the review, including the original
            // option positions. Do not mix a fresh board into this dialog.
            self.personal.panel = Some(Panel::reviewed_order(
                &key,
                &receipt,
                &self.personal.peer["address"]["identity"],
            )?);
            return Ok(());
        }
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
            Subject::ReviewedOrder => {
                if !self.personal_home()
                    || self.personal.peer["address"]["identity"] != r["recipient"]
                {
                    return Err("stale_child_question".into());
                }
                let mut req = json!({"action":"personal.answer_order","order_report":r["id"],
                    "review":r["review"],"choices":r["choices"]});
                if let Some(text) = r.get("text") {
                    req["text"] = text.clone();
                }
                self.pointer.check_interrupt()?;
                let result = client.secretary(req).await;
                self.load_personal(client, false).await?;
                let receipt = result?;
                if receipt["status"] != "answered"
                    || receipt["id"] != r["review"]["order_id"]
                    || !receipt["version"].is_u64()
                    || receipt["question"] != r["review"]
                    || receipt["choices"] != r["choices"]
                {
                    return Err("stale_child_question".into());
                }
                self.notice = tr("Answer recorded", "答复已登记").into();
                return Ok(());
            }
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
fn order_answer_uses_the_reviewed_report_and_original_option_positions() {
    let review = json!({"instance":"i","order_id":"o","order_version":4,"question_id":"q",
        "revision":3,"asked_by":"8381","review_id":mint_random_hex(8).unwrap()});
    let mut receipt = json!({"instance":"i","order_id":"o","version":4,"object":"q","revision":3,
        "kind":"root_question","status":"current","owner":"8381","answer_review":review,
        "question":mint_random_hex(8).unwrap(),"options":{"multiple":true,"recommended":1,
            "choices":[mint_random_hex(8).unwrap(),mint_random_hex(8).unwrap()]}});
    let mut panel = Panel::reviewed_order(&json!("event"), &receipt, &json!("p")).unwrap();
    panel.picked.insert(1);
    let (op, raw) = panel.send("answer");
    assert!(matches!(op, Op::Respond(Subject::ReviewedOrder)));
    let decision: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(decision["id"], "event");
    assert_eq!(decision["review"], review);
    assert_eq!(decision["recipient"], "p");
    assert_eq!(decision["choices"], json!([2]));
    receipt["owner"] = json!("8382");
    assert!(Panel::reviewed_order(&json!("event"), &receipt, &json!("p")).is_err());
}

#[test]
fn member_question_panel_keeps_the_original_child_author_and_checks_the_referral() {
    let review = json!({"instance":"i","order_id":"child","order_version":5,"question_id":"q",
        "revision":2,"asked_by":"8382","review_id":mint_random_hex(8).unwrap()});
    let receipt = json!({"instance":"i","order_id":"child","version":5,"object":"q","revision":2,
        "kind":"member_question","status":"current","owner":"8382","answer_review":review,
        "question":mint_random_hex(8).unwrap(),"options":{"choices":[]},"target":"child",
        "forwarded_by":"8381","root_order_id":"root"});
    let panel = Panel::reviewed_order(&json!("event"), &receipt, &json!("p")).unwrap();
    assert_eq!(panel.request["requester"]["id"], "8382");
    assert_eq!(panel.request["review"], review);
    for key in ["target", "forwarded_by", "root_order_id", "answer_review"] {
        let mut invalid = receipt.clone();
        invalid[key] = Value::Null;
        assert!(Panel::reviewed_order(&json!("event"), &invalid, &json!("p")).is_err());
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
