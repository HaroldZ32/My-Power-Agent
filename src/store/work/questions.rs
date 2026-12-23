use super::*;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Question {
    id: String,
    version: u64,
    asked_by: String,
    asked_ms: Option<i64>,
    question: String,
    answer: Option<String>,
    answered_by: Option<String>,
    answered_ms: Option<i64>,
}

impl Order {
    // The order and version make this reference stable even when upgrading
    // an older WAITING order that has only a note. The caller's board or
    // run version is checked independently of the reference.
    pub(super) fn reconcile_question(&mut self, legacy: bool) {
        if self.state != "WAITING" {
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
        self.note = field(r, "note")?.into();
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
