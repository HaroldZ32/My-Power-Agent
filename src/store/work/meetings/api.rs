use super::*;

// Keep meeting identifiers and excerpts out of the pre-existing proposal
// channel. A paired client must separately negotiate meeting access.
pub(in crate::store::work) fn hide(board: &mut serde_json::Map<String, Value>) {
    for item in board
        .get_mut("orders")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(fields) = item.as_object_mut() {
            fields.remove("meeting_waits");
            fields.remove("meeting_proposal");
            fields.remove("meeting_review");
            fields.remove("decisions");
            if let Some(reasons) = fields.get_mut("blockers").and_then(Value::as_array_mut) {
                reasons
                    .retain(|reason| !reason.as_str().is_some_and(|s| s.starts_with("meeting:")));
            }
        }
    }
    if let Some(runs) = board.get_mut("active_runs").and_then(Value::as_array_mut) {
        runs.retain(|r| {
            !r["order_id"]
                .as_str()
                .is_some_and(|s| s.starts_with("MC-RM-"))
        });
    }
}

fn number(r: &Value, key: &str) -> Result<Option<i64>> {
    r.get(key)
        .map(|v| {
            v.as_i64()
                .filter(|v| *v >= 0)
                .ok_or_else(|| Error::Request("invalid_meeting_cursor".into()))
        })
        .transpose()
}

