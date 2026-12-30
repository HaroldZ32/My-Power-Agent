//! Reconcile previously frozen operations by durable identity only. No
//! incoming text, model proposal or retry can create a new legacy item.
use super::*;
use crate::store::dispatch::{self, Action, Item};

fn write<T>(db: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    // Recovery can also be entered during startup outside the request worker.
    if !db.is_autocommit() {
        return f();
    }
    let tx = db.unchecked_transaction()?;
    let result = f()?;
    tx.commit()?;
    Ok(result)
}

/// Revalidate a single frozen local source. Older composite instructions
/// and manager handoffs cannot be recovered without another review.
pub(super) fn restore(call: &Call<'_>, effect: &mut Value) -> Result<()> {
    if effect["kind"] != "goal" || effect["action"] != "create" {
        return Ok(());
    }
    if call.turn["source"] != "local_human_composer"
        || call.args.get("item").is_some_and(|item| item != 1)
    {
        return conflict("legacy_goal_requires_review");
    }
    let uid = field(&effect["target"], "instance")?;
    let frozen: Option<(String,Value)> = call
        .db
        .query_row(
            "SELECT s.id,i.constraints_json FROM dispatch_sources s JOIN dispatch_items i ON i.source=s.id
       WHERE s.issuer='0' AND s.device='local' AND s.request=? AND s.session=? AND s.audience=?
       AND s.sealed=1 AND s.original=? AND i.uid=? AND i.slot=0
       AND NOT EXISTS(SELECT 1 FROM dispatch_items other WHERE other.source=s.id AND other.slot<>0)
       AND NOT EXISTS(SELECT 1 FROM dispatch_call_items m WHERE m.source_id=s.id)",
            params![
                call.key(),
                call.session(),
                field(&call.turn["to"], "identity")?,
                field(call.turn, "text")?,
                uid
            ],
            |r| Ok((r.get(0)?,stored_json(r.get(1)?)?)),
        )
        .optional()?;
    let Some((source, limits)) = frozen else {
        return Ok(());
    };
    let target = &effect["target"];
    let project = field(target, "project")?;
    let leadership = director::appointment(call.db)?;
    if limits["project"] != project
        || !limits["hold"].is_boolean()
        || !limits["read_only"].is_boolean()
        || limits["clause"].as_u64().is_none()
        || !limits.as_object().is_some_and(|l| {
            l.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "project"
                        | "hold"
                        | "read_only"
                        | "clause"
                        | "meeting_first"
                        | "meeting_decision"
                )
            })
        })
        || (limits["hold"] == true
            && !matches!(effect["dispatch"].as_str(), Some("hold" | "register")))
        || (limits["read_only"] == true && effect["input"]["work_kind"] != "read_only")
        || director::authority::permits_dispatch(&leadership["policy"], project, uid, now_ms())
    {
        return conflict("legacy_goal_requires_review");
    }
    let mut item = json!({"source":source,"slot":0});
    for flag in ["meeting_first", "meeting_decision"] {
        if let Some(value) = limits.get(flag) {
            if !value.is_boolean() {
                return conflict("legacy_goal_requires_review");
            }
            item[flag] = value.clone();
        }
    }
    let leader = field(target, "leader")?;
    let identity = address::person(call.db, leader)?.address.identity;
    let binding = json!({"source":"leader","dispatcher":leader,"target":{"project":project,"instance":uid,"version":target["version"]},
        "leader":{"agent":leader,"identity":identity,"appointment":target["appointment"]}});
    effect["coordination"] = json!({"source":"leader","binding":binding});
    effect["dispatch_item"] = item;
    Ok(())
}

fn item(effect: &Value) -> Result<Option<Item<'_>>> {
    if effect["kind"] != "goal"
        || !matches!(
            effect["action"].as_str(),
            Some("consult_manager" | "create" | "confirm_secretary")
        )
    {
        return Ok(None);
    }
    let key = &effect["dispatch_item"];
    if !key.is_object() {
        return conflict("legacy_goal_requires_review");
    }
    Ok(Some(Item {
        uid: field(&effect["target"], "instance")?,
        source: field(key, "source")?,
        slot: key["slot"]
            .as_u64()
            .ok_or_else(|| Error::Conflict("invalid_dispatch_item".into()))?,
    }))
}

