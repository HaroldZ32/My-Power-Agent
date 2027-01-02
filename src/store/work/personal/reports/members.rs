//! A leader can refer one original child question to the local user. The
//! event itself is the durable referral. No second question, copied answer
//! or new authority for the child is created.
use super::*;

pub(super) const KIND: &str = "member_question";
const STALE: &str = "stale_child_question";

impl Fact {
    pub(super) fn question_subject(&self) -> Option<(String, String)> {
        match self.kind.as_str() {
            QUESTION => Some((self.root.clone(), self.object.clone())),
            KIND => {
                let (child, question, _): (String, String, String) =
                    serde_json::from_str(&self.object).ok()?;
                Some((child, question))
            }
            _ => None,
        }
    }
}

// Pin the affected step and both appointments. A sibling reporting back can
// advance the root or start a new leader run without changing this question.
fn reference(b: &Board, root: &Order, child: &Order) -> Option<Fact> {
    if !b.enabled
        || !root.owner_verified
        || root.parent.is_some()
        || root.merged_into.is_some()
        || !b.leader(&root.owner)
        || !b.seats.contains_key(&root.owner)
        || matches!(root.state.as_str(), "CANCELLED" | "ACCEPTED" | "SUBMITTED")
        || child.parent.as_ref() != Some(&root.id)
        || !child.owner_verified
        || !b.seats.contains_key(&child.owner)
        || child.owner == root.owner
        || child.state != "WAITING"
        || child.run.is_some()
        || child.merged_into.is_some()
        || child.meeting_review.is_some()
        || child.meeting_proposal.is_some()
        || !child.meeting_waits.is_empty()
        || !child.staffing_waits.is_empty()
        || child.reconciliation.is_some()
        || child.issue_wait
        || !child.issues.is_empty()
        || child.scope_request["status"] == "pending"
    {
        return None;
    }
    let q = child.reportable_question()?;
    let options = &q["options"];
    // Only explicit questions, including options=[] for a text response.
    if q["asked_by"] != child.owner
        || questions::options(&options["choices"], options)
            .ok()
            .as_ref()
            != Some(options)
    {
        return None;
    }
    let pin = sha256_hex(
        &json!([
            root.id,
            root.owner,
            b.owner_identity(root)?,
            b.appointments.get(&root.owner)?,
            child.id,
            child.version,
            child.owner,
            b.owner_identity(child)?,
            b.appointments.get(&child.owner)?,
            q
        ])
        .to_string(),
    );
    Some(Fact {
        root: root.id.clone(),
        kind: KIND.into(),
        object: json!([child.id, q["question_id"], pin]).to_string(),
        version: q["version"].as_u64()?,
    })
}

pub(super) fn target<'a>(b: &'a Board, f: &Fact) -> Option<&'a Order> {
    let (id, _) = f.question_subject()?;
    let root = b.orders.iter().find(|o| o.id == f.root)?;
    let child = b.orders.iter().find(|o| o.id == id)?;
    (reference(b, root, child).as_ref() == Some(f)).then_some(child)
}

fn active(db: &Connection, uid: &str, f: &Fact) -> Result<bool> {
    let version =
        i64::try_from(f.version).map_err(|_| Error::Conflict("invalid_order_version".into()))?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_events WHERE uid=? AND order_id=? AND kind=?
            AND object=? AND version=? AND audience=? AND state IN ('pending','visible','acked'))",
        params![uid, f.root, KIND, f.object, version, USER],
        |row| row.get(0),
    )?)
}

/// Expose only the current leader's own children. The private claim holds
/// the references observed at admission, not another copy of their text.
pub(in crate::store::work) fn offer(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    root: &Order,
    job: &mut Value,
) -> Result<()> {
    let uid = knowledge::uid(db, &p.name)?;
    let mut refs = Value::Null;
    for child in &b.orders {
        let Some(f) = reference(b, root, child) else {
            continue;
        };
        if refs.is_null() && audience::access(db, &uid, p, &root.id, b)?.is_none() {
            return Ok(());
        }
        let raised = active(db, &uid, &f)?;
        refs[&child.id] = json!([f.object, raised, child.version]);
    }
    if !refs.is_null() {
        job["member_questions"] = page(&job["board"], &refs);
        job["member_question_count"] = json!(refs.as_object().map_or(0, |m| m.len()));
        job["member_question_refs"] = refs;
    }
    Ok(())
}

// Never add unbounded or duplicate question text to the model's context.
fn page(view: &Value, refs: &Value) -> Value {
    let items = view["orders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let observed = &refs[o["id"].as_str()?];
            (observed[2] == o["version"]
                && observed[1].is_boolean()
                && o["state"] == "WAITING"
                && o["question_id"].is_string())
            .then(|| json!({"id":o["id"],"question_id":o["question_id"],"raised":observed[1]}))
        });
    Value::Array(items.collect())
}

pub(in crate::store::work) fn follow_page(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    root: &Order,
    claim: &Value,
    view: &mut Value,
) -> Result<()> {
    if let Some(refs) = claim.get("member_question_refs") {
        if audience::access(db, field(claim, "instance")?, p, &root.id, b)?.is_some() {
            view["member_questions"] = page(view, refs);
            view["member_question_count"] = json!(refs.as_object().map_or(0, |m| m.len()));
        }
    }
    Ok(())
}

