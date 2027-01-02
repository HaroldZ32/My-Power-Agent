use super::*;

pub(super) enum RoundRequest {
    Chair(String),
    User,
}

// Notes are evidence only. Preserve the original shape and ordering in
// minutes, with the same total text budget for a list as for one string.
fn has_notes(r: &Value, key: &str) -> Result<bool> {
    let items = match &r[key] {
        Value::Null => return Ok(false),
        Value::Array(items) => items.as_slice(),
        item => std::slice::from_ref(item),
    };
    let mut remaining = 1024;
    for item in items {
        let text = checked_text(item, key, remaining)?;
        remaining -= text.chars().count();
    }
    Ok(!items.is_empty())
}

impl Meeting {
    pub(super) fn opinions(&self, db: &Connection) -> Result<Vec<Value>> {
        self.cells
            .iter()
            .filter_map(|c| c.opinion)
            .map(|seq| self.source(db, seq))
            .collect()
    }

    pub(super) fn evidence(&self, db: &Connection, refs: &[i64]) -> Result<Vec<Value>> {
        refs.iter().map(|seq| self.source(db, *seq)).collect()
    }

    fn check_sources(&self, r: &Value) -> Result<Vec<i64>> {
        let refs: Vec<i64> = decode(r["sources"].to_string())?;
        if refs.is_empty()
            || refs.len() > 256
            || !refs.iter().all(|id| {
                self.cells.iter().any(|c| c.opinion == Some(*id))
                    || self.inputs.contains(id)
                    || self.previous_sources.contains(id)
            })
        {
            return invalid("unknown_meeting_source");
        }
        Ok(refs)
    }

    /// Produce an independent, deterministic draft even when the service is
    /// missing, interrupted or returns ungrounded citations.
    pub(super) fn summarize(
        &mut self,
        db: &Connection,
        generated: Option<&Value>,
        why: &str,
    ) -> Result<()> {
        let contributions = self.opinions(db)?;
        if contributions.len() != self.cells.len() {
            return conflict("missing_opinions");
        }
        let mut choices: BTreeMap<String, Vec<i64>> = BTreeMap::new();
        let mut facts = vec![];
        let mut unknowns = vec![];
        let mut assumptions = vec![];
        for record in &contributions {
            let opinion = &record["body"]["opinion"];
            let seq = record["seq"].as_i64().unwrap();
            choices
                .entry(label(opinion, "position", 1536)?)
                .or_default()
                .push(seq);
            facts.push(json!({"source":seq,"agent":record["actor"],"fact":opinion["fact"],"basis":opinion["basis"]}));
            if let Some(t) = opinion["assumption"].as_str() {
                assumptions.push(json!({"source":seq,"assumption":t}));
            }
            if let Some(q) = opinion["question"].as_str() {
                unknowns.push(json!({"source":seq,"agent":record["actor"],"question":q,"impact":opinion["impact"]}));
            }
        }
        let sources: Vec<_> = self.cells.iter().filter_map(|c| c.opinion).collect();
        let positions = choices
            .iter()
            .map(|(p, ids)| json!({"position":p,"sources":ids}))
            .collect::<Vec<_>>();
        let shared = choices.len() == 1;
        let suggested = unknowns
            .iter()
            .find(|v| v["impact"].is_string())
            .or_else(|| unknowns.first())
            .cloned();
        let mut draft = json!({"round":self.round,"facts":facts,"assumptions":assumptions,
            "consensus":if shared{&positions[..]}else{&[]},
            "alternatives":if shared{&[]}else{&positions[..]},"unresolved":unknowns,
            "followup":suggested,"sources":sources,"needs_verification":true,"fallback":why,
            "summary":format!("{} contributions, {} distinct positions. Verify the cited evidence.",self.cells.len(),choices.len())});
        if let Some(raw) = generated {
            let parse = || -> Result<Value> {
                check_fields(
                    raw,
                    &[
                        "action", "summary", "sources", "followup", "agent", "impact",
                    ],
                )?;
                if raw["action"] != "summary" {
                    return invalid("invalid_meeting_summary");
                }
                let summary = label(raw, "summary", 3072)?;
                let refs = self.check_sources(raw)?;
                let followup = if raw.get("followup").is_some_and(|v| !v.is_null()) {
                    let agent = field(raw, "agent")?;
                    if !self.cells.iter().any(|c| c.agent == agent) {
                        return invalid("unknown_participant");
                    }
                    Some(json!({"question":label(raw,"followup",1024)?,"agent":agent,
                        "impact":label(raw,"impact",1024)?,"sources":refs}))
                } else {
                    None
                };
                Ok(json!({"summary":summary,"sources":refs,"followup":followup}))
            };
            if let Ok(valid) = parse() {
                draft["summary"] = valid["summary"].clone();
                draft["summary_sources"] = valid["sources"].clone();
                draft["needs_verification"] = json!(false);
                if !valid["followup"].is_null() {
                    draft["followup"] = valid["followup"].clone();
                }
                draft["fallback"] = Value::Null;
            }
        }
        let event = self.event(db, "secretary", "summary", &draft)?;
        draft["event"] = json!(event);
        self.draft = Some(draft);
        self.write_minutes(db, "draft", &Value::Null)?;
        self.refresh_card(db, "summary")
    }

