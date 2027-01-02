//! One host turn may cover several ordinary L2 reservations. A private
//! envelope is only a transport: each original ticket is still the complete
//! unit of authority, recovery, review and issuance.
use super::*;
pub(in crate::store::work) mod verification;

pub(super) fn inspect(db: &Connection, job: &Job, first: Value) -> Result<Value> {
    let Some(id) = job
        .assignment
        .as_deref()
        .filter(|_| job.constraints["assignment_revision"] == 1)
    else {
        return Ok(first);
    };
    let group = assignment::coordinated::linked(db, id)?;
    if group.len() < 2 {
        return Ok(first);
    }
    let mut tickets = vec![first["ticket"].clone()];
    let mut items = vec![first["context"].clone()];
    for candidate in group {
        if candidate == id {
            continue;
        }
        let target = db
            .query_row(
                "SELECT d.operation,d.attempt FROM assignments a
             JOIN dispatch_actions d ON d.source=a.source_id AND d.slot=a.item-1
                AND d.uid=a.bound_uid AND d.operation=a.operation_id AND d.action='manager'
             JOIN dispatch_attempts t USING(action,operation,attempt)
             WHERE a.id=? AND a.revision=1 AND a.withdrawn_ms IS NULL AND t.state='reserved'",
                [candidate],
                |row| {
                    Ok(json!({"operation_id":row.get::<_,String>(0)?,
                "attempt":row.get::<_,String>(1)?}))
                },
            )
            .optional()?;
        let Some(target) = target else { continue };
        let other = Job::load(db, &target)?;
        // Pending reviews, changed assignments and lost grants stay on
        // their own path. Don't even disclose that an item was omitted.
        let next = match other.inspect(db) {
            Ok(next) => next,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => continue,
        };
        if same_office(&first["ticket"], &next["ticket"]) {
            tickets.push(next["ticket"].clone());
            items.push(next["context"].clone());
        }
    }
    if tickets.len() == 1 {
        return Ok(first);
    }
    let mut result = json!({"ticket":{"tickets":tickets},"service_version":first["service_version"],
        "context":{"author":first["context"]["author"],"epoch":first["context"]["epoch"],"items":items}});
    if verification::enabled() {
        let checks = verification::offers(db, &tickets)?;
        if !checks.is_empty() {
            result["ticket"]["joint_checks"] = json!(checks);
            result["context"]["joint_checks"] = json!(checks);
        }
    }
    Ok(result)
}

fn same_office(a: &Value, b: &Value) -> bool {
    b["assignment_revision"] == 1
        && b["manager"] == a["manager"]
        && b["epoch"] == a["epoch"]
        && b["version"] == a["version"]
}

fn stale() -> Error {
    Error::Conflict("manager_context_changed".into())
}

// An intervening revision may already have replaced a cancelled attempt.
// Validate the original receipt without letting it act on its replacement.
fn cancelled(db: &Connection, ticket: &Value) -> Result<bool> {
    let id = field(ticket, "assignment_ref")?;
    let op = field(ticket, "operation_id")?;
    let attempt = field(ticket, "attempt")?;
    let (uid, state, limits) = db
        .query_row(
            "SELECT d.uid,t.state,coalesce(t.receipt->'prior_constraints',
                   CASE WHEN d.attempt=t.attempt THEN i.constraints_json END)
         FROM dispatch_attempts t JOIN dispatch_actions d USING(action,operation)
         JOIN dispatch_items i USING(uid,source,slot)
         WHERE t.action='manager' AND t.operation=? AND t.attempt=?
           AND (d.attempt=t.attempt OR t.state='cancelled')",
            params![op, attempt],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    stored_json(r.get(2)?)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(stale)?;
    if limits["assignment_ref"] != id
        || Job::frozen_ticket(id, &uid, op, attempt, &limits)? != *ticket
    {
        return Err(stale());
    }
    Ok(state == "cancelled")
}

