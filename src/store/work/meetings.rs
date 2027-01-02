//! A requirement discussion belongs to a project instance and an immutable
//! set of assignments. Each round collects attendance before any opinion.
//! Neither the ordinary work queue nor the resident channel owns its replies.
use super::*;
use rusqlite::Transaction;
mod agenda;
mod archive;
pub(super) mod chat;
mod execution;
mod progress;
mod questions;
mod receipt;
pub(in crate::store) mod resident;
mod roster;
pub(super) use agenda::migrate;
pub(super) use execution::{active, candidate, claim, deadline, expire, finish, recover, stage};
pub(super) use progress::{assignment_hold, Hold};
pub(super) use roster::{manager_changed, reconcile};

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "requirement_meetings")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(include_str!("meetings/schema.sql"))?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::MEETING_WRITER; 2],
    )?;
    tx.commit()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Phase {
    Preparing,
    Exchange,
    Review,
    WaitingUser,
    Finalizing,
    Closed,
    Cancelled,
}
use Phase::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Policy {
    enabled: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self { enabled: true }
    }
}
impl Policy {
    fn get(db: &Connection, uid: &str) -> Result<Self> {
        db.query_row("SELECT body FROM meeting_policy WHERE uid=?", [uid], |r| {
            r.get(0)
        })
        .optional()?
        .map(decode)
        .transpose()
        .map(Option::unwrap_or_default)
    }
    fn input(v: &Value) -> Result<Self> {
        check_fields(v, &["enabled"])?;
        if !v["enabled"].is_boolean() {
            return invalid("invalid_meeting_policy");
        }
        decode(v.to_string())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Appointment {
    agent: String,
    epoch: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Question {
    question_id: String,
    revision: i64,
    text: String,
    options: Vec<String>,
    impact: String,
    required: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    legacy_review: bool,
    invitation: Option<i64>,
    decision: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Cell {
    id: String,
    agent: String,
    role: String,
    appointment: String,
    ready: Option<i64>,
    opinion: Option<i64>,
    failed: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Meeting {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    resident: bool,
    #[serde(default)]
    display_names: BTreeMap<String, String>,
    id: String,
    instance: String,
    project: String,
    goal: String,
    initiator: String,
    topic: String,
    leader: String,
    manager: Option<Appointment>,
    previous: Option<String>,
    targets: BTreeMap<String, Value>,
    cells: Vec<Cell>,
    phase: Phase,
    round: u32,
    focus: String,
    focus_agent: Option<String>,
    previous_sources: Vec<i64>,
    policy: Policy,
    #[serde(default)]
    coordination: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    recovery_due: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    unconfirmed: BTreeSet<String>,
    #[serde(default)]
    proposal: Option<String>,
    #[serde(default, rename = "user_deadline_ms")]
    deadline_ms: Option<i64>,
    question: Question,
    reserved: bool,
    material: i64,
    revision: i64,
    inputs: Vec<i64>,
    draft: Option<Value>,
    review: Option<Value>,
    stopped: Option<String>,
    cancelled_for: Option<String>,
    redirect: Option<String>,
    minutes: Option<i64>,
    created_ms: i64,
    updated_ms: i64,
}

fn check_fields(r: &Value, fields: &[&str]) -> Result<()> {
    if r.as_object()
        .is_none_or(|m| m.keys().any(|key| !fields.contains(&key.as_str())))
    {
        return invalid("invalid_meeting_fields");
    }
    Ok(())
}

// The per-field limit is a JSON Schema maxLength (Unicode scalar values).
// Do not pass prose through field(), whose byte cap is for protocol fields.
// The host reply and request envelopes retain their independent byte limits.
pub(super) fn label(r: &Value, key: &str, max: usize) -> Result<String> {
    Ok(checked_text(&r[key], key, max)?.to_owned())
}

fn checked_text<'a>(value: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    let s = value
        .as_str()
        .filter(|v| !v.trim().is_empty() && !v.contains('\0'))
        .ok_or_else(|| Error::Request(format!("invalid_{key}")))?;
    if s.chars().count() > max
        || s.chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return invalid("invalid_meeting_text");
    }
    Ok(s)
}

pub(super) fn requirement(o: &Order) -> Value {
    let body = json!({"outcome":o.outcome,"scope":o.scope,"acceptance":o.acceptance,
        "write_paths":o.write_paths,"inputs":o.depends_on,"baseline":o.input_baseline});
    json!({"order":o.id,"revision":sha256_hex(&body.to_string()),"requirement":body})
}

impl Meeting {
    fn load(db: &Connection, uid: &str, id: &str) -> Result<Self> {
        let raw = db
            .query_row(
                "SELECT body FROM requirement_meetings WHERE uid=? AND id=?",
                [uid, id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound("meeting_not_found".into()))?;
        decode(raw)
    }
    fn terminal(&self) -> bool {
        matches!(self.phase, Closed | Cancelled)
    }
    fn save(&mut self, db: &Connection) -> Result<()> {
        self.revision += 1;
        self.updated_ms = now_ms();
        let mut due = (!self.terminal() && self.phase != WaitingUser && self.stopped.is_none())
            .then_some(self.deadline_ms)
            .flatten();
        if !self.terminal() {
            if let Some(at) = self.recovery_due.values().copied().filter(|t| *t > 0).min() {
                due = Some(due.unwrap_or(i64::MAX).min(at));
            }
        }
        if let Some(until) = self.manager.as_ref().and_then(|m| m.expires_ms) {
            if !self.terminal() {
                due = Some(due.unwrap_or(i64::MAX).min(until));
            }
        }
        db.execute("INSERT INTO requirement_meetings VALUES(?,?,?,?,?,?,?,?)
            ON CONFLICT(uid,id) DO UPDATE SET phase=excluded.phase,due_ms=excluded.due_ms,body=excluded.body,updated_ms=excluded.updated_ms",
            params![self.instance,self.id,self.goal,json!(self.phase).as_str(),due,json!(self).to_string(),self.created_ms,self.updated_ms])?;
        Ok(())
    }
    fn event(&self, db: &Connection, actor: &str, kind: &str, body: &Value) -> Result<i64> {
        db.execute(
            "INSERT INTO meeting_events(uid,meeting,round,actor,kind,body,created_ms)
            VALUES(?,?,?,?,?,?,?)",
            params![
                self.instance,
                self.id,
                self.round,
                actor,
                kind,
                body.to_string(),
                now_ms()
            ],
        )?;
        Ok(db.last_insert_rowid())
    }
    fn source(&self, db: &Connection, seq: i64) -> Result<Value> {
        db.query_row("SELECT seq,round,actor,kind,body,created_ms FROM meeting_events WHERE uid=? AND meeting=? AND seq=?",
            params![self.instance,self.id,seq],source_row).optional()?.ok_or_else(||Error::Request("unknown_meeting_source".into()))
    }
    fn failures(&self) -> Vec<Value> {
        let mut rows: Vec<Value> = self
            .cells
            .iter()
            .filter_map(|c| {
                c.failed
                    .as_ref()
                    .map(|run| json!({"agent":c.agent,"role":c.role,"run":run}))
            })
            .collect();
        for run in &self.unconfirmed {
            if !rows.iter().any(|r| r["run"] == *run) {
                rows.push(json!({"agent":self.chair(),"role":self.chair_role(),"run":run}));
            }
        }
        rows
    }
    fn card(&self) -> Value {
        let pending = self
            .cells
            .iter()
            .filter(|c| match self.phase {
                Preparing => c.ready.is_none(),
                Exchange => c.opinion.is_none(),
                _ => false,
            })
            .map(|c| &c.agent)
            .collect::<Vec<_>>();
        json!({"meeting_id":self.id,"goal":self.goal,"instance":self.instance,"project":self.project,
            "topic":self.topic,"round":self.round,"revision":self.revision,"phase":self.phase,
            "leader":self.leader,"manager":self.manager,"participants":self.cells.len(),"display_names":self.display_names,
            "ready":self.cells.iter().filter(|c|c.ready.is_some()).count(),
            "opinions":self.cells.iter().filter(|c|c.opinion.is_some()).count(),"waiting_for":pending,
            "failures":self.failures(),
            "reconciliation":self.unconfirmed,"retry_ms":self.recovery_due.values().filter(|t|**t>0).min(),
            "question":self.question,"focus":self.focus,"focus_agent":self.focus_agent,"stopped":self.stopped,
            "previous":self.previous,"redirect":self.redirect,"minutes":self.minutes,"decision_owner":self.chair(),"proposal":self.proposal,
            "policy":self.policy,"deadline_ms":self.deadline_ms,"created_ms":self.created_ms,"updated_ms":self.updated_ms,
            "next":self.next_step(),"cancelled_for":self.cancelled_for,"draft_ready":self.draft.is_some()})
    }
    pub(super) fn is_reopenable_cancelled(&self) -> bool {
        self.phase == Cancelled
            && self.redirect.is_none()
            && self.minutes.is_none()
            && !matches!(
                self.cancelled_for.as_deref(),
                Some("goal_cancelled" | "project_deleted")
            )
    }
    fn next_step(&self) -> &'static str {
        if self.is_reopenable_cancelled() {
            return "reopen_or_resolve";
        }
        if self.terminal() {
            return "archive";
        }
        if self.stopped.is_some() || self.cells.iter().any(|c| c.failed.is_some()) {
            return "verify_or_resume_meeting";
        }
        match self.phase {
            Preparing => "ready",
            Exchange => "opinion",
            Review if self.draft.is_none() => "summary",
            Review if self.coordination => "manager_review",
            Review => "leader_review",
            WaitingUser if self.question.legacy_review => "review_legacy_invitation",
            WaitingUser => "decision",
            Finalizing => "archive",
            _ => "done",
        }
    }
    pub(super) fn responsible_actor(&self) -> Value {
        if self.phase == Closed {
            return json!({
                "role": "leader",
                "agents": [&self.leader],
                "step": "goal_queue_resumes",
            });
        }
        if self.phase == Cancelled {
            if self.redirect.is_some() {
                return json!({
                    "role": "replacement_meeting",
                    "agents": [],
                    "step": "replaced",
                });
            }
            if !self.is_reopenable_cancelled() {
                return json!({
                    "role": "none",
                    "agents": [],
                    "step": "archive",
                });
            }
            return json!({
                "role": "user_or_leader",
                "agents": ["0", &self.leader],
                "step": "reopen_or_resolve",
            });
        }
        if self.stopped.is_some() || self.cells.iter().any(|c| c.failed.is_some()) {
            return json!({
                "role": self.chair_role(),
                "agents": [self.chair()],
                "step": "verify_or_resume_meeting",
            });
        }
        match self.phase {
            Preparing => {
                let waiting: Vec<&str> = self
                    .cells
                    .iter()
                    .filter(|c| c.ready.is_none())
                    .map(|c| c.agent.as_str())
                    .collect();
                json!({
                    "role": "participants",
                    "agents": waiting,
                    "step": "ready",
                })
            }
            Exchange => {
                let waiting: Vec<&str> = self
                    .cells
                    .iter()
                    .filter(|c| c.opinion.is_none())
                    .map(|c| c.agent.as_str())
                    .collect();
                json!({
                    "role": "participants",
                    "agents": waiting,
                    "step": "opinion",
                })
            }
            Review if self.draft.is_none() => json!({
                "role": "secretary",
                "agents": ["secretary"],
                "step": "summary",
            }),
            Review => json!({
                "role": self.chair_role(),
                "agents": [self.chair()],
                "step": self.next_step(),
            }),
            WaitingUser => json!({
                "role": "user",
                "agents": ["0"],
                "step": self.next_step(),
            }),
            Finalizing => json!({
                "role": "secretary",
                "agents": ["secretary"],
                "step": "archive",
            }),
            _ => json!({
                "role": "none",
                "agents": [],
                "step": "done",
            }),
        }
    }
}

fn source_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"seq":row.get::<_,i64>(0)?,"round":row.get::<_,u32>(1)?,"actor":row.get::<_,String>(2)?,
        "kind":row.get::<_,String>(3)?,"body":stored_json(row.get(4)?)?,"created_ms":row.get::<_,i64>(5)?}),
    )
}

