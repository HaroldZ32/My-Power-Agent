use super::*;

pub(super) fn options(r: &Value) -> Result<Vec<String>> {
    let Some(list) = r.get("options") else {
        return Ok(vec![]);
    };
    let choices = list
        .as_array()
        .filter(|v| v.len() <= 12)
        .ok_or_else(|| Error::Request("invalid_meeting_options".into()))?;
    let mut out = vec![];
    for choice in choices {
        let s = choice
            .as_str()
            .filter(|v| {
                !v.trim().is_empty() && v.chars().count() <= 768 && !v.chars().any(char::is_control)
            })
            .ok_or_else(|| Error::Request("invalid_meeting_options".into()))?;
        let s = s.trim();
        if out
            .iter()
            .any(|prior: &String| prior.eq_ignore_ascii_case(s))
        {
            return invalid("duplicate_option");
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

impl Meeting {
    pub(super) fn message(&self, db: &Connection, kind: &str, body: Value) -> Result<i64> {
        let scope = json!({"project":self.project,"instance":self.instance,"matter_id":self.id,
            "revision":self.question.revision});
        secretary::meeting_message(
            db,
            &scope,
            "meeting",
            "meeting",
            &json!({"event":kind,
            "meeting_id":self.id,"goal":self.goal,"round":self.round,"data":body}),
            now_ms(),
        )
    }
    pub(super) fn invite(&mut self, db: &Connection) -> Result<()> {
        self.question.required = true;
        if self.question.invitation.is_some() {
            return Ok(());
        }
        let seq = self.message(
            db,
            "invitation",
            json!({"question":self.question,"topic":self.topic,
            "impact":self.question.impact,"previous":self.previous}),
        )?;
        self.question.invitation = Some(seq);
        self.event(
            db,
            "secretary",
            "invitation",
            &json!({"message_id":seq,"question":self.question}),
        )?;
        self.matter(
            db,
            seq,
            "waiting_user",
            Some("0"),
            "review_meeting_question",
        )
    }
    fn matter(
        &self,
        db: &Connection,
        seq: i64,
        state: &str,
        who: Option<&str>,
        next: &str,
    ) -> Result<()> {
        db.execute("INSERT INTO secretary_matters(id,project,uid,revision,goal,state,waiting_for,next_action,
            timezone,source_seq,receipt,updated_ms,since_event) VALUES(?,?,?,?,?,?,?,?,'UTC',?,?,?,0)
            ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,goal=excluded.goal,state=excluded.state,
            waiting_for=excluded.waiting_for,next_action=excluded.next_action,source_seq=excluded.source_seq,
            receipt=excluded.receipt,updated_ms=excluded.updated_ms",
            params![self.id,self.project,self.instance,self.question.revision,self.question.text,state,who,next,seq,
                json!({"meeting_id":self.id,"question":self.question,"goal":self.goal}).to_string(),now_ms()])?;
        Ok(())
    }
    pub(super) fn retire_invitation(&self, db: &Connection, state: &str) -> Result<()> {
        db.execute("UPDATE secretary_matters SET state=?,waiting_for=NULL,next_action=?,updated_ms=? WHERE uid=? AND id=?",
            params![state,state,now_ms(),self.instance,self.id])?;
        Ok(())
    }
    pub(super) fn unresolved(&self, db: &Connection, b: &Board) -> Result<()> {
        let who = b
            .leader
            .as_deref()
            .filter(|leader| b.seats.contains_key(*leader))
            .unwrap_or("0");
        let seq = self.message(
            db,
            "unresolved",
            json!({"topic":self.topic,"reason":self.cancelled_for,"owner":who}),
        )?;
        self.matter(
            db,
            seq,
            if who == "0" { "waiting_user" } else { "review" },
            Some(who),
            "reopen_or_resolve_meeting",
        )
    }

    pub(super) fn refresh_card(&self, db: &Connection, kind: &str) -> Result<()> {
        if let Some(seq) = self.question.invitation {
            self.message(
                db,
                kind,
                json!({"topic":self.topic,"question":self.question,
                "phase":self.phase,"draft":self.draft.as_ref().and_then(|d|d.get("summary")),
                "stopped":self.stopped,"next":self.next_step()}),
            )?;
            if self.question.decision.is_none() {
                self.matter(
                    db,
                    seq,
                    "waiting_user",
                    Some("0"),
                    "review_meeting_question",
                )?;
            } else {
                self.matter(db, seq, "review", Some(self.chair()), self.next_step())?;
            }
        }
        Ok(())
    }

    fn check_question(&self, r: &Value) -> Result<()> {
        if r["revision"] != self.question.revision || r["question_id"] != self.question.question_id
        {
            return conflict("stale_meeting_question");
        }
        Ok(())
    }
    fn changed_material(&mut self) {
        self.material += 1;
        self.review = None;
        if matches!(self.phase, WaitingUser | Finalizing) {
            self.phase = Review;
        }
    }
    pub(super) fn speak(&mut self, db: &Connection, r: &Value, actor: &str) -> Result<Value> {
        self.check_question(r)?;
        if self.terminal() {
            return conflict("meeting_closed");
        }
        let kind = match r.get("kind") {
            None => "comment",
            Some(v) => v
                .as_str()
                .filter(|k| matches!(*k, "comment" | "clarify" | "defer" | "round"))
                .ok_or_else(|| Error::Request("invalid_meeting_message".into()))?,
        };
        let text = label(r, "text", 2048)?;
        if kind == "defer" && (!self.question.required || self.question.decision.is_some()) {
            return conflict("no_open_question");
        }
        if kind == "round" && !matches!(self.phase, Review | WaitingUser) {
            return conflict("round_in_progress");
        }
        if kind == "round" && agenda::revision_rounds() {
            if !self.unconfirmed.is_empty() {
                return conflict("meeting_receipt_check_required");
            }
            if self.expired()
                || self.cells.iter().any(|c| c.failed.is_some())
                || !matches!(
                    self.stopped.as_deref(),
                    None | Some("no_new_material" | "owner_review_needed")
                )
            {
                return conflict("meeting_retry_unavailable");
            }
        }
        let row = json!({"actor":"0","text":text,"kind":kind,"question_id":self.question.question_id,
            "revision":self.question.revision});
        let seq = self.message(db, "user", row.clone())?;
        let source = self.event(db, actor, kind, &json!({"message_id":seq,"message":row}))?;
        self.inputs.push(source);
        self.changed_material();
        if matches!(kind, "comment" | "clarify")
            && self.stopped.as_deref() == Some("no_new_material")
            && !agenda::revision_rounds()
            && self.legacy_new_material(db, false)?
        {
            self.stopped = None;
        }
        match kind {
            "defer" => {
                self.question.legacy_review = false;
                if self.phase == Review && self.draft.is_some() {
                    self.phase = WaitingUser;
                }
                self.question.revision += 1;
                self.refresh_card(db, "deferred")?;
            }
            "round" => {
                self.next_round(db, text, archive::RoundRequest::User, vec![source])?;
            }
            _ => {}
        }
        Ok(json!({"meeting_id":self.id,"message_id":seq,"source":source,"phase":self.phase}))
    }

    pub(super) fn decide(&mut self, db: &Connection, r: &Value, actor: &str) -> Result<Value> {
        self.check_question(r)?;
        if self.phase == Cancelled {
            return conflict("meeting_closed");
        }
        if !self.question.required || self.question.invitation.is_none() {
            return conflict("no_open_question");
        }
        let choice = label(r, "choice", 768)?;
        let text = r.get("text").map(|_| label(r, "text", 2048)).transpose()?;
        let selection = if choice == "custom" {
            text.clone()
                .ok_or_else(|| Error::Request("decision_text_required".into()))?
        } else {
            let index = if choice.len() == 1 && choice.as_bytes()[0].is_ascii_uppercase() {
                Some((choice.as_bytes()[0] - b'A') as usize)
            } else {
                None
            };
            // A button always refers to its displayed position, even if
            // another option happens to use the same letter as its label.
            match index {
                Some(i) => self.question.options.get(i),
                None => self.question.options.iter().find(|s| **s == choice),
            }
            .cloned()
            .ok_or_else(|| Error::Request("unknown_meeting_option".into()))?
        };
        if let Some(existing) = &self.question.decision {
            if existing["selection"] == selection && existing["text"] == json!(text) {
                return Ok(existing.clone());
            }
            return conflict("meeting_decision_conflict");
        }
        if self.terminal() {
            return conflict("meeting_closed");
        }
        let mut answer = json!({"meeting_id":self.id,"actor":"0","question_id":self.question.question_id,
            "revision":self.question.revision,"choice":choice,"selection":selection,"text":text,"decided_ms":now_ms()});
        let seq = self.message(db, "decision", answer.clone())?;
        answer["message_id"] = json!(seq);
        let event = self.event(db, actor, "decision", &answer)?;
        answer["source"] = json!(event);
        self.inputs.push(event);
        self.question.legacy_review = false;
        self.question.decision = Some(answer.clone());
        self.changed_material();
        if agenda::revision_rounds() && self.stopped.as_deref() == Some("no_new_material") {
            self.stopped = None;
        }
        self.matter(db, seq, "review", Some(self.chair()), self.next_step())?;
        Ok(answer)
    }

    pub(super) fn amend(&mut self, db: &Connection, r: &Value, actor: &str) -> Result<()> {
        self.check_question(r)?;
        if self.terminal() {
            return conflict("meeting_closed");
        }
        let previous = json!(self.question);
        self.question.revision += 1;
        self.question.text = label(r, "question", 2048)?;
        self.question.impact = label(r, "impact", 1536)?;
        self.question.options = options(r)?;
        self.question.legacy_review = false;
        self.question.decision = None;
        self.question.required = true;
        self.reserved = true;
        self.question.invitation = None;
        self.changed_material();
        let source = self.event(
            db,
            actor,
            "amended",
            &json!({"previous":previous,"question":self.question}),
        )?;
        self.inputs.push(source);
        self.invite(db)?;
        // Let the chair consider the new revision before the user decides.
        // The reserved decision and invitation still fence finalization.
        if agenda::revision_rounds() {
            if self.stopped.as_deref() == Some("no_new_material") {
                self.stopped = None;
            }
        } else if self.phase == Review && self.draft.is_some() {
            self.phase = WaitingUser;
        }
        Ok(())
    }
}
