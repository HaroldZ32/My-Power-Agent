//! Local human receipts only. The assignment tools share neither this view
//! nor its authority. Project the current board cut, never a model's report.
use super::*;
use crate::store::dispatch::Action;
use facts::Record;

// A completed root action binds an operation to one slot and one immutable
// project instance. A matching project name or an order number alone does not.
pub(super) struct Issued {
    pub uid: String,
    pub created_ms: i64,
    pub item: u64,
}

pub(super) fn issued(db: &Connection, r: &Record, id: &str) -> Result<Option<Issued>> {
    let binding = match issuance::binding(db, r) {
        Ok(binding) => binding,
        Err(Error::Conflict(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let Ok(slot) = i64::try_from(binding.slot) else {
        return Ok(None);
    };
    let Some(root) = binding.item().lookup(db, Action::Root)? else {
        return Ok(None);
    };
    let Some(receipt) = root.receipt else {
        return Ok(None);
    };
    if Some(&binding.uid) != r.uid.as_ref()
        || root.operation != r.operation
        || root.state != "completed"
        || receipt["goal"] != id
        || receipt["operation_id"] != r.operation
        || receipt["item"] != binding.slot + 1
        || receipt["project_ref"] != binding.uid
        || receipt["project"].as_str() != r.project.as_deref()
    {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT d.created_ms FROM order_dispatch d
         JOIN project_instances i ON i.uid=d.uid AND i.project=?5
         JOIN dispatch_items item ON item.uid=d.uid AND item.source=d.source AND item.slot=d.slot
           AND item.constraints_json=d.constraints_json AND item.evidence=?8
         WHERE d.uid=?1 AND d.source=?2 AND d.slot=?3 AND d.order_id=?4
           AND d.constraints_json->>'dispatch_protocol'=3
           AND d.constraints_json->>'assignment_ref'=?6
           AND d.constraints_json->>'assignment_revision'=?7
           AND d.constraints_json->>'project'=?5 AND d.constraints_json->>'project_ref'=?1",
            params![
                binding.uid,
                binding.source,
                slot,
                id,
                r.project,
                r.id,
                r.revision,
                r.operation
            ],
            |row| {
                Ok(Issued {
                    uid: binding.uid.clone(),
                    created_ms: row.get(0)?,
                    item: binding.slot + 1,
                })
            },
        )
        .optional()?)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Queued,
    Claimed,
    Running,
    Meeting,
    MeetingStopped {
        stage: &'static str,
        reason: &'static str,
    },
    Waiting,
    Decision,
    Blocked,
    Reconcile,
    Submitted,
    Rework,
    Failed,
    Accepted,
    Cancelled,
    Unverified,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Meeting => "meeting",
            Self::Waiting => "waiting",
            Self::Decision => "decision",
            Self::Blocked | Self::MeetingStopped { .. } => "blocked",
            Self::Reconcile => "reconcile",
            Self::Submitted => "submitted",
            Self::Rework => "rework",
            Self::Failed => "failed",
            Self::Accepted => "accepted",
            Self::Cancelled => "cancelled",
            Self::Unverified => "unverified",
        }
    }
}

