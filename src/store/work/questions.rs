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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    internal: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    options: Value,
    answer: Option<String>,
    answered_by: Option<String>,
    answered_ms: Option<i64>,
}

impl Question {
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
                q.internal = internal;
            }
        }
        Ok(())
    }
}

impl Order {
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
            .filter(|q| !q.internal && q.asked_ms.is_some())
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
            internal: false,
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
