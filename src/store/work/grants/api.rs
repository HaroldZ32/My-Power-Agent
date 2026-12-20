//! UDS-only. A pause review and an execution review are deliberately
//! different requests. Both are checked against live state before commit.
use super::*;

fn closing(db: &Connection, p: &ProjectRecord, uid: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT id FROM work_runs WHERE project=?1 AND ended_ms IS NULL
         UNION SELECT id FROM snapshot_compositions WHERE uid=?2 AND state='building'
         UNION SELECT id FROM delivery_orders WHERE uid=?2 AND state IN ('PREPARING','ISSUED')",
    )?;
    let rows = stmt
        .query_map(params![p.name, uid], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn list(db: &Connection, p: &ProjectRecord, b: &Board, uid: &str, r: &Value) -> Result<Value> {
    models::check_fields(r, &["action", "expected_instance", "grant_id", "offset"])?;
    let id = r
        .get("grant_id")
        .map(|_| field(r, "grant_id"))
        .transpose()?;
    let offset = if r.get("offset").is_some() {
        integer(r.get("offset"), 0, i64::MAX, "invalid_offset")?
    } else {
        0
    };
    let mut stmt = db.prepare(
        "SELECT body,(SELECT revision FROM snapshot_projects WHERE uid=?1) FROM goal_grants WHERE uid=?1 AND (?2 IS NULL OR id=?2)
        ORDER BY created_ms DESC,rowid DESC LIMIT 21 OFFSET ?3",
    )?;
    let mut rows = stmt.query(params![uid, id, offset])?;
    let mut grants = vec![];
    while let Some(row) = rows.next()? {
        let mut g: Grant = decode(row.get(0)?)?;
        g.changed_baseline = row.get::<_, Option<i64>>(1)? != g.baseline;
        grants.push(g.value(db, b)?)
    }
    let more = grants.len() > 20;
    grants.truncate(20);
    let choices=b.orders.iter().filter(|o|o.parent.is_none() && matches!(o.state.as_str(),"READY"|"DRAFT"|"WAITING"|"RUNNING"))
        .map(|o|json!({"id":o.id,"outcome":o.outcome,"owner":o.owner,"state":o.state,"blockers":b.blockers(o,p)}))
        .collect::<Vec<_>>();
    Ok(
        json!({"instance":uid,"project":p.name,"version":b.version,"automatic":b.automatic,
        "in_flight":closing(db,p,uid)?,"goals":choices,"grants":grants,"more":more}),
    )
}

fn preview(db: &Connection, p: &ProjectRecord, b: &Board, uid: &str, r: &Value) -> Result<Value> {
    models::check_fields(
        r,
        &[
            "action",
            "expected_instance",
            "goal",
            "deadline_ms",
            "max_calls",
            "children",
            "meetings",
            "request_id",
            "review_id",
        ],
    )?;
    if !b.enabled
        || p.status != "active"
        || migration_pending(db, &p.name)?
        || crate::storage::maintenance::blocked(db)?
    {
        return conflict("active_on_demand_project_required");
    }
    let goal = field(r, "goal")?;
    let root = &b.orders[b.index(goal)?];
    if root.parent.is_some()
        || !b.leader(&root.owner)
        || !b.seats.contains_key(&root.owner)
        || !matches!(
            root.state.as_str(),
            "DRAFT" | "READY" | "WAITING" | "RUNNING"
        )
        || root.verifying.is_some()
    {
        return conflict("inactive_goal");
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_plans WHERE uid=? AND goal=?)",
        params![uid, goal],
        |row| row.get::<_, bool>(0),
    )? {
        return conflict("delivery_requires_separate_approval");
    }
    if root.state == "DRAFT"
        && !b.seats.iter().any(|(id, seat)| {
            !b.leader(id)
                && !b.runtime_errors.contains_key(id)
                && (p.snapshot_id.is_none() || seat.snapshot_allowed())
        })
    {
        return conflict("staffing_incomplete_team");
    }
    let baseline: Option<i64> = db
        .query_row(
            "SELECT revision FROM snapshot_projects WHERE uid=?",
            [uid],
            |r| r.get(0),
        )
        .optional()?;
    if baseline.is_some()
        && (root.depends_on.len() > 1 || delivery::drift::input(db, uid, goal)?.is_some())
    {
        return conflict("external_input_requires_project_review");
    }
    let deadline = integer(
        r.get("deadline_ms"),
        now_ms() + 1,
        i64::MAX,
        "invalid_grant_deadline",
    )?;
    let limit = integer(r.get("max_calls"), 1, 1024, "invalid_grant_budget")?;
    let meetings = r["meetings"]
        .as_bool()
        .ok_or_else(|| Error::Request("choose_meeting_scope".into()))?;
    let children = field(r, "children")?;
    if !matches!(children, "none" | "current" | "scope") {
        return invalid("invalid_child_scope");
    }
    let mut approved = BTreeMap::new();
    for o in &b.orders {
        if o.parent.as_deref() == Some(goal) && o.state != "CANCELLED" && children != "none" {
            runs::validate_grants(&o.write_paths, Some(root))?;
            approved.insert(&o.id, revision(o));
        }
    }
    let other = b
        .orders
        .iter()
        .filter(|o| {
            o.parent.is_none()
                && o.id != goal
                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED" | "DRAFT")
        })
        .map(|o| json!({"id":o.id,"outcome":o.outcome,"state":o.state}))
        .collect::<Vec<_>>();
    let active = Grant::open(db, &p.name)?.filter(|g| g.state(b) == "active");
    let in_flight = closing(db, p, uid)?;
    let step = if b.automatic {
        "pause"
    } else if active.is_some() {
        "stop"
    } else if !in_flight.is_empty() {
        "closing"
    } else {
        "authorize"
    };
    let requirement = meetings::requirement(root);
    let mut effect = json!({"step":step,"goal":goal,"instance":uid,"project":p.name,
        "version":b.version,"state":root.state,"leader":root.owner,"revision":requirement["revision"],
        "baseline":baseline,"scope":requirement["requirement"],"mode":if p.snapshot_id.is_some(){"snapshot"}else{"managed_git"},
        "children":children,"approved":approved,"meetings":meetings,"max_calls":limit,"deadline_ms":deadline,
        "automatic":b.automatic,"publish":step=="authorize"&&root.state=="DRAFT","other_goals":other,
        "in_flight":in_flight,"active_grant":active.map(|g|g.grant_id),"blockers":b.blockers(root,p)});
    if matches!(step, "pause" | "authorize") {
        effect["review_id"] = json!(sha256_hex(&effect.to_string()));
    }
    Ok(effect)
}

