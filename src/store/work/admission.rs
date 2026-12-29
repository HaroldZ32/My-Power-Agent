//! The project stop, root intent and mutable work locks are independent.
//! Only an authenticated user can resume a stopped project or a historical
//! root. A dependent task never authorizes its prerequisites.
use super::*;

#[derive(Clone, Default)]
pub(super) struct Gate {
    loaded: bool,
    paused: bool,
    pub(super) allowed: Option<Vec<String>>,
    roots: BTreeMap<String, String>,
    blocked_api: BTreeSet<String>,
    // Dirty entries are flushed together with the board, including when a
    // secretary operation or approved staffing change creates the root.
    dirty: BTreeSet<String>,
    stop_changed: bool,
}

// A device grant can stop work, never supply the independent project
// authority to run it. Older writers logged device starts under actor 0.
// Do not mistake one of those receipts for a local start after upgrading.
pub(super) fn project_execution(db: &Connection, project: &str, b: &Board) -> Result<bool> {
    if !b.automatic || b.dispatch.paused() {
        return Ok(false);
    }
    let from_device = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM secretary_requests a WHERE a.input->>'_device' IS NOT NULL
            AND a.op=(SELECT coalesce(request->>'delegation', CASE WHEN request_id GLOB 'dispatch-*'
                       THEN substr(request_id,10) END) FROM work_log
                WHERE project=? AND request->>'action'='automatic' ORDER BY seq DESC LIMIT 1))",
        [project],
        |r| r.get::<_, bool>(0),
    )?;
    Ok(!from_device)
}

