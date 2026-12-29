//! The compatibility parser accepts a concrete order. A dispatcher can
//! summarize and schedule it, never choose a different scope or recipient.
//! The same sealed item owns both the external send and the local order.
use super::*;
use crate::store::dispatch::{self, Action::Manager};
use director::authority::{self, Route};
use personal::dispatch_brief;
mod scheduling;
pub(super) use scheduling::check_direct_move;

fn route(m: &Value, plan: &Value, text: &str) -> Result<Route> {
    authority::route(
        &json!({"source":"local_human_composer","model":{"origin":"secretary"},
            "dispatch_constraints":plan["_constraints"]}),
        m,
        field(plan, "project")?,
        field(plan, "instance")?,
        &personal::workbench_instruction(text),
        now_ms(),
    )
    .map_err(|why| Error::Conflict(why.into()))
}

pub(super) fn pin(tx: &Transaction<'_>, plan: &mut Value, text: &str) -> Result<()> {
    if plan["pending"][0]["action"] == "move" {
        plan["_constraints"] = scheduling::limits(plan);
    }
    if !plan["instance"].is_string() {
        // A project which is not yet imported has no incumbent dispatcher.
        return Ok(());
    }
    let m = director::appointment(tx)?;
    if route(&m, plan, text)? == Route::Manager {
        if plan["_constraints"]["no_reply"] == true {
            return conflict("manager_reply_held");
        }
        let agent = field(&m, "agent")?;
        let identity = address::person(tx, agent)?.address.identity;
        plan["_manager"] = json!({"agent":agent,"identity":identity,"epoch":m["epoch"]});
        if matches!(
            plan["pending"][0]["action"].as_str(),
            Some("create" | "move")
        ) {
            let p = Store::query_project(tx, field(plan, "project")?)?
                .ok_or_else(|| Error::Conflict("secretary_project_changed".into()))?;
            bind_goal(tx, plan, &p, &Board::load(tx, &p)?)?;
        }
    }
    Ok(())
}

fn recipient(db: &Connection, b: &Board) -> Result<Value> {
    let Some(leader) = b.leader.as_deref() else {
        return Ok(Value::Null);
    };
    Ok(
        json!({"id":leader,"identity":address::person(db,leader)?.address.identity,
              "appointment":b.appointments.get(leader)}),
    )
}

// Other orders can advance while the Manager is away. Only the assignment
// and execution conditions of this new goal belong to its dispatch.
fn goal_binding(p: &ProjectRecord, b: &Board) -> Value {
    let leader = b.leader.as_ref();
    let guard = json!([
        b.enabled,
        b.automatic,
        b.dispatch.paused(),
        leader.and_then(|id| b.seats.get(id)),
        leader.and_then(|id| b.pending_runtimes.get(id)),
        b.dispatch.allowed,
        p.location,
        p.hub_git_path,
        p.snapshot_id
    ]);
    json!(sha256_hex(&guard.to_string()))
}

pub(super) fn bind_goal(
    db: &Connection,
    plan: &mut Value,
    p: &ProjectRecord,
    b: &Board,
) -> Result<()> {
    plan["_manager"]["recipient"] = recipient(db, b)?;
    plan["_manager"]["goal_binding"] = goal_binding(p, b);
    Ok(())
}

fn validate(
    db: &Connection,
    service: &Service,
    plan: &Value,
    p: &ProjectRecord,
    b: &Board,
) -> Result<()> {
    service.authorize(plan)?;
    conversation::check_origin(db, plan)?;
    let project = field(plan, "project")?;
    let uid = field(plan, "instance")?;
    let m = director::appointment(db)?;
    let bound = &plan["_manager"];
    let action = field(&plan["pending"][0], "action")?;
    if action == "move" {
        scheduling::check(plan, b)?;
    }
    let compatible_board = match bound.get("goal_binding") {
        Some(guard) => {
            plan["expected_version"]
                .as_u64()
                .is_some_and(|v| v <= b.version)
                && bound.get("recipient").is_some()
                && guard == &goal_binding(p, b)
        }
        // Older plans without a saved context still require an exact match.
        None => plan["expected_version"] == b.version,
    };
    if plan["status"] != "running"
        || !matches!(action, "create" | "move")
        || m["agent"] != bound["agent"]
        || m["epoch"] != bound["epoch"]
        || bound["identity"] != address::person(db, field(&m, "agent")?)?.address.identity
        || !authority::permits_dispatch(&m["policy"], project, uid, now_ms())
        || knowledge::uid(db, project)? != uid
        || !compatible_board
        || (bound.get("recipient").is_some() && bound["recipient"] != recipient(db, b)?)
    {
        return conflict("dispatch_context_changed");
    }
    Ok(())
}

