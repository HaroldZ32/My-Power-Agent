//! A later project is a separate item in the original human instruction.
//! A dependency event carries only stable references. It cannot grant a
//! permission, make a previous answer current, or issue a tool call.
use super::*;
use crate::store::dispatch::{self, Action, FrozenItem, Item, OrderEvent};
use requests::plans::manager::routing;

const KIND: &str = "dispatch_dependency";

fn binding(db: &Connection, turn: &Value, item: &FrozenItem) -> Result<Value> {
    let name = field(&item.constraints, "project")?;
    requests::project_ref(db, name, &item.uid)?;
    let mut scoped = turn.clone();
    scoped["dispatch_constraints"] = item.constraints.clone();
    let office = director::appointment(db)?;
    let route = routing::decide(&scoped, &office, name, &item.uid)?;
    let project = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let board = Board::load(db, &project)?;
    // Routine changes on the board are expected while the first team works.
    // A different term, person or appointment must not inherit this request.
    let bound = routing::binding(db, route, &json!({"instance":item.uid}), &board, &office)?;
    Ok(json!(sha256_hex(&bound.to_string())))
}

pub(super) fn pin(db: &Connection, turn: &Value, items: &mut [FrozenItem]) -> Result<()> {
    for n in 0..items.len() {
        if let Some(after) = items[n].constraints["after"].as_u64() {
            let Some(previous) = items[..n].get(after as usize) else {
                return conflict("invalid_dispatch_dependency");
            };
            if previous.uid == items[n].uid {
                continue;
            }
        } else if items[n].constraints["clarify_after"] != true {
            continue;
        }
        // A missing or inaccessible target must not block an independent
        // project. It cannot silently become dispatchable under a new role.
        let bound = match binding(db, turn, &items[n]) {
            Ok(v) => v,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => Value::Null,
        };
        items[n].constraints["dispatch_authority"] = bound;
    }
    Ok(())
}

// A clarification is separate from the sealed source. Only an answer to a
// platform-issued choice on this turn can narrow an unresolved dependency.
// Re-read it after a restart, even if a later receipt replaced continuation.
pub(super) fn items(db: &Connection, source: &str) -> Result<Vec<FrozenItem>> {
    let mut items = dispatch::items(db, source)?;
    for part in items
        .iter_mut()
        .filter(|i| i.constraints["clarify_after"] == true)
    {
        let after: Option<i64> = db
            .query_row(
                "SELECT c.result->>'$.selected_option.global_ordinal' - 1
             FROM dispatch_sources s JOIN chat_requests r ON r.turn=s.request
              AND r.session=s.session AND r.identity=s.audience
             JOIN chat_calls c ON c.id=r.call_id AND c.turn=r.turn AND c.session=r.session
             WHERE s.id=?1 AND s.sealed=1 AND r.kind='question' AND r.state='answered'
              AND c.tool='chat_goal' AND c.result->>'state'='answered'
              AND c.result->>'$.selected_option.dependency_for'=?2+1
              AND c.result->>'$.selected_option.global_ordinal' BETWEEN 1 AND ?2
             ORDER BY r.seq LIMIT 1",
                params![source, part.slot as i64],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(slot) = after {
            part.constraints["after"] = json!(slot);
        }
    }
    Ok(items)
}

pub(super) fn authorized(db: &Connection, turn: &Value, item: &FrozenItem) -> Result<bool> {
    Ok(item.constraints["dispatch_authority"].is_string()
        && item.constraints["dispatch_authority"] == binding(db, turn, item)?)
}

// The last outstanding item can be clarified *after* its predecessors
// were issued. There will be no further root commit to arm its wake.
pub(super) fn park_answer(db: &Connection, turn: &Value) -> Result<bool> {
    let Some(id) = turn["business"]["id"].as_str() else {
        return Ok(false);
    };
    let r = requests::get(db, id)?;
    if r["turn"] != turn["request_id"]
        || r["session"] != turn["session"]
        || r["receipt"]["confirmed"] != true
        || r["receipt"]["reconcile_required"] == true
        || requests::plans::delegation::saved(db, &r)?.as_ref() != Some(&turn["business"])
    {
        return Ok(false);
    }
    park(db, &r)
}

pub(super) fn active(db: &Connection, uid: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_instances i JOIN projects p ON p.name=i.project
          WHERE i.uid=?1 AND p.status='active' AND NOT EXISTS(SELECT 1 FROM project_pauses WHERE uid=?1))",
        [uid], |r|r.get(0))?)
}

