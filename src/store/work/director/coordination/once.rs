//! A connection-local preference for a single ordinary claim. Only the
//! suggestion and actual receipt survive a restart. Neither can arm a turn.
use super::*;

pub(super) fn fresh(
    db: &Connection,
    uid: &str,
    p: &ProjectRecord,
    b: &Board,
    order: &Order,
) -> Result<bool> {
    Ok(order.run.is_none()
        && !order.resuming_scope()
        && order.integration.is_none()
        && order.depends_on.len() <= 1
        && order.snapshot_blockers.is_empty()
        && queue_ready(db, uid, p, b, order)?
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE uid=?1 AND order_id=?2)
                OR EXISTS(SELECT 1 FROM work_runs WHERE project=?3 AND order_id=?2)",
            params![uid, order.id, p.name],
            |r| r.get::<_, bool>(0),
        )?)
}

fn eligible(db: &Connection, p: &ProjectRecord, b: &Board, c: &Value) -> Result<bool> {
    let uid = knowledge::uid(db, &p.name)?;
    let before = &b.orders[b.index(field(c, "before")?)?];
    let target = &b.orders[b.index(field(c, "order")?)?];
    if c["project"] != p.name
        || c["owner"] != target.owner
        || c["version"] != target.version
        || target.owner == before.owner
        || migration_pending(db, &p.name)?
        || !can_delegate(
            b,
            p,
            &json!({"action":"move","id":target.id,"position":c["position"]}),
        )
    {
        return Ok(false);
    }
    for order in [before, target] {
        if !fresh(db, &uid, p, b, order)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn offer(
    db: &Connection,
    snapshot: &Value,
    row: &Value,
    installed: Option<&[&str]>,
) -> Result<Value> {
    let c = &row["options"]["move"]["candidate"];
    if installed.is_some() && snapshot["level"] == 2 && c.is_object() {
        let name = field(c, "project")?;
        if let Some(p) = Store::query_project(db, name)? {
            if eligible(db, &p, &Board::load_with_hosts(db, &p, installed)?, c)? {
                return Ok(offered(snapshot, row));
            }
        }
    }
    Ok(context(snapshot, row))
}

fn offered(snapshot: &Value, row: &Value) -> Value {
    let mut input = context(snapshot, row);
    input["conflict"]["options"]["move_once"] = json!({"protocol":1,
        "effect":"prefer_listed_move_candidate_on_next_project_claim_only"});
    input
}

pub(super) fn stage(
    tx: &Transaction<'_>,
    row: &Value,
    mut plan: Value,
    out: &mut ControlOutcome,
) -> Result<Value> {
    let project = field(&plan["candidate"], "project")?.to_owned();
    // The connection is the activation boundary. A receipt lookup, even
    // after re-enabling the feature, never inserts into this table.
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS next_claim_preferences(
        project TEXT PRIMARY KEY, problem TEXT NOT NULL, proposal TEXT NOT NULL)",
    )?;
    tx.execute(
        "INSERT INTO temp.next_claim_preferences VALUES(?,?,?)
        ON CONFLICT(project) DO UPDATE SET problem=excluded.problem,proposal=excluded.proposal",
        params![
            project,
            field(row, "problem")?,
            field(&plan, "proposal_id")?
        ],
    )?;
    plan["status"] = json!("suggestion");
    plan["choice"] = json!("move_once");
    plan["next"] = json!("next_project_claim");
    out.events.extend(changed(&project, Value::Null).events);
    Ok(plan)
}

fn exists(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE name='next_claim_preferences')",
        [],
        |r| r.get(0),
    )
}

pub(super) fn pending(db: &Connection, name: &str) -> Result<bool> {
    Ok(exists(db)?
        && db
            .prepare("SELECT 1 FROM temp.next_claim_preferences WHERE project=?")?
            .exists([name])?)
}

fn expired(plan: &Value) -> bool {
    plan.get("expires_ms")
        .is_some_and(|v| v.as_i64().is_none_or(|t| t <= now_ms()))
}

pub(super) fn receipt(db: &Connection, problem: &str, plan: Value) -> Result<Value> {
    if plan["status"] == "suggestion" && plan["choice"] == "cross_once" {
        return priority::receipt(db, problem, plan);
    }
    if plan["status"] == "suggestion" && plan["choice"] == "move_once"
        && (expired(&plan) || !exists(db)? || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM temp.next_claim_preferences WHERE project=? AND problem=? AND proposal=?)",
            params![field(&plan["candidate"],"project")?,problem,field(&plan,"proposal_id")?],
            |r|r.get::<_,bool>(0))?) {
        return Ok(json!({"status":"stale","changed":["next_claim"],"next":"user_or_leader"}));
    }
    Ok(plan)
}