// Verify the immutable source independently of live state. Revocation after
// send must not lose an exact, late recommendation. The existing per-ticket
// fences separately check live authority before disclosure and effect.
type Members<'a> = BTreeMap<&'a str, (&'a Value, bool)>;

fn members<'a>(db: &Connection, ticket: &'a Value) -> Result<Members<'a>> {
    let items = ticket["tickets"]
        .as_array()
        .filter(|v| (2..=16).contains(&v.len()))
        .ok_or_else(stale)?;
    let group = assignment::coordinated::linked(db, field(&items[0], "assignment_ref")?)?;
    let mut indexed = BTreeMap::new();
    for t in items {
        let id = field(t, "assignment_ref")?;
        if !same_office(&items[0], t)
            || !group.iter().any(|r| r == id)
            || indexed
                .insert(field(t, "operation_id")?, (t, cancelled(db, t)?))
                .is_some()
        {
            return Err(stale());
        }
    }
    Ok(indexed)
}

pub(super) fn handle(tx: &Transaction<'_>, req: &Value, phase: &str) -> Result<Value> {
    let mut tickets = members(tx, &req["ticket"])?;
    // All selected items cross the send fence in the same transaction.
    // A failed recheck rolls every earlier transition back before the host
    // can see any business data.
    if phase == "send" {
        verification::send(tx, &req["ticket"])?;
        for (ticket, _) in tickets.values() {
            let mut child = json!({"ticket":ticket});
            if let Some(version) = req.get("service_version") {
                child["service_version"] = version.clone();
            }
            single(tx, &child, phase)?;
        }
        return Ok(json!({"sent":true}));
    }
    if phase == "live" {
        // A probe after delivery discloses no data. An individual withdrawal
        // must not turn the remaining valid requests into unknown attempts.
        // Tool reads and actual effects still require their own live ticket.
        // A surviving ticket resolves the same manager's seat in this
        // transaction. Do not launch a second check after releasing it.
        for (ticket, _) in tickets.values() {
            match single(tx, &json!({"ticket":ticket}), phase) {
                Ok(active) => return Ok(active.value),
                Err(e @ Error::Storage(_)) => return Err(e),
                Err(_) => (),
            }
        }
        return Err(stale());
    }
    if phase != "tool" {
        return Err(stale());
    }
    let args = &req["args"];
    let call = |ticket: &Value, args: &Value, selection: Option<&Value>| -> Result<Value> {
        let child = json!({"ticket":ticket,"actor":req["actor"],"tool":req["tool"],"args":args});
        Job::load(tx, ticket)?.tool(tx, &child, selection)
    };
    if req["tool"] == "chat_lookup" {
        let (t, _) = tickets
            .get(field(args, "operation_id")?)
            .ok_or_else(stale)?;
        return call(t, args, None);
    }
    if req["tool"] != "manager_submit" {
        return conflict("service_operation_denied");
    }
    models::check_fields(args, &["items", "verification_refs"])?;
    if req["actor"] != req["ticket"]["tickets"][0]["manager"] {
        return conflict("service_operation_denied");
    }
    let choices = args["items"]
        .as_array()
        .filter(|v| v.len() == tickets.len())
        .ok_or_else(|| Error::Request("invalid_manager_advice".into()))?;
    let selections = verification::choices(tx, &req["ticket"], &tickets, args)?;
    let mut results = Vec::new();
    for choice in choices {
        let (t, retired) = tickets
            .remove(field(choice, "operation_id")?)
            .ok_or_else(stale)?;
        if retired {
            if req["actor"] != t["manager"] {
                return conflict("service_operation_denied");
            }
            Job::check_advice(t, choice)?;
            results.push(
                json!({"operation_id":t["operation_id"],"recorded":false,"state":"cancelled"}),
            );
        } else {
            results.push(call(t, choice, selections.get(field(t, "operation_id")?))?);
        }
    }
    let recorded = results.iter().any(|r| r["recorded"] == true);
    let mut result = json!({"recorded":recorded,"items":results});
    if args.get("verification_refs").is_some() {
        result["verification_recorded"] = Value::Array(
            selections
                .values()
                .filter_map(|s| s["selected"].as_array())
                .flatten()
                .cloned()
                .collect(),
        );
    }
    Ok(result)
}
