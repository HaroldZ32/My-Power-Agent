//! Bounded restart and notification handling for local secretary instructions.
//! All transitions run on the mailbox worker. A wakeup is a hint, never proof
//! of completion, permission or a change in the approved plan.
use super::*;

const BACKOFF_MS: i64 = 1_000;
const RECONCILE_MS: i64 = 60_000;

pub(super) fn dispatch(db: &Connection, req: &Value) -> Result<Value> {
    let key = field(req, "request_id")?;
    let turn = receipt(db, key)?;
    current(db, &turn)?;
    let p = &turn["progress"];
    if turn["reply_protocol"] != 1 {
        return conflict("review_required_after_upgrade");
    }
    if turn["status"] != "generating"
        || turn["cancelling"] == true
        || turn["waiting"].is_string()
        || !req["attempt"].is_number()
        || req["attempt"] != turn["starts"]
    {
        return conflict("personal_turn_inactive");
    }
    // Legacy approved continuations can still run through the ordinary
    // path. They have no reliable pre-send marker for automatic recovery.
    if p["protocol"] != 1 {
        return Ok(Value::Null);
    }
    if db.execute("UPDATE personal_turns SET body=json_set(body,'$.progress.dispatch.phase','sent',
        '$.progress.dispatch.sent_ms',?1) WHERE request_id=?2 AND status='generating'
        AND body->>'$.progress.dispatch.attempt'=?3 AND body->>'$.progress.dispatch.phase'='reserved'",
        params![now_ms(),key,req["attempt"].as_i64()])? != 1 {
        return conflict("personal_already_started");
    }
    Ok(Value::Null)
}

pub(super) fn report(db: &Connection, key: &str, reason: &str) -> Result<Value> {
    let stage = if reason.ends_with("_unknown") {
        "reconcile"
    } else {
        "reported"
    };
    db.execute(
        "UPDATE personal_turns SET status='interrupted',updated_ms=?1,seen_ms=NULL,
        body=json_set(json_remove(body,'$.progress.wake','$.progress.wait'),'$.reason',?2,
        '$.progress.stage',?3,'$.progress.blocker',?2,'$.progress.reported_ms',?1)
        WHERE request_id=?4 AND status IN ('queued','generating','waiting')",
        params![now_ms(), reason, stage, key],
    )?;
    receipt(db, key)
}

fn confirmed(db: &Connection, turn: &Value) -> Result<bool> {
    let Some(id) = turn["decision_id"].as_str() else {
        return Ok(false);
    };
    let receipt = &turn["business"];
    if receipt["id"] != id
        || receipt["state"] != "done"
        || receipt["confirmed"] != true
        || receipt["reconcile_required"] == true
    {
        return Ok(false);
    }
    let r = requests::get(db, id)?;
    Ok(r["turn"] == turn["request_id"]
        && r["session"] == turn["session"]
        && r["state"] == "done"
        && r["receipt"] == *receipt)
}

// A final report can be reconstructed from the original local receipt.
// Do not send another prompt just to summarize a committed operation.
fn complete_locally(db: &Connection, key: &str) -> Result<Value> {
    db.execute(
        "UPDATE personal_turns SET status='done',seen_ms=NULL,updated_ms=?,
        body=json_set(json_remove(body,'$.progress.wake','$.progress.wait','$.reason'),
        '$.progress.stage','receipt','$.progress.local_report',json('true'))
        WHERE request_id=? AND status IN ('queued','generating')",
        params![now_ms(), key],
    )?;
    receipt(db, key)
}

