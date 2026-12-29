//! The compatibility workbench creates at most one root per accepted plan.
//! The transport-normalized key remains in secretary_requests for old receipts.
//! Source identity uses the authenticated device and the original client key.
use super::*;
use crate::store::dispatch::{self, Action, Item, Source};

pub(super) fn begin(
    tx: &Transaction<'_>,
    req: &Value,
    plan: &mut Value,
    origin: Option<(&str, &str)>,
) -> Result<()> {
    if !plan["pending"].as_array().is_some_and(|steps| {
        steps
            .iter()
            .any(|s| matches!(s["action"].as_str(), Some("create" | "move")))
    }) {
        return Ok(());
    }
    let (device, key) = origin.unwrap_or(("local", field(req, "request_id")?));
    let contact = address::role(tx, "0", "secretary", None)?;
    let id = Source {
        issuer: "0",
        device,
        request: key,
        audience: &contact.address.identity,
        session: field(plan, "operation_id")?,
        original: field(req, "text")?,
    }
    .record(tx)?;
    plan["_dispatch_source"] = json!(id);
    routing::pin(tx, plan, field(req, "text")?)?;
    if plan["pending"][0]["action"] == "move" {
        // The existing order and its queue position are already concrete.
        frozen(tx, plan)?;
    }
    Ok(())
}

pub(super) fn frozen<'a>(tx: &Transaction<'_>, plan: &'a Value) -> Result<(Item<'a>, String)> {
    // An import may have established the project identity in an earlier step.
    // Recheck both it and the secretary incarnation before binding the item.
    let contact = address::role(tx, "0", "secretary", None)?;
    let source = plan["_dispatch_source"]
        .as_str()
        .ok_or_else(|| Error::Conflict("legacy_goal_requires_review".into()))?;
    let op = field(plan, "operation_id")?;
    let original:String = tx.query_row(
        "SELECT original FROM dispatch_sources WHERE id=? AND session=? AND audience=? AND issuer='0'",
        params![source,op,contact.address.identity], |r|r.get(0),
    ).optional()?.ok_or_else(||Error::Conflict("dispatch_source_changed".into()))?;
    let item = Item {
        uid: field(plan, "instance")?,
        source,
        slot: 0,
    };
    item.freeze(
        tx,
        &original,
        &json!({"project":plan["project"], "write_paths":plan["pending"][0]["write_paths"],"constraints":plan["_constraints"]}),
    )?;
    dispatch::seal(tx, source)?;
    Ok((item, original))
}

pub(super) fn reserve<'a>(tx: &Transaction<'_>, plan: &'a Value, key: &str) -> Result<Item<'a>> {
    let (item, _) = frozen(tx, plan)?;
    let op = field(plan, "operation_id")?;
    if item.reserve(tx, Action::Root, op, key)?.is_some() {
        // A committed create also removes this pending step in the same TX.
        // An inconsistent/incomplete operation is for reconciliation only.
        return conflict("root_dispatch_pending");
    }
    Ok(item)
}
