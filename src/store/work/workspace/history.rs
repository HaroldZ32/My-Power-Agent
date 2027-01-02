//! Identity proof is captured on a board write, never reconstructed from
//! a display name. The board's public projection deliberately omits this map.
use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(in crate::store::work) struct Assignment {
    owner: String,
    identity: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    participants: BTreeSet<String>,
    created_ms: i64,
    sequence: u64,
    updated_ms: i64,
    #[serde(default)]
    milestones: BTreeMap<String, i64>,
    #[serde(default)]
    last_state: String,
    version: u64,
}

impl Assignment {
    pub(in crate::store::work) fn contributors(&self) -> &BTreeSet<String> {
        &self.participants
    }

    pub(in crate::store::work) fn rebind(&mut self) {
        self.owner.clear();
    }
}

impl Board {
    // v0.3.0 persisted immutable Run claims, but no assignment map.
    // Choose the last attempt before validating the evidence. A missing or
    // stale claim on a retry must not revive a previous owner's claim.
    pub(in crate::store::work) fn hydrate_legacy_owners(
        &mut self,
        db: &Connection,
        project: &str,
    ) -> Result<()> {
        self.legacy_owners.clear();
        let legacy: BTreeMap<_, _> = self
            .orders
            .iter()
            .filter(|o| !self.assignments.contains_key(&o.id))
            .map(|o| (o.id.as_str(), o))
            .collect();
        if legacy.is_empty() {
            return Ok(());
        }
        let mut st = db.prepare_cached(
            "WITH latest AS (
                SELECT max(w.rowid) AS seq FROM work_runs w
                WHERE w.project=? AND NOT EXISTS (SELECT 1 FROM meeting_runs m WHERE m.run=w.id)
                GROUP BY w.order_id)
             SELECT w.order_id,w.owner,p.identity,
                CASE WHEN w.ended_ms IS NULL THEN w.id END,e.claim->>'order_version',
                coalesce(w.ended_ms,w.started_ms)
             FROM latest a JOIN work_runs w ON w.rowid=a.seq
             JOIN project_instances i ON i.project=w.project
             JOIN run_environments e ON e.run=w.id AND e.claim->>'instance'=i.uid
             JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
             WHERE json_type(e.claim,'$.order_version')='integer' AND e.claim->>'meeting' IS NULL",
        )?;
        let mut rows = st.query([project])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let Some(order) = legacy.get(id.as_str()) else {
                continue;
            };
            let owner: String = row.get(1)?;
            let active: Option<String> = row.get(3)?;
            let version: i64 = row.get(4)?;
            if owner == order.owner
                && active == order.run
                && active.is_some() == (order.state == "RUNNING")
                && version > 0
                && (version as u64) <= order.version
            {
                self.legacy_owners.insert(id, (row.get(2)?, row.get(5)?));
            }
        }
        Ok(())
    }

    pub(in crate::store::work) fn record_assignments(&mut self, db: &Connection) -> Result<()> {
        if self.orders.is_empty() {
            return Ok(());
        }
        let now = now_ms();
        let mut profiles =
            db.prepare_cached("SELECT identity FROM person_profiles WHERE agent=?")?;
        for order in &self.orders {
            let Some(trace) = self.assignments.get_mut(&order.id) else {
                // Older, unproven history stays project-local. A new explicit
                // assignment or a signed claim supplies proof going forward.
                continue;
            };
            // Reassigning an old board entry supplies a new owner but
            // provides no evidence of when the original order was created.
            if trace.version == 0 && order.version == 1 {
                trace.created_ms = now;
                trace.sequence = self.version;
            }
            if trace.owner != order.owner {
                if let Some(previous) = trace.identity.take() {
                    trace.participants.insert(previous);
                }
                trace.owner.clone_from(&order.owner);
                trace.identity = profiles
                    .query_row([&order.owner], |r| r.get(0))
                    .optional()?;
            }
            // One timestamp per state keeps the record bounded. Individual
            // retries remain available in the immutable run ledger.
            if trace.last_state != order.state {
                trace.last_state.clone_from(&order.state);
                trace.milestones.insert(order.state.clone(), now);
            }
            if trace.version != order.version {
                trace.updated_ms = now;
                trace.version = order.version;
            }
        }
        Ok(())
    }

    pub(in crate::store::work) fn order_created_ms(&self, id: &str) -> Option<i64> {
        self.assignments
            .get(id)
            .map(|t| t.created_ms)
            .filter(|t| *t > 0)
    }

    pub(in crate::store::work) fn owner_identity(&self, order: &Order) -> Option<&str> {
        match self.assignments.get(&order.id) {
            Some(t) if t.owner == order.owner => t.identity.as_deref(),
            Some(_) => None,
            None => self
                .legacy_owners
                .get(&order.id)
                .map(|(identity, _)| identity.as_str()),
        }
    }
}

