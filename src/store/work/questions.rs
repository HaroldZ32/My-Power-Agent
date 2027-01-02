use super::*;
use std::collections::BTreeSet;

/// Only present choices validated by the server. Older human questions may
/// contain arbitrary JSON as options. Leave those on the text-only route.
pub(in crate::store::work) fn options(raw: &Value, meta: &Value) -> Result<Value> {
    let Some(items) = raw.as_array() else {
        return invalid("invalid_question_choices");
    };
    let mut seen = BTreeSet::new();
    if items.len() > 32
        || items.iter().any(|v| {
            v.as_str().is_none_or(|s| {
                s.trim().is_empty()
                    || s.chars().count() > 160
                    || s.chars().any(people::unsafe_char)
                    || !seen.insert(people::fold(s))
            })
        })
    {
        return invalid("invalid_question_choices");
    }
    if let Some(index) = meta.get("recommended").filter(|i| !i.is_null()) {
        integer(Some(index), 1, items.len() as i64, "invalid_recommendation")?;
    }
    if meta.get("multiple").is_some_and(|v| !v.is_boolean()) {
        return invalid("invalid_question_choices");
    }
    Ok(json!({"choices":items,"recommended":meta["recommended"],"multiple":meta["multiple"]==true}))
}

fn response(options: &Value, req: &Value) -> Result<String> {
    let mut selected = Vec::new();
    let indices = req["choices"]
        .as_array()
        .ok_or_else(|| Error::Request("invalid_choice".into()))?;
    let choices = options["choices"]
        .as_array()
        .ok_or_else(|| Error::Request("invalid_question_choices".into()))?;
    for index in indices {
        let n = integer(Some(index), 1, choices.len() as i64, "invalid_choice")? as usize;
        let s = choices[n - 1]
            .as_str()
            .ok_or_else(|| Error::Request("invalid_choice".into()))?;
        if selected.contains(&s) {
            return invalid("duplicate_choice");
        }
        selected.push(s);
    }
    if req.get("text").is_some() {
        selected.push(field(req, "text")?);
    }
    if selected.is_empty() || selected.len() > 1 && options["multiple"] != true {
        return invalid("invalid_number_of_choices");
    }
    let answer = selected.join("\n");
    if answer.len() > 16384 {
        return invalid("invalid_answer");
    }
    Ok(answer)
}

pub(super) fn respond(db: &Connection, p: &ProjectRecord, req: &Value) -> Result<ControlOutcome> {
    models::check_fields(
        req,
        &[
            "action",
            "project",
            "expected_instance",
            "question_id",
            "revision",
            "choices",
            "text",
        ],
    )?;
    let id = field(req, "question_id")?;
    let uid = field(req, "expected_instance")?;
    let q = Store::query_question(db, &p.name, id)?
        .ok_or_else(|| Error::NotFound("question_not_found".into()))?;
    let serial = q
        .submission_id
        .ok_or_else(|| Error::Conflict("stale_question".into()))?;
    if req["revision"]!=serial || p.leader_id.as_ref()!=Some(&q.asked_by) ||
        !db.query_row("SELECT EXISTS(SELECT 1 FROM person_signatures s JOIN person_profiles n ON n.agent=s.agent
            WHERE s.kind='work-report:' || n.identity || ':' || ?1 AND s.seq=?2 AND s.agent=?3)",
            params![uid,serial,q.asked_by],|r|r.get::<_,bool>(0))? {
        return conflict("stale_question");
    }
    let opts = options(
        &q.options.unwrap_or_else(|| json!([])),
        &q.metadata.unwrap_or_default(),
    )?;
    let text = response(&opts, req)?;
    // Preserve the original decision with the project log, within the same
    // transaction as the answer and its single recipient notification.
    let key = format!("internal:question-{serial}");
    let decision = json!({"action":"question.respond","digest":sha256_hex(&req.to_string())});
    if let Some(prior) = replay(db, &p.name, "0", &key, &decision)? {
        return Ok(ControlOutcome::plain(prior));
    }
    let mut result = Store::answer_question_tx(db, p.name.clone(), id.into(), text, None, None)?;
    result.value = json!({"question_id":id,"revision":serial,"status":"answered",
        "delivered_to":q.asked_by,"submission_id":result.value["submission_id"]});
    log(db, &p.name, "0", &key, &decision, &result.value)?;
    Ok(result)
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Question {
    id: String,
    version: u64,
    asked_by: String,
    asked_ms: Option<i64>,
    question: String,
    // M71 and early upgrades left this absent for plain wait notes.
    // Persist false too, so later changes cannot reclassify a decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internal: Option<bool>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    options: Value,
    answer: Option<String>,
    answered_by: Option<String>,
    answered_ms: Option<i64>,
}