pub(super) fn constrain(plan: &Value, step: &mut Value) {
    let limits = &plan["_constraints"];
    // Only new dispatches have these sealed choices. A resumed older plan
    // keeps its original fields and the legacy meeting prerequisite.
    for key in ["meeting_first", "meeting_decision"] {
        if let Some(value) = limits.get(key) {
            step[key] = value.clone();
        }
    }
    if limits["read_only"] == true {
        step["write_paths"] = json!([]);
        step["work_kind"] = json!("read_only");
    } else {
        step["work_kind"] = json!("change");
    }
    step["planning"] = json!(true);
    if limits["held"] == true {
        step["dispatch_intent"] = json!("hold");
    } else if step["draft"] != true && step.get("dispatch_intent").is_none() {
        step["dispatch_intent"] = json!("execute");
    }
}

fn park(tx: &Transaction<'_>, plan: &mut Value, reason: &str) -> Result<Value> {
    plan["status"] = json!("waiting");
    plan["reason"] = json!(reason);
    plan["summary"] = json!(match reason {
        "manager_service" => "正在等待原任总经理恢复服务。",
        "manager_reply_unknown" => "总经理已收到交办，回执尚未核实。请核对原委托。",
        _ => "交办条件已变化，请核对原委托。",
    });
    save_plan(tx, plan)?;
    Ok(public(plan.clone()))
}

/// The job ticket stays inside the control plane. A concurrent replay can
/// observe a wait, but cannot obtain a second ticket or change the order.
pub(super) fn before_work(
    tx: &Transaction<'_>,
    service: &Service,
    plan: &mut Value,
    p: &ProjectRecord,
    b: &Board,
) -> Result<Option<Value>> {
    validate(tx, service, plan, p, b)?;
    if plan["_manager"].get("goal_binding").is_none() {
        bind_goal(tx, plan, p, b)?;
    }
    let leader = json!(b.leader);
    if leader.is_null() && !b.enabled {
        return conflict("missing_leader");
    }
    let (item, user) = delegation::frozen(tx, plan)?;
    let m = &plan["_manager"];
    let step = &plan["pending"][0];
    let mut context = json!({"author":m["agent"],"epoch":m["epoch"],"leader":leader,"user":user,
        "project":plan["project"],"task":"goal","operation":step["action"],"constraints":plan["_constraints"]});
    if step["action"] == "move" {
        scheduling::describe(&mut context, step, b)?;
    }
    let prior = item.lookup(tx, Manager)?;
    if let Some(record) = &prior {
        match record.state.as_str() {
            "completed" => {
                let receipt = record
                    .receipt
                    .as_ref()
                    .ok_or_else(|| Error::Conflict("missing_manager_reply".into()))?;
                if receipt["recipient"] != leader
                    || receipt["constraints"] != context["constraints"]
                    || (step["action"] == "move"
                        && (receipt["order"] != step["id"]
                            || receipt["position"] != step["position"]))
                {
                    return conflict("manager_context_changed");
                }
                plan["dispatcher"] = m["agent"].clone();
                plan["recipient"] = receipt["recipient"].clone();
                if let Some(schedule) = receipt.get("schedule") {
                    plan["schedule"] = schedule.clone();
                }
                return Ok(None);
            }
            "reserved" | "sent" => {
                let mut waiting = public(plan.clone());
                waiting["status"] = json!("waiting");
                waiting["reason"] = json!("manager_pending");
                return Ok(Some(waiting));
            }
            "unsent" => {}
            "unknown" => return park(tx, plan, "manager_reply_unknown").map(Some),
            _ => return conflict("manager_request_expired"),
        }
    }
    if service.policy.manager.is_none() {
        return park(tx, plan, "manager_service").map(Some);
    }
    let attempt = mint_random_hex(16)?;
    let op = field(plan, "operation_id")?;
    if let Some(record) = prior {
        item.retry(tx, Manager, &record.attempt, &attempt)?;
    } else if item.reserve(tx, Manager, op, &attempt)?.is_some() {
        return conflict("manager_request_pending");
    }
    let job = json!({"context":context,"version":service.version,"ticket":{"operation_id":op,"attempt":attempt}});
    plan["_manager"]["attempt"] = json!(attempt);
    plan["_manager"]["leader"] = leader;
    save_plan(tx, plan)?;
    Ok(Some(json!({"instance":plan["instance"],"manager_job":job})))
}

