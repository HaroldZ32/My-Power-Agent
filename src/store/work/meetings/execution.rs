use super::*;

pub(in crate::store::work) struct Task {
    meeting: String,
    stage: &'static str,
    owner: String,
    cell: String,
    role: String,
    runtime: Option<(Option<i64>, Seat)>,
}

fn available(
    db: &Connection,
    m: &Meeting,
    b: &Board,
    agent: &str,
    role: &str,
) -> Result<Option<(Option<i64>, Seat)>> {
    if !matches!(role, "manager" | "secretary") {
        let Some(s) = b.seats.get(agent) else {
            return Ok(None);
        };
        if b.runtime_errors.contains_key(agent) {
            return Ok(None);
        }
        return Ok(Some((None, s.clone())));
    }
    if role == "manager" && m.manager.as_ref().is_none_or(|v| v.agent != agent) {
        return Ok(None);
    }
    match roles::service_seat(db, role) {
        Ok((v, seat)) => Ok(Some((Some(v), seat))),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(None),
    }
}

pub(in crate::store::work) fn candidate(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    gate: &admission::Gate,
) -> Result<Option<(Task, i64)>> {
    if !b.enabled || p.status != "active" {
        return Ok(None);
    }
    let uid = knowledge::uid(db, &p.name)?;
    let mut selected = None;
    for id in open_ids(db, &uid)? {
        let m = Meeting::load(db, &uid, &id)?;
        if !gate.meeting(b, &m.goal, m.targets.keys())
            || m.phase == WaitingUser
            || m.stopped.is_some()
            || m.expired()
            || !m.valid_authority(db, b)?
            || !m.targets_match(b)
            || b.orders
                .iter()
                .any(|o| m.targets.contains_key(&o.id) && o.run.is_some())
        {
            continue;
        }
        let mut consider = |owner: &str,
                            cell: &str,
                            stage: &'static str,
                            role: &str|
         -> Result<()> {
            if m.recovery_due
                .get(&format!("{cell}/{stage}"))
                .is_some_and(|t| *t > now_ms())
            {
                return Ok(());
            }
            let busy: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_runs WHERE owner=?1 AND ended_ms IS NULL)
                        OR EXISTS(SELECT 1 FROM personal_turns WHERE status='generating' AND body->>'$.to.id'=?1)
                        OR EXISTS(SELECT 1 FROM direct_turns WHERE status='running' AND body->>'owner'=?1)",
                    [owner],
                    |r| r.get(0),
                )?;
            if busy {
                return Ok(());
            }
            let runtime = available(db, &m, b, owner, role)?;
            if runtime.is_none() && stage != "summary" {
                return Ok(());
            }
            let last = db.query_row(
                "SELECT coalesce(max(rowid),0) FROM work_runs WHERE owner=? AND project=?",
                params![owner, p.name],
                |row| row.get::<_, i64>(0),
            )?;
            if selected.as_ref().is_none_or(|(_, prior)| last < *prior) {
                selected = Some((
                    Task {
                        meeting: id.clone(),
                        stage,
                        owner: owner.into(),
                        cell: cell.into(),
                        role: role.into(),
                        runtime,
                    },
                    last,
                ));
            }
            Ok(())
        };
        match m.phase {
            Preparing | Exchange => {
                for c in &m.cells {
                    if c.failed.is_some() {
                        continue;
                    }
                    if m.phase == Preparing && c.ready.is_none() {
                        consider(&c.agent, &c.id, "ready", &c.role)?;
                    }
                    if m.phase == Exchange && c.ready.is_some() && c.opinion.is_none() {
                        consider(&c.agent, &c.id, "opinion", &c.role)?;
                    }
                }
            }
            Review if m.draft.is_none() => {
                consider(
                    &secretary_id(db)?,
                    &format!("MC-{id}-{}-summary", m.round),
                    "summary",
                    "secretary",
                )?;
            }
            Review => {
                consider(
                    m.chair(),
                    &format!("MC-{id}-{}-review-{}", m.round, m.material),
                    "review",
                    m.chair_role(),
                )?;
            }
            _ => {}
        }
    }
    Ok(selected)
}

pub(super) struct Submission<'a> {
    pub owner: &'a str,
    pub cell: &'a str,
    pub stage: &'a str,
    pub material: i64,
    pub source: Value,
}

impl Meeting {
    // A meeting Run owns a cell, not the order's Run slot. Recheck just
    // its prerequisites, so a normal project pause still allows completion.
    fn input_blocked(&self, b: &Board) -> bool {
        b.orders
            .iter()
            .any(|o| (o.id == self.goal || self.targets.contains_key(&o.id)) && b.input_blocked(o))
    }