impl Gate {
    pub(super) fn load(db: &Connection, project: &str, b: &Board) -> Result<Self> {
        if b.dispatch.loaded {
            return Ok(b.dispatch.clone());
        }
        // Read-only previews of older backups have no dispatch tables yet.
        if !database::has_table(db, "project_pauses")? {
            return Ok(Self {
                loaded: true,
                paused: true,
                ..Self::default()
            });
        }
        let uid = knowledge::uid(db, project)?;
        let paused = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_pauses WHERE uid=?1)",
            [&uid],
            |r| r.get(0),
        )?;
        let mut stmt = db.prepare(
            "SELECT order_id,intent FROM order_dispatch WHERE uid=? AND intent!='registered'",
        )?;
        let roots = stmt
            .query_map([&uid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<String, String>>>()?;
        let allowed = planning::project_paths(db, project)?;
        let mut gate = Self {
            loaded: true,
            allowed,
            paused,
            roots,
            ..Self::default()
        };
        // The API capability only authorizes recording the operation.
        // A worker consumes a root or a child under the separate project
        // authorization. Re-evaluate it on every board load, including
        // recovery, without needing the device token or a model session.
        if !b.orders.is_empty() && database::has_table(db, "dispatch_call_items")? {
            gate.refresh_api(db, project, &uid, project_execution(db, project, b)?)?;
        }
        if b.orders
            .iter()
            .any(|o| o.parent.is_none() && !gate.roots.contains_key(&o.id))
        {
            gate.legacy(db, project, &uid, b)?;
        }
        Ok(gate)
    }

    fn refresh_api(
        &mut self,
        db: &Connection,
        project: &str,
        uid: &str,
        authorized: bool,
    ) -> Result<()> {
        let mut stmt=db.prepare_cached(
                "SELECT d.order_id FROM order_dispatch d
                 JOIN dispatch_call_items m ON m.source_id=d.source AND m.item=d.slot+1 AND m.op_kind='root'
                 JOIN secretary_requests a ON a.op=m.api_ref
                 WHERE d.uid=?1 AND NOT (
                    ?2 AND d.constraints_json->>'dispatch_protocol' IS 2
                    AND d.constraints_json->>'project' IS ?3
                    AND a.input->>'expected_instance' IS ?1
                    AND (a.input->>'_device' IS NULL OR EXISTS(
                        SELECT 1 FROM conversation_devices c WHERE c.id=a.input->>'_device'
                          AND c.uid=?1 AND c.expires_ms>?4
                          AND EXISTS(SELECT 1 FROM json_each(c.permissions) WHERE value='read')
                          AND EXISTS(SELECT 1 FROM json_each(c.permissions) WHERE value='create')))
                    AND EXISTS(SELECT 1 FROM secretary_service v
                      WHERE v.slot=1 AND v.version=a.input->>'expected_policy_version'
                        AND v.version=d.constraints_json->>'policy_version'
                        AND EXISTS (SELECT 1 FROM json_each(v.bindings,'$.instances') WHERE key=?3 AND value=?1)
                        AND EXISTS (SELECT 1 FROM json_each(v.policy,'$.roots') g
                            JOIN projects p ON p.name=g.key AND p.location=g.value WHERE g.key=?3)
                        AND EXISTS (SELECT 1 FROM json_each(v.policy,'$.allow') WHERE value='create')))")?;
        self.blocked_api = stmt
            .query_map(params![uid, authorized, project, now_ms()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(())
    }

    // No legacy decision is inferred from the factory default. A matching
    // user receipt and active project execution are required to keep running.
    // Old finite permissions and ambiguous requests require reconciliation.
    fn legacy(&mut self, db: &Connection, project: &str, uid: &str, b: &Board) -> Result<()> {
        let plan = migration::Inventory::read(db, project, uid, b)?;
        self.paused |= plan.stopped;
        for (id, decision) in plan.roots {
            if !self.roots.contains_key(&id) {
                self.put(&id, &decision.intent);
            }
        }
        Ok(())
    }

    fn put(&mut self, id: &str, intent: &str) {
        self.roots.insert(id.into(), intent.into());
        self.dirty.insert(id.into());
    }
    pub(super) fn register(
        &mut self,
        id: &str,
        r: &Value,
        managed: bool,
        automatic: bool,
    ) -> Result<()> {
        let mode = match r.get("dispatch_intent") {
            Some(v) => v
                .as_str()
                .filter(|m| matches!(*m, "execute" | "hold" | "draft"))
                .ok_or_else(|| Error::Request("invalid_dispatch_intent".into()))?,
            None if managed && !automatic => "queued",
            None => "execute",
        };
        self.put(id, mode);
        Ok(())
    }
    pub(super) fn project(&mut self, on: bool) {
        self.paused = !on;
        self.stop_changed = true;
        if on {
            for (id, intent) in &mut self.roots {
                // Pre-dispatch API entries created on this writer while
                // stopped. Historical and user-held entries remain separate.
                if intent == "queued" {
                    *intent = "execute".into();
                    self.dirty.insert(id.clone());
                }
            }
        }
    }
    pub(super) fn release(&mut self, root: &str, op: &str) {
        if let Some(intent) = self.roots.get(root) {
            if matches!(
                (intent.as_str(), op),
                ("hold", "release") | ("draft", "publish") | ("historical" | "reconcile", "resume")
            ) {
                self.put(root, "execute");
            }
        }
    }
    pub(super) fn save(&mut self, db: &Connection, project: &str) -> Result<()> {
        if self.dirty.is_empty() && !self.stop_changed {
            return Ok(());
        }
        let uid = knowledge::uid(db, project)?;
        let at = now_ms();
        if self.stop_changed {
            if self.paused {
                db.execute("INSERT OR IGNORE INTO project_pauses(uid,actor,reason,created_ms) VALUES(?,'0','explicit_stop',?)",params![uid,at])?;
            } else {
                db.execute("DELETE FROM project_pauses WHERE uid=? AND actor='0' AND reason IN ('explicit_stop','backfill:explicit_stop')",[&uid])?;
                self.paused = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_pauses WHERE uid=?)",
                    [&uid],
                    |row| row.get(0),
                )?;
                if !self.blocked_api.is_empty() && !self.paused {
                    // The resume was authorized locally. Refresh before
                    // computing durable notices in this same transaction.
                    self.refresh_api(db, project, &uid, true)?;
                }
            }
            self.stop_changed = false;
        }
        for id in std::mem::take(&mut self.dirty) {
            db.execute(
                "INSERT INTO order_dispatch(uid,order_id,intent,created_ms,updated_ms)
                VALUES(?1,?2,?3,?4,?4) ON CONFLICT(uid,order_id) DO UPDATE
                SET intent=excluded.intent,updated_ms=excluded.updated_ms",
                params![uid, id, self.roots[&id], at],
            )?;
        }
        Ok(())
    }
    pub(super) fn paused(&self) -> bool {
        self.paused
    }
    pub(super) fn intent(&self, o: &Order) -> &str {
        self.roots
            .get(o.parent.as_ref().unwrap_or(&o.id))
            .map_or("historical", String::as_str)
    }
    pub(super) fn permits(&self, o: &Order) -> bool {
        execution_scope::blocker(o).is_none()
            && (o.planning || permits(self.allowed.as_deref(), &o.write_paths, o.bound_to_policy))
    }
    pub(super) fn reason(&self, o: &Order) -> Option<&'static str> {
        if o.merged_into.is_some() {
            return Some("historical_order_merged");
        }
        if o.reconciliation.is_some() {
            return Some("pending_reconciliation");
        }
        if self.paused {
            return Some("project_stopped");
        }
        if self
            .blocked_api
            .contains(o.parent.as_ref().unwrap_or(&o.id))
        {
            return Some("project_execution_authorization_required");
        }
        if let Some(reason) = execution_scope::blocker(o) {
            return Some(reason);
        }
        if !self.permits(o) {
            return Some("write_permission_changed");
        }
        match self.intent(o) {
            "execute" => None,
            "draft" => Some("draft"),
            "hold" => Some("manual"),
            "queued" => Some("queued"),
            "reconcile" => Some("pending_reconciliation"),
            _ => Some("historical_hold"),
        }
    }
    pub(super) fn order(&self, b: &Board, o: &Order) -> bool {
        b.enabled && self.reason(o).is_none()
    }
    pub(super) fn meeting<'a>(
        &self,
        b: &Board,
        goal: &str,
        mut targets: impl Iterator<Item = &'a String>,
    ) -> bool {
        let ready = |o: &Order| {
            self.reason(o).is_none()
                && !o.hold
                && !o.approval
                && !matches!(o.state.as_str(), "DRAFT" | "CANCELLED" | "ACCEPTED")
                && o.depends_on.iter().all(|dep| {
                    b.orders
                        .iter()
                        .any(|d| &d.id == dep && d.state == "ACCEPTED")
                })
        };
        b.orders.iter().any(|o| o.id == goal && ready(o))
            && targets.all(|id| b.orders.iter().any(|o| &o.id == id && ready(o)))
    }
    pub(super) fn composition(&self, b: &Board, plan: &Value) -> bool {
        let Some(target) = b.orders.iter().find(|o| o.id == plan["target"]) else {
            return false;
        };
        let available = |o: &Order| {
            self.order(b, o)
                && !o.hold
                && !o.approval
                && o.issues.is_empty()
                && o.staffing_waits.is_empty()
                && o.meeting_waits.is_empty()
                && !matches!(o.state.as_str(), "DRAFT" | "CANCELLED")
        };
        available(target)
            && target
                .parent
                .as_ref()
                .is_none_or(|id| b.orders.iter().any(|o| &o.id == id && available(o)))
    }
    pub(super) fn impact(&self, affected: impl Fn(&str) -> bool) -> Option<Value> {
        if self.paused {
            return None;
        }
        let ids: Vec<_> = self
            .roots
            .iter()
            .filter_map(|(id, mode)| (mode == "execute" && affected(id)).then_some(id))
            .collect();
        if ids.is_empty() {
            return None;
        }
        Some(json!({"count":ids.len(),"digest":sha256_hex(&json!(ids).to_string())}))
    }
    pub(super) fn summary(&self, b: &Board) -> Option<Value> {
        let open: BTreeSet<_> = b
            .orders
            .iter()
            .filter(|o| {
                o.parent.is_none()
                    && !matches!(
                        o.state.as_str(),
                        "ACCEPTED" | "CANCELLED" | "DRAFT" | "SUBMITTED"
                    )
                    && !o.hold
                    && !o.approval
                    && o.reconciliation.is_none()
            })
            .map(|o| o.id.as_str())
            .collect();
        self.impact(|id| open.contains(id))
    }
}

