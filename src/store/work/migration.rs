//! One read-only classification shared by offline inspection and migration.
//! This never calls the scheduler, recovers a run or rewrites a work board.
use super::*;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(super) struct Decision {
    pub(super) intent: String,
    reason: String,
}

impl Decision {
    fn new(intent: &str, reason: &str) -> Self {
        Self {
            intent: intent.to_owned(),
            reason: reason.to_owned(),
        }
    }
}

pub(super) struct Inventory {
    pub(super) stopped: bool,
    pub(super) roots: BTreeMap<String, Decision>,
    limited: BTreeSet<String>,
}

impl Inventory {
    pub(super) fn read(db: &Connection, project: &str, uid: &str, board: &Board) -> Result<Self> {
        let mut roots = BTreeMap::new();
        let mut stopped = false;
        if database::has_table(db, "project_pauses")? {
            stopped = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_pauses WHERE uid=?)",
                [uid],
                |r| r.get(0),
            )?;
            let mut st = db.prepare(
                "SELECT order_id,intent,CASE WHEN reason GLOB 'backfill:*'
                    THEN substr(reason,10) ELSE coalesce(reason,'current_dispatch') END
                 FROM order_dispatch WHERE uid=? AND intent!='registered'",
            )?;
            for row in st.query_map([uid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    Decision {
                        intent: r.get(1)?,
                        reason: r.get(2)?,
                    },
                ))
            })? {
                let (id, decision) = row?;
                roots.insert(id, decision);
            }
        }

        // The old default false bit alone does not prove that the user stopped
        // this project. The last *successful* decision for this instance does.
        if !stopped && !board.automatic {
            let last = db
                .query_row(
                    "SELECT request->>'on' FROM work_log WHERE project=?1 AND actor='0'
                 AND request->>'action'='automatic' AND request_id NOT LIKE 'internal:%'
                 AND coalesce(request->>'expected_instance',?2)=?2
                 ORDER BY seq DESC LIMIT 1",
                    params![project, uid],
                    |r| r.get::<_, Option<bool>>(0),
                )
                .optional()?
                .flatten();
            stopped = last == Some(false);
        }
        let mut limited = BTreeSet::new();
        if database::has_table(db, "goal_grants")? {
            let mut st = db.prepare("SELECT goal FROM goal_grants WHERE uid=?")?;
            limited = st
                .query_map([uid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        let mut st = db.prepare(
            "SELECT response->>'id', count(*) FROM work_log
             WHERE project=?1 AND actor='0' AND request->>'action'='create'
             AND coalesce(request->>'expected_instance',?2)=?2 AND response->>'id' IS NOT NULL
             GROUP BY response->>'id'",
        )?;
        let known = st
            .query_map(params![project, uid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<String, i64>>>()?;
        let mut st =
            db.prepare("SELECT order_id FROM work_runs WHERE project=? AND ended_ms IS NULL")?;
        let active = st
            .query_map([project], |r| r.get(0))?
            .collect::<rusqlite::Result<BTreeSet<String>>>()?;
        let mut in_flight = BTreeSet::new();
        for order in &board.orders {
            if order.state == "RUNNING"
                || order.run.is_some()
                || active.contains(&order.id)
                || order.reconciliation.is_some()
            {
                in_flight.insert(order.parent.as_ref().unwrap_or(&order.id));
            }
        }
        for root in board.orders.iter().filter(|o| o.parent.is_none()) {
            if roots.contains_key(&root.id) {
                continue;
            }
            let (intent, why) = if matches!(root.state.as_str(), "ACCEPTED" | "CANCELLED") {
                ("historical", "closed")
            } else if limited.contains(&root.id) {
                ("reconcile", "finite_permission")
            } else if in_flight.contains(&root.id) {
                ("reconcile", "unverified_attempt")
            } else if root.state == "DRAFT" {
                ("draft", "draft")
            } else if !known.contains_key(&root.id) {
                ("historical", "missing_source")
            } else if known[&root.id] != 1 {
                ("historical", "possible_duplicate")
            } else if board.enabled && !board.automatic {
                // Before M72 only on-demand boards used the automatic
                // switch. A resident captain already received eligible,
                // authenticated work through the project inbox.
                ("historical", "previous_queue")
            } else if root.hold {
                ("hold", "manual")
            } else {
                // Do not change the order's own locks, owner, scope, version,
                // dependencies, approval or verification requirements.
                (
                    "execute",
                    if board.enabled {
                        "previous_automatic"
                    } else {
                        "previous_resident"
                    },
                )
            };
            roots.insert(root.id.clone(), Decision::new(intent, why));
        }
        Ok(Self {
            stopped,
            roots,
            limited,
        })
    }

    fn persist(&self, db: &Connection, uid: &str) -> Result<()> {
        let at = now_ms();
        if self.stopped {
            db.execute(
                "INSERT OR IGNORE INTO project_pauses(uid,actor,reason,created_ms)
                        VALUES(?,'0','backfill:explicit_stop',?)",
                params![uid, at],
            )?;
        }
        let mut insert = db.prepare_cached(
            "INSERT INTO order_dispatch(uid,order_id,intent,reason,created_ms,updated_ms)
             VALUES(?1,?2,?3,'backfill:'||?4,?5,?5) ON CONFLICT(uid,order_id) DO UPDATE
             SET intent=excluded.intent
             WHERE order_dispatch.intent='registered'",
        )?;
        for (id, decision) in &self.roots {
            insert.execute(params![uid, id, decision.intent, decision.reason, at])?;
        }
        Ok(())
    }
}

impl Store {
    // A writer-56/57 registered receipt predates per-order intent. Compute
    // the exact value the restore fingerprint must expect for that one column.
    pub(crate) fn registered_intents(
        db: &Connection,
    ) -> Result<BTreeMap<(String, String), String>> {
        let mut expected = BTreeMap::new();
        for (project, uid, _, board) in boards(db)? {
            let mut query = db.prepare_cached(
                "SELECT order_id FROM order_dispatch WHERE uid=? AND intent='registered'",
            )?;
            let mut ids = query.query([&uid])?;
            let mut plan = None;
            while let Some(row) = ids.next()? {
                let id: String = row.get(0)?;
                if plan.is_none() {
                    plan = Some(Inventory::read(db, &project, &uid, &board)?);
                }
                if let Some(decision) = plan.as_ref().and_then(|p| p.roots.get(&id)) {
                    expected.insert((uid.clone(), id), decision.intent.clone());
                }
            }
        }
        Ok(expected)
    }

    /// Only stable IDs, states and counts leave the mailbox. No prompts,
    /// titles, personal messages, credentials or provider settings.
    /// The connection may point at a scratch copy with replayed WAL frames.
    /// Check installed model sources in the original state directory.
    pub(crate) fn dispatch_inventory(db: &Connection, state: &Path) -> Result<Vec<Value>> {
        if !database::has_table(db, "project_instances")?
            || !database::has_table(db, "work_boards")?
            || !database::has_table(db, "work_log")?
            || !database::has_table(db, "person_profiles")?
        {
            return Ok(Vec::new());
        }
        let mut projects = Vec::new();
        for (name, uid, status, mut board) in boards(db)? {
            let plan = Inventory::read(db, &name, &uid, &board)?;
            let mut report = json!({"project":name,"instance":uid,"status":status,
                "project_stopped":plan.stopped,"continue":[],"held":[],"reconcile":[],"closed":[],
                "retired":{"finite_goal_permissions":plan.limited,
                    "features":["goal_grants","manager_calls","turn_budgets","reply_quotas","meeting_limits","price_filters"]}});
            if board.orders.is_empty() {
                projects.push(report);
                continue;
            }
            let project = Self::query_project(db, &name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let migrating = migration_pending(db, &name)?;
            // Evaluate today's permissions without persisting new root intents.
            board.dispatch.allowed = planning::project_paths(db, &name)?;
            board.hydrate_blockers(db, &project, Some(state), None)?;
            for order in &board.orders {
                let blocker = board.dispatch_blocker(order, &project);
                let root = order.parent.as_ref().unwrap_or(&order.id);
                let decision = plan
                    .roots
                    .get(root)
                    .ok_or_else(|| Error::Conflict("missing_order_root".into()))?;
                let (group, reason) = if matches!(order.state.as_str(), "CANCELLED" | "ACCEPTED") {
                    ("closed", order.state.as_str())
                } else if decision.intent == "reconcile" || order.reconciliation.is_some() {
                    ("reconcile", decision.reason.as_str())
                } else if plan.stopped || status != "active" {
                    (
                        "held",
                        if plan.stopped {
                            "project_stopped"
                        } else {
                            &status
                        },
                    )
                } else if order.hold {
                    ("held", "manual")
                } else if order.approval {
                    ("held", "approval")
                } else if order.state == "DRAFT" {
                    ("held", "draft")
                } else if decision.intent != "execute" {
                    ("held", decision.reason.as_str())
                } else if !order.owner_verified {
                    ("held", "check_identity")
                } else if order.state != "READY" {
                    ("held", order.state.as_str())
                } else if migrating {
                    ("held", "migration_paused")
                } else if let Some(reason) = blocker.as_deref() {
                    ("held", reason)
                } else if !board.dispatch.permits(order) {
                    ("held", "write_permission_changed")
                } else if board.enabled
                    && order.resuming_scope()
                    && !scope::current(db, &project, &board, order)?
                {
                    ("held", "scope_baseline_changed")
                } else {
                    ("continue", decision.reason.as_str())
                };
                report[group]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":order.id,"root":root,
                    "version":order.version,"state":order.state,"reason":reason}));
            }
            projects.push(report);
        }
        Ok(projects)
    }
}

fn boards(db: &Connection) -> Result<Vec<(String, String, String, Board)>> {
    let mut st = db.prepare(
        "SELECT i.project,i.uid,p.status,b.body FROM project_instances i
        JOIN projects p ON p.name=i.project LEFT JOIN work_boards b ON b.project=i.project
        ORDER BY i.project,i.uid",
    )?;
    let mut rows = st.query([])?;
    let mut boards = Vec::new();
    while let Some(r) = rows.next()? {
        let board: Option<String> = r.get(3)?;
        boards.push((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            board.map(decode).transpose()?.unwrap_or_default(),
        ));
    }
    Ok(boards)
}

pub(in crate::store) fn initialize(db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let writer: i64 = tx.query_row("SELECT min_writer FROM mpa_format WHERE slot=1", [], |r| {
        r.get(0)
    })?;
    if writer == database::MAILBOX_WRITER {
        // The common before_write check has already verified the live schema.
        return Ok(());
    }
    if writer == database::REPLY_SCOPE_WRITER {
        tx.execute(database::dispatch::CALL_ITEMS, [])?;
        for (project, uid, _, board) in boards(&tx)? {
            Inventory::read(&tx, &project, &uid, &board)?.persist(&tx, &uid)?;
        }
        database::dispatch::verify(&tx, database::AUTONOMY_WRITER)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::AUTONOMY_WRITER, database::REPLY_SCOPE_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    } else if !matches!(
        writer,
        database::AUTONOMY_WRITER
            | database::STAFFING_SEATS_WRITER
            | database::ASSIGNMENT_WRITER
            | database::PROJECT_WRITER
            | database::CONSENT_WRITER
            | database::RETRY_WRITER
            | database::ARRANGEMENT_WRITER
            | database::EVIDENCE_WRITER
            | database::REQUIRED_INPUT_WRITER
    ) {
        return conflict("unexpected_mailbox_writer");
    }
    if writer < database::STAFFING_SEATS_WRITER {
        database::staffing::install(&tx)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::STAFFING_SEATS_WRITER, database::AUTONOMY_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    }
    if writer < database::ASSIGNMENT_WRITER {
        database::assignments::install(&tx)?;
        database::dispatch::upgrade_mappings(&tx)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::ASSIGNMENT_WRITER, database::STAFFING_SEATS_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    }
    if writer < database::PROJECT_WRITER {
        database::assignments::install_creation(&tx)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::PROJECT_WRITER, database::ASSIGNMENT_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    }
    // Leave all historical terms, cards and queued turns unchanged. Only
    // new authenticated intake can opt into the combined review protocol.
    if writer < database::CONSENT_WRITER
        && tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::CONSENT_WRITER, database::PROJECT_WRITER],
        )? != 1
    {
        return conflict("unexpected_mailbox_writer");
    }
    if writer < database::RETRY_WRITER {
        database::retries::install(&tx)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::RETRY_WRITER, database::CONSENT_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    }
    if writer < database::ARRANGEMENT_WRITER {
        database::arrangements::install(&tx)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::ARRANGEMENT_WRITER, database::RETRY_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    }
    if writer < database::EVIDENCE_WRITER {
        database::evidence::install(&tx)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::EVIDENCE_WRITER, database::ARRANGEMENT_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    }
    // Existing adoptions remain optional. No historical board is rewritten.
    if writer < database::REQUIRED_INPUT_WRITER {
        database::required_inputs::install(&tx)?;
        if tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
            params![database::REQUIRED_INPUT_WRITER, database::EVIDENCE_WRITER],
        )? != 1
        {
            return conflict("unexpected_mailbox_writer");
        }
    }
    // Existing assignments and adoptions do not authorize a comparison.
    database::joint_members::install(&tx)?;
    if tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer=?",
        params![
            database::JOINT_MEMBER_WRITER,
            database::REQUIRED_INPUT_WRITER
        ],
    )? != 1
    {
        return conflict("unexpected_mailbox_writer");
    }
    tx.commit()?;
    Ok(())
}