pub(super) fn failed(db: &Connection, turn: &Value, reason: &str) -> Result<Option<Value>> {
    let key = field(turn, "request_id")?;
    let p = &turn["progress"];
    let stalled = reason == "secretary_no_progress_loop";
    let lost = reason == "service_timeout"
        || reason == "service_probe_failed"
        || reason.ends_with("_host_unavailable")
        || reason == "service_restarted";
    let empty = reason == "empty_service_reply";
    if !stalled && !lost && !empty {
        return Ok(None);
    }
    let stop = |why| report(db, key, why).map(Some);
    if let Err(err) = current(db, turn) {
        return stop(err.code());
    }
    if confirmed(db, turn)? {
        return complete_locally(db, key).map(Some);
    }
    // A completed host can return an empty answer after a native
    // refusal. Preserve that outcome without calling the host again.
    if empty {
        return stop(reason);
    }
    let unsent = p["dispatch"]["phase"] == "reserved" && p["dispatch"]["attempt"] == turn["starts"];
    // A live host was stopped by the platform after verified tool replies,
    // or startup failed before sending the prompt. Silence after send is
    // ambiguous. Never replay a request without evidence it was unsent.
    if !stalled && !unsent {
        return stop("personal_result_unknown");
    }
    if turn["reply_protocol"] != 1 {
        return stop("review_required_after_upgrade");
    }
    if p["rebuilt"] == true
        || p["failed"] == true
        || intent::turn_holds_reply(turn)
        || turn["continuation"]["reconcile_required"] == true
        || (stalled && p["stalls"].as_i64().unwrap_or(0) < 5)
    {
        return stop(reason);
    }
    let restricted:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE turn=? AND
          (state IN ('pending','executing','deferred','denied','cancelled','revoked','expired','allowed_once')
           OR (kind='permission' AND decision->>'decision'='once')))",[key],|r|r.get(0))?;
    if restricted {
        return stop(reason);
    }
    let now = now_ms();
    let wait = json!({"kind":"backoff","since_ms":now,"check_ms":now+BACKOFF_MS});
    if db.execute("UPDATE personal_turns SET status='queued',updated_ms=?1,
       body=json_set(body,'$.round',coalesce(body->>'round',0)+1,'$.progress.rebuilt',json('true'),
       '$.progress.stage','rebuilding','$.progress.wake','turn','$.progress.wait',json(?2),
       '$.progress.blocker',?3)
       WHERE request_id=?4 AND status='generating' AND body->>'starts'=?5 AND coalesce(body->>'cancelling',0)=0",
       params![now,wait.to_string(),reason,key,turn["starts"].as_i64()])?!=1{
        return conflict("personal_turn_inactive");
    }
    Ok(Some(receipt(db, key)?))
}

fn pause(db: &Connection, r: &Value, reason: &str) -> Result<()> {
    requests::plans::pause(db, &json!({"id":r["id"],"reason":reason}))?;
    let key = field(r, "turn")?;
    db.execute("UPDATE personal_turns SET body=json_set(json_remove(body,'$.progress.wake','$.progress.wait'),
       '$.progress.stage',?1,'$.progress.blocker',?2,'$.progress.reported_ms',?3)
       WHERE request_id=?4 AND status='interrupted'",
       params![if reason.ends_with("_unknown") {"reconcile"} else {"reported"},reason,now_ms(),key])?;
    Ok(())
}

pub(super) fn plan_failed(db: &Connection, req: &Value) -> Result<Value> {
    let why = req["reason"].as_str().unwrap_or_default();
    let transient = matches!(
        why,
        "manager_service_changed"
            | "service_timeout"
            | "service_probe_failed"
            | "empty_service_reply"
    ) || why.ends_with("_host_unavailable");
    if req["recovery"] == true && transient {
        let r = requests::get(db, field(req, "id")?)?;
        if r["state"] == "executing" && r["effect"]["action"] == "consult_manager" {
            let key = field(&r, "turn")?;
            let t = receipt(db, key)?;
            if t["progress"]["protocol"] == 1 && t["status"] == "waiting" && t["waiting"] == r["id"]
            {
                recover_plan(db, &t, &r)?;
                let t = receipt(db, key)?;
                if t["progress"]["wake"].is_string() {
                    let mut result = r["receipt"].clone();
                    result["recover"] = json!(true);
                    return Ok(result);
                }
            }
        }
    }
    requests::plans::pause(db, req)
}