    pub(super) fn brief(
        &self,
        db: &Connection,
        cell: &str,
        stage: &str,
        owner: &str,
        role: &str,
    ) -> Result<Value> {
        let mut brief = json!({"meeting_id":self.id,"round":self.round,"cell":cell,
            "stage":stage,"agent":owner,"role":role,"topic":self.topic,
            "question":self.question,"focus":self.focus,"focus_agent":self.focus_agent,
            "material":self.material,"decision_owner":self.chair(),"deadline_ms":self.deadline_ms});
        if stage != "ready" {
            brief["requirements"] = json!(self.targets);
            brief["previous"] = json!(self.evidence(db, &self.previous_sources)?);
            brief["user_messages"] = json!(self.evidence(db, &self.inputs)?);
        }
        if matches!(stage, "review" | "summary") {
            brief["opinions"] = json!(self.opinions(db)?);
        }
        if stage == "review" {
            brief["draft"] = json!(self.draft);
            brief["requires_user_decision"] = json!(self.question.required);
            if agenda::revision_rounds() {
                let amendment = self.round_amendment(db)?;
                let mut actions = vec!["conclude"];
                if amendment.is_some() {
                    actions.push("round");
                }
                if self.question.decision.is_none() {
                    actions.push("ask");
                }
                brief["allowed_actions"] = json!(actions);
                brief["round_requires"] = json!({
                    "amendment_source":amendment,"current_opinion_required":true
                });
            } else if self.resident {
                brief["allowed_actions"] = json!(["conclude", "round", "ask"]);
            }
        } else if self.resident {
            brief["allowed_actions"] = json!([stage]);
        }
        Ok(brief)
    }

    pub(super) fn accept(
        &mut self,
        db: &Connection,
        b: &mut Board,
        task: Submission<'_>,
        reply: &Value,
    ) -> Result<Value> {
        let agent = task.owner;
        let stage = task.stage;
        let mut source = task.source;
        if matches!(stage, "summary" | "review") && task.material != self.material {
            // A user supplied fresh input while the host was thinking. The
            // new material permits exactly one fresh review.
            source["stage"] = json!(stage);
            self.event(db, agent, "superseded", &source)?;
            return Ok(json!({"state":"superseded"}));
        }
        if stage == "summary" {
            if self.phase != Review || self.draft.is_some() {
                return conflict("stale_meeting_stage");
            }
            self.summarize(db, Some(reply), "summary_unavailable")?;
        } else if stage == "review" {
            if agent != self.chair() {
                return invalid("requires_meeting_chair");
            }
            self.review(db, b, reply, source)?;
        } else {
            let index = self
                .cells
                .iter()
                .position(|c| c.agent == agent && c.id == task.cell)
                .ok_or_else(|| Error::Conflict("stale_meeting_cell".into()))?;
            if stage == "ready" && self.phase == Preparing && self.cells[index].ready.is_none() {
                check_fields(reply, &["action"])?;
                if reply["action"] != "ready" {
                    return invalid("meeting_ready_required");
                }
                source["cell"] = json!(task.cell);
                let seq = self.event(db, agent, "ready", &source)?;
                self.cells[index].ready = Some(seq);
                if self.cells.iter().all(|c| c.ready.is_some()) {
                    self.phase = Exchange;
                }
            } else if stage == "opinion"
                && self.phase == Exchange
                && self.cells.iter().all(|c| c.ready.is_some())
                && self.cells[index].opinion.is_none()
            {
                check_fields(
                    reply,
                    &[
                        "action",
                        "position",
                        "fact",
                        "basis",
                        "assumption",
                        "question",
                        "impact",
                        "reserved",
                    ],
                )?;
                if reply["action"] != "opinion" {
                    return invalid("meeting_opinion_required");
                }
                for key in ["position", "basis"] {
                    label(reply, key, 1536)?;
                }
                for key in ["fact", "assumption", "question", "impact"] {
                    if !reply[key].is_null() {
                        label(reply, key, 1024)?;
                    }
                }
                // A member can raise a risk for the chair to review. Only
                // the user reserves a decision, or the chair asks for it with
                // alternatives and the impact of changing the agreed goal.
                if flag(reply, "reserved")?
                    && (!reply["question"].is_string() || !reply["impact"].is_string())
                {
                    return invalid("meeting_risk_requires_impact");
                }
                source["cell"] = json!(task.cell);
                source["opinion"] = reply.clone();
                let seq = self.event(db, agent, "opinion", &source)?;
                self.cells[index].opinion = Some(seq);
                if self.cells.iter().all(|c| c.opinion.is_some()) {
                    self.phase = Review;
                    if self.resident {
                        self.summarize(db, None, "resident_recorded_opinions")?;
                    } else if available(db, self, b, &secretary_id(db)?, "secretary")?.is_none() {
                        self.summarize(db, None, "secretary_unavailable")?;
                    }
                }
            } else {
                return conflict("stale_meeting_stage");
            }
        }
        Ok(json!({"state":"recorded","phase":self.phase,"minutes":self.minutes}))
    }
}