pub(in crate::store::work) struct Shift {
    pub(in crate::store::work) index: usize,
    pub(in crate::store::work) uid: String,
    pub(super) problem: String,
    pub(super) body: Value,
    pub(super) delegation: Option<String>,
}

// Only the winner of ordinary project/meeting arbitration can consume a
// slot. Report retirement separately so the original head's Git probe can
// commit the retirement, while an alternate's probe keeps the slot intact.
pub(in crate::store::work) fn take(
    tx: &Transaction<'_>,
    p: &ProjectRecord,
    b: &Board,
    index: usize,
) -> Result<(Option<Shift>, bool)> {
    if !exists(tx)? {
        return Ok((None, false));
    }
    let Some((problem, proposal)) = tx
        .query_row(
            "DELETE FROM temp.next_claim_preferences WHERE project=? RETURNING problem,proposal",
            [&p.name],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok((None, false));
    };
    let Some(mut body) = load(tx, &problem)? else {
        return Ok((None, true));
    };
    let plan = &body["result"];
    if plan["status"] != "suggestion"
        || plan["choice"] != "move_once"
        || plan["proposal_id"] != proposal
    {
        return Ok((None, true));
    }
    match recheck(tx, p, b, index, &problem, &body) {
        Ok(Some(index)) => Ok((
            Some(Shift {
                index,
                uid: knowledge::uid(tx, &p.name)?,
                problem,
                body,
                delegation: None,
            }),
            false,
        )),
        Err(e @ Error::Storage(_)) => Err(e),
        Ok(None) | Err(_) => {
            body["result"] =
                json!({"status":"stale","changed":["next_claim"],"next":"user_or_leader"});
            save(tx, &problem, &body)?;
            Ok((None, true))
        }
    }
}

fn recheck(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    index: usize,
    problem: &str,
    body: &Value,
) -> Result<Option<usize>> {
    let m = appointment(db)?;
    let plan = &body["result"];
    let c = &plan["candidate"];
    check_scope(db, &m["policy"], p)?;
    if m["policy"]["level"] != 2
        || m["epoch"] != plan["epoch"]
        || m["agent"] != plan["agent"]
        || expired(plan)
        || c["before"] != b.orders[index].id
        || c["project"] != p.name
        || body["contact"].is_object()
        || !eligible(db, p, b, c)?
    {
        return Ok(None);
    }
    let view = scan::snapshot(db, &m, None)?;
    let Some(row) = view["conflicts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["problem"] == problem)
    else {
        return Ok(None);
    };
    let mut row = row.clone();
    row["review"] = Value::Null;
    let checked = json!({"installed":environment::installed_hosts(db)?});
    let state = actions::observation(db, Some(&m), &row, &checked)?;
    if state["available"] != true
        || state != body["checks"]
        || state["candidate"] != *c
        || offered(&view, &row) != body["source"]
    {
        return Ok(None);
    }
    Ok(Some(b.index(field(c, "order")?)?))
}

impl Shift {
    pub(in crate::store::work) fn retire(
        mut self,
        tx: &Transaction<'_>,
        reason: &str,
    ) -> Result<()> {
        self.body["result"] = json!({"status":"stale","changed":[reason],"next":"user_or_leader"});
        save(tx, &self.problem, &self.body)
    }

    pub(in crate::store::work) fn applied(
        mut self,
        tx: &Transaction<'_>,
        run: &str,
        version: u64,
    ) -> Result<bool> {
        let plan = &mut self.body["result"];
        if expired(plan) {
            return Ok(false);
        }
        if let Some(id) = self.delegation {
            if !priority::consume(tx, &id)? {
                return Ok(false);
            }
            plan["mode"] = json!("automatic_cross_once");
        } else {
            plan["mode"] = json!("automatic_once");
        }
        plan["status"] = json!("applied");
        plan["attempt"] = json!(replay::attempt(run));
        plan["version"] = json!(version);
        plan["applied_ms"] = json!(now_ms());
        plan["next"] = json!("leader");
        save(tx, &self.problem, &self.body)?;
        Ok(true)
    }
}