fn permits(allowed: Option<&[String]>, paths: &[String], bound: bool) -> bool {
    match allowed {
        Some(limit) => paths.iter().all(|p| crate::snapshot::includes(limit, p)),
        None => !bound,
    }
}

// Every authenticated tool operation rechecks the current project permission.
// Use the immutable claim to avoid rebuilding an entire board on a heartbeat.
pub(super) fn active(db: &Connection, run: &str) -> Result<bool> {
    let row: Option<(String,String,bool)> = db.query_row(
        "SELECT r.project,coalesce(e.claim->'write_paths','[]'),coalesce(e.claim->>'bound_to_policy',0)
         FROM work_runs r JOIN projects p ON p.name=r.project
         JOIN run_environments e ON e.run=r.id
         JOIN project_instances i ON i.project=r.project AND i.uid=e.claim->>'instance'
         JOIN person_profiles u ON u.agent=r.owner AND u.identity=e.claim->>'owner_identity'
         JOIN order_attempts a ON a.run=r.id AND a.uid=i.uid AND a.identity=u.identity
         WHERE r.id=? AND r.ended_ms IS NULL AND p.status IN ('paused','active') AND a.ended_ms IS NULL",
         [run], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((project, encoded, bound)) = row else {
        return Ok(false);
    };
    let paths: Vec<String> = serde_json::from_str(&encoded)
        .map_err(|_| Error::Conflict("invalid_project_write_scope".into()))?;
    if paths.is_empty() && !bound {
        return Ok(true);
    }
    Ok(permits(
        planning::project_paths(db, &project)?.as_deref(),
        &paths,
        bound,
    ))
}

// Delivery and cross-project publication retain their dedicated authenticated
// approval paths. A dispatch does not entitle a model to authorize either.
pub(super) fn validate_reply(
    db: &Connection,
    run: &str,
    order: &Order,
    reply: &Value,
) -> Result<()> {
    if db.query_row("SELECT EXISTS(SELECT 1 FROM run_environments WHERE run=? AND claim->>'grant_id' IS NOT NULL)",
        [run],|r|r.get::<_,bool>(0))? {
        return conflict("legacy_attempt_requires_reconciliation");
    }
    // A Leader can name another, exportable version. Enforce the active
    // assignment as well as the source version checked by delivery::create.
    let local_only = order.dispatch_scope.as_ref().is_some_and(|s| s.local_only);
    for action in reply["actions"].as_array().into_iter().flatten() {
        match action["action"].as_str() {
            Some("delivery.create" | "delivery.propose") if local_only => {
                return conflict("local_delivery_only");
            }
            Some("delivery.authorize" | "delivery.publish" | "version.publish") => {
                return conflict("requires_local_user");
            }
            _ => {}
        }
    }
    Ok(())
}

// A retry of an interrupted attempt retains the work round. A later
// assignment, feedback cycle or continuation starts a distinct round.
pub(super) fn begin(db: &Connection, p: &ProjectRecord, o: &Order, run: &str) -> Result<()> {
    let (uid, identity): (String, String) = db.query_row(
        "SELECT claim->>'instance',claim->>'owner_identity' FROM run_environments WHERE run=?",
        [run],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let round = db
        .query_row(
            "SELECT a.round+(a.state!='interrupted') FROM work_runs w
        JOIN order_attempts a ON a.run=w.id WHERE w.project=? AND w.order_id=? AND a.uid=?
        ORDER BY w.rowid DESC LIMIT 1",
            params![p.name, o.id, uid],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(1) as u64;
    dispatch::Claim {
        run,
        uid: &uid,
        order_id: &o.id,
        owner: &o.owner,
        identity: &identity,
        round,
        input_version: o.version,
    }
    .begin(db)
}