pub(in crate::store::work) fn claim(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    t: Task,
) -> Result<ControlOutcome> {
    let uid = knowledge::uid(db, &p.name)?;
    let mut m = Meeting::load(db, &uid, &t.meeting)?;
    let gate = admission::Gate::load(db, &p.name, b)?;
    if !gate.meeting(b, &m.goal, m.targets.keys()) {
        return Ok(ControlOutcome::plain(Value::Null));
    }
    if !m.valid_authority(db, b)? || !m.targets_match(b) || m.expired() {
        return conflict("meeting_changed");
    }
    if t.stage == "summary" && t.runtime.is_none() {
        m.summarize(db, None, "secretary_unavailable")?;
        m.save(db)?;
        return Ok(super::notify(&p.name, json!({"meeting_updated":true})));
    }
    let (version, seat) = t
        .runtime
        .as_ref()
        .ok_or_else(|| Error::Conflict("meeting_host_unavailable".into()))?;
    seat.available(db)?;
    let run = mint_random_hex(16)?;
    let brief = m.brief(db, &t.cell, t.stage, &t.owner, &t.role)?;
    let job = json!({"run":run,"owner":t.owner,"order_id":t.cell,"project":p.name,
        "instance":uid,"seat":seat,"service_version":version,"meeting":brief,"deadline_ms":m.deadline_ms});
    db.execute(
        "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES(?,?,?,?,?)",
        params![run, p.name, t.owner, t.cell, now_ms()],
    )?;
    db.execute(
        "INSERT INTO meeting_runs VALUES(?,?,?,?,?,?,?,?,NULL)",
        params![run, uid, m.id, t.cell, m.round, t.stage, t.owner, m.material],
    )?;
    environment::claim(db, p, &job)?;
    m.event(
        db,
        &t.owner,
        "claim",
        &json!({"run":run,"cell":t.cell,"stage":t.stage,"material":m.material}),
    )?;
    m.save(db)?;
    b.version += 1;
    b.save(db, &p.name)?;
    Ok(ControlOutcome::plain(job))
}

struct Attempt {
    uid: String,
    id: String,
    cell: String,
    round: u32,
    stage: String,
    owner: String,
    material: i64,
    receipt: Option<Value>,
}
fn attempt(db: &Connection, run: &str) -> Result<Option<Attempt>> {
    Ok(db.query_row("SELECT uid,meeting,cell,round,stage,owner,material,receipt FROM meeting_runs WHERE run=?",
        [run],|row|Ok(Attempt{uid:row.get(0)?,id:row.get(1)?,cell:row.get(2)?,round:row.get(3)?,
            stage:row.get(4)?,owner:row.get(5)?,material:row.get(6)?,
            receipt:row.get::<_,Option<String>>(7)?.map(stored_json).transpose()?})).optional()?)
}

pub(in crate::store::work) fn active(db: &Connection, run: &str) -> Result<Option<bool>> {
    let Some(t) = attempt(db, run)? else {
        return Ok(None);
    };
    if t.receipt.is_some() {
        return Ok(Some(false));
    }
    let m = Meeting::load(db, &t.uid, &t.id)?;
    let Some(p) = Store::query_project(db, &m.project)? else {
        return Ok(Some(false));
    };
    let b = Board::load(db, &p)?;
    Ok(Some(
        matches!(p.status.as_str(), "active" | "paused")
            && !m.terminal()
            && m.round == t.round
            && !m.expired()
            && m.valid_authority(db, &b)?
            && m.targets_match(&b)
            && !m.input_blocked(&b)
            && (!matches!(t.stage.as_str(), "summary" | "review") || t.material == m.material),
    ))
}