fn activate(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    view: &Value,
    key: &str,
) -> Result<Value> {
    super::reconcile(db, &p.name, b)?;
    let goal = field(view, "goal")?;
    if view["publish"] == true {
        let publish = json!({"action":"publish","id":goal});
        b.apply(p, "0", &publish)?;
        b.after_action(db, p, "0", &publish)?;
    }
    let o = &b.orders[b.index(goal)?];
    let max_calls = view["max_calls"].as_u64().unwrap() as u32;
    let grant = Grant {
        grant_id: format!("EG-{}", mint_random_hex(12)?),
        grantor: "0".into(),
        request_id: key.into(),
        instance: field(view, "instance")?.into(),
        goal: goal.into(),
        leader: o.owner.clone(),
        appointment: b.appointments.get(&o.owner).cloned(),
        revision: revision(o),
        write_paths: o.write_paths.clone(),
        baseline: view["baseline"].as_i64(),
        changed_baseline: false,
        children: field(view, "children")?.into(),
        approved: decode(view["approved"].to_string())?,
        meetings: view["meetings"] == true,
        deadline_ms: view["deadline_ms"].as_i64().unwrap(),
        max_calls,
        remaining: max_calls,
        claims: vec![],
        state: "active".into(),
        created_ms: now_ms(),
        closed_ms: None,
    };
    if grant.state(b) != "active" {
        return conflict("goal_grant_expired");
    }
    db.execute(
        "INSERT INTO goal_grants VALUES(?,?,?,?,?,?,?)",
        params![
            grant.instance,
            grant.grant_id,
            goal,
            grant.state,
            grant.deadline_ms,
            json!(grant).to_string(),
            grant.created_ms
        ],
    )?;
    grant.value(db, b)
}

pub(in crate::store::work) fn request(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    r: &Value,
) -> Result<ControlOutcome> {
    let uid = knowledge::uid(db, &p.name)?;
    if field(r, "expected_instance")? != uid {
        return conflict("stale_project_instance");
    }
    let op = field(r, "action")?;
    if r.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    match op {
        "grant.list" => return Ok(ControlOutcome::plain(list(db, p, b, &uid, r)?)),
        "grant.preview" => return Ok(ControlOutcome::plain(preview(db, p, b, &uid, r)?)),
        "grant.apply" | "grant.pause" | "grant.stop" => {}
        _ => return invalid("unknown_grant_action"),
    }
    let key = name(r.get("request_id"), "missing_request_id")?;
    if key.starts_with("internal:") {
        return invalid("reserved_request_id");
    }
    if let Some(prior) = replay(db, &p.name, "0", key, r)? {
        return Ok(ControlOutcome::plain(prior));
    }
    let mut result = if op == "grant.stop" {
        models::check_fields(
            r,
            &["action", "grant_id", "expected_instance", "request_id"],
        )?;
        let id = field(r, "grant_id")?;
        let mut g = Grant::open(db, &p.name)?
            .filter(|g| g.grant_id == id)
            .ok_or_else(|| Error::Conflict("inactive_goal_grant".into()))?;
        let state = g.state(b).to_owned();
        g.close(if state == "active" { "revoked" } else { &state });
        g.save(db)?;
        g.value(db, b)?
    } else {
        let view = preview(db, p, b, &uid, r)?;
        if field(r, "review_id")? != view["review_id"] {
            return conflict("stale_grant_review");
        }
        match (op, view["step"].as_str()) {
            ("grant.pause", Some("pause")) => {
                b.apply(p, "0", &json!({"action":"automatic","on":false}))?;
                json!({"state":"paused_queue","goal":view["goal"],"in_flight":view["in_flight"]})
            }
            ("grant.apply", Some("authorize")) => activate(db, p, b, &view, key)?,
            _ => return conflict("stale_grant_review"),
        }
    };
    b.version += 1;
    result["instance"] = json!(uid);
    result["version"] = json!(b.version);
    result["automatic"] = json!(b.automatic);
    result["receipt_id"] = json!(key);
    b.save(db, &p.name)?;
    log(db, &p.name, "0", key, r, &result)?;
    Ok(changed(&p.name, result))
}