pub(super) fn order_key(board: &Board, o: &Order) -> (i64, u64, i64) {
    match board.assignments.get(&o.id) {
        Some(t) => (t.created_ms, t.sequence, t.updated_ms),
        None => (
            0,
            0,
            board.legacy_owners.get(&o.id).map_or(0, |(_, ms)| *ms),
        ),
    }
}

pub(super) fn milestones(board: &Board, o: &Order) -> Vec<Value> {
    let Some(trace) = board.assignments.get(&o.id) else {
        return vec![];
    };
    let mut events = trace.milestones.iter().collect::<Vec<_>>();
    events.sort_by_key(|(_, ms)| Reverse(**ms));
    events
        .into_iter()
        .map(|(state, ms)| json!({"state":state,"at_ms":ms}))
        .collect()
}

pub(super) fn participated(board: &Board, o: &Order, identity: &str) -> bool {
    board
        .assignments
        .get(&o.id)
        .is_some_and(|t| t.participants.contains(identity))
}

// Old attempts are displayable on the original project, never on a numeric
// successor's page. The claim must also belong to the live project instance.
pub(super) fn claims(
    db: &Connection,
    id: &str,
    identity: &str,
    scope: Option<&str>,
) -> Result<BTreeMap<(String, String), i64>> {
    let mut st = db.prepare(
        "SELECT i.uid,coalesce(mt.goal,w.order_id),max(coalesce(w.ended_ms,w.started_ms))
         FROM work_runs w JOIN project_instances i ON i.project=w.project
         JOIN run_environments e ON e.run=w.id AND e.claim->>'instance'=i.uid
         LEFT JOIN meeting_runs mr ON mr.run=w.id AND mr.uid=i.uid
         LEFT JOIN requirement_meetings mt ON mt.uid=i.uid AND mt.id=mr.meeting
         WHERE w.owner=?1 AND e.claim->>'owner_identity'=?2 AND (?3 IS NULL OR i.uid=?3)
         GROUP BY i.uid,coalesce(mt.goal,w.order_id)",
    )?;
    let mut out = BTreeMap::new();
    let mut rows = st.query(params![id, identity, scope])?;
    while let Some(row) = rows.next()? {
        out.insert((row.get(0)?, row.get(1)?), row.get(2)?);
    }
    Ok(out)
}

fn receipt_state(raw: Option<String>) -> &'static str {
    match raw.as_deref() {
        Some("FAILED" | "failed" | "timed_out") => "FAILED",
        Some("recorded") => "RECORDED",
        Some("superseded" | "stale" | "CANCELLED") => "CANCELLED",
        Some("SUBMITTED") => "SUBMITTED",
        Some("WAITING") => "WAITING",
        Some("READY") => "READY",
        _ => "UNKNOWN",
    }
}

fn failure(code: Option<String>) -> Option<String> {
    code.filter(|s| {
        matches!(
            s.as_str(),
            "invalid_action"
                | "invalid_leader_actions"
                | "invalid_work_result"
                | "invalid_dependencies"
                | "invalid_member"
                | "forbidden_or_invalid_transition"
                | "snapshot_order_changed"
                | "stale_integration"
                | "superseded_integration_check"
                | "superseded_conflict_order"
                | "work_order_locked"
                | "unfinished_children"
                | "project_not_active"
                | "meeting_required"
                | "staffing_required"
                | "wrong_parent"
                | "issue_locked"
                | "invalid_evidence"
                | "evidence_too_long"
                | "invalid_commit"
                | "commit_not_from_accepted_child"
                | "verification_result_required"
                | "invalid_note"
        )
    })
}

