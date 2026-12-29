//! Local action previews never enqueue a message. Only a matching reviewed
//! request may enter the normal secretary plan and receipt lifecycle.
use super::*;

fn totals(board: &Board) -> BTreeMap<&str, (usize, usize)> {
    let mut counts = BTreeMap::new();
    for child in &board.orders {
        if let Some(id) = child.parent.as_deref() {
            if child.state != "CANCELLED" {
                let (accepted, total) = counts.entry(id).or_insert((0, 0));
                *total += 1;
                *accepted += usize::from(child.state == "ACCEPTED");
            }
        }
    }
    counts
}

#[derive(Default)]
pub(in crate::store::work) struct Activity {
    // Run ID, closing, and whether the host has actually joined the session.
    active: BTreeMap<String, (String, String, bool, bool)>,
    pub(super) scope: String,
    pub(super) execution: admission::Gate,
    occupied: BTreeSet<String>,
    pub(in crate::store::work) updated: BTreeMap<String, i64>,
}
impl Activity {
    pub(in crate::store::work) fn current(
        db: &Connection,
        project: &str,
        b: &Board,
    ) -> Result<Self> {
        let mut activity = Self {
            execution: admission::Gate::load(db, project, b)?,
            scope: project.to_owned(),
            ..Default::default()
        };
        // Probe the active-owner index and the exact Run IDs. A busy owner
        // can belong to another project, but unrelated Runs never contribute.
        if b.orders.is_empty() {
            return Ok(activity);
        }
        let owners = b.orders.iter().map(|o| &o.owner).collect::<BTreeSet<_>>();
        let runs = b
            .orders
            .iter()
            .filter_map(|o| o.run.as_ref())
            .collect::<Vec<_>>();
        let mut st = db.prepare_cached(
            "SELECT w.project,w.owner,w.id,w.result IS NOT NULL,e.session IS NOT NULL
             FROM work_runs w LEFT JOIN run_environments e ON e.run=w.id WHERE w.rowid IN (
               SELECT rowid FROM work_runs WHERE ended_ms IS NULL AND owner IN (SELECT value FROM json_each(?1))
               UNION SELECT rowid FROM work_runs WHERE ended_ms IS NULL AND id IN (SELECT value FROM json_each(?2)))",
        )?;
        let mut rows = st.query(params![json!(owners).to_string(), json!(runs).to_string()])?;
        while let Some(r) = rows.next()? {
            let owner: String = r.get(1)?;
            activity.occupied.insert(owner);
            activity
                .active
                .insert(r.get(2)?, (r.get(0)?, r.get(1)?, r.get(3)?, r.get(4)?));
        }
        Ok(activity)
    }

    pub(in crate::store::work) fn load(db: &Connection, project: &str, b: &Board) -> Result<Self> {
        let mut activity = Self::current(db, project, b)?;
        let mut st=db.prepare(
            "SELECT item, max(time) FROM (
               SELECT order_id AS item, coalesce(ended_ms,started_ms) AS time FROM work_runs WHERE project=?1
               UNION ALL SELECT coalesce(json_extract(response,'$.id'),json_extract(request,'$.id')),
               created_ms FROM work_log WHERE project=?1
             ) WHERE item IS NOT NULL GROUP BY item"
        )?;
        let mut rows = st.query([project])?;
        while let Some(r) = rows.next()? {
            if let Ok(id) = r.get::<_, String>(0) {
                activity.updated.insert(id, r.get(1)?);
            }
        }
        Ok(activity)
    }

    pub(in crate::store::work) fn phase(
        &self,
        board: &Board,
        order: &Order,
        blockers: &mut Vec<String>,
    ) -> (&'static str, &'static str) {
        if order.merged_into.is_some() {
            blockers.clear();
            return ("merged", "view_survivor");
        }
        match order.state.as_str() {
            "READY" => {
                if let Some(reason) = self.execution.reason(order) {
                    if !blockers.iter().any(|v| v == reason) {
                        blockers.push(reason.into());
                    }
                }
                if board.enabled {
                    if crate::orchestrator::is_host_mode_off_env() {
                        blockers.push("executor_off".into());
                    }
                    if self.occupied.contains(&order.owner) {
                        blockers.push("owner_busy".into());
                    }
                }
                (
                    "queued",
                    if blockers.is_empty() {
                        "claim"
                    } else {
                        "resolve_blockers"
                    },
                )
            }
            "RUNNING" => match order
                .run
                .as_ref()
                .and_then(|id| self.active.get(id))
                .filter(|(project, _, _, _)| project == &self.scope)
            {
                Some((_, _, true, _)) => ("finishing", "wait"),
                Some((_, owner, _, true)) if owner == &order.owner => ("running", "wait"),
                Some(_) => ("starting", "wait"),
                None if !board.enabled => ("running", "wait"),
                None => ("unverified", "refresh"),
            },
            "WAITING" if !order.meeting_waits.is_empty() => ("waiting", "meeting"),
            "WAITING" => ("waiting", "answer"),
            "SUBMITTED" if board.needs_transfer(order) => ("user_review", "review_evidence"),
            "SUBMITTED" if order.parent.is_some() => ("leader_review", "leader_decides"),
            "SUBMITTED" => ("user_review", "review_evidence"),
            "ACCEPTED" => ("accepted", "check_delivery"),
            "FAILED" => ("failed", "inspect_retry"),
            "DRAFT" => ("draft", "edit"),
            "CANCELLED" => ("cancelled", "none"),
            _ => ("unverified", "refresh"),
        }
    }
}