fn list(db: &Connection, uid: &str, r: &Value, b: &Board, p: &ProjectRecord) -> Result<Value> {
    let filter = |key| r.get(key).map(|_| field(r, key)).transpose();
    let search = r
        .get("search")
        .map(|_| {
            // Search keys have an explicit byte budget in the public API.
            let key = label(r, "search", 256)?;
            if key.len() > 256 {
                return invalid("invalid_meeting_text");
            }
            Ok(key)
        })
        .transpose()?;
    // Filter before pagination. Search only the readable, instance-scoped
    // projection and minute values. Never treat user text as a LIKE pattern.
    let mut st=db.prepare("SELECT m.rowid,m.body,
        CASE WHEN ?9 IS NOT NULL THEN (
            SELECT h.revision FROM meeting_minutes h
            WHERE h.uid=m.uid AND h.meeting=m.id
                AND EXISTS(SELECT 1 FROM json_tree(h.body) j
                    WHERE j.type='text' AND instr(lower(j.value),lower(?9)))
            ORDER BY h.revision DESC LIMIT 1
        ) END AS hit FROM requirement_meetings m WHERE m.uid=?1 AND m.rowid>?2
        AND (?3 IS NULL OR goal=?3) AND (?4 IS NULL OR created_ms>=?4)
        AND (?5 IS NULL OR created_ms<=?5) AND (?6 IS NULL OR id=?6)
        AND (?7 IS NULL OR json_extract(body,'$.question.question_id')=?7)
        AND (?8 IS NULL OR EXISTS(SELECT 1 FROM meeting_events e WHERE e.uid=?1 AND e.meeting=m.id AND
            json_extract(e.body,'$.message_id')=?8))
        AND (?9 IS NULL OR instr(lower(m.id),lower(?9)) OR instr(lower(m.goal),lower(?9))
            OR instr(lower(json_extract(m.body,'$.topic')),lower(?9))
            OR EXISTS (SELECT 1 FROM json_each(m.body,'$.targets') t
                WHERE instr(lower(json_extract(t.value,'$.requirement.outcome')),lower(?9)))
            OR EXISTS (SELECT 1 FROM json_tree(m.body,'$.question') q
                WHERE q.type='text' AND instr(lower(q.value),lower(?9)))
            OR EXISTS (SELECT 1 FROM json_each(m.body,'$.cells') c
                WHERE instr(json_extract(c.value,'$.agent'),?9))
            OR EXISTS (SELECT 1 FROM json_each(m.body,'$.display_names') n
                WHERE instr(lower(n.value),lower(?9)))
            OR hit IS NOT NULL)
        ORDER BY m.rowid LIMIT 16")?;
    let mut items = vec![];
    let mut after = number(r, "after")?.unwrap_or_default();
    let mut rows = st.query(params![
        uid,
        after,
        filter("goal")?,
        number(r, "from_ms")?,
        number(r, "to_ms")?,
        filter("meeting_id")?,
        filter("question_id")?,
        number(r, "message_id")?,
        search
    ])?;
    let mut status = None;
    let gate = admission::Gate::load(db, &p.name, b)?;
    while let Some(row) = rows.next()? {
        after = row.get(0)?;
        let meeting = decode::<Meeting>(row.get(1)?)?;
        let mut card = meeting.status_card(b, p, &gate);
        if meeting.terminal() {
            let activity = match &status {
                Some(v) => v,
                None => status.insert(receipt::Status::load(db, &p.name, b)?),
            };
            card["return_receipt"] = meeting.receipt(db, b, p, activity, true)?;
        }
        if let Some(rev) = row.get::<_, Option<i64>>(2)? {
            card["matched_minutes"] = json!(rev);
        }
        items.push(card);
    }
    Ok(json!({"items":items,"after":after,"instance":uid}))
}

impl Meeting {
    fn status_card(&self, b: &Board, p: &ProjectRecord, gate: &admission::Gate) -> Value {
        let mut row = self.card();
        row["affected"] = json!(self.targets.keys().collect::<Vec<_>>());
        row["goal_outcome"] = self
            .targets
            .get(&self.goal)
            .map(|v| v["requirement"]["outcome"].clone())
            .unwrap_or_default();
        row["roster"] = self
            .cells
            .iter()
            .map(|c| json!({"agent":c.agent,"role":c.role}))
            .collect();
        row["project_paused"] = json!(p.status == "paused" || gate.paused());
        row["dispatched"] = json!(gate.meeting(b, &self.goal, self.targets.keys()));
        row["project_status"] = json!(p.status);
        row
    }
    fn detail(&self, db: &Connection, b: &Board, p: &ProjectRecord) -> Result<Value> {
        let mut row = self.status_card(b, p, &admission::Gate::load(db, &p.name, b)?);
        row["cells"] = json!(self.cells);
        row["targets"] = json!(self.targets);
        row["return_receipt"] = self.return_receipt(db, b, p)?;
        row["draft"] = json!(self.draft);
        row["review"] = json!(self.review);
        row["initiator"] = json!(self.initiator);
        for failure in row["failures"].as_array_mut().into_iter().flatten() {
            if let Some(run) = failure["run"].as_str() {
                let reason:Option<String>=db.query_row(
                    "SELECT json_extract(receipt,'$.reason') FROM meeting_runs WHERE uid=? AND meeting=? AND run=?",
                    params![self.instance,self.id,run], |row|row.get(0)).optional()?.flatten();
                failure["reason"] = json!(reason);
            }
        }
        if !self.terminal() {
            let mut missing = json!({});
            for cell in &self.cells {
                if let Some(e) = b.runtime_errors.get(&cell.agent) {
                    missing[&cell.agent] = json!(e)
                }
                if cell.role == "manager" {
                    match roles::service_seat(db, "manager") {
                        Ok(_) => {}
                        Err(e @ Error::Storage(_)) => return Err(e),
                        Err(e) => missing[&cell.agent] = json!(e.code()),
                    }
                }
            }
            if missing.as_object().is_some_and(|m| !m.is_empty()) {
                row["recovery"] = json!({"by":"0","steps":"restore_participant_runtime",
                    "actions":["meeting.resume","meeting.cancel"]});
            }
            row["unavailable"] = missing;
        }
        let mut st=db.prepare("SELECT run,owner,stage FROM meeting_runs WHERE uid=? AND meeting=? AND receipt IS NULL ORDER BY rowid")?;
        let active = st
            .query_map([&self.instance, &self.id], |r| {
                Ok(json!({"run":r.get::<_,String>(0)?,
            "owner":r.get::<_,String>(1)?,"stage":r.get::<_,String>(2)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        row["active"] = json!(active);
        Ok(row)
    }
    fn events(&self, db: &Connection, r: &Value) -> Result<Value> {
        let mut st = db.prepare(
            "SELECT seq,round,actor,kind,body,created_ms FROM meeting_events
            WHERE uid=?1 AND meeting=?2 AND seq>?3 AND (?4 IS NULL OR seq=?4)
            AND (?5 IS NULL OR json_extract(body,'$.message_id')=?5) ORDER BY seq LIMIT 32",
        )?;
        let after = number(r, "after")?.unwrap_or_default();
        let mut items = st
            .query_map(
                params![
                    self.instance,
                    self.id,
                    after,
                    number(r, "source")?,
                    number(r, "message_id")?
                ],
                source_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for item in &mut items {
            if let Some(actor) = item["actor"].as_str() {
                let role = self
                    .cells
                    .iter()
                    .find(|c| c.agent == actor)
                    .map(|c| c.role.as_str())
                    .unwrap_or(match actor {
                        "0" => "user",
                        "secretary" => "secretary",
                        _ => "system",
                    });
                item["role"] = json!(role);
            }
            if let Some(display) = item["actor"]
                .as_str()
                .and_then(|id| self.display_names.get(id))
            {
                item["display_name"] = json!(display);
            }
        }
        let cursor = items
            .last()
            .and_then(|v| v["seq"].as_i64())
            .unwrap_or(after);
        Ok(json!({"items":items,"after":cursor,"meeting_id":self.id,"instance":self.instance}))
    }
    fn minutes(&self, db: &Connection, r: &Value) -> Result<Value> {
        let body = db
            .query_row(
                "SELECT body FROM meeting_minutes WHERE uid=?1 AND meeting=?2 AND
            (?3 IS NULL OR revision=?3) ORDER BY revision DESC LIMIT 1",
                params![self.instance, self.id, number(r, "revision")?],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound("no_meeting_minutes".into()))?;
        decode(body)
    }
    fn retry(&mut self, db: &Connection, r: &Value) -> Result<()> {
        if let Some(next) = r.get("deadline_ms") {
            self.deadline_ms = Some(
                next.as_i64()
                    .filter(|t| *t > now_ms())
                    .ok_or_else(|| Error::Request("invalid_meeting_deadline".into()))?,
            );
        }
        if self.terminal() || self.phase == WaitingUser || self.expired() {
            return conflict("meeting_retry_unavailable");
        }
        if let Some(run) = r.get("run").and_then(Value::as_str) {
            let unknown = self.unconfirmed.contains(run);
            if unknown {
                let note = field(r, "note")?;
                if r["no_effect"] != true || note.trim().is_empty() || note.len() > 2048 {
                    return conflict("meeting_receipt_check_required");
                }
                self.event(
                    db,
                    "0",
                    "receipt_checked",
                    &json!({"run":run,"no_effect":true,"note":note}),
                )?;
                self.unconfirmed.remove(run);
            }
            if let Some(cell) = self
                .cells
                .iter_mut()
                .find(|c| c.failed.as_deref() == Some(run))
            {
                cell.failed = None;
            } else if !unknown || self.phase != Review {
                return conflict("stale_meeting_attempt");
            }
        } else if !self.unconfirmed.is_empty() {
            return conflict("meeting_receipt_check_required");
        } else if self.stopped.is_none() {
            return conflict("failed_run_required");
        }
        if self.stopped.is_some() {
            if db.query_row("SELECT EXISTS(SELECT 1 FROM meeting_runs WHERE uid=? AND meeting=? AND receipt IS NULL)",
                [&self.instance,&self.id],|r|r.get::<_,bool>(0))?{return conflict("meeting_run_closing")}
            // A resident review may have stopped after consuming its notice.
            // An explicit retry needs a fresh reference, never reuse its vote.
            if self.resident {
                self.material += 1;
            }
            self.stopped = None;
        }
        self.event(
            db,
            "0",
            "retry",
            &json!({"run":r["run"],"deadline_ms":self.deadline_ms}),
        )?;
        Ok(())
    }

    pub(super) fn edit(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        b: &mut Board,
        r: &Value,
        actor: &str,
        installed: Option<&[&str]>,
    ) -> Result<Value> {
        let op = field(r, "action")?;
        if !self.terminal() && (!self.targets_match(b) || !self.valid_authority(db, b)?) {
            return conflict("meeting_changed");
        }
        if !matches!(op, "meeting.decide" | "meeting.speak" | "meeting.amend")
            && r["meeting_revision"] != self.revision
        {
            return conflict("stale_meeting_revision");
        }
        let mut result = None;
        match op {
            "meeting.speak" => result = Some(self.speak(db, r, actor)?),
            "meeting.decide" => {
                let already = self.question.decision.is_some();
                let answer = self.decide(db, r, actor)?;
                if already {
                    return Ok(answer);
                }
                result = Some(answer);
            }
            "meeting.amend" => self.amend(db, r, actor)?,
            "meeting.retry" => self.retry(db, r)?,
            "meeting.resume" => {
                if !matches!(self.phase, Preparing | Exchange)
                    || self.stopped.is_some()
                    || self.expired()
                    || self.cells.iter().any(|c| c.failed.is_some())
                {
                    return conflict("meeting_resume_unavailable");
                }
                // Rechecking availability wakes the existing scheduler. Keep
                // the admitted callers, explicit deadline and material.
                self.event(db, actor, "runtime_restored", &json!({}))?;
            }
            "meeting.cancel" => {
                self.cancel(db, b, "cancelled_by_user", false)?;
                self.unresolved(db, b)?;
                return Ok(self.card());
            }
            "meeting.reopen" => return self.reopen(db, p, b, r, "reopened_by_user", installed),
            "meeting.takeover" => {
                if self.redirect.is_some()
                    || self.minutes.is_some()
                    || matches!(
                        self.cancelled_for.as_deref(),
                        Some("goal_cancelled" | "project_deleted")
                    )
                {
                    return conflict("meeting_closed");
                }
                let review = json!({"conclusion":label(r,"conclusion",2048)?,"basis":label(r,"basis",2048)?,
                    "conditions":label(r,"conditions",2048)?});
                self.event(db, actor, "takeover", &review)?;
                self.review = Some(review.clone());
                self.close(db, b, "user", &review)?;
            }
            _ => return invalid("invalid_meeting_action"),
        }
        self.save(db)?;
        Ok(result.unwrap_or_else(|| self.card()))
    }
}

pub(in crate::store::work) fn request(
    tx: &Transaction<'_>,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    r: &Value,
    installed: Option<&[&str]>,
) -> Result<ControlOutcome> {
    let uid = knowledge::uid(tx, &p.name)?;
    if r["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    if r.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    if [
        "actor",
        "agent",
        "agent_id",
        "author",
        "device",
        "decided_by",
        "manager",
        "leader",
        "role",
    ]
    .iter()
    .any(|k| r.get(*k).is_some())
    {
        return invalid("caller_identity_forbidden");
    }
    let op = field(r, "action")?;
    let replay = |key: &str| -> Result<Option<Value>> {
        let prior = tx.query_row(
            "SELECT digest,reply FROM meeting_receipts WHERE uid=? AND actor=? AND request_id=?",
            params![uid, actor, key],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).optional()?;
        if let Some((digest, reply)) = prior {
            check_request_match(&digest, &sha256_hex(&r.to_string()))?;
            return decode(reply).map(Some);
        }
        Ok(None)
    };
    if [
        "max_rounds",
        "round_seconds",
        "max_calls",
        "timeout_seconds",
        "technical_meeting",
        "meeting_technical",
    ]
    .iter()
    .any(|key| r.get(key).is_some() || r["policy"].get(key).is_some())
    {
        // New requests cannot amend the old limits. An exact receipt
        // remains readable by its original authorized caller only.
        if actor == "0" || matches!(op, "meeting.speak" | "meeting.decide") {
            if let Some(key) = r["request_id"].as_str() {
                validate_request_id(key)?;
                if let Some(reply) = replay(key)? {
                    return Ok(ControlOutcome::plain(reply));
                }
            }
        }
        return invalid("retired_meeting_settings_upgrade_client");
    }
    let meeting = || Meeting::load(tx, &uid, field(r, "meeting_id")?);
    let data = match op {
        "meeting.list" => Some(list(tx, &uid, r, b, p)?),
        "meeting.get" => Some(meeting()?.detail(tx, b, p)?),
        "meeting.events" => Some(meeting()?.events(tx, r)?),
        "meeting.minutes" => Some(meeting()?.minutes(tx, r)?),
        "meeting.policy.get" => Some(json!({"policy":Policy::get(tx,&uid)?,"version":b.version})),
        "meeting.preview" => {
            Some(Meeting::new(tx, p, b, actor, r, None)?.preview(tx, b, installed)?)
        }
        _ => None,
    };
    if let Some(v) = data {
        return Ok(ControlOutcome::plain(v));
    }
    if !matches!(p.status.as_str(), "active" | "paused") {
        return conflict("project_not_active");
    }
    if actor != "0" && !matches!(op, "meeting.speak" | "meeting.decide") {
        return invalid("requires_user");
    }
    let key = field(r, "request_id")?;
    validate_request_id(key)?;
    if let Some(reply) = replay(key)? {
        return Ok(ControlOutcome::plain(reply));
    }
    let digest = sha256_hex(&r.to_string());
    if matches!(op, "meeting.open" | "meeting.policy") && r["version"] != b.version {
        return conflict("stale_work_version");
    }
    let before = b.resident_targets(p);
    let mut update = true;
    let result = match op {
        "meeting.open" => {
            let mut m = Meeting::new(tx, p, b, actor, r, None)?;
            let review = m.preview(tx, b, installed)?;
            if r["preview"] != review["preview"] {
                return conflict("stale_meeting_preview");
            }
            if review["can_open"] != true {
                return conflict("meeting_participant_unavailable");
            }
            m.open(tx, b)?;
            m.card()
        }
        "meeting.policy" => {
            let policy = Policy::input(&r["policy"])?;
            tx.execute("INSERT INTO meeting_policy VALUES(?,?) ON CONFLICT(uid) DO UPDATE SET body=excluded.body",
                params![uid,json!(policy).to_string()])?;
            json!({"policy":policy})
        }
        _ => {
            let mut m = meeting()?;
            if op == "meeting.resume"
                && (m.terminal()
                    || !m.valid_authority(tx, b)?
                    || m.preview(tx, b, installed)?["can_open"] != true)
            {
                return conflict("meeting_participant_unavailable");
            }
            let previous = m.revision;
            let value = m.edit(tx, p, b, r, actor, installed)?;
            update = previous != m.revision;
            value
        }
    };
    if update {
        b.version += 1;
        b.save(tx, &p.name)?;
    }
    tx.execute(
        "INSERT INTO meeting_receipts VALUES(?,?,?,?,?)",
        params![uid, actor, key, digest, result.to_string()],
    )?;
    Ok(if update {
        b.notify(p, before, result)
    } else {
        ControlOutcome::plain(result)
    })
}
