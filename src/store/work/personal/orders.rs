//! Wait for one order from an authenticated plan receipt. Board refreshes,
//! unrelated work and duplicate events never renew this wait or start a host.
use super::*;

pub(super) const CHECK_MS: i64 = 60_000;
pub(super) const EXPIRY_MS: i64 = 30 * 60_000;

fn snapshot(db: &Connection, t: &Value, r: &Value) -> Result<Value> {
    if t["progress"]["protocol"] != 1
        || t["business_reads"] != true
        || t["model"]["origin"] != "secretary"
        || r["requester"] != t["to"]
        || r["kind"] != "plan"
        || r["state"] != "done"
        || r["receipt"]["confirmed"] != true
        || r["receipt"]["reconcile_required"] == true
    {
        return conflict("order_wait_unavailable");
    }
    let target = &r["effect"]["target"];
    let project = field(target, "project")?;
    let uid = field(target, "instance")?;
    requests::project_ref(db, project, uid)?;
    let result = &r["receipt"]["result"];
    let Some(id) = (match result["kind"].as_str() {
        Some("order") => result["order_id"].as_str(),
        Some("goal") => result["goal"].as_str(),
        _ => None,
    }) else {
        return invalid("requires_order_receipt");
    };
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if p.status != "active" {
        return conflict("inactive_project");
    }
    let board = Board::load(db, &p)?;
    let o = &board.orders[board.index(id)?];
    Ok(
        json!({"request":r["id"],"revision":r["revision"],"project":project,"instance":uid,
        "order_id":o.id,"version":o.version,"status":o.state,"owner":o.owner}),
    )
}

pub(super) fn prepare(db: &Connection, t: &Value, r: &Value) -> Result<Value> {
    let order = snapshot(db, t, r)?;
    let result = &r["receipt"]["result"];
    let version = if result["kind"] == "order" {
        &result["order_version"]
    } else {
        &result["version"]
    };
    // Compare against the reviewed receipt, not a new baseline selected
    // after subscription. A change already present needs no new wait.
    let ready = order["version"] != *version
        || order["status"] != result["state"]
        || matches!(
            order["status"].as_str(),
            Some("FAILED" | "CANCELLED" | "SUBMITTED" | "ACCEPTED")
        );
    if !ready
        && (t["order_receipt"]["request"] == r["id"]
            || t["continuation"]["reconcile_required"] == true)
    {
        return conflict("order_wait_unavailable");
    }
    Ok(
        json!({"state":if ready{"verified"}else{"waiting_for_order"},"request":r["id"],
        "revision":r["revision"],"order":order}),
    )
}

// Persist the dependency before the host is asked to stop. Only arm it once
// teardown has finished, so an immediate receipt cannot race the old bearer.
pub(super) fn park(db: &Connection, t: &Value) -> Result<Value> {
    let key = field(t, "request_id")?;
    if let Err(e) = current(db, t) {
        return recovery::report(db, key, e.code());
    }
    if db.execute("UPDATE personal_turns SET status='waiting',updated_ms=?,
        body=json_set(body,'$.progress.wake','order') WHERE request_id=? AND status='generating'
        AND body->>'$.progress.wait.kind'='order' AND body->>'starts'=? AND coalesce(body->>'cancelling',0)=0",
        params![now_ms(),key,t["starts"].as_i64()])?!=1 {return conflict("personal_turn_inactive");}
    receipt(db, key)
}

pub(super) enum Check {
    Sleep(i64),
    Done,
    Resume(Value),
}

pub(super) fn reconcile(db: &Connection, t: &Value, now: i64) -> Result<Check> {
    let key = field(t, "request_id")?;
    let wait = &t["progress"]["wait"];
    let before = &wait["order"];
    let id = field(wait, "id")?;
    let stop = |reason| recovery::report(db, key, reason).map(|_| Check::Done);
    if t["status"] != "waiting" || wait["kind"] != "order" || t["cancelling"] == true {
        return stop("inactive_chat_request");
    }
    if let Err(e) = current(db, t) {
        return stop(e.code());
    }
    // A changed order observed after a long outage cannot extend the
    // authority to start a paid follow-up. Expiry wins even at equality.
    let until = wait["expires_ms"].as_i64().unwrap_or(now);
    if until <= now {
        return stop("order_wait_timeout");
    }
    let mut order = match requests::get(db, id).and_then(|r| snapshot(db, t, &r)) {
        Ok(o) => o,
        Err(e) => return stop(e.code()),
    };
    if order["revision"] != wait["revision"]
        || order["instance"] != before["instance"]
        || order["order_id"] != before["order_id"]
    {
        return stop("stale_project_instance");
    }
    if order == *before {
        let due = wait["check_ms"].as_i64().unwrap_or(now);
        if due > now {
            return Ok(Check::Sleep(due));
        }
        let next = (now + CHECK_MS).min(until);
        db.execute("UPDATE personal_turns SET body=json_set(body,'$.progress.wait.check_ms',?) WHERE request_id=?",
            params![next,key])?;
        return Ok(Check::Sleep(next));
    }
    let funded = budget::available(db, field(&t["to"], "identity")?)?;
    let resume = funded && !intent::turn_holds_paid_reply(t);
    let state = if resume {
        "queued"
    } else {
        order["resume_skipped"] = json!(if funded {
            "paid_reply_held"
        } else {
            "chat_budget_exhausted"
        });
        "done"
    };
    if db.execute(
        "UPDATE personal_turns SET status=?1,updated_ms=?2,seen_ms=NULL,
        body=json_set(json_remove(body,'$.progress.wake'),'$.order_receipt',json(?3),
            '$.round',coalesce(body->>'round',0)+1)
        WHERE request_id=?4 AND status='waiting' AND body->>'$.progress.wake'='order'
        AND body->>'$.progress.wait.id'=?5 AND body->>'starts'=?6",
        params![state, now, order.to_string(), key, id, t["starts"].as_i64()],
    )? != 1
    {
        return Ok(Check::Done);
    }
    progress::completed(db, key, id, resume)?;
    if resume {
        Ok(Check::Resume(receipt(db, key)?))
    } else {
        Ok(Check::Done)
    }
}