pub(in crate::store::work) fn apply(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    run: &str,
    reply: &Value,
    action: &Value,
    enabled: bool,
) -> Result<()> {
    if !enabled {
        return conflict("question_receipts_disabled");
    }
    models::check_fields(action, &["action", "id", "question_id"])?;
    let id = field(action, "id")?;
    let withdraw = action["action"] == "withdraw_question";
    if reply["action"] != "wait"
        || !reply["options"].is_null()
        || reply["actions"]
            .as_array()
            .is_none_or(|a| a.iter().filter(|v| v["id"] == id).count() != 1)
    {
        return invalid("invalid_leader_actions");
    }
    let index = b.index(id)?;
    let child = &b.orders[index];
    let Some(parent) = child.parent.as_deref() else {
        return conflict(STALE);
    };
    let parent = b.index(parent)?;
    let root = &b.orders[parent];
    let Some(f) = reference(b, root, child) else {
        return conflict(STALE);
    };
    let uid = knowledge::uid(db, &p.name)?;
    let observed = db.query_row(
        "SELECT claim->'member_question_refs' FROM run_environments e JOIN work_runs r ON e.run=r.id
           WHERE e.run=? AND claim->>'instance'=? AND claim->'member_question_refs' IS NOT NULL
             AND r.order_id=? AND r.owner=? AND r.project=? AND r.ended_ms IS NULL",
        params![run,uid,root.id,root.owner,p.name], |row| stored_json(row.get(0)?)
    ).optional()?.unwrap_or_default();
    if child.question_id.as_deref() != Some(field(action, "question_id")?)
        || observed[id] != json!([f.object, withdraw, child.version])
        || active(db, &uid, &f)? != withdraw
        || audience::access(db, &uid, p, &root.id, b)?.is_none()
    {
        return conflict(STALE);
    }
    // Version the referral like other child changes. A later referral needs
    // a new observation even if the same leader is reappointed. The question
    // itself (including its original revision and choices) never changes.
    b.orders[index].version += 1;
    if withdraw {
        return Ok(());
    }
    let Some(f) = reference(b, &b.orders[parent], &b.orders[index]) else {
        return conflict(STALE);
    };
    if !(OrderEvent {
        uid: &uid,
        order_id: &f.root,
        kind: KIND,
        object: &f.object,
        version: f.version,
        audience: USER,
    })
    .enqueue(db)?
    {
        return conflict(STALE);
    }
    Ok(())
}

pub(in crate::store::work) fn retire(db: &Connection, project: &str, b: &mut Board) -> Result<()> {
    if !b.orders.iter().any(|o| o.parent.is_some()) {
        return Ok(());
    }
    retire_open(db, project, b).map(|_| ())
}

// The dispatch session, its device and the manager's authority may change
// without a board write, even after the local receipt has been acknowledged.
// Reconcile before delivery can hide an event and lose the wake-up.
pub(in crate::store::work) fn reconcile_access(
    db: &Connection,
    out: &mut ControlOutcome,
) -> Result<()> {
    let projects = db
        .prepare_cached(
            "SELECT DISTINCT i.project FROM order_events e JOIN project_instances i ON e.uid=i.uid
         WHERE e.kind=? AND e.audience=? AND e.state IN ('pending','visible','acked')",
        )?
        .query_map(params![KIND, USER], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for project in projects {
        let Some(p) = Store::query_project(db, &project)? else {
            continue;
        };
        let mut b = Board::load(db, &p)?;
        if retire_open(db, &project, &mut b)? {
            b.version += 1;
            b.save(db, &project)?;
            out.events.extend(changed(&project, Value::Null).events);
        }
    }
    Ok(())
}

fn retire_open(db: &Connection, project: &str, b: &mut Board) -> Result<bool> {
    let events = db
        .prepare(&format!(
            "{SELECT_EVENT} WHERE uid=(SELECT uid FROM project_instances WHERE project=?)
            AND kind=? AND audience=? AND state IN ('pending','visible','acked')"
        ))?
        .query_map(params![project, KIND, USER], event)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if events.is_empty() {
        return Ok(false);
    }
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut refresh = false;
    let mut wakes = BTreeSet::new();
    // A member referral has no other route when local replies are disabled.
    // Return the question before delivery can retire the event on its own.
    let enabled = answers::enabled();
    for e in events {
        let denied = !enabled || audience::access(db, &e.uid, &p, &e.fact.root, b)?.is_none();
        if denied || target(b, &e.fact).is_none() {
            refresh |= e.key.is_some();
            let status = if denied { "withheld" } else { "superseded" };
            delivery::retire(db, e.seq, e.key.as_deref(), status)?;
            // The old referral no longer has a recipient. Give the leader
            // back a still-open question exactly once. An answered child
            // continues on its own and must not wake the parent here.
            if let Some((child, q)) = e.fact.question_subject() {
                if b.orders.iter().any(|o| {
                    o.id == child
                        && o.parent.as_ref() == Some(&e.fact.root)
                        && o.state == "WAITING"
                        && o.question_id.as_ref() == Some(&q)
                }) {
                    wakes.insert(e.fact.root);
                }
            }
        }
    }
    if refresh {
        db.execute(
            "INSERT INTO secretary_events(uid,project,kind,body)
            SELECT uid,project,'order_result_changed','{}' FROM project_instances WHERE project=?",
            [project],
        )?;
    }
    for root in &wakes {
        b.wake_parent(root);
    }
    Ok(!wakes.is_empty())
}