fn parent_state(db: &Connection, uid: &str, id: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT o.value->>'state' FROM project_instances i JOIN work_boards b USING(project)
          JOIN json_each(b.body,'$.orders') o WHERE i.uid=?1 AND o.value->>'id'=?2
          AND o.value->>'parent' IS NULL AND o.value->>'merged_into' IS NULL
          AND o.value->>'reconciliation' IS NULL",
            params![uid, id],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn blocked(turn: &Value, slot: u64) -> bool {
    turn["dispatch_blocked"]
        .as_array()
        .is_some_and(|list| list.iter().any(|i| i["item"] == slot + 1))
}

// Closing one chain must not consume the wake of a second, unrelated one.
fn record_block(db: &Connection, key: &str, item: &FrozenItem, why: &str) -> Result<()> {
    let turn = receipt(db, key)?;
    let mut blocks = turn["dispatch_blocked"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    blocks.push(json!({"project":item.constraints["project"],"item":item.slot+1,"reason":why}));
    db.execute(
        "UPDATE personal_turns SET updated_ms=?,seen_ms=NULL,
        body=json_set(body,'$.dispatch_blocked',json(?)) WHERE request_id=?",
        params![now_ms(), json!(blocks).to_string(), key],
    )?;
    Ok(())
}

/// Called in the transaction that publishes a root receipt. Leave the normal
/// continuation alone while *any* independent item can still be dispatched.
pub(super) fn park(db: &Connection, r: &Value) -> Result<bool> {
    let e = &r["effect"];
    let Some(source) = e["dispatch_item"]["source"].as_str() else {
        return Ok(false);
    };
    if e["kind"] != "goal" || e["action"] != "create" {
        return Ok(false);
    }
    let items = items(db, source)?;
    if !items
        .iter()
        .any(|i| i.constraints.get("dispatch_authority").is_some())
    {
        return Ok(false);
    }
    let key = field(r, "turn")?;
    let turn = receipt(db, key)?;
    let mut retired = false;
    let mut waits = vec![];
    let mut events = vec![];
    for part in &items {
        if blocked(&turn, part.slot) {
            retired = true;
            continue;
        }
        let item = Item {
            uid: &part.uid,
            source,
            slot: part.slot,
        };
        if item.lookup(db, Action::Root)?.is_some() || item.lookup(db, Action::Manager)?.is_some() {
            continue;
        }
        let Some(after) = part.constraints["after"].as_u64() else {
            return Ok(false);
        };
        let Some(previous) = items
            .get(after as usize)
            .filter(|i| i.slot == after && after < part.slot)
        else {
            return conflict("invalid_dispatch_dependency");
        };
        let prior = Item {
            uid: &previous.uid,
            source,
            slot: after,
        };
        let Some(receipt) = prior
            .lookup(db, Action::Root)?
            .filter(|p| p.state == "completed")
            .and_then(|p| p.receipt)
        else {
            // A chain can extend beyond the next unissued item.
            continue;
        };
        let goal = field(&receipt, "goal")?;
        if previous.uid == part.uid {
            return Ok(false);
        }
        let state = parent_state(db, &previous.uid, goal)?;
        if state.as_deref() == Some("CANCELLED") {
            record_block(db, key, part, "dispatch_dependency_cancelled")?;
            retired = true;
            continue;
        }
        let accepted = state.as_deref() == Some("ACCEPTED");
        if accepted && active(db, &part.uid)? && active(db, &previous.uid)? {
            return Ok(false);
        }
        events.push((&previous.uid, goal.to_owned(), part.slot));
        waits.push(
            json!({"item":part.slot+1,"project":part.constraints["project"],
            "after":after+1,"order":goal,"accepted":accepted,"predecessor":previous.constraints["project"]}),
        );
    }
    if waits.is_empty() {
        return Ok(retired);
    }
    for (uid, id, slot) in events {
        OrderEvent {
            uid,
            order_id: &id,
            kind: KIND,
            object: source,
            version: slot,
            audience: field(&r["requester"], "identity")?,
        }
        .enqueue(db)?;
    }
    db.execute("UPDATE personal_turns SET body=json_set(body,'$.dispatch_wait',json(?)) WHERE request_id=?",
        params![json!(waits).to_string(),key])?;
    Ok(true)
}

fn changed_authority(db: &Connection, turn: &Value, target: &FrozenItem) -> Result<Option<String>> {
    match current(db, turn).and_then(|_| authorized(db, turn, target)) {
        Ok(true) => Ok(None),
        Ok(false) => Ok(Some("manager_context_changed".to_owned())),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(e) => Ok(Some(e.code().to_owned())),
    }
}

/// A stop may be committed after the acceptance but before the controller
/// claims the continuation. Rearm the same event only while no call was
/// issued. An in-flight action stays under the usual receipt checks.
pub(super) fn ready(db: &Connection, turn: &Value) -> Result<bool> {
    let Some(number) = turn["continuation"]["dispatch_ready"]["item"].as_u64() else {
        return Ok(true);
    };
    let r = requests::get(db, field(turn, "decision_id")?)?;
    let source = field(&r["effect"]["dispatch_item"], "source")?;
    let items = items(db, source)?;
    let target = items
        .iter()
        .find(|i| i.slot + 1 == number)
        .ok_or_else(|| Error::Conflict("invalid_dispatch_dependency".into()))?;
    let key = field(turn, "request_id")?;
    let previous = items
        .iter()
        .find(|p| target.constraints["after"] == p.slot && p.slot < target.slot)
        .ok_or_else(|| Error::Conflict("invalid_dispatch_dependency".into()))?;
    let item = Item {
        uid: &previous.uid,
        source,
        slot: previous.slot,
    };
    if !requests::plans::delegation::confirmed_dependency(db, turn, item)? {
        recovery::report(db, key, "dispatch_dependency_unknown")?;
        return Ok(false);
    }
    if let Some(why) = changed_authority(db, turn, target)? {
        recovery::report(db, key, &why)?;
        return Ok(false);
    }
    if !park(db, &r)? {
        return Ok(true);
    }
    db.execute(
        "UPDATE order_events SET state='pending',ack_ms=NULL
        WHERE kind=? AND object=? AND version=? AND state='acked' AND audience=?",
        params![
            KIND,
            source,
            target.slot as i64,
            field(&turn["to"], "identity")?
        ],
    )?;
    db.execute(
        "UPDATE personal_turns SET status='done',updated_ms=?,seen_ms=NULL,
        body=json_remove(body,'$.progress.wake','$.progress.wait','$.continuation.dispatch_ready')
        WHERE request_id=? AND status='queued'",
        params![now_ms(), key],
    )?;
    Ok(false)
}

struct Link {
    seq: i64,
    source: String,
    slot: u64,
    uid: String,
    goal: String,
    key: String,
    confirmed: bool,
    after: u64,
}

/// Board::save calls this after persisting the new state, still inside its
/// transaction. An event can match either the original acceptance or a later
/// explicit resume. No timer, background host or query over all boards.
pub(in crate::store::work) fn changed(db: &Connection, project: &str) -> Result<()> {
    let mut stmt=db.prepare_cached(
        "SELECT e.seq,e.object,e.version,e.uid,e.order_id,s.request,
            coalesce(p.state='completed' AND p.receipt->>'goal'=d.order_id
              AND r.state='done' AND r.receipt->>'confirmed'=1 AND r.receipt->'result'=json(p.receipt)
              AND coalesce(r.receipt->>'reconcile_required',0)=0,0),d.slot
         FROM order_events e
         JOIN dispatch_sources s ON s.id=e.object AND s.sealed=1 AND s.issuer='0' AND s.device='local'
         JOIN personal_turns t ON t.request_id=s.request AND t.identity=s.audience AND t.identity=e.audience
            AND t.body->>'session'=s.session AND t.body->>'text'=s.original AND t.status='done'
            AND t.body->>'source'='local_human_composer' AND t.body->>'reply_protocol'=1
            AND t.body->>'dispatch_wait' IS NOT NULL
         JOIN dispatch_items i ON i.source=e.object AND i.slot=e.version AND i.uid!=e.uid
         JOIN order_dispatch d ON d.source=e.object
            AND d.uid=e.uid AND d.order_id=e.order_id
         JOIN dispatch_actions a ON a.source=d.source AND a.slot=d.slot AND a.uid=d.uid AND a.action='root'
         JOIN dispatch_attempts p USING(action,operation,attempt)
         JOIN chat_requests r ON r.id=a.operation AND r.turn=s.request AND r.session=s.session AND r.identity=s.audience
         WHERE e.state='pending' AND e.kind=?1
            AND EXISTS(SELECT 1 FROM project_instances WHERE project=?2 AND uid IN (e.uid,i.uid))
            AND NOT EXISTS(SELECT 1 FROM dispatch_actions x WHERE x.uid=i.uid AND x.source=i.source AND x.slot=i.slot)")?;
    let links = stmt
        .query_map(params![KIND, project], |r| {
            Ok(Link {
                seq: r.get(0)?,
                source: r.get(1)?,
                slot: r.get::<_, i64>(2)? as u64,
                uid: r.get(3)?,
                goal: r.get(4)?,
                key: r.get(5)?,
                confirmed: r.get(6)?,
                after: r.get::<_, i64>(7)? as u64,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for link in links {
        let items = items(db, &link.source)?;
        let Some(target) = items
            .get(link.slot as usize)
            .filter(|i| i.slot == link.slot && i.constraints["after"] == link.after)
        else {
            continue;
        };
        let state = parent_state(db, &link.uid, &link.goal)?;
        if !matches!(state.as_deref(), Some("ACCEPTED" | "CANCELLED")) {
            continue;
        }
        let turn = receipt(db, &link.key)?;
        let Some(index) = turn["dispatch_wait"].as_array().and_then(|waits| {
            waits.iter().position(|w| {
                w["item"] == link.slot + 1
                    && w["order"] == link.goal
                    && w["project"] == target.constraints["project"]
            })
        }) else {
            continue;
        };
        if turn["status"] != "done" {
            continue;
        }
        let reason = if state.as_deref() == Some("CANCELLED") {
            Some("dispatch_dependency_cancelled".to_owned())
        } else if !link.confirmed {
            Some("dispatch_dependency_unknown".to_owned())
        } else {
            changed_authority(db, &turn, target)?
        };
        if reason.is_none() && (!active(db, &target.uid)? || !active(db, &link.uid)?) {
            // Acceptance is a fact even while a stop suppresses the wake.
            if turn["dispatch_wait"][index]["accepted"] != true {
                db.execute(
                    "UPDATE personal_turns SET updated_ms=?,seen_ms=NULL,
                    body=json_set(body,?,json('true')) WHERE request_id=? AND status='done'",
                    params![
                        now_ms(),
                        format!("$.dispatch_wait[{index}].accepted"),
                        link.key
                    ],
                )?;
            }
            continue;
        }
        let after = target.constraints["after"]
            .as_u64()
            .filter(|n| *n < link.slot)
            .ok_or_else(|| Error::Conflict("invalid_dispatch_dependency".into()))?;
        let ready = if reason.is_none() {
            json!({"project":target.constraints["project"],"item":link.slot+1,
            "after":after+1,"state":"ACCEPTED"})
        } else {
            Value::Null
        };
        let now = now_ms();
        if let Some(why) = reason.as_ref().filter(|_| {
            turn["dispatch_wait"]
                .as_array()
                .is_some_and(|w| w.len() > 1)
        }) {
            record_block(db, &link.key, target, why)?;
            db.execute("UPDATE personal_turns SET body=json_remove(body,?) WHERE request_id=? AND status='done'",
                params![format!("$.dispatch_wait[{index}]"),link.key])?;
        } else {
            db.execute(
                "UPDATE personal_turns SET status='queued',seen_ms=NULL,updated_ms=?1,
            body=json_set(json_remove(body,'$.dispatch_wait'),'$.progress.wake','turn',
               '$.progress.wait',json(?2),'$.continuation.dispatch_ready',json(?3))
            WHERE request_id=?4 AND status='done'",
                params![
                    now,
                    progress::initial(now)["wait"].to_string(),
                    ready.to_string(),
                    link.key
                ],
            )?;
            if let Some(why) = &reason {
                recovery::report(db, &link.key, why)?;
            }
        }
        db.execute(
            "UPDATE order_events SET state=?,ack_ms=? WHERE seq=? AND state='pending'",
            params![
                if reason.is_some() {
                    "withheld"
                } else {
                    "acked"
                },
                now,
                link.seq
            ],
        )?;
        // The durable queue and timeline wake commit together. If the wake is
        // missed, normal recovery sees the queued turn and its original round.
        db.execute(
            "INSERT INTO secretary_events(uid,project,kind,body)
                 SELECT uid,project,'order_result_changed','{}' FROM project_instances WHERE uid=?",
            [&link.uid],
        )?;
    }
    Ok(())
}