pub(super) fn ticket(tx: &Transaction<'_>, service: &Service, req: &Value) -> Result<Value> {
    let ticket = &req["ticket"];
    let attempt = field(ticket, "attempt")?;
    let mut plan = read_plan(tx, ticket)?;
    let m = &plan["_manager"];
    if m["attempt"] != attempt {
        return conflict("stale_dispatch_attempt");
    }
    let bound = dispatch::by_attempt(tx, Manager, attempt)?
        .ok_or_else(|| Error::Conflict("missing_dispatch_attempt".into()))?;
    let item = bound.item();
    let op = field(&plan, "operation_id")?;
    let record = item
        .lookup(tx, Manager)?
        .filter(|r| {
            r.attempt == attempt && r.operation == op && plan["_dispatch_source"] == item.source
        })
        .ok_or_else(|| Error::Conflict("stale_dispatch_attempt".into()))?;
    if req["action"] == "dispatch.failed" {
        if plan["status"] == "running" {
            match record.state.as_str() {
                "reserved" => {
                    item.unsent(tx, Manager, attempt)?;
                    return park(tx, &mut plan, "manager_service");
                }
                "sent" => {
                    item.unknown(tx, Manager, attempt)?;
                    return park(tx, &mut plan, "manager_reply_unknown");
                }
                _ => {}
            }
        }
        return Ok(public(plan));
    }
    let live = || -> Result<String> {
        let p = Store::query_project(tx, field(&plan, "project")?)?
            .filter(|p| p.status == "active")
            .ok_or_else(|| Error::Conflict("secretary_project_changed".into()))?;
        validate(tx, service, &plan, &p, &Board::load(tx, &p)?)?;
        Ok(delegation::frozen(tx, &plan)?.1)
    };
    if req["action"] == "dispatch.reply" {
        let original = match live() {
            Ok(user) => user,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => {
                item.record_reply(
                    tx,
                    Manager,
                    attempt,
                    &json!({"reply":req["reply"],"late":true}),
                )?;
                if matches!(record.state.as_str(), "sent" | "unknown") {
                    item.cancel(tx, Manager, attempt)?;
                }
                return Ok(json!({"recorded":false}));
            }
        };
        let context = json!({"leader":m["leader"],"project":plan["project"],"user":original,"constraints":plan["_constraints"]});
        let reply = if plan["pending"][0]["action"] == "move" {
            scheduling::reply(&context, &req["reply"])
        } else {
            dispatch_brief::goal(&context, &req["reply"])
        }
        .map_err(|e| Error::Conflict(e.into()))?;
        item.complete(tx, Manager, attempt, &reply)?;
        return Ok(json!({"recorded":true}));
    }
    live()?;
    if req["action"] == "dispatch.check" {
        item.sent(tx, Manager, attempt)?;
    } else if !matches!(record.state.as_str(), "reserved" | "sent") {
        return conflict("stale_dispatch_attempt");
    }
    Ok(json!({"valid":true}))
}

// Only the manager profile setter can refresh a parked job. A grant edit
// or a project replacement invalidates the old service version permanently.
pub(super) fn refresh_runtime(tx: &Transaction<'_>, old: i64) -> Result<()> {
    tx.execute(
        "UPDATE secretary_requests SET body=json_set(body,'$.version',?1,'$._manager.wake',1)
        WHERE body->>'$.status'='waiting' AND body->>'$.reason'='manager_service'
        AND body->>'$.version'=?2 AND body->>'$._manager.epoch' IS NOT NULL",
        params![old + 1, old],
    )?;
    Ok(())
}

fn plans(tx: &Transaction<'_>, sql: &str) -> Result<Vec<Value>> {
    let mut st = tx.prepare(sql)?;
    let rows = st
        .query_map([], |r| stored_json(r.get(0)?))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(super) fn interrupted(tx: &Transaction<'_>) -> Result<()> {
    let pending=plans(tx,"SELECT body FROM secretary_requests WHERE body->>'$.status'='running' AND body->>'$._manager.attempt' IS NOT NULL")?;
    for mut plan in pending {
        // The project or office may already be gone. Recover by the
        // recorded attempt, then validate current authority on resumption.
        let Some(attempt) = plan["_manager"]["attempt"].as_str() else {
            continue;
        };
        let Some(bound) = dispatch::by_attempt(tx, Manager, attempt)? else {
            continue;
        };
        let item = bound.item();
        let Some(record) = item.lookup(tx, Manager)?.filter(|r| {
            r.attempt == attempt
                && plan["operation_id"] == r.operation
                && plan["_dispatch_source"] == item.source
        }) else {
            continue;
        };
        match record.state.as_str() {
            "sent" => {
                item.unknown(tx, Manager, &record.attempt)?;
                park(tx, &mut plan, "manager_reply_unknown")?;
                continue;
            }
            "reserved" => item.unsent(tx, Manager, &record.attempt)?,
            "completed" | "unsent" => {}
            _ => continue,
        }
        plan["_manager"]["wake"] = json!(1);
        park(tx, &mut plan, "manager_service")?;
    }
    Ok(())
}

pub(super) fn resume(tx: &Transaction<'_>, service: &Service) -> Result<Value> {
    let mut jobs = vec![];
    if service.policy.manager.is_some() {
        for mut plan in plans(tx,"SELECT body FROM secretary_requests WHERE body->>'$.status'='waiting' AND body->>'$.reason'='manager_service' AND body->>'$._manager.wake'=1 ORDER BY rowid")? {
            plan["_manager"].as_object_mut().unwrap().remove("wake");
            plan["status"]=json!("running");
            plan.as_object_mut().unwrap().remove("reason");
            plan.as_object_mut().unwrap().remove("summary");
            save_plan(tx,&plan)?;
            jobs.push(public(plan));
        }
    }
    Ok(json!(jobs))
}