impl Question {
    fn waited_on_children(
        &self,
        db: &Connection,
        project: &str,
        root: &str,
        mut children: BTreeSet<&str>,
    ) -> Result<bool> {
        let Ok(version) = i64::try_from(self.version) else {
            return Ok(false);
        };
        // Even a still-pending receipt proves that this was a user question.
        if database::has_table(db, "order_events")?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM order_events e JOIN project_instances i ON i.uid=e.uid
             WHERE i.project=? AND e.order_id=? AND e.kind='root_question'
             AND e.object=? AND e.version=? AND e.audience='human:0')",
                params![project, root, self.id, version],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(false);
        }
        // A user or Leader could create another child after a plain
        // question. The audit sequence disambiguates same-millisecond writes.
        let mut later = db.prepare(
            "SELECT response->>'id' FROM work_log
             WHERE project=?1 AND request->>'action'='create' AND request->>'parent'=?2
             AND created_ms>=?3 AND seq>coalesce((
               SELECT seq FROM work_log WHERE project=?1 AND actor=?4
               AND request->>'action'='wait' AND response->>'id'=?2
               ORDER BY seq DESC LIMIT 1),0)",
        )?;
        for id in later.query_map(params![project, root, self.asked_ms, self.asked_by], |r| {
            r.get::<_, String>(0)
        })? {
            children.remove(id?.as_str());
        }
        Ok(!children.is_empty())
    }

    pub(in crate::store::work) fn summary_value(&self) -> Value {
        json!({
            "question_id": self.id,
            "version": self.version,
            "asked_by": self.asked_by,
            "asked_ms": self.asked_ms,
            "question": self.question,
            "options": self.options,
        })
    }
}

impl Board {
    // M71 assigned an ID and a timestamp even to a Leader yielding to
    // unfinished children. Recover the distinction before applying a child
    // result, without a board write or a new event during upgrade.
    pub(super) fn restore_question_intent(&mut self, db: &Connection, project: &str) -> Result<()> {
        for i in 0..self.orders.len() {
            let o = &self.orders[i];
            if o.parent.is_some() || o.state != "WAITING" {
                continue;
            }
            let Some(q) = o.open_question().filter(|q| q.internal.is_none()) else {
                continue;
            };
            let mut internal = false;
            // Explicit choices, including options=[] for a text answer,
            // always win. Never infer intent from the wording of the note.
            if q.options.is_null()
                && q.asked_ms.is_some()
                && q.version == o.version
                && q.asked_by == o.owner
                && q.question == o.note
            {
                let children = self
                    .orders
                    .iter()
                    .filter(|child| {
                        child.parent.as_ref() == Some(&o.id)
                            && !matches!(child.state.as_str(), "ACCEPTED" | "CANCELLED")
                    })
                    .map(|child| child.id.as_str())
                    .collect::<BTreeSet<_>>();
                if !children.is_empty() {
                    internal = q.waited_on_children(db, project, &o.id, children)?;
                }
            }
            let id = q.id.clone();
            if let Some(q) = self.orders[i]
                .questions
                .iter_mut()
                .rev()
                .find(|q| q.id == id)
            {
                q.internal = Some(internal);
            }
        }
        Ok(())
    }

