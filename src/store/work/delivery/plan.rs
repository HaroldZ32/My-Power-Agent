//! Bind user-supplied targets to a promoted secretary goal. Only the
//! projection of each request enters the Leader's read-only Run.
use super::*;

pub(in crate::store) fn initialize_delivery_plans(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "delivery_plans")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE delivery_plans(
            uid TEXT NOT NULL,goal TEXT NOT NULL,order_id TEXT NOT NULL,
            revision INTEGER NOT NULL,snapshot_id TEXT NOT NULL,requests TEXT NOT NULL,
            targets TEXT NOT NULL,delivery_ids TEXT,PRIMARY KEY(uid,goal),
            FOREIGN KEY(uid,order_id) REFERENCES secretary_followups(uid,order_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::DELIVERY_PLAN_WRITER; 2],
    )?;
    tx.commit()
}

fn requests(db: &Connection, uid: &str, b: &Board, r: &Value) -> Result<Value> {
    let v = promotion::approved(db, uid, r)?;
    let id = field(r, "order_id")?;
    issuance::check_delivery(db, uid, id)?;
    let source = &b.orders[b.index(id)?];
    if v["order_id"] != id
        || v["revision"] != r["revision"]
        || source.state != "ACCEPTED"
        || source
            .integration
            .as_ref()
            .is_none_or(|g| g["promoted_revision"] != r["revision"])
    {
        return conflict("delivery_source_changed");
    }
    let requested: Value = db
        .query_row(
            "SELECT f.deliveries FROM secretary_followups f
         JOIN secretary_matters m ON m.uid=f.uid AND m.order_id=f.order_id AND m.op=f.op
         WHERE f.uid=? AND f.order_id=? AND m.state NOT IN ('done','cancelled')",
            params![uid, id],
            |row| stored_json(row.get(0)?),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("delivery_request_closed".into()))?;
    let mut remaining = requested.as_array().into_iter().flatten();
    let Some(targets) = r["targets"].as_array().filter(|items| !items.is_empty()) else {
        return invalid("missing_delivery_targets");
    };
    let mut selected = Vec::new();
    for t in targets {
        let method = field(t, "method")?;
        let request = remaining
            .find(|d| d["method"] == method)
            .ok_or_else(|| Error::Request("unrequested_delivery".into()))?;
        if t.as_object()
            .unwrap()
            .keys()
            .any(|k| !matches!(k.as_str(), "method" | "destination" | "baseline"))
        {
            return invalid("unsupported_delivery_field");
        }
        let (dest, _, base) = crate::delivery::spec(t).map_err(Error::Request)?;
        match method {
            "archive" if t.get("baseline").is_none() => (),
            "github"
                if dest["base_ref"] == request["base_ref"]
                    && dest["pull_request"].is_object()
                    && request["pull_request"] == true
                    && request["merge"] == false =>
            {
                let revision = integer(base.get("revision"), 1, i64::MAX, "invalid_revision")?;
                if promotion::get(db, uid, revision)?["snapshot_id"] != base["snapshot_id"] {
                    return conflict("delivery_baseline_mismatch");
                }
            }
            _ => return invalid("unrequested_delivery"),
        }
        selected.push(request.clone());
    }
    Ok(json!(selected))
}

pub(in crate::store::work) fn prepare(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    r: &Value,
) -> Result<Value> {
    if p.status != "active" {
        return conflict("project_not_active");
    }
    if r.as_object().unwrap().keys().any(|k| {
        !matches!(
            k.as_str(),
            "action"
                | "expected_instance"
                | "version"
                | "request_id"
                | "order_id"
                | "revision"
                | "snapshot_id"
                | "targets"
        )
    }) {
        return invalid("unsupported_delivery_field");
    }
    let uid = knowledge::uid(db, &p.name)?;
    let id = field(r, "order_id")?;
    issuance::check_delivery(db, &uid, id)?;
    let selected = requests(db, &uid, b, r)?;
    let revision = integer(r.get("revision"), 1, i64::MAX, "invalid_revision")?;
    let snapshot = field(r, "snapshot_id")?;
    let mut q = db.prepare(
        "SELECT goal,delivery_ids IS NOT NULL FROM delivery_plans AS p
        WHERE uid=?1 AND order_id=?2 AND revision=?3 AND EXISTS(
            SELECT 1 FROM json_each(p.requests) a JOIN json_each(?4) b
            ON json_extract(a.value,'$.method')=json_extract(b.value,'$.method'))",
    )?;
    let mut rows = q.query(params![uid, id, revision, selected.to_string()])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, bool>(1)?
            || b.orders[b.index(&row.get::<_, String>(0)?)?].state != "CANCELLED"
        {
            return conflict("delivery_already_planned");
        }
    }
    let work = json!({
        "scope": "delivery",
        "outcome": format!("Review the requested deliveries of approved v{revision} for {id}."),
        "acceptance": "Propose the bound targets for separate user approval. Do not publish or merge."
    });
    let goal = b.create("0", &work)?;
    let i = b.index(&goal)?;
    b.orders[i].snapshot_base = Some(snapshot.into());
    db.execute(
        "INSERT INTO delivery_plans VALUES(?,?,?,?,?,?,?,NULL)",
        params![
            uid,
            goal,
            id,
            revision,
            snapshot,
            selected.to_string(),
            r["targets"].to_string()
        ],
    )?;
    Ok(
        json!({"id":goal,"order_id":id,"revision":revision,"snapshot_id":snapshot,"requests":selected}),
    )
}