    pub(super) fn next_round(
        &mut self,
        db: &Connection,
        text: String,
        request: RoundRequest,
        refs: Vec<i64>,
    ) -> Result<()> {
        if self.cells.iter().any(|c| c.opinion.is_none()) {
            return conflict("round_in_progress");
        }
        let by_revision = agenda::revision_rounds();
        let agent = match request {
            RoundRequest::Chair(agent) => {
                if !self.cells.iter().any(|c| c.agent == agent) {
                    return invalid("unknown_participant");
                }
                if by_revision
                    && self
                        .round_amendment(db)?
                        .is_none_or(|seq| !refs.contains(&seq))
                {
                    return self.stop(db, "no_new_material");
                }
                Some(agent)
            }
            RoundRequest::User => None,
        };
        if !by_revision && !self.legacy_new_material(db, true)? {
            return self.stop(db, "no_new_material");
        }
        self.round += 1;
        self.phase = Preparing;
        self.focus = text;
        self.focus_agent = agent;
        self.previous_sources = refs;
        self.material += 1;
        self.stopped = None;
        self.review = None;
        self.draft = None;
        for cell in &mut self.cells {
            cell.id = format!("MC-{}-{}-{}", self.id, self.round, cell.agent);
            cell.ready = None;
            cell.opinion = None;
            cell.failed = None;
        }
        self.event(
            db,
            self.chair(),
            "round",
            &json!({"focus":self.focus,"agent":self.focus_agent,
            "sources":self.previous_sources,"deadline_ms":self.deadline_ms}),
        )?;
        self.refresh_card(db, "round")
    }

    pub(super) fn review(
        &mut self,
        db: &Connection,
        b: &mut Board,
        r: &Value,
        mut source: Value,
    ) -> Result<()> {
        source["review"] = r.clone();
        if self.draft.is_none() || self.phase != Review {
            return conflict("meeting_not_reviewable");
        }
        let sources = self.check_sources(r)?;
        if !self
            .cells
            .iter()
            .filter_map(|c| c.opinion)
            .any(|s| sources.contains(&s))
        {
            return invalid("meeting_opinion_not_cited");
        }
        let action = field(r, "action")?;
        match action {
            "round" => {
                check_fields(r, &["action", "question", "impact", "agent", "sources"])?;
                let text = label(r, "question", 2048)?;
                label(r, "impact", 1536)?;
                let target = field(r, "agent")?.to_owned();
                self.event(db, self.chair(), "review", &source)?;
                self.next_round(db, text, RoundRequest::Chair(target), sources)
            }
            "ask" => {
                check_fields(r, &["action", "question", "impact", "options", "sources"])?;
                let question = label(r, "question", 2048)?;
                let impact = label(r, "impact", 1536)?;
                let options = questions::options(r)?;
                if options.len() < 2 {
                    return invalid("meeting_alternatives_required");
                }

                self.review = Some(r.clone());
                self.event(db, self.chair(), "review", &source)?;
                // One current question per meeting. The Leader may refine an
                // unanswered question, never undo a decision already issued.
                if self.question.decision.is_some() {
                    return conflict("question_already_decided");
                }
                self.question.legacy_review = false;
                if question != self.question.text
                    || options != self.question.options
                    || impact != self.question.impact
                {
                    self.question.revision += 1;
                    self.question.invitation = None;
                    self.question.text = question;
                    self.question.impact = impact;
                    self.question.options = options;
                    self.material += 1;
                }
                self.phase = WaitingUser;
                self.invite(db)
            }
            "conclude" => {
                check_fields(
                    r,
                    &[
                        "action",
                        "conclusion",
                        "basis",
                        "sources",
                        "conditions",
                        "dissent",
                        "unresolved",
                        "kind",
                        "decision_source",
                    ],
                )?;
                for k in ["conclusion", "basis", "conditions"] {
                    label(r, k, 2048)?;
                }
                has_notes(r, "dissent")?;
                let unresolved = has_notes(r, "unresolved")?;
                if self.question.decision.is_none() && r["decision_source"].is_number() {
                    return invalid("meeting_decision_not_cited");
                }
                if (self.reserved || self.question.required || r["kind"] == "goal_change")
                    && self.question.decision.is_none()
                {
                    if !self.question.required && self.question.options.len() < 2 {
                        return invalid("meeting_alternatives_required");
                    }
                    self.review = Some(r.clone());
                    self.event(db, self.chair(), "review", &source)?;
                    if r["kind"] == "goal_change" {
                        self.question.legacy_review = false;
                    }
                    self.phase = WaitingUser;
                    return self.invite(db);
                }
                if self.question.decision.is_none() && unresolved {
                    return self.stop(db, "owner_review_needed");
                }
                if let Some(answer) = &self.question.decision {
                    if r["decision_source"] != answer["source"]
                        || !sources.contains(&answer["source"].as_i64().unwrap())
                    {
                        return invalid("meeting_decision_not_cited");
                    }
                }
                self.event(db, self.chair(), "review", &source)?;
                self.review = Some(r.clone());
                self.close(db, b, self.chair_role(), r)
            }
            _ => invalid("invalid_meeting_review"),
        }
    }

