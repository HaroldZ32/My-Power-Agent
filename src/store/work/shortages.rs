//! Only the active Leader's run can request a shortage. The wait is
//! orthogonal to other board blockers and survives a restart or partial fill.
use super::*;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "staffing_needs")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE staffing_needs(
        uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
        id TEXT NOT NULL,signature TEXT NOT NULL,goal TEXT NOT NULL,state TEXT NOT NULL,body TEXT NOT NULL,
        created_ms INTEGER NOT NULL,updated_ms INTEGER NOT NULL,PRIMARY KEY(uid,id));
        CREATE INDEX staffing_queue ON staffing_needs(uid,state,created_ms);
        CREATE INDEX staffing_gap ON staffing_needs(uid,signature);")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::NEEDS_WRITER],
    )?;
    tx.commit()
}

#[derive(Serialize, Deserialize, Clone)]
struct Need {
    id: String,
    instance: String,
    goal: String,
    revision: String,
    affected: BTreeMap<String, String>,
    requested_by: String,
    appointment: Option<String>,
    run: String,
    role: String,
    count: usize,
    remaining: usize,
    reason: String,
    priority: String,
    state: String,
    version: i64,
    added: Vec<String>,
    assignments: BTreeMap<String, String>,
}

fn revision(order: &Order) -> String {
    meetings::requirement(order)["revision"]
        .as_str()
        .unwrap()
        .to_owned()
}
impl Need {
    fn read(db: &Connection, uid: &str, id: &str) -> Result<Self> {
        decode(
            db.query_row(
                "SELECT body FROM staffing_needs WHERE uid=? AND id=?",
                params![uid, id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound("unknown_staffing_need".into()))?,
        )
    }
    fn public(&self) -> Value {
        json!({"id":self.id,"instance":self.instance,"goal":self.goal,"revision":self.revision,
            "affected":self.affected.keys().collect::<Vec<_>>(),"requested_by":self.requested_by,
            "role":self.role,"count":self.count,"remaining":self.remaining,"reason":self.reason,
            "priority":self.priority,"state":self.state,"version":self.version,"added":self.added})
    }
    fn valid(&self, b: &Board) -> bool {
        b.enabled
            && b.leader(&self.requested_by)
            && b.appointments.get(&self.requested_by) == self.appointment.as_ref()
            && self.affected.iter().all(|(id, rev)| {
                b.orders.iter().any(|o| {
                    o.id == *id
                        && !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED")
                        && o.staffing_waits.contains(&self.id)
                        && revision(o) == *rev
                        && (id == &self.goal || o.parent.as_deref() == Some(&self.goal))
                })
            })
    }
    fn announce(&self, db: &Connection, project: &str, event: &str) -> Result<()> {
        let scope = json!({"instance":self.instance,"project":project,"matter_id":self.id,"revision":self.version});
        let body = json!({"event":event,"need":self.public()});
        secretary::staffing_message(db, &scope, "secretary", "staffing", &body, now_ms())?;
        Ok(())
    }
    fn persist(&mut self, db: &Connection, project: &str, b: &mut Board) -> Result<()> {
        self.version += 1;
        let n=db.execute("UPDATE staffing_needs SET state=?,body=?,updated_ms=? WHERE uid=? AND id=? AND state IN ('open','partial')",
            params![self.state,json!(self).to_string(),now_ms(),self.instance,self.id])?;
        if n != 1 {
            return conflict("stale_staffing_need");
        }
        if self.state != "partial" {
            for o in &mut b.orders {
                if o.staffing_waits.remove(&self.id) {
                    // A hold gates future claims. An in-flight child must
                    // still match its immutable snapshot assignment.
                    if o.run.is_none() {
                        o.version += 1;
                    }
                    if o.id == self.goal {
                        o.staffing_result = Some(self.public());
                    }
                }
            }
            self.announce(db, project, &self.state)?;
        }
        Ok(())
    }
}

pub(super) fn list(db: &Connection, uid: &str) -> Result<Vec<Value>> {
    let mut st=db.prepare("SELECT body FROM staffing_needs WHERE uid=? AND state IN ('open','partial') ORDER BY created_ms,id")?;
    let mut rows = st.query([uid])?;
    let mut needs = vec![];
    while let Some(row) = rows.next()? {
        needs.push(decode::<Need>(row.get(0)?)?.public())
    }
    needs.sort_by_key(|r| match r["priority"].as_str() {
        Some("high") => 0,
        Some("normal") => 1,
        _ => 2,
    });
    Ok(needs)
}

pub(super) fn request(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    id: &str,
    run: &str,
    r: &Value,
) -> Result<()> {
    // Snapshot metadata was attached by the store after the isolated
    // host stopped. It has no bearing on the requested seats.
    let mut spec = r.clone();
    if p.snapshot_id.is_some() {
        for key in ["snapshot_id", "artifact_id", "_changed_paths"] {
            spec.as_object_mut().unwrap().remove(key);
        }
    }
    models::check_fields(
        &spec,
        &[
            "action", "role", "count", "priority", "reason", "affected", "handoff",
        ],
    )?;
    let i = b.index(id)?;
    let root = &b.orders[i];
    // finish_work checked and detached this exact run in the same transaction.
    // Rework retains the last delivery as evidence for the next attempt.
    if !b.enabled
        || !b.leader(actor)
        || !root.owned_by(actor)
        || root.parent.is_some()
        || root.state != "RUNNING"
        || root.delivery_run.as_deref() == Some(run)
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs WHERE id=? AND project=? AND owner=?
              AND order_id=? AND ended_ms IS NULL AND result IS NOT NULL)",
            params![run, p.name, actor, id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return conflict("staffing_requires_current_leader_run");
    }
    let role = field(r, "role")?;
    let priority = field(r, "priority")?;
    let count = usize::try_from(integer(
        r.get("count"),
        1,
        i64::MAX,
        "invalid_staffing_count",
    )?)
    .map_err(|_| Error::Request("invalid_staffing_count".into()))?;
    let reason = field(r, "reason")?;
    if !matches!(
        role,
        "member" | "developer" | "tester" | "reviewer" | "documentation"
    ) || !matches!(priority, "high" | "normal" | "low")
        || reason.len() > 1024
        || reason.chars().any(char::is_control)
    {
        return invalid("invalid_staffing_request");
    }
    let ids: Vec<String> = serde_json::from_value(r.get("affected").cloned().unwrap_or(json!([])))
        .map_err(|_| Error::Request("invalid_staffing_targets".into()))?;
    if ids.len() > 128 {
        return invalid("too_many_staffing_targets");
    }
    let rev = revision(root);
    let mut affected = BTreeMap::from([(id.to_owned(), rev.clone())]);
    for child in ids {
        let o = &b.orders[b.index(&child)?];
        if o.parent.as_deref() != Some(id)
            || matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED" | "SUBMITTED")
            || affected.insert(child, revision(o)).is_some()
        {
            return invalid("invalid_staffing_targets");
        }
    }
    let uid = knowledge::uid(db, &p.name)?;
    // A paraphrase or a changed count must not turn a refusal into
    // another prompt for the same role on the same requirements.
    let signature = sha256_hex(&json!([id, actor, role, affected]).to_string());
    let past:Option<String>=db.query_row("SELECT body FROM staffing_needs WHERE uid=? AND signature=? AND state!='stale' ORDER BY rowid DESC LIMIT 1",
        params![uid,signature], |r|r.get(0)).optional()?;
    if let Some(raw) = past {
        let old: Need = decode(raw)?;
        if old.state != "filled"
            || old
                .assignments
                .iter()
                .all(|(a, k)| b.appointments.get(a) == Some(k))
        {
            let o = &mut b.orders[i];
            o.state = "WAITING".into();
            o.note="Review the prior staffing decision with the user before requesting the same role again.".into();
            o.staffing_result = Some(old.public());
            o.pending = false;
            o.version += 1;
            return Ok(());
        }
    }
    let need = Need {
        id: format!("SR-{}", mint_random_hex(10)?),
        instance: uid,
        goal: id.into(),
        revision: rev,
        affected,
        requested_by: actor.into(),
        appointment: b.appointments.get(actor).cloned(),
        run: run.into(),
        role: role.into(),
        count,
        remaining: count,
        reason: reason.into(),
        priority: priority.into(),
        state: "open".into(),
        version: 1,
        added: vec![],
        assignments: BTreeMap::new(),
    };
    let now = now_ms();
    db.execute(
        "INSERT INTO staffing_needs VALUES(?,?,?,?,?,?,?7,?7)",
        params![
            need.instance,
            need.id,
            signature,
            id,
            need.state,
            json!(need).to_string(),
            now
        ],
    )?;
    for o in &mut b.orders {
        if need.affected.contains_key(&o.id) {
            o.staffing_waits.insert(need.id.clone());
            if o.id == id {
                o.state = "READY".into();
                o.pending = false;
                o.staffing_result = None;
            }
            if o.run.is_none() {
                o.version += 1;
            }
        }
    }
    secretary::admit_delegation(db, p, b, &need.public())?;
    need.announce(db, &p.name, "requested")
}

