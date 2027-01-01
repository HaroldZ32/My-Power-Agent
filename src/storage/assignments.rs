//! Read-only per-operation evidence for an offline cutover. This is not a
//! replay queue. No derived disposition can authorize or retry an effect.
use super::*;
use serde_json::{json, Value};

#[cfg(test)]
mod tests;

impl StorageGuard {
    pub fn assignment_inventory(
        state: &Path,
        data: Option<&Path>,
        memory: Option<&Path>,
    ) -> Result<Value> {
        let guard = Self::acquire(state, data, memory, true, true)?;
        guard.report.require_format()?;
        let path = guard.report.state.join("mailbox.sqlite3");
        let mut audit = inspect(&path, inventory)?.ok_or("assignment_inventory_missing_mailbox")?;
        audit["boards"] = json!(guard.report.dispatch_inventory);
        Ok(audit)
    }
}

mod approvals;
mod decision;
mod imports;
mod projections;

// A reviewed decision, a planning receipt and an issued root are distinct.
// Only a matching completed root attempt proves issuance. Keep in-flight
// and contradictory evidence visible even after withdrawal.
#[derive(Default)]
struct Evidence<'a> {
    mapping: Option<&'a Value>,
    assignment: Option<&'a Value>,
    slot: Option<&'a Value>,
    root: Option<&'a Value>,
    reviews: Vec<&'a Value>,
    ledger: Option<&'a Value>,
    attempts: Vec<&'a Value>,
    staffing: Vec<&'a Value>,
    planning: Vec<&'a Value>,
}

#[derive(Serialize)]
struct Disposition {
    status: &'static str,
    owner: &'static str,
    reason: &'static str,
}

fn pending(owner: &'static str, reason: &'static str) -> Disposition {
    Disposition {
        status: "continue_or_withdraw",
        owner,
        reason,
    }
}

fn reconcile(owner: &'static str, reason: &'static str) -> Disposition {
    Disposition {
        status: "reconcile",
        owner,
        reason,
    }
}

fn history(reason: &'static str) -> Disposition {
    Disposition {
        status: "unlinked",
        owner: "records",
        reason,
    }
}

fn closed(reason: &'static str) -> Disposition {
    Disposition {
        status: "closed",
        owner: "records",
        reason,
    }
}

fn recorded(reason: &'static str) -> Disposition {
    Disposition {
        status: "receipt_only",
        owner: "records",
        reason,
    }
}

fn key<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    row[field]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("invalid_inventory_reference: {field}").into())
}

fn list<'a>(audit: &'a Value, field: &str) -> &'a [Value] {
    audit[field]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn index(audit: &Value) -> Result<BTreeMap<&str, Evidence<'_>>> {
    let mut map = BTreeMap::<&str, Evidence>::new();
    let mut by_assignment = BTreeMap::new();
    for m in list(audit, "operations") {
        let e = map.entry(key(m, "operation")?).or_default();
        if e.mapping.replace(m).is_some() {
            return Err("duplicate_inventory_operation".into());
        }
    }
    for item in list(audit, "assignments") {
        let op = key(item, "operation")?;
        let id = key(item, "assignment")?;
        let e = map.entry(op).or_default();
        if e.assignment.replace(item).is_some() || by_assignment.insert(id, op).is_some() {
            return Err("duplicate_inventory_assignment".into());
        }
    }
    for row in list(audit, "planning") {
        let op = by_assignment
            .get(key(row, "assignment")?)
            .ok_or("unbound_planning_evidence")?;
        map.entry(op).or_default().planning.push(row)
    }
    for r in list(audit, "reviews") {
        if let Some(op) = r["operation"].as_str() {
            map.entry(op).or_default().reviews.push(r)
        }
    }
    for r in list(audit, "workbench") {
        let e = map.entry(key(r, "operation")?).or_default();
        if e.ledger.replace(r).is_some() {
            return Err("duplicate_workbench_operation".into());
        }
    }
    for r in list(audit, "staffing") {
        map.entry(key(r, "operation")?)
            .or_default()
            .staffing
            .push(r)
    }
    for s in list(audit, "slots") {
        if let Some(op) = s["operation"].as_str() {
            let e = map.entry(op).or_default();
            if e.slot.replace(s).is_some() {
                return Err("duplicate_inventory_slot".into());
            }
        }
    }
    for t in list(audit, "attempts") {
        let e = map.entry(key(t, "operation")?).or_default();
        if t["action"] == "root" && t["current"] == 1 && e.root.replace(t).is_some() {
            return Err("duplicate_root_attempt".into());
        }
        e.attempts.push(t)
    }
    Ok(map)
}