    // A Leader can use a plain wait note both for a user decision and
    // to yield to a child, meeting, or resource dependency. Capture the
    // distinction in the same write. Removing a blocker must never turn
    // yesterday's internal note into a new question for the user.
    pub(super) fn reconcile_questions(&mut self, db: &Connection, project: &str) -> Result<()> {
        let mut inferred = Vec::new();
        for (i, o) in self.orders.iter_mut().enumerate() {
            // Explicit questions, even free text with options=[], already
            // have an ID from attach_options and remain user decisions.
            let new = o.question_id.is_none();
            o.reconcile_question(false);
            if new && o.parent.is_none() && o.question_id.is_some() {
                inferred.push(i);
            }
        }
        if inferred.is_empty() {
            return Ok(());
        }
        let p = Store::query_project(db, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let parents = self
            .orders
            .iter()
            .filter(|o| !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED"))
            .filter_map(|o| o.parent.clone())
            .collect::<BTreeSet<_>>();
        for i in inferred {
            let o = &self.orders[i];
            let internal = parents.contains(&o.id)
                || self.dispatch.paused()
                || !self.dispatch.permits(o)
                || o.issue_wait
                || !self.blockers(o, &p).is_empty()
                || o.integration.as_ref().is_some_and(|g| {
                    matches!(
                        g["state"].as_str(),
                        Some("queued" | "building" | "conflict")
                    )
                });
            if let Some(q) = self.orders[i].questions.last_mut() {
                q.internal = Some(internal);
            }
        }
        Ok(())
    }
}

impl Order {
    // Saving the first delegation can create a private wait record.
    // It must never make a real user decision eligible for batching.
    pub(super) fn only_internal_wait(&self) -> bool {
        matches!(self.questions.as_slice(), [q] if self.parent.is_none() && q.internal==Some(true)
            && q.asked_by==self.owner && q.answer.is_none() && q.options.is_null())
    }

    fn open_question(&self) -> Option<&Question> {
        let qid = self.question_id.as_deref()?;
        self.questions
            .iter()
            .rev()
            .find(|q| q.id == qid && q.answer.is_none())
    }

    pub(in crate::store::work) fn open_question_summary(&self) -> Option<Value> {
        self.open_question().map(Question::summary_value)
    }

    pub(in crate::store::work) fn reportable_question(&self) -> Option<Value> {
        self.open_question()
            .filter(|q| q.internal != Some(true) && q.asked_ms.is_some())
            .map(Question::summary_value)
    }

    // The order and version make this reference stable even when upgrading
    // an older WAITING order that has only a note. The caller's board or
    // run version is checked independently of the reference.
    pub(super) fn reconcile_question(&mut self, legacy: bool) {
        if self.state != "WAITING" {
            self.meeting_review = None;
            self.meeting_proposal = None;
        }
        if self.state != "WAITING" || self.meeting_review.is_some() || self.reconciliation.is_some()
        {
            self.question_id = None;
            return;
        }
        if self.question_id.is_some() || self.note.is_empty() {
            return;
        }
        let id = format!(
            "Q-{}",
            sha256_hex(&json!([self.id, self.version, self.owner, self.note]).to_string())
        );
        self.questions.push(Question {
            id: id.clone(),
            version: self.version,
            asked_by: self.owner.clone(),
            asked_ms: (!legacy).then(now_ms),
            question: self.note.clone(),
            internal: Some(false),
            options: Value::Null,
            answer: None,
            answered_by: None,
            answered_ms: None,
        });
        self.question_id = Some(id);
        // Keep a bounded working context. Earlier successful actions remain
        // in the durable work log independently of memory summarization.
        if self.questions.len() > 16 {
            self.questions.remove(0);
        }
    }

    pub(super) fn attach_options(&mut self, req: &Value) -> Result<()> {
        if let Some(raw) = req.get("options") {
            let choices = options(raw, req)?;
            if self.state == "WAITING" {
                self.reconcile_question(false);
                let q = self
                    .questions
                    .last_mut()
                    .filter(|q| {
                        self.question_id.as_ref() == Some(&q.id) && q.version == self.version
                    })
                    .ok_or_else(|| Error::Conflict("stale_child_question".into()))?;
                q.options = choices;
            }
        }
        Ok(())
    }

    pub(super) fn answer_question(&mut self, actor: &str, r: &Value) -> Result<()> {
        self.reconcile_question(true);
        let Some(q) = self.questions.last_mut() else {
            return conflict("stale_child_question");
        };
        if self.question_id.as_ref() != Some(&q.id)
            || q.answer.is_some()
            || r.get("question_id").is_some_and(|id| id != &q.id)
        {
            return conflict("stale_child_question");
        }
        self.note = if r.get("choices").is_some() {
            if r["question_id"] != q.id || r.get("note").is_some() {
                return conflict("stale_child_question");
            }
            response(&q.options, r)?
        } else {
            field(r, "note")?.into()
        };
        q.answer = Some(self.note.clone());
        q.answered_by = Some(actor.into());
        q.answered_ms = Some(now_ms());
        self.question_id = None;
        self.state = "READY".into();
        Ok(())
    }
}

fn basis(o: &Order) -> Value {
    json!({"question_id":o.question_id,"owner":o.owner,"version":o.version})
}

pub(super) fn claim(board: &Board, root: &Order) -> Value {
    Value::Object(
        board
            .orders
            .iter()
            .filter(|o| {
                o.parent.as_ref() == Some(&root.id)
                    && o.state == "WAITING"
                    && o.question_id.is_some()
            })
            .map(|o| (o.id.clone(), basis(o)))
            .collect(),
    )
}

pub(super) fn validate(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    root: &str,
    run: &str,
    reply: &Value,
) -> Result<()> {
    let mut answers = reply["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["action"] == "answer")
        .peekable();
    if answers.peek().is_none() {
        return Ok(());
    }
    let seen = db
        .query_row(
            "SELECT coalesce(e.claim->'questions','{}') FROM run_environments e
        JOIN project_instances i ON i.uid=e.claim->>'instance' WHERE e.run=? AND i.project=?",
            params![run, p.name],
            |row| stored_json(row.get(0)?),
        )
        .optional()?
        .unwrap_or_default();
    for answer in answers {
        let o = &b.orders[b.index(field(answer, "id")?)?];
        if o.parent.as_deref() != Some(root) {
            return invalid("wrong_parent");
        }
        if o.state != "WAITING"
            || o.question_id.is_none()
            || seen[&o.id] != basis(o)
            || answer
                .get("question_id")
                .is_some_and(|v| v != &seen[&o.id]["question_id"])
        {
            return conflict("stale_child_question");
        }
    }
    Ok(())
}

#[test]
fn m76_preupgrade_wait_respects_explicit_options_and_earlier_receipts() {
    let mut s = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let mut b = Board {
        leader: Some("8381".into()),
        ..Board::default()
    };
    b.seats.insert("8381".into(), Seat::native("pi", None));
    b.seats.insert("8382".into(), Seat::native("pi", None));
    let id = b
        .create("0", &json!({"outcome":"x","scope":"s","acceptance":"a"}))
        .unwrap();
    b.create(
        "0",
        &json!({"parent":id,"owner":"8382","outcome":"y","scope":"s","acceptance":"a"}),
    )
    .unwrap();
    let o = &mut b.orders[0];
    o.state = "WAITING".into();
    o.note = mint_random_hex(8).unwrap();
    o.reconcile_question(false);
    o.questions[0].internal = None;
    let q = o.questions[0].clone();
    let mut implicit = b.clone();
    implicit.restore_question_intent(&s.db, "delta").unwrap();
    assert!(implicit.orders[0].reportable_question().is_none());
    let mut explicit = b.clone();
    explicit.orders[0]
        .attach_options(&json!({"options":[]}))
        .unwrap();
    explicit.restore_question_intent(&s.db, "delta").unwrap();
    assert!(explicit.orders[0].reportable_question().is_some());
    let tx = s.db.transaction().unwrap();
    crate::store::dispatch::OrderEvent {
        uid: &uid,
        order_id: &id,
        kind: "root_question",
        object: &q.id,
        version: q.version,
        audience: "human:0",
    }
    .enqueue(&tx)
    .unwrap();
    b.restore_question_intent(&tx, "delta").unwrap();
    assert!(b.orders[0].reportable_question().is_some());
}