pub(super) fn progress(db: &Connection, project: &str, query: &str) -> Result<Value> {
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let uid = knowledge::uid(db, project)?;
    let board = Board::load(db, &p)?;
    let counts = totals(&board);
    let activity = Activity::load(db, project, &board)?;
    let query = if query == project { "" } else { query };
    let exact = board.orders.iter().any(|o| o.id == query);
    let needle = query.to_lowercase();
    let profiles = overview::people(db)?;
    let mut cards = vec![];
    for (o, stage) in overview::order_activity(&board, &activity, &p.status, &profiles) {
        if !query.is_empty()
            && o.id != query
            && (exact || !o.outcome.to_lowercase().contains(&needle))
        {
            continue;
        }
        let (accepted, total) = counts.get(o.id.as_str()).copied().unwrap_or_default();
        let updated = activity.updated.get(&o.id).copied().unwrap_or(p.updated_ms);
        let name = profiles
            .get(&o.owner)
            .filter(|(_, identity)| board.owner_verified(o, identity))
            .map(|(name, _)| name);
        cards.push(json!({"id":o.id,"parent":o.parent,"version":o.version,"outcome":o.outcome,"owner":o.owner,"merged_into":o.merged_into,
            "display_name":name,"phase":stage.phase,"accepted":accepted,"children":total,
            "blockers":stage.blockers,"next":stage.next,"actor":stage.actor,"attention":stage.attention,
            "decision":stage.decision,"updated_ms":updated}));
    }
    if !query.is_empty() && cards.len() != 1 {
        let choices = cards
            .iter()
            .map(|v| json!({"id":v["id"],"outcome":v["outcome"]}))
            .collect::<Vec<_>>();
        return Ok(json!({"status":"clarify","project":project,"instance":uid,
            "summary":if choices.is_empty(){"没找到这个目标，请核对工单号。"}else{"有多个目标，请指定工单号。"},"choices":choices}));
    }
    Ok(
        json!({"status":"done","project":project,"instance":uid,"version":board.version,
        "stopped":board.dispatch.paused(),"automatic":board.automatic,"executor":!crate::orchestrator::is_host_mode_off_env(),"cards":cards}),
    )
}

pub(super) fn review(tx: &Transaction<'_>, input: &Value, plan: &mut Value) -> Result<Value> {
    let project = field(plan, "project")?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let board = Board::load(tx, &p)?;
    let steps = plan["pending"]
        .as_array()
        .ok_or_else(|| Error::Conflict("action_review_changed".into()))?;
    if steps.len() != 1 || matches!(steps[0]["action"].as_str(), Some("team" | "import")) {
        return conflict("separate_intake_required");
    }
    let mut card = steps[0].clone();
    card.as_object_mut().unwrap().remove("idempotency_key");
    let mut people = vec![];
    let mut st = tx.prepare_cached("SELECT display_name FROM person_profiles WHERE agent=?")?;
    for (id, seat) in &board.seats {
        let name: Option<String> = st.query_row([id], |r| r.get(0)).optional()?;
        people.push(
            json!({"id":id,"display_name":name,"leader":board.leader(id),"harness":seat.harness,
            "model":seat.model}),
        );
    }
    if card["action"] == "create" && card["write_paths"].is_null() {
        card["write_paths"] = json!([]);
    }
    card["members"] = json!(people);
    card["leader"] = json!(board.leader);
    card["queued"] = json!(board
        .orders
        .iter()
        .filter(|o| o.state == "READY" && board.blockers(o, &p).is_empty())
        .count());
    card["mode"] = json!(if board.enabled {
        "on_demand"
    } else {
        "resident"
    });
    let execution = admission::Gate::load(tx, project, &board)?;
    card["automatic"] = json!(board.automatic);
    card["stopped"] = json!(execution.paused());
    card["may_start"] = json!(if card["action"] == "automatic" {
        card["on"] == true
    } else {
        !execution.paused()
            && if card["action"] == "create" {
                !matches!(card["dispatch_intent"].as_str(), Some("hold" | "draft"))
                    && card["draft"] != true
                    && card["hold"] != true
                    && (!board.enabled || board.automatic || card["dispatch_intent"] == "execute")
            } else {
                board
                    .orders
                    .iter()
                    .any(|o| o.id == card["id"] && execution.reason(o).is_none())
            }
    });
    if board.enabled {
        card["executor"] = json!(!crate::orchestrator::is_host_mode_off_env());
    }
    card["follow_up"] = plan["follow_up"].clone();
    if let Some(o) = board.orders.iter().find(|o| card["id"] == o.id) {
        card["outcome"] = json!(o.outcome);
        card["scope"] = json!(o.scope);
        card["acceptance"] = json!(o.acceptance);
        card["owner"] = json!(o.owner);
    }
    if card["action"] == "create"
        && (board.leader.is_none()
            || !board
                .seats
                .keys()
                .any(|id| !board.leader(id) && !board.runtime_errors.contains_key(id)))
    {
        return Ok(
            json!({"status":"needs_team","project":project,"summary":"先核对负责人和成员，再确认交办。"}),
        );
    }
    let mut result = json!({"status":"review","project":project,"instance":plan["instance"],"version":plan["expected_version"],
        "policy_version":plan["version"],"request_id":input["request_id"],"text":input["text"],"card":card});
    let digest = sha256_hex(&result.to_string());
    result["review_id"] = json!(digest);
    if input["action"] != "preview" {
        if input["review_id"] != digest {
            return conflict("action_review_changed");
        }
        plan["review_id"] = json!(digest);
        if card["action"] == "automatic" || plan["_constraints"]["review"] == true {
            // The operator has already confirmed this exact local preview.
            plan["decision"] = json!(true);
            plan["status"] = json!("running");
            plan.as_object_mut().unwrap().remove("summary");
        }
    }
    Ok(result)
}