    fn write_minutes(&mut self, db: &Connection, kind: &str, excerpt: &Value) -> Result<i64> {
        let revision: i64 = db.query_row(
            "SELECT coalesce(max(revision),0)+1 FROM meeting_minutes WHERE uid=? AND meeting=?",
            [&self.instance, &self.id],
            |r| r.get(0),
        )?;
        let body = json!({"kind":kind,"meeting_id":self.id,"instance":self.instance,"revision":revision,
            "round":self.round,"goal":self.goal,"topic":self.topic,"leader":self.leader,"manager":self.manager,
            "targets":self.targets,"question":self.question,"user_sources":self.inputs,"draft":self.draft,
            "review":self.review,"opinions":self.cells.iter().filter_map(|c|c.opinion).collect::<Vec<_>>(),
            "participants":self.cells,"excerpt":excerpt,"recorded_ms":now_ms()});
        db.execute(
            "INSERT INTO meeting_minutes VALUES(?,?,?,?,?,?,?)",
            params![
                self.instance,
                self.id,
                revision,
                self.goal,
                body.to_string(),
                excerpt.to_string(),
                now_ms()
            ],
        )?;
        Ok(revision)
    }

    pub(super) fn close(
        &mut self,
        db: &Connection,
        b: &mut Board,
        authority: &str,
        review: &Value,
    ) -> Result<()> {
        if b.orders
            .iter()
            .any(|o| self.targets.contains_key(&o.id) && o.run.is_some())
        {
            return conflict("meeting_target_run_closing");
        }
        if !self.targets_match(b) {
            return conflict("meeting_requirement_changed");
        }
        if authority != "user"
            && (!self.valid_authority(db, b)?
                || self.cells.iter().any(|c| c.opinion.is_none())
                || self.question.required && self.question.decision.is_none())
        {
            return conflict("meeting_decision_required");
        }
        self.phase = Finalizing;
        let conclusion = label(review, "conclusion", 2048)?;
        let conditions = label(review, "conditions", 2048)?;
        let decided_by = if authority == "user" || self.question.decision.is_some() {
            "0"
        } else {
            self.chair()
        };
        // Only this small, explicitly shared projection can enter engineering
        // context. The transcript, service output and deliberations stay local.
        let mut excerpt = json!({"meeting_id":self.id,"goal":self.goal,"round":self.round,
            "conclusion":conclusion,"conditions":conditions,"decided_by":decided_by,
            "selection":self.question.decision.as_ref().map(|v|&v["selection"])});
        let revision = self.write_minutes(
            db,
            if authority == "user" {
                "manual"
            } else {
                "decision"
            },
            &excerpt,
        )?;
        self.minutes = Some(revision);
        excerpt["minutes"] = json!(revision);
        for (id, input) in &self.targets {
            let index = b.index(id)?;
            let o = &mut b.orders[index];
            o.meeting_waits.remove(&self.id);
            let mut shared = excerpt.clone();
            shared["requirement_revision"] = input["revision"].clone();
            o.decisions.push(shared);
            o.meeting_first = false;
            self.advance_target(db, b, index)?;
        }
        self.phase = Closed;
        self.stopped = None;
        self.retire_invitation(db, "done")?;
        self.event(
            db,
            "secretary",
            "archived",
            &json!({"revision":revision,"excerpt":excerpt,"authority":authority}),
        )?;
        let project = Store::query_project(db, &self.project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let mut receipt = self.return_receipt(db, b, &project)?;
        // Keep the inbox bounded even on large dependency graphs. meeting.get
        // projects the full, current list without changing this saved snapshot.
        for target in receipt["targets"].as_array_mut().unwrap() {
            let blockers = target["blockers"].as_array_mut();
            if let Some(blockers) = blockers.filter(|v| v.len() > 4) {
                let remaining = blockers.len() - 4;
                blockers.truncate(4);
                target["more_blockers"] = json!(remaining);
            }
        }
        excerpt["return_receipt"] = receipt;
        if self.question.invitation.is_some() || authority == "user" {
            self.message(db, "closed", excerpt)?;
        }
        Ok(())
    }

    pub(super) fn stop(&mut self, db: &Connection, reason: &str) -> Result<()> {
        if self.stopped.as_deref() == Some(reason) {
            return Ok(());
        }
        self.stopped = Some(reason.into());
        self.event(
            db,
            "system",
            "stopped",
            &json!({"reason":reason,"owner":self.chair()}),
        )?;
        self.refresh_card(db, "stopped")
    }
}
