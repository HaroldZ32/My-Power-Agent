//! A local user can permit one exchange of two projects' ordinary heads.
//! The manager can recommend an order before or after that permission.
//! Only the live connection holds either half of the authority to execute.
use super::*;

mod grants;
pub(super) use self::grants::{consume, handle};

pub(in crate::store) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS claim_permissions(
            owner TEXT PRIMARY KEY, id TEXT UNIQUE NOT NULL, scope TEXT NOT NULL,
            created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, active INTEGER NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS claim_preferences(
            owner TEXT PRIMARY KEY, problem TEXT UNIQUE NOT NULL, ticket TEXT NOT NULL,
            scope TEXT NOT NULL, proposal TEXT,
            permission_id TEXT REFERENCES claim_permissions(id) ON DELETE CASCADE);",
    )
}

// A partially configured pair cannot disable the existing conflict review.
fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(None),
    }
}

// The first eligible order decides whether the pair qualifies. Never
// skip another worker's turn to manufacture a shared head.
pub(in crate::store::work) fn fresh_head<'a>(
    db: &Connection,
    p: &ProjectRecord,
    b: &'a Board,
    request: &Value,
    owner: &str,
) -> Result<Option<&'a Order>> {
    let uid = field(request, "instance")?;
    for o in &b.orders {
        if queue_ready(db, uid, p, b, o)? {
            let matches = request["phase"] == "ready"
                && request["order"] == o.id
                && o.owner == owner
                && once::fresh(db, uid, p, b, o)?;
            return Ok(matches.then_some(o));
        }
    }
    Ok(None)
}

pub(super) fn reserve(
    db: &Connection,
    m: &Value,
    row: &Value,
    ticket: &str,
    installed: &[&str],
) -> Result<Option<Value>> {
    let Some(requests) = row["requests"].as_array().filter(|a| a.len() == 2) else {
        return Ok(None);
    };
    let owner = field(row, "agent")?;
    let instances = json!([requests[0]["instance"], requests[1]["instance"]]);
    let Some(scope) = optional(grants::scope(db, m, owner, &instances))? else {
        return Ok(None);
    };
    for request in requests {
        let Some(p) = Store::query_project(db, field(request, "project")?)? else {
            return Ok(None);
        };
        let b = Board::load_with_hosts(db, &p, Some(installed))?;
        if fresh_head(db, &p, &b, request, owner)?.is_none() {
            return Ok(None);
        }
    }
    // Only a live grant owns this ticket. A later grant can bind an
    // unassigned ticket, including one reserved after an older grant expired.
    db.execute(
        "INSERT INTO temp.claim_preferences VALUES(?1,?2,?3,?4,NULL,(
            SELECT id FROM temp.claim_permissions WHERE owner=?1 AND scope=?4
            AND active=1 AND created_ms<=?5 AND ?5<expires_ms))
         ON CONFLICT(owner) DO UPDATE SET problem=excluded.problem,ticket=excluded.ticket,
            scope=excluded.scope,proposal=NULL,permission_id=excluded.permission_id",
        params![
            owner,
            field(row, "problem")?,
            ticket,
            scope.to_string(),
            now_ms()
        ],
    )?;
    Ok(Some(json!({"protocol":1,"instances":instances,
        "effect":"prefer_one_shared_owner_head_once_if_delegated"})))
}

pub(super) fn stage(
    db: &Connection,
    row: &Value,
    reply: &Value,
    body: &Value,
    mut plan: Value,
    out: &mut ControlOutcome,
) -> Result<Value> {
    let target = field(reply, "project_ref")?;
    let requests = row["requests"]
        .as_array()
        .ok_or_else(|| Error::Conflict("coordination_changed".into()))?;
    let Some(chosen) = requests.iter().find(|r| r["instance"] == target) else {
        return invalid("invalid_priority_target");
    };
    let Some(other) = requests.iter().find(|r| r["instance"] != target) else {
        return invalid("invalid_priority_target");
    };
    let problem = field(row, "problem")?;
    if db.execute(
        "UPDATE temp.claim_preferences SET proposal=?1
         WHERE problem=?2 AND ticket=?3 AND owner=?4 AND proposal IS NULL",
        params![
            field(&plan, "proposal_id")?,
            problem,
            field(body, "ticket")?,
            field(row, "agent")?
        ],
    )? != 1
    {
        return Ok(stale("revoked"));
    }
    plan["status"] = json!("suggestion");
    plan["choice"] = json!("cross_once");
    plan["candidate"] = json!({"owner":row["agent"],"preferred":chosen,"deferred":other});
    plan["next"] = json!("user_or_leader");
    out.events
        .extend(changed(field(chosen, "project")?, Value::Null).events);
    receipt(db, problem, plan)
}

fn stale(reason: &str) -> Value {
    json!({"status":"stale","changed":[reason],"next":"user_or_leader"})
}