pub(in crate::store::work) fn annotate(
    db: &Connection,
    uid: &str,
    orders: &mut [Value],
) -> Result<()> {
    let mut q = db.prepare(
        "SELECT goal,json_object('order_id',order_id,'revision',revision,'snapshot_id',snapshot_id,
            'requests',json(requests),'delivery_ids',json(delivery_ids))
         FROM delivery_plans WHERE uid=?1 AND (?2 IS NULL OR goal=?2)",
    )?;
    let only = if let [one] = orders {
        one["id"].as_str()
    } else {
        None
    };
    let mut plans = q
        .query_map(params![uid, only], |r| {
            Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    for o in orders {
        if let Some(plan) = plans.remove(field(o, "id")?) {
            o["delivery_plan"] = plan;
        }
    }
    Ok(())
}

pub(in crate::store::work) fn guard(db: &Connection, p: &ProjectRecord, r: &Value) -> Result<()> {
    if !matches!(r["action"].as_str(), Some("revise" | "rework" | "cancel"))
        || p.snapshot_id.is_none()
    {
        return Ok(());
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_plans WHERE uid=?1 AND goal=?2
            AND (?3 != 'cancel' OR delivery_ids IS NOT NULL))",
        params![
            knowledge::uid(db, &p.name)?,
            r["id"].as_str(),
            r["action"].as_str()
        ],
        |row| row.get::<_, bool>(0),
    )? {
        return conflict("immutable_delivery_plan");
    }
    Ok(())
}

// Called inside the Run completion savepoint. The host can wait or submit
// exactly this plan. Any error rolls back every order, event, card and pin.
pub(in crate::store::work) fn complete(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
    goal: &str,
    reply: &Value,
) -> Result<bool> {
    let uid = knowledge::uid(db, &p.name)?;
    let Some(r) = db
        .query_row(
            "SELECT json_object('order_id',order_id,'revision',revision,'snapshot_id',snapshot_id,
            'requests',json(requests),'targets',json(targets),'delivery_ids',json(delivery_ids))
        FROM delivery_plans WHERE uid=? AND goal=?",
            params![uid, goal],
            |row| stored_json(row.get(0)?),
        )
        .optional()?
    else {
        return Ok(false);
    };
    if !b.leader(actor) || !r["delivery_ids"].is_null() || reply.get("integrate").is_some() {
        return conflict("invalid_delivery_plan");
    }
    if reply["action"] == "wait" && reply.get("actions").is_none_or(|v| v == &json!([])) {
        return Ok(true);
    }
    if reply["action"] != "submit" || reply["actions"] != json!([{"action":"delivery.propose"}]) {
        return invalid("expected_delivery_proposal");
    }
    if requests(db, &uid, b, &r)? != r["requests"] {
        return conflict("delivery_request_changed");
    }
    let mut ids = Vec::new();
    for target in r["targets"].as_array().unwrap() {
        let mut proposal = target.clone();
        proposal["action"] = json!("delivery.create");
        proposal["revision"] = r["revision"].clone();
        proposal["snapshot_id"] = r["snapshot_id"].clone();
        proposal["acceptance"] = json!(if target["method"] == "archive" {
            "Verify the approved snapshot in a new source archive."
        } else {
            "Verify the new branch and pull request against the requested base. Do not merge."
        });
        let order = edit(db, p, b, actor, &proposal)?;
        ids.push(order["id"].clone());
    }
    if db.execute(
        "UPDATE delivery_plans SET delivery_ids=? WHERE uid=? AND goal=? AND delivery_ids IS NULL",
        params![json!(ids).to_string(), uid, goal],
    )? != 1
    {
        return conflict("delivery_already_planned");
    }
    Ok(true)
}
