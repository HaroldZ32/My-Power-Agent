//! Compare two already authorized views. Only the proposal fields are
//! historical. A removed item can still have work in flight, so report
//! its *current* public progress, never a guessed cancellation.
use super::*;

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn check_difference(first: &Value, second: &Value) -> Vec<Value> {
    let other = rows(&second["joint_checks"]);
    rows(&first["joint_checks"])
        .iter()
        .filter(|check| !other.iter().any(|item| same_check(check, item)))
        .cloned()
        .collect()
}

pub(super) fn compare(previous: i64, prior: &Proposal, old: &Value, current: &Value) -> Value {
    let mut before = json!({});
    if current["purpose"] != prior.purpose {
        before["purpose"] = json!(prior.purpose);
    }
    if current["deadline_ms"] != json!(prior.deadline) {
        before["deadline_ms"] = json!(prior.deadline);
    }
    let mut added = Vec::new();
    let mut edited = Vec::new();
    let mut removed = Vec::new();
    let prior_members = rows(&old["members"]);
    let members = rows(&current["members"]);
    // Both projections matched the same live assignment, operation,
    // revision and project instance. Neither names nor positions are keys.
    for item in members {
        let id = &item["assignment_ref"];
        let Some(last) = prior_members.iter().find(|m| m["assignment_ref"] == *id) else {
            added.push(id);
            continue;
        };
        let mut fields = serde_json::Map::new();
        for key in ["required", "deliverable"] {
            if last[key] != item[key] {
                fields.insert(key.to_owned(), last[key].clone());
            }
        }
        if !fields.is_empty() {
            edited.push(json!({"assignment_ref":id,"before":fields}));
        }
    }
    for (i, last) in prior_members.iter().enumerate() {
        if members
            .iter()
            .any(|m| m["assignment_ref"] == last["assignment_ref"])
        {
            continue;
        }
        let mut item = json!({"position":i + 1});
        for key in [
            "assignment_ref",
            "project",
            "revision",
            "required",
            "deliverable",
            "state",
            "reason",
            "needs_reconciliation",
            "order_version",
        ] {
            if let Some(value) = last.get(key) {
                item[key] = value.clone();
            }
        }
        removed.push(item);
    }
    json!({
        "state":"compared","previous_revision":previous,"before":before,
        "added":added,"edited":edited,"removed":removed,
        "added_checks":check_difference(current, old),
        "removed_checks":check_difference(old, current)
    })
}