pub(super) fn reconcile(db: &Connection, project: &str, b: &mut Board) -> Result<()> {
    let uid = knowledge::uid(db, project)?;
    let waits: BTreeSet<_> = b
        .orders
        .iter()
        .flat_map(|o| o.staffing_waits.iter().cloned())
        .collect();
    for id in waits {
        let mut need = Need::read(db, &uid, &id)?;
        if !need.valid(b) {
            need.state = "stale".into();
            need.persist(db, project, b)?;
        } else {
            let old = need.added.len();
            need.added.retain(|a| {
                b.appointments
                    .get(a)
                    .is_some_and(|k| need.assignments.get(a) == Some(k))
            });
            if old != need.added.len() {
                need.remaining = need.count - need.added.len();
                need.assignments.retain(|a, _| need.added.contains(a));
                need.state = "partial".into();
                need.persist(db, project, b)?;
            }
        }
    }
    Ok(())
}

pub(super) fn review(db: &Connection, b: &Board, uid: &str, id: &str) -> Result<Value> {
    let need = Need::read(db, uid, id)?;
    if !matches!(need.state.as_str(), "open" | "partial") || !need.valid(b) {
        return conflict("stale_staffing_need");
    }
    Ok(need.public())
}

pub(super) fn settle(
    db: &Connection,
    project: &str,
    b: &mut Board,
    effect: &mut Value,
) -> Result<()> {
    let r = &effect["need"];
    let mut need = Need::read(db, field(r, "instance")?, field(r, "id")?)?;
    if &need.public() != r || !need.valid(b) {
        return conflict("stale_staffing_need");
    }
    if effect["kind"] == "decline" {
        need.state = "declined".into();
    } else {
        let add: Vec<String> = decode(effect["added"].to_string())?;
        if add.is_empty() || add.len() > need.remaining {
            return invalid("invalid_staffing_count");
        }
        for agent in add {
            let assignment = b
                .appointments
                .get(&agent)
                .ok_or_else(|| Error::Conflict("missing_appointment".into()))?;
            if need
                .assignments
                .insert(agent.clone(), assignment.clone())
                .is_some()
            {
                return conflict("duplicate_staffing_addition");
            }
            need.added.push(agent);
            need.remaining -= 1;
        }
        need.state = if need.remaining == 0 {
            "filled"
        } else {
            "partial"
        }
        .into();
    }
    need.persist(db, project, b)?;
    effect["need"] = need.public();
    Ok(())
}