fn open_ids(db: &Connection, uid: &str) -> Result<Vec<String>> {
    let mut st=db.prepare("SELECT id FROM requirement_meetings WHERE uid=? AND phase NOT IN ('CLOSED','CANCELLED') ORDER BY created_ms,id")?;
    let items = st
        .query_map([uid], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(items)
}

mod api;
pub(super) use api::{hide, request};

fn notify(project: &str, value: Value) -> ControlOutcome {
    // Both the scheduler and the project conversation consume work_changed.
    // A broadcast conveys no authority, transcript or private decision.
    changed(project, value)
}

pub(super) fn requested(r: &Value) -> Result<bool> {
    match r.get("meeting_when") {
        Some(_) if r.get("meeting_first").is_some() => invalid("conflicting_meeting_fields"),
        Some(v) if v == "before_work" => Ok(true),
        Some(v) if v == "none" || v == "after_work" => Ok(false),
        Some(_) => invalid("invalid_meeting_when"),
        None => flag(r, "meeting_first"),
    }
}

pub(super) fn reservation(r: &Value) -> Result<Option<bool>> {
    if r.get("meeting_decision").is_some() && r.get("reserve_decision").is_some() {
        return invalid("conflicting_meeting_fields");
    }
    ["meeting_decision", "reserve_decision"]
        .iter()
        .find(|k| r.get(**k).is_some())
        .map(|k| flag(r, k))
        .transpose()
}

/// Start the requested post-work discussion only with real material from the
/// submitting Leader. The submission and its acceptance lock commit together.
pub(super) fn after_submit(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    r: &Value,
) -> Result<()> {
    let id = field(r, "id")?;
    let o = &b.orders[b.index(id)?];
    if !o.meeting_after || o.state != "SUBMITTED" {
        return Ok(());
    }
    let mut spec = r["meeting"].clone();
    if !spec.is_object() || !b.leader(actor) || o.parent.is_some() {
        return invalid("meeting_agenda_required");
    }
    check_fields(
        &spec,
        &[
            "topic",
            "question",
            "impact",
            "options",
            "participants",
            "kind",
            "include_manager",
        ],
    )?;
    spec["goal"] = json!(id);
    let mut m = Meeting::new(db, p, b, actor, &spec, None)?;
    m.open(db, b)
}

pub(super) fn preserve_held_reply(
    o: &mut Order,
    actor: &str,
    run: &str,
    reply: &Value,
) -> Result<bool> {
    if !o.meeting_waits.is_empty() {
        // A user requested discussion while this engineering run was live.
        // Preserve its captured candidate and evidence, never apply a plan
        // computed before the hold or treat a pending submission as accepted.
        match reply["action"].as_str() {
            // These requests attach independent blockers. Let their handlers
            // validate the request without allowing an attached plan through.
            Some("scope.request" | "staffing.request") if reply.get("plan").is_none() => {
                return Ok(false);
            }
            Some("submit" | "wait" | "meeting.open" | "meeting.propose") => {}
            _ => return invalid("invalid_work_reply"),
        }
        o.state = "READY".into();
        o.pending = false;
        o.result = reply["evidence"]
            .as_str()
            .map(|s| s.chars().take(4096).collect());
        o.note = "Review the prior attempt against the meeting decision before continuing.".into();
        o.handover = Some(
            json!({"author":actor,"run":run,"progress":o.result,"snapshot_id":o.snapshot_id,
            "artifact_id":o.artifact_id,"remaining":o.note}),
        );
        o.version += 1;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn leader_open(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    id: &str,
    run: &str,
    reply: &Value,
) -> Result<bool> {
    let i = b.index(id)?;
    let o = &b.orders[i];
    if reply["action"] == "meeting.propose" {
        agenda::propose(b, actor, id, run, reply)?;
        return Ok(true);
    }
    let direct = reply["action"] == "meeting.open";
    let actions = reply["actions"].as_array();
    let nested = actions.is_some_and(|a| a.iter().any(|v| v["action"] == "meeting.open"));
    if !direct && !nested {
        if o.meeting_first {
            return conflict("meeting_required");
        }
        return Ok(false);
    }
    if o.parent.is_some()
        || o.owner != actor
        || !b.leader(actor)
        || reply.get("integrate").is_some()
        || reply.get("knowledge").is_some()
        || reply.get("project_handoff").is_some()
        || (direct && reply.get("actions").is_some())
        || (nested && (reply["action"] != "wait" || actions.unwrap().len() != 1))
    {
        return invalid("invalid_meeting_action");
    }
    let mut spec = if direct {
        reply.clone()
    } else {
        reply["actions"][0].clone()
    };
    if spec.get("goal").is_some_and(|v| v != id) {
        return invalid("wrong_parent");
    }
    for k in ["snapshot_id", "artifact_id", "_changed_paths"] {
        spec.as_object_mut().unwrap().remove(k);
    }
    check_fields(
        &spec,
        &[
            "action",
            "goal",
            "topic",
            "question",
            "options",
            "impact",
            "participants",
            "kind",
            "affected",
            "include_manager",
            "proposal_id",
        ],
    )?;
    spec["goal"] = json!(id);
    let proposal = agenda::from_proposal(b, id, &mut spec)?;
    let mut meeting = Meeting::new(db, p, b, actor, &spec, None)?;
    meeting.proposal = proposal;
    if meeting.reuse(db, b)? {
        return Ok(true);
    }
    meeting.admit_child(b);
    b.orders[i].state = "READY".into();
    b.orders[i].pending = false;
    meeting.open(db, b)?;
    Ok(true)
}

pub(in crate::store) fn prepare_meeting_deletion(db: &Connection, p: &ProjectRecord) -> Result<()> {
    let uid = knowledge::uid(db, &p.name)?;
    let mut b = Board::load(db, p)?;
    for id in open_ids(db, &uid)? {
        let mut m = Meeting::load(db, &uid, &id)?;
        m.cancel(db, &mut b, "project_deleted", true)?;
    }
    // The project board is removed in the same transaction. Immutable
    // records retain their old uid, even if that project name is reused.
    db.execute("UPDATE secretary_matters SET state='cancelled',waiting_for=NULL,next_action='project_deleted',
        updated_ms=? WHERE uid=? AND id GLOB 'RM-*' AND state NOT IN ('done','cancelled')",params![now_ms(),uid])?;
    Ok(())
}