// A missing reference stays missing. These records still need an explicit
// owner, especially when the older schema never allocated an operation ID.
fn separate(audit: &mut Value) {
    let mut retained = Vec::new();
    for row in list(audit, "slots")
        .iter()
        .filter(|r| r["operation"].is_null())
    {
        let state = if row["order_id"].is_null() {
            history("slot_without_operation")
        } else {
            reconcile("dispatch", "root_without_operation")
        };
        retained.push(
            json!({"entry":"slot","source":row["source"],"item":row["item"],
              "uid":row["uid"],"order_id":row["order_id"],"disposition":state}),
        );
    }
    for row in list(audit, "roots")
        .iter()
        .filter(|r| r["source"].is_null())
    {
        retained.push(
            json!({"entry":"root","uid":row["uid"],"order_id":row["order_id"],
              "disposition":history("no_dispatch_source")}),
        );
    }
    // Older boards predate order_dispatch. Keep their root references in
    // the same exception list without inventing a source for any child.
    let roots = list(audit, "roots")
        .iter()
        .map(|r| (r["uid"].as_str(), r["order_id"].as_str()))
        .collect::<std::collections::BTreeSet<_>>();
    for order in list(audit, "orders") {
        if order["parent"].is_null()
            && !roots.contains(&(order["uid"].as_str(), order["order_id"].as_str()))
        {
            retained.push(
                json!({"entry":"root","uid":order["uid"],"order_id":order["order_id"],
                "disposition":history("no_dispatch_record")}),
            );
        }
    }
    let reviews = list(audit, "reviews")
        .iter()
        .filter_map(|r| r["request"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for step in list(audit, "steps") {
        if step["request"]
            .as_str()
            .is_none_or(|id| !reviews.contains(id))
        {
            retained.push(
                json!({"entry":"step","request":step["request"],"step":step["step"],
                "disposition":reconcile("review", "missing_step_review")}),
            );
        }
    }
    for row in list(audit, "reviews")
        .iter()
        .filter(|r| r["operation"].is_null())
    {
        let state = match row["state"].as_str() {
            _ if approvals::unsettled(row) => reconcile("review", "unconfirmed_legacy_action"),
            Some("pending" | "item_pending" | "item_deferred" | "deferred") => {
                pending("review", "open_decision")
            }
            Some("executing" | "native_live" | "native_held" | "native_dispatch") => {
                reconcile("review", "unconfirmed_legacy_action")
            }
            _ => history("no_review_operation"),
        };
        retained.push(
            json!({"entry":"review","request":row["request"],"uid":row["uid"],"disposition":state}),
        );
    }
    audit["without_operation"] = Value::Array(retained);
}

fn inventory(db: &Connection) -> Result<Value> {
    let mut audit = projections::facts(db)?;
    approvals::bind(db, &mut audit)?;
    imports::bind(db, &mut audit)?;
    separate(&mut audit);
    let mut decisions = Vec::new();
    let mut totals = BTreeMap::<&str, u64>::new();
    for (operation, evidence) in index(&audit)? {
        let status = evidence.decision(operation);
        *totals.entry(status.status).or_default() += 1;
        let row = evidence
            .mapping
            .or(evidence.assignment)
            .or(evidence.slot)
            .or(evidence.ledger);
        let uid = evidence
            .slot
            .or(evidence.assignment)
            .or(evidence.ledger)
            .or_else(|| {
                evidence
                    .reviews
                    .iter()
                    .copied()
                    .find(|r| r["uid"].is_string())
            });
        let review = evidence
            .reviews
            .iter()
            .copied()
            .rev()
            .find(|r| r["order_id"].is_string());
        decisions.push(json!({
          "operation":operation, "source":row.map(|r|&r["source"]), "item":row.map(|r|&r["item"]),
          "uid":uid.map(|r|&r["uid"]), "assignment":evidence.assignment.map(|r|&r["assignment"]),
          "reviews":evidence.reviews.iter().map(|r|&r["request"]).collect::<Vec<_>>(),
          "order_id":evidence.slot.or(review).or(evidence.ledger).map(|r|&r["order_id"]),
          "appointment_request":evidence.slot.map(|r|&r["approval"]),
          "disposition":status
        }));
    }
    audit["decisions"] = json!(decisions);
    audit["by_disposition"] = json!(totals);
    Ok(audit)
}