pub(in crate::store::work) fn stage(
    db: &Connection,
    run: &str,
    result: &Value,
) -> Result<Option<ControlOutcome>> {
    if attempt(db, run)?.is_none() {
        return Ok(None);
    }
    let previous: Option<String> =
        db.query_row("SELECT result FROM work_runs WHERE id=?", [run], |row| {
            row.get(0)
        })?;
    if let Some(prior) = previous {
        if decode::<Value>(prior)? != *result {
            return conflict("meeting_reply_conflict");
        }
    } else {
        let reply = if result.to_string().len() > 32768 {
            json!({"error":"meeting_reply_too_large"})
        } else {
            result.clone()
        };
        let n = db.execute(
            "UPDATE work_runs SET result=? WHERE id=? AND ended_ms IS NULL AND result IS NULL",
            params![reply.to_string(), run],
        )?;
        if n != 1 {
            return conflict("stale_run");
        }
    }
    Ok(Some(ControlOutcome::plain(json!({"run":run}))))
}

// Only claims carrying the send protocol can prove that a lack of
// sent_ms means "not sent". Older clients had no such intent marker.
fn recover_attempt(
    db: &Connection,
    m: &mut Meeting,
    t: &Attempt,
    run: &str,
    reply: &Value,
    error: &str,
) -> Result<Value> {
    // An invalidated reply cannot establish that the host had no effect.
    // Only a durable pre-send marker permits replacing this attempt freely.
    let blocked = error == relation::required::BLOCKED;
    let interrupted = blocked || reply["error"].is_string();
    let unsent = interrupted
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_environments WHERE run=? AND
            claim->>'$.meeting.send_protocol'=1 AND host->>'sent_ms' IS NULL AND session IS NULL)",
            [run],
            |r| r.get::<_, bool>(0),
        )?;
    if blocked && unsent {
        return Ok(json!({"state":"stale","reason":error}));
    }
    let key = format!("{}/{}", t.cell, t.stage);
    if unsent && !m.recovery_due.contains_key(&key) {
        let due = now_ms() + 1_000;
        m.recovery_due.insert(key, due);
        let retry = json!({"state":"retrying","reason":"meeting_not_sent","run":run,"stage":t.stage,"retry_ms":due});
        m.event(db, &t.owner, "retry_scheduled", &retry)?;
        return Ok(retry);
    }
    let reason = if unsent {
        "participant_unavailable"
    } else if interrupted {
        m.unconfirmed.insert(run.into());
        "meeting_receipt_check_required"
    } else {
        error
    };
    if let Some(cell) = m.cells.iter_mut().find(|c| c.id == t.cell) {
        cell.failed = Some(run.into());
    }
    m.event(
        db,
        &t.owner,
        "failed",
        &json!({"run":run,"stage":t.stage,"reason":reason}),
    )?;
    if t.stage == "review" || (blocked && t.stage == "summary") {
        m.stop(db, reason)?;
    }
    Ok(json!({"state":"failed","reason":reason}))
}