// A finished child can leave an uncertain effect even when the leader is
// working on something else. Check the precise Run the board points to.
// Late receipts of earlier attempts cannot replace that pointer.
fn attempt(db: &Connection, uid: &str, order: &Order, run: &str, uncertain: bool) -> Result<Phase> {
    let Ok(version) = i64::try_from(order.version) else {
        return Ok(Phase::Unverified);
    };
    let state = db
        .query_row(
            "SELECT a.state FROM order_attempts a
         JOIN work_runs w ON w.id=a.run AND w.order_id=a.order_id AND w.owner=a.owner
         JOIN project_instances i ON i.uid=a.uid AND i.project=w.project
         WHERE a.uid=?1 AND a.order_id=?2 AND a.run=?3 AND a.input_version<=?4
          AND ((?5 AND a.state='unknown' AND a.ended_ms IS NOT NULL AND w.ended_ms IS NOT NULL
                AND a.waiting_for IS NOT 'checked_no_effect')
            OR (NOT ?5 AND a.owner=?6 AND a.ended_ms IS NULL AND w.ended_ms IS NULL))",
            params![uid, order.id, run, version, uncertain, order.owner],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(match state.as_deref() {
        Some("unknown") if uncertain => Phase::Reconcile,
        Some("claimed") => Phase::Claimed,
        Some("sent" | "running") => Phase::Running,
        _ => Phase::Unverified,
    })
}

pub(in crate::store::work) fn unknown_attempt(
    db: &Connection,
    uid: &str,
    order: &Order,
    run: &str,
) -> Result<bool> {
    Ok(attempt(db, uid, order, run, true)? == Phase::Reconcile)
}

fn phase(
    db: &Connection,
    uid: &str,
    p: &ProjectRecord,
    board: &Board,
    root: &Order,
) -> Result<(Phase, bool)> {
    use Phase::*;
    let mut active = None;
    let mut blocked = false;
    let mut decision = false;
    let mut reconcile = false;
    for order in board
        .orders
        .iter()
        .filter(|o| o.id == root.id || o.parent.as_deref() == Some(&root.id))
    {
        if !matches!(
            order.state.as_str(),
            "DRAFT"
                | "READY"
                | "RUNNING"
                | "WAITING"
                | "SUBMITTED"
                | "ACCEPTED"
                | "CANCELLED"
                | "FAILED"
        ) {
            return Ok((Unverified, false));
        }
        if let Some(run) = &order.reconciliation {
            if !matches!(order.state.as_str(), "WAITING" | "CANCELLED")
                || order.run.is_some()
                || !unknown_attempt(db, uid, order, run)?
            {
                return Ok((Unverified, false));
            }
            // Verify every sibling, regardless of board order. A child
            // reconciliation is not a question for the human to answer.
            reconcile = true;
            continue;
        }
        if let Some(run) = &order.run {
            if order.state != "RUNNING" {
                return Ok((Unverified, false));
            }
            match attempt(db, uid, order, run, false)? {
                Running => active = Some(Running),
                Claimed => {
                    active.get_or_insert(Claimed);
                }
                _ => return Ok((Unverified, false)),
            }
        } else if order.state == "RUNNING" {
            return Ok((Unverified, false));
        }
        if order.state == "WAITING" && personal::reports::result_ref(order).is_some() {
            // Internal meetings and questions addressed to the leader are
            // excluded by the same rule the report producer uses.
            decision = true;
        }
        if order.state == "FAILED"
            || order.state == "READY"
                && (board.dispatch_blocker(order, p).is_some()
                    || !matches!(board.dispatch.reason(order), None | Some("queued")))
        {
            blocked = true;
        }
    }
    let phase = match root.state.as_str() {
        "ACCEPTED" => Accepted,
        "CANCELLED" => Cancelled,
        "FAILED" => Failed,
        _ if decision => Decision,
        _ if reconcile => Reconcile,
        "SUBMITTED" if root.meeting_waits.is_empty() => Submitted,
        "READY" | "WAITING" | "SUBMITTED" if !root.meeting_waits.is_empty() => {
            // Keep every independent dispatch fence. Never remove a hold
            // from the actual board or infer the reason from a Run label.
            let mut order = root.clone();
            order.meeting_waits.clear();
            if board.dispatch_blocker(&order, p).is_some() || migration_pending(db, &p.name)? {
                Blocked
            } else {
                match meetings::assignment_hold(db, uid, p, board, root)? {
                    meetings::Hold::Meeting => Meeting,
                    meetings::Hold::Decision => Decision,
                    meetings::Hold::Blocked => Blocked,
                    meetings::Hold::Stopped { stage, reason } => MeetingStopped { stage, reason },
                }
            }
        }
        _ if active == Some(Running) => Running,
        _ if active == Some(Claimed) => Claimed,
        _ if p.status != "active" || board.dispatch.paused() => Blocked,
        // A leader can be ready to handle failed or obstructed children.
        // Only the leader's own dispatch fence can prevent that work.
        "READY"
            if board.dispatch_blocker(root, p).is_none()
                && matches!(board.dispatch.reason(root), None | Some("queued")) =>
        {
            if root.feedback.is_empty() {
                Queued
            } else {
                Rework
            }
        }
        "READY" => Blocked,
        _ if blocked => Blocked,
        "WAITING" => Waiting,
        "DRAFT" => Queued,
        _ => Unverified,
    };
    Ok((phase, reconcile))
}

/// Called only on the original user's local page after current session and
/// project visibility checks. No actor, child identifier, waiting object,
/// project-wide counter, file name or text is disclosed by this projection.
#[derive(Default)]
pub(super) struct Page {
    boards: BTreeMap<String, (ProjectRecord, Board)>,
    issued: BTreeMap<String, (String, String)>,
}

impl Page {
    // Only the verified local projection below populates this index. Never
    // resolve an arrangement input from a supplied project or order name.
    pub(super) fn root(&self, assignment: &str) -> Option<(&str, &ProjectRecord, &Board, &Order)> {
        let (uid, id) = self.issued.get(assignment)?;
        let (project, board) = self.boards.get(uid)?;
        let order = board
            .orders
            .iter()
            .find(|o| o.id == *id && o.parent.is_none())?;
        Some((uid, project, board, order))
    }

    pub(super) fn local(&mut self, db: &Connection, r: &Record, order: &str) -> Result<Value> {
        match self.project(db, r, order) {
            // A conflict in a second dispatch in this project must not
            // take down the entire home conversation. Do surface DB errors.
            Err(Error::Conflict(_)) => Ok(json!({"phase":"unverified"})),
            other => other,
        }
    }

    fn project(&mut self, db: &Connection, r: &Record, order: &str) -> Result<Value> {
        let unknown = || json!({"phase":"unverified"});
        let Some(name) = &r.project else {
            return Ok(unknown());
        };
        let Some(Issued {
            uid,
            created_ms: issued_ms,
            ..
        }) = issued(db, r, order)?
        else {
            return Ok(unknown());
        };
        let (p, b) = match self.boards.entry(uid.clone()) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let Some(p) = Store::query_project(db, name)?
                    .filter(|p| matches!(p.status.as_str(), "active" | "paused"))
                else {
                    return Ok(unknown());
                };
                let b = Board::load(db, &p)?;
                e.insert((p, b))
            }
        };
        let Some(root) = b
            .orders
            .iter()
            .find(|o| o.id == order && o.parent.is_none())
        else {
            return Ok(unknown());
        };
        let (status, uncertain) = phase(db, &uid, p, b, root)?;
        if status == Phase::Unverified {
            return Ok(unknown());
        }
        let mut local =
            json!({"phase":status.name(),"issued_ms":issued_ms,"order_version":root.version});
        if let Phase::MeetingStopped { stage, reason } = status {
            local["meeting"] = json!({"stage":stage, "reason":reason});
        }
        if uncertain && status != Phase::Reconcile {
            local["needs_reconciliation"] = json!(true);
        }
        self.issued.insert(r.id.clone(), (uid, root.id.clone()));
        Ok(local)
    }
}