fn completed(db: &Connection, item: Item<'_>) -> Result<Option<Value>> {
    let Some(record) = item.lookup(db, Action::Root)? else {
        return Ok(None);
    };
    if record.state != "completed" {
        return conflict("root_dispatch_pending");
    }
    let request = get(db, &record.operation)?;
    if request["state"] != "done"
        || request["receipt"]["confirmed"] != true
        || record.receipt.as_ref() != Some(&request["receipt"]["result"])
    {
        return conflict("unconfirmed_dispatch_receipt");
    }
    Ok(Some(request))
}

/// A delayed approval or perform callback may arrive after the manager and
/// the root have both committed. Resolve the original receipt without granting
/// a new authorization or waking the secretary a second time.
pub(in crate::store::work::personal) fn saved(db: &Connection, r: &Value) -> Result<Option<Value>> {
    if !r["effect"]["dispatch_item"].is_object() || r["state"] != "done" {
        return Ok(None);
    }
    let e = &r["effect"];
    let Some(i) = item(e)? else {
        return Ok(None);
    };
    let Some(old) = completed(db, i)? else {
        return Ok(None);
    };
    let turn = receipt(db, field(&old, "turn")?)?;
    if r["turn"] != old["turn"]
        || r["requester"]["identity"] != old["requester"]["identity"]
        || old["requester"]["identity"] != peer(db, &turn)?.address.identity
    {
        return conflict("receipt_recipient_changed");
    }
    lookup::project_ref(db, field(&e["target"], "project")?, i.uid)?;
    Ok(Some(old["receipt"].clone()))
}

pub(in crate::store::work::personal) enum Interruption {
    BeforeSend,
    Unknown,
    Cancelled,
}

pub(in crate::store::work::personal) fn interrupt(
    db: &Connection,
    r: &Value,
    why: Interruption,
) -> Result<()> {
    let e = &r["effect"];
    if e["action"] != "consult_manager" || !e["dispatch_item"].is_object() {
        return Ok(());
    }
    let Some(i) = item(e)? else {
        return Ok(());
    };
    let Some(record) = i.lookup(db, Action::Manager)? else {
        return Ok(());
    };
    if r["id"] != record.operation {
        return conflict("stale_dispatch_attempt");
    }
    write(db, || match why {
        Interruption::BeforeSend if record.state == "reserved" => {
            i.unsent(db, Action::Manager, &record.attempt)
        }
        Interruption::Unknown if record.state == "sent" => {
            i.unknown(db, Action::Manager, &record.attempt)
        }
        Interruption::Cancelled if !matches!(record.state.as_str(), "cancelled" | "completed") => {
            i.cancel(db, Action::Manager, &record.attempt)
        }
        _ => Ok(()),
    })
}

pub(super) fn reserve_root(db: &Connection, r: &Value) -> Result<()> {
    if let Some(i) = item(&r["effect"])? {
        if let Some(manager) = i.lookup(db, Action::Manager)? {
            if manager.state != "completed"
                || r["effect"]["coordination"]["request"] != manager.operation
            {
                return conflict("unconfirmed_manager_dispatch");
            }
        }
        let id = field(r, "id")?;
        if i.reserve(db, Action::Root, id, id)?.is_some() {
            return conflict("root_already_created");
        }
    }
    Ok(())
}

pub(super) fn finish_root(db: &Connection, r: &Value, result: &mut Value) -> Result<()> {
    if r["effect"]["kind"] != "goal" || r["effect"]["action"] != "create" {
        return Ok(());
    }
    let Some(i) = item(&r["effect"])? else {
        return conflict("missing_dispatch_item");
    };
    let all = dispatch::items(db, i.source)?;
    if all.len() > 1 {
        result["item"] = json!(i.slot + 1);
        result["items"] = json!(all.len());
    }
    i.complete(db, Action::Root, field(r, "id")?, result)
}