pub(super) fn receipt(db: &Connection, problem: &str, mut plan: Value) -> Result<Value> {
    if plan
        .get("expires_ms")
        .is_some_and(|v| v.as_i64().is_none_or(|t| t <= now_ms()))
        || !db
            .prepare("SELECT 1 FROM sqlite_temp_schema WHERE name='claim_preferences'")?
            .exists([])?
    {
        return Ok(stale("cross_once"));
    }
    let Some((scope, authorized)) = db
        .query_row(
            "SELECT p.scope,p.permission_id IS NOT NULL FROM temp.claim_preferences p
             WHERE p.problem=?1 AND p.proposal=?2 AND (p.permission_id IS NULL OR EXISTS(
                SELECT 1 FROM temp.claim_permissions g
                WHERE g.id=p.permission_id AND g.owner=p.owner AND g.scope=p.scope
                AND g.active=1 AND g.created_ms<=?3 AND ?3<g.expires_ms))",
            params![problem, field(&plan, "proposal_id")?, now_ms()],
            |r| Ok((stored_json(r.get(0)?)?, r.get::<_, bool>(1)?)),
        )
        .optional()?
    else {
        return Ok(stale("cross_once"));
    };
    if !grants::current(db, &appointment(db)?, &scope)? {
        return Ok(stale("cross_once"));
    }
    plan["next"] = json!(if authorized {
        "next_claim"
    } else {
        "local_delegation"
    });
    Ok(plan)
}

fn matches_head(db: &Connection, selection: &Selection, candidate: &Value) -> Result<bool> {
    let (p, b, idx) = selection;
    let o = &b.orders[*idx];
    let uid = knowledge::uid(db, &p.name)?;
    Ok(candidate["project"] == p.name
        && candidate["instance"] == uid
        && candidate["order"] == o.id
        && candidate["version"] == o.version
        && candidate["appointment"] == json!(b.appointments.get(&o.owner))
        && once::fresh(db, &uid, p, b, o)?)
}

fn recheck(
    db: &Connection,
    first: &Selection,
    second: &Selection,
    problem: &str,
    scope: &Value,
    body: &Value,
) -> Result<bool> {
    let m = appointment(db)?;
    let plan = &body["result"];
    let c = &plan["candidate"];
    if !grants::current(db, &m, scope)?
        || m["epoch"] != plan["epoch"]
        || m["agent"] != plan["agent"]
        || c["owner"] != scope["owner"]
        || body["contact"].is_object()
        || !matches_head(db, first, &c["deferred"])?
        || !matches_head(db, second, &c["preferred"])?
    {
        return Ok(false);
    }
    let Some(installed) = environment::installed_hosts(db)? else {
        return Ok(false);
    };
    let hosts: Vec<_> = installed.iter().map(String::as_str).collect();
    let view = scan::snapshot(db, &m, Some(&hosts))?;
    let Some(row) = view["conflicts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["problem"] == problem)
    else {
        return Ok(false);
    };
    let mut row = row.clone();
    row["review"] = Value::Null;
    let state = actions::observation(db, Some(&m), &row, &json!({"installed":installed}))?;
    let once_offered = body["source"]["conflict"]["options"]["move_once"]["protocol"] == 1;
    Ok(state["available"] == true
        && state == body["checks"]
        && once::offer(db, &view, &row, once_offered.then_some(hosts.as_slice()))?
            == body["source"])
}

pub(super) fn clear(tx: &Transaction<'_>, problem: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM temp.claim_preferences WHERE problem=?",
        [problem],
    )?;
    Ok(())
}

// Only called after global arbitration has found exactly two ordinary
// heads and no meeting. Both are already in the replay's original heads.
pub(in crate::store::work) fn take(
    tx: &Transaction<'_>,
    first: &Selection,
    second: &Selection,
) -> Result<(Option<once::Shift>, bool)> {
    let owner = &first.1.orders[first.2].owner;
    if *owner != second.1.orders[second.2].owner {
        return Ok((None, false));
    }
    let Some((id, scope, problem, proposal)) = tx
        .query_row(
            "SELECT g.id,g.scope,p.problem,p.proposal
         FROM temp.claim_permissions g JOIN temp.claim_preferences p USING(owner,scope)
         WHERE g.owner=?1 AND g.id=p.permission_id AND g.active=1 AND p.proposal IS NOT NULL
           AND g.created_ms<=?2 AND ?2<g.expires_ms",
            params![owner, now_ms()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    stored_json(r.get(1)?)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok((None, false));
    };
    let (pending, retired) = once::inspect(tx, second)?;
    if pending.is_some() {
        return Ok((None, false));
    }
    // A Git probe may commit retirement of either project's stale move.
    // Leave the live preference bound until consuming the grant cascades.
    let Some(mut body) = once::suggestion(tx, &problem, &proposal, "cross_once")? else {
        clear(tx, &problem)?;
        return Ok((None, true));
    };
    if optional(recheck(tx, first, second, &problem, &scope, &body))? != Some(true) {
        clear(tx, &problem)?;
        body["result"] = stale("cross_once");
        save(tx, &problem, &body)?;
        return Ok((None, true));
    }
    Ok((
        Some(once::Shift {
            index: second.2,
            uid: knowledge::uid(tx, &second.0.name)?,
            problem,
            body,
            delegation: Some(id),
        }),
        retired,
    ))
}