pub(in crate::store::work) fn finish(db: &Connection, run: &str) -> Result<Option<ControlOutcome>> {
    let Some(t) = attempt(db, run)? else {
        return Ok(None);
    };
    if let Some(receipt) = t.receipt {
        return Ok(Some(ControlOutcome::plain(receipt)));
    }
    let raw: String = db
        .query_row(
            "SELECT result FROM work_runs WHERE id=? AND ended_ms IS NULL AND result IS NOT NULL",
            [run],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("meeting_reply_not_staged".into()))?;
    let reply: Value = decode(raw)?;
    let mut m = Meeting::load(db, &t.uid, &t.id)?;
    let p = Store::query_project(db, &m.project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut b = Board::load(db, &p)?;
    let mut receipt = if m.terminal()
        || t.round != m.round
        || !m.valid_authority(db, &b)?
        || !m.targets_match(&b)
        || matches!(p.status.as_str(), "deleted" | "aborted")
    {
        reconcile(db, &p, &mut b)?;
        json!({"state":"stale"})
    } else if m.input_blocked(&b) {
        let receipt = recover_attempt(db, &mut m, &t, run, &reply, relation::required::BLOCKED)?;
        m.save(db)?;
        receipt
    } else if m.expired() {
        m.stop(db, "user_deadline")?;
        m.save(db)?;
        json!({"state":"timed_out"})
    } else {
        db.execute_batch("SAVEPOINT meeting_reply")?;
        let mut next = m.clone();
        let mut board = b.clone();
        let result = next.accept(
            db,
            &mut board,
            Submission {
                owner: &t.owner,
                cell: &t.cell,
                stage: &t.stage,
                material: t.material,
                source: json!({"run":run}),
            },
            &reply,
        );
        let receipt = match result {
            Ok(receipt) => {
                next.recovery_due.remove(&format!("{}/{}", t.cell, t.stage));
                m = next;
                b = board;
                receipt
            }
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(err) => {
                db.execute_batch("ROLLBACK TO meeting_reply")?;
                recover_attempt(db, &mut m, &t, run, &reply, err.code())?
            }
        };
        db.execute_batch("RELEASE meeting_reply")?;
        m.save(db)?;
        receipt
    };
    receipt["run"] = json!(run);
    receipt["meeting_id"] = json!(t.id);
    receipt["round"] = json!(t.round);
    receipt["stage"] = json!(t.stage);
    b.promote_runtime(&t.owner, run, &mut receipt);
    b.version += 1;
    receipt["version"] = json!(b.version);
    db.execute(
        "UPDATE meeting_runs SET receipt=? WHERE run=? AND receipt IS NULL",
        params![receipt.to_string(), run],
    )?;
    db.execute(
        "UPDATE work_runs SET ended_ms=? WHERE id=? AND ended_ms IS NULL",
        params![now_ms(), run],
    )?;
    b.save(db, &p.name)?;
    Ok(Some(super::notify(&p.name, receipt)))
}

// A single timer is armed from the earliest live deadline. The scheduler
// recomputes it on a committed change, never by scanning in a sleep loop.
pub(in crate::store::work) fn deadline(db: &Connection) -> Result<ControlOutcome> {
    let t:Option<i64>=db.query_row("SELECT min(due_ms) FROM (
        SELECT min(m.due_ms) AS due_ms FROM requirement_meetings m JOIN project_instances i ON i.uid=m.uid
        JOIN projects p ON p.name=i.project WHERE m.due_ms IS NOT NULL AND p.status IN ('active','paused')
)",[],|r|r.get(0))?;
    Ok(ControlOutcome::plain(json!(
        t.map(|v| v.saturating_sub(now_ms()).max(0))
    )))
}
pub(in crate::store::work) fn expire(db: &mut Connection) -> Result<ControlOutcome> {
    let tx = db.transaction()?;
    let now = now_ms();
    let mut st=tx.prepare("SELECT DISTINCT i.project FROM requirement_meetings m JOIN project_instances i ON i.uid=m.uid
        JOIN projects p ON p.name=i.project WHERE m.due_ms<=?1 AND p.status IN ('active','paused')
")?;
    let projects = st
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    drop(st);
    let mut out = ControlOutcome::plain(json!({}));
    for project in projects {
        let Some(p) = Store::query_project(&tx, &project)? else {
            continue;
        };
        let uid = knowledge::uid(&tx, &project)?;
        let mut b = Board::load(&tx, &p)?;
        let mut updated = reconcile(&tx, &p, &mut b)?;
        for id in open_ids(&tx, &uid)? {
            let mut m = Meeting::load(&tx, &uid, &id)?;
            let mut woke = false;
            for at in m
                .recovery_due
                .values_mut()
                .filter(|at| **at > 0 && **at <= now)
            {
                *at = 0;
                woke = true;
            }
            if woke {
                m.save(&tx)?;
                updated = true;
            }
            if m.phase != WaitingUser
                && m.stopped.is_none()
                && m.deadline_ms.is_some_and(|t| t <= now)
            {
                m.stop(&tx, "user_deadline")?;
                m.save(&tx)?;
                updated = true;
            }
        }
        if updated {
            b.version += 1;
            b.save(&tx, &project)?;
            out.events
                .extend(super::notify(&project, Value::Null).events);
        }
    }
    tx.commit()?;
    Ok(out)
}

pub(in crate::store::work) fn recover(db: &mut Connection) -> Result<()> {
    let tx = db.transaction()?;
    // A restored mailbox has already retired the prior manager epoch.
    // Reconcile even a waiting meeting with no live attempt or imminent timer.
    manager_changed(&tx)?;
    let mut st = tx.prepare(
        "SELECT r.run FROM meeting_runs r JOIN work_runs w ON w.id=r.run
        WHERE w.ended_ms IS NULL ORDER BY w.rowid",
    )?;
    let runs = st
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    drop(st);
    for run in runs {
        tx.execute(
            "UPDATE work_runs SET result=? WHERE id=? AND result IS NULL",
            params![json!({"error":"interrupted"}).to_string(), run],
        )?;
        // Group ownership survives a restart. Return this staged Run to the
        // scheduler until all members of its previous writer group are gone.
        let draining: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_environments WHERE run=? AND host->>'_group'>1)",
            [&run],
            |r| r.get(0),
        )?;
        if !draining {
            finish(&tx, &run)?;
        }
    }
    tx.commit()?;
    Ok(())
}