// Only pre-send reservations created by this protocol can be released.
// The operation and approval stay unchanged on a retry.
fn recover_plan(db: &Connection, t: &Value, r: &Value) -> Result<()> {
    if r["state"] != "executing"
        || r["session"] != t["session"]
        || r["turn"] != t["request_id"]
        || r["revision"] != t["progress"]["wait"]["revision"]
    {
        return Ok(());
    }
    let id = field(r, "id")?;
    let key = field(t, "request_id")?;
    let mut p = t["progress"].clone();
    let now = now_ms();
    let manager = r["effect"]["action"] == "consult_manager";
    let local = matches!(
        r["decision"]["decision"].as_str(),
        Some("approve" | "dispatch")
    ) && r["effect"]["grant"].is_null()
        && matches!(
            (r["effect"]["kind"].as_str(), r["effect"]["action"].as_str()),
            (Some("goal"), Some("create"))
                | (
                    Some("order"),
                    Some("create" | "reassign" | "move" | "priority")
                )
        )
        && (r["effect"]["kind"] != "goal"
            || matches!(
                r["effect"]["dispatch"].as_str(),
                Some("register" | "queue" | "hold" | "execute")
            ));
    if !manager && !local {
        return Ok(());
    }
    if let Err(e) = current(db, t) {
        return pause(db, r, e.code());
    }
    let mut check = now + BACKOFF_MS;
    if manager {
        let step = |name: &str| {
            db.query_row(
                "SELECT body FROM chat_plan_steps WHERE request=? AND step=?",
                params![id, name],
                |r| stored_json(r.get(0)?),
            )
            .optional()
        };
        let sent = step("manager_sent")?;
        let result = step("manager_result")?;
        if sent.is_some() {
            if result.is_none() {
                requests::plans::delegation::interrupt(
                    db,
                    r,
                    requests::plans::delegation::Interruption::Unknown,
                )?;
            }
            // Preserve the original deadline across repeated restarts.
            let until = if p["wake"] == "manager" {
                p["wait"]["check_ms"].as_i64().unwrap_or(now)
            } else {
                now + RECONCILE_MS
            };
            p["wake"] = json!("manager");
            p["stage"] = json!("reconcile");
            p["wait"]["kind"] = json!("manager");
            p["wait"]["check_ms"] = json!(until.min(r["expires_ms"].as_i64().unwrap_or(now)));
            return progress::save(db, key, &p);
        }
        if p["wake"] == "manager_service" {
            // A restart may restore the host without changing its profile.
            // Recheck once. If it is still absent, park on the new facts.
            p["wait"]["service_version"] = Value::Null;
            return progress::save(db, key, &p);
        }
        if result.is_some() {
            return pause(db, r, "manager_result_unknown");
        }
        if let Some(d) = step("manager_dispatch")? {
            if d["operation"] != id || d["review_id"] != r["review_id"] {
                return pause(db, r, "manager_result_unknown");
            }
            requests::plans::delegation::interrupt(
                db,
                r,
                requests::plans::delegation::Interruption::BeforeSend,
            )?;
            db.execute(
                "DELETE FROM chat_plan_steps WHERE request=? AND step='manager_dispatch'",
                [id],
            )?;
        }
    } else if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_plan_steps WHERE request=?)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    if p["retry_plan"] == id && p["wake"] != "plan" {
        return pause(db, r, "plan_recovery_stopped");
    }
    if p["wake"] == "plan" {
        check = p["wait"]["check_ms"].as_i64().unwrap_or(check);
    }
    p["retry_plan"] = json!(id);
    p["wake"] = json!("plan");
    p["stage"] = json!("rebuilding");
    p["wait"]["check_ms"] = json!(check);
    progress::save(db, key, &p)
}