// Join to the stored completion decision rather than trusting action or error
// text returned by a host. Keep raw arguments, reports and provider logs out.
pub(super) fn runs(
    db: &Connection,
    q: &Query,
    req: &Value,
) -> Result<(Vec<Value>, Option<String>)> {
    let mut st = db.prepare(
        "SELECT w.id,w.project,i.uid,coalesce(mt.goal,w.order_id),w.started_ms,w.ended_ms,w.result IS NOT NULL AS closing,
          coalesce(l.response->>'state',m.receipt->>'state'),l.response->>'error',e.claim->>'harness',e.claim->>'requested_model',
          e.session->>'model',e.claim->>'requested_effort',e.session->>'effort',e.claim->>'meeting' IS NOT NULL,
          CASE WHEN json_type(w.result,'$.commit')='text' THEN w.result->>'commit' END,
          json_type(w.result,'$.evidence')='text',e.host IS NOT NULL,
          e.session->>'sent_effort',e.session->>'effort_status',m.meeting,m.stage,e.session IS NOT NULL AS session_open
         FROM work_runs w JOIN project_instances i ON i.project=w.project
         JOIN projects p ON p.name=i.project AND p.status!='deleted'
         JOIN run_environments e ON e.run=w.id AND e.claim->>'instance'=i.uid
         LEFT JOIN meeting_runs m ON m.run=w.id AND m.uid=i.uid
         LEFT JOIN requirement_meetings mt ON mt.uid=i.uid AND mt.id=m.meeting
         LEFT JOIN work_log l ON l.project=w.project AND l.actor=w.owner AND l.request_id='internal:finish-'||w.id
         WHERE w.owner=?1 AND e.claim->>'owner_identity'=?2 AND (?3 IS NULL OR i.uid=?3)
           AND (?4 IS NULL OR w.started_ms>=?4) AND (?5 IS NULL OR w.started_ms<=?5)
         ORDER BY w.rowid DESC")?;
    let mut rows = st.query(params![
        q.agent_id, q.identity, q.instance, q.from_ms, q.until_ms
    ])?;
    let mut out = vec![];
    let limit = q.limit.unwrap_or(24);
    let mut seeking = q.cursor.is_some();
    let mut filters = req.clone();
    filters.as_object_mut().unwrap().remove("cursor");
    let digest = sha256_hex(&filters.to_string());
    let token =
        |item: &Value| sha256_hex(&json!([digest, item["instance"], item["run"]]).to_string());
    while let Some(row) = rows.next()? {
        let run: String = row.get(0)?;
        let project: String = row.get(1)?;
        let order_id: String = row.get(3)?;
        let time: i64 = row.get(4)?;
        let ended: Option<i64> = row.get(5)?;
        let state = if ended.is_some() {
            receipt_state(row.get(7)?)
        } else if row.get("closing")? {
            "FINISHING"
        } else if row.get("session_open")? {
            "RUNNING"
        } else {
            "STARTING"
        };
        if !q.matches(state, time) || !q.contains(&[&order_id, &project, &run]) {
            continue;
        }
        let submitted = state == "SUBMITTED";
        let commit = row.get::<_, Option<String>>(15)?.filter(|s| {
            submitted && matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
        });
        let item = json!({"project":project,"instance":row.get::<_,String>(2)?,"run":run,"order_id":order_id,
            "started_ms":time,"ended_ms":ended,"state":state,"reason":failure(row.get(8)?),
            "harness":row.get::<_,Option<String>>(9)?,"requested":row.get::<_,Option<String>>(10)?,
            "actual":row.get::<_,Option<String>>(11)?,"effort":row.get::<_,Option<String>>(12)?,
            "reported_effort":row.get::<_,Option<String>>(13)?,
            "kind":if row.get::<_,bool>(14)?{"meeting"}else{"work"},
            "commit":commit,"evidence":submitted && row.get::<_,Option<bool>>(16)?.unwrap_or(false),
            "host_observed":row.get::<_,bool>(17)?,"sent_effort":row.get::<_,Option<String>>(18)?,
            "effort_status":row.get::<_,Option<String>>(19)?,
            "meeting_id":row.get::<_,Option<String>>(20)?,"stage":row.get::<_,Option<String>>(21)?});
        if seeking {
            seeking = q.cursor.as_ref() != Some(&token(&item));
        } else if out.len() == limit {
            let next = out.last().map(token);
            return Ok((out, next));
        } else {
            out.push(item);
        }
    }
    if seeking {
        return conflict("stale_people_cursor");
    }
    Ok((out, None))
}

// Report bodies are correspondence. Expose only the latest submission time
// and its reference when both the instance and the original person are known.
pub(super) fn reports(db: &Connection, q: &Query) -> Result<Vec<Value>> {
    let mut st = db.prepare(
        "SELECT i.project,i.uid,s.id,s.created_ms
         FROM project_instances i JOIN projects p ON p.name=i.project AND p.status!='deleted'
         JOIN person_signatures n ON n.kind='work-report:'||?2||':'||i.uid
         JOIN submissions s ON s.id=n.seq AND s.project_name=i.project AND s.sender=n.agent
         WHERE n.agent=?1 AND s.destination='0'
           AND (?3 IS NULL OR i.uid=?3) ORDER BY s.created_ms DESC,s.id DESC LIMIT 8",
    )?;
    let rows = st.query_map(params![q.agent_id, q.identity, q.instance], |r| {
        Ok(
            json!({"project":r.get::<_,String>(0)?,"instance":r.get::<_,String>(1)?,
            "submission_id":r.get::<_,i64>(2)?,"created_ms":r.get::<_,i64>(3)?}),
        )
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