pub(in crate::store::work) fn recover_pending(db: &Connection) -> Result<()> {
    // Only these reservations were still awaiting host teardown when
    // the process exited. Never reclassify an existing human decision.
    let mut pending=db.prepare("SELECT request_id FROM personal_turns WHERE status='generating'
        AND body->>'waiting' IS NOT NULL AND body->>'$.progress.protocol'=1 AND coalesce(body->>'cancelling',0)=0")?;
    let unfinished = pending
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
    requests::recover(db, true)?;
    let mut stmt = db.prepare(&format!(
        "{SELECT} WHERE status IN ('queued','generating','waiting') ORDER BY seq"
    ))?;
    let turns = stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for t in turns {
        let key = field(&t, "request_id")?;
        let p = &t["progress"];
        if t["reply_protocol"] != 1 {
            // Legacy automatic waits and reservations never imply consent
            // to a new invocation. Keep pending decisions available for an
            // explicit answer, denial or cancellation. Preserve issued steps.
            if t["status"] == "waiting" && t["waiting"].is_string() {
                let req = requests::get(db, field(&t, "waiting")?)?;
                if matches!(req["state"].as_str(), Some("pending" | "deferred")) {
                    continue;
                }
            }
            if matches!(t["status"].as_str(), Some("queued" | "generating")) && confirmed(db, &t)? {
                complete_locally(db, key)?;
            } else {
                report(db, key, "review_required_after_upgrade")?;
            }
            continue;
        }
        if p["protocol"] != 1 || t["model"]["origin"] != "secretary" {
            db.execute("UPDATE personal_turns SET status='interrupted',updated_ms=?,body=json_set(body,'$.reason','service_restarted')
                WHERE request_id=? AND status IN ('queued','generating')",params![now_ms(),key])?;
            continue;
        }
        if t["cancelling"] == true {
            report(db, key, "service_interrupted")?;
            continue;
        }
        if t["status"] == "generating" && p["wait"]["kind"] == "order" {
            orders::park(db, &t)?;
        } else if t["status"] == "waiting" {
            if let Some(id) = t["waiting"].as_str() {
                if unfinished.contains(key)
                    && current(db, &t).is_ok()
                    && requests::plans::manager::reserve(db, &t, id)?
                {
                    recover_plan(db, &receipt(db, key)?, &requests::get(db, id)?)?;
                } else {
                    let request = requests::get(db, id)?;
                    recover_plan(db, &t, &request)?;
                }
            }
        } else if t["status"] == "generating" {
            failed(db, &t, "service_restarted")?;
        } else if let Err(e) = current(db, &t) {
            report(db, key, e.code())?;
        } else if confirmed(db, &t)? {
            complete_locally(db, key)?;
        } else if progress::queue_expired(&p["wait"], now_ms()) {
            report(db, key, "personal_queue_timeout")?;
        } else if p["wake"] != "turn" {
            db.execute("UPDATE personal_turns SET body=json_set(body,'$.progress.wake','turn') WHERE request_id=?",[key])?;
        }
    }
    Ok(())
}

// The controller subscribes before entering the transaction. Only armed
// turns can yield a job. A second wake sees the cleared claim or a receipt.
pub(super) fn tick(db: &Connection, now: i64) -> Result<Value> {
    let mut stmt = db.prepare(&format!(
        "{SELECT} WHERE status IN ('queued','waiting')
        AND body->>'$.reply_protocol'=1 AND body->>'$.progress.wake' IS NOT NULL ORDER BY seq"
    ))?;
    let turns = stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut jobs = Vec::new();
    let mut changed = false;
    let mut next = None::<i64>;
    let mut projects = std::collections::BTreeSet::new();
    for t in turns {
        let p = &t["progress"];
        let key = field(&t, "request_id")?;
        let wait = &p["wait"];
        let wake = field(p, "wake")?;
        if wake == "order" {
            match orders::reconcile(db, &t, now)? {
                orders::Check::Sleep(due) => {
                    // A new check time must reach already-open home screens.
                    changed |= wait["check_ms"].as_i64() != Some(due);
                    projects.insert(field(&wait["order"], "project")?.to_owned());
                    next = Some(next.map_or(due, |n| n.min(due)));
                }
                orders::Check::Resume(turn) => {
                    jobs.push(json!({"turn":turn}));
                    changed = true;
                }
                orders::Check::Done => changed = true,
            }
            continue;
        }
        if wake == "manager_service" && !requests::plans::manager::service::changed(db, wait, now)?
        {
            projects.insert(field(wait, "project")?.to_owned());
            if let Some(due) = wait["check_ms"].as_i64() {
                next = Some(next.map_or(due, |n| n.min(due)));
            }
            continue;
        }
        if wake == "turn" && progress::queue_expired(wait, now) {
            report(db, key, "personal_queue_timeout")?;
            changed = true;
            continue;
        }
        let due = if wait["kind"] == "queue" || wake == "manager_service" {
            now
        } else {
            wait["check_ms"].as_i64().unwrap_or(now)
        };
        let manager = wake == "manager";
        let ready=manager && db.query_row("SELECT EXISTS(SELECT 1 FROM chat_plan_steps WHERE request=? AND step='manager_result')",
            [field(wait,"id")?],|r|r.get::<_,bool>(0))?;
        if !ready && due > now {
            next = Some(next.map_or(due, |n| n.min(due)));
            continue;
        }
        changed = true;
        let job = if wake == "turn" && t["status"] == "queued" {
            if let Err(e) = current(db, &t) {
                report(db, key, e.code())?;
                continue;
            }
            json!({"turn":key})
        } else if matches!(wake, "manager" | "manager_service" | "plan") && t["status"] == "waiting"
        {
            let id = field(wait, "id")?;
            let r = requests::get(db, id)?;
            if r["state"] != "executing"
                || r["revision"] != wait["revision"]
                || r["turn"] != key
                || t["waiting"] != id
                || r["session"] != t["session"]
            {
                report(db, key, "inactive_plan")?;
                continue;
            }
            if manager && !ready {
                pause(db, &r, "manager_result_unknown")?;
                continue;
            }
            if let Err(e) = current(db, &t) {
                pause(db, &r, e.code())?;
                continue;
            }
            json!({"plan":id,"request_id":key})
        } else {
            report(db, key, "inactive_chat_request")?;
            continue;
        };
        if db.execute(
            "UPDATE personal_turns SET body=json_remove(body,'$.progress.wake')
            WHERE request_id=? AND status=? AND body->>'$.progress.wake'=?
            AND coalesce(body->>'round',0)=? AND coalesce(body->>'starts',0)=?",
            params![
                key,
                t["status"].as_str(),
                wake,
                t["round"].as_i64().unwrap_or(0),
                t["starts"].as_i64().unwrap_or(0)
            ],
        )? == 1
        {
            if wake == "turn" {
                if wait["kind"] != "queue" {
                    db.execute("UPDATE personal_turns SET body=json_set(body,'$.progress.wait',json(?)) WHERE request_id=?",
                        params![progress::initial(wait["since_ms"].as_i64().unwrap_or(now))["wait"].to_string(),key])?;
                }
                jobs.push(json!({"turn":receipt(db,key)?}));
            } else {
                jobs.push(job);
            }
        }
    }
    Ok(json!({"jobs":jobs,"changed":changed,"next_ms":next,"projects":projects}))
}
