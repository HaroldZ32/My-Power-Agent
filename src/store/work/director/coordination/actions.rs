//! Commit only the one move derived by the scheduler from the current
//! conflict. All observations used for execution stay on the mailbox actor.
use super::*;

fn digest(v: &Value) -> String {
    sha256_hex(&v.to_string())
}

fn mandates(db: &Connection, uid: &str, b: &Board) -> Result<Value> {
    let delegation = db
        .query_row(
            "SELECT body,expires_ms FROM staffing_delegations WHERE uid=? AND state='active'",
            [uid],
            |row| Ok((stored_json(row.get(0)?)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    let pool = delegation.map(|(body, expiry)| {
        json!({"term":digest(&director::authority::recommendation(body.clone())),
            "active":director::authority::nomination_in_term(&body,expiry,now_ms())})
    });
    Ok(json!({"automatic":b.automatic,"goal":b.dispatch.summary(b),"staffing":pool}))
}

fn stamp(db: &Connection, m: &Value, row: &Value, checked: &Value) -> Result<Value> {
    observation(db, Some(m), row, checked)
}

pub(super) fn installed(checked: &Value) -> Option<Vec<&str>> {
    checked["installed"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
}

pub(super) fn observation(
    db: &Connection,
    manager_scope: Option<&Value>,
    row: &Value,
    checked: &Value,
) -> Result<Value> {
    let names = installed(checked);
    let installed = names.as_deref();
    let mut evidence = availability::Evidence::load(db, installed)?;
    // Starting this review writes a fresh runtime observation for the
    // Manager. Pin the appointment, identity and configured service seat;
    // that expected observation is not a change to a worker's availability.
    let (manager, ready) = if let Some(m) = manager_scope {
        let identity = address::person(db, field(m, "agent")?)?.address.identity;
        match roles::service_seat(db, "manager") {
            Ok((version, seat)) => (
                json!([identity, version, digest(&json!(seat))]),
                evidence.error(&seat, false).is_none(),
            ),
            Err(Error::Conflict(_) | Error::Request(_) | Error::NotFound(_)) => {
                (Value::Null, false)
            }
            Err(e) => return Err(e),
        }
    } else {
        (Value::Null, true)
    };
    let m = manager_scope.unwrap_or(&Value::Null);
    let candidate = &row["options"]["move"]["candidate"];
    // The live organization directory changes independently of the mandate.
    // Each affected instance is checked below and pinned in boards.
    let authority = if m["policy"]["scope"] == "organization" {
        let policy: BTreeMap<_, _> = m["policy"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| *key != "projects")
            .collect();
        digest(&json!({"agent":m["agent"],"epoch":m["epoch"],"policy":policy}))
    } else {
        digest(m)
    };
    let mut state = json!({"manager":manager,"epoch":m["epoch"],"authority":authority,
        "available":ready,"boards":{},"leaders":{},"people":{},"mandates":{},"candidate":candidate});
    let mut relevant = BTreeSet::from([field(row, "agent")?.to_owned()]);
    if let Some(owner) = candidate["owner"].as_str() {
        relevant.insert(owner.to_owned());
    }
    for item in row["requests"].as_array().into_iter().flatten() {
        let name = field(item, "project")?;
        if state["boards"][name].is_object() {
            continue;
        }
        let p = Store::query_project(db, name)?
            .ok_or_else(|| Error::Conflict("project_changed".into()))?;
        if let Some(m) = manager_scope {
            check_scope(db, &m["policy"], &p)?;
        }
        let uid = knowledge::uid(db, name)?;
        if item["instance"] != uid {
            return conflict("project_changed");
        }
        let b = Board::load_with_hosts(db, &p, installed)?;
        state["boards"][name] = json!({"instance":uid,"version":b.version});
        let leader = b
            .leader
            .as_ref()
            .ok_or_else(|| Error::Conflict("missing_leader".into()))?;
        relevant.insert(leader.clone());
        state["leaders"][name] = json!([leader, b.appointments.get(leader)]);
        state["mandates"][name] = mandates(db, &uid, &b)?;
        for id in [
            Some(field(row, "agent")?),
            Some(leader),
            candidate["owner"]
                .as_str()
                .filter(|_| candidate["project"] == name),
        ]
        .into_iter()
        .flatten()
        {
            if b.seats
                .get(id)
                .is_none_or(|s| evidence.error(s, p.snapshot_id.is_some()).is_some())
            {
                state["available"] = json!(false);
            }
        }
    }
    // Reuse the personnel review fingerprint, including changes to other
    // assignments. Neither other projects nor their workloads go to the model.
    let people = availability::snapshot(db, &json!({}), installed)?;
    for entry in people["people"].as_array().into_iter().flatten() {
        let id = field(entry, "id")?;
        if relevant.remove(id) {
            state["people"][id] = entry["review"]["observation"].clone();
        }
    }
    if !relevant.is_empty() {
        state["available"] = json!(false)
    }
    Ok(state)
}

pub(super) fn reserve(
    db: &Connection,
    m: &Value,
    row: &Value,
    checked: &Value,
    body: &mut Value,
    consider_cross: bool,
) -> Result<()> {
    // A pair of projects sharing an owner can have no alternative within
    // either project. Observe availability before reserving a cross-project
    // proposal, not after the proposal would already have needed it.
    if row["options"]["move"]["candidate"].is_object() || consider_cross {
        body["checks"] = stamp(db, m, row, checked)?;
    }
    Ok(())
}

fn proposal(m: &Value, state: &Value) -> Result<Value> {
    let now = now_ms();
    if !authority::in_term(&m["policy"], now) {
        return conflict("appointment_changed");
    }
    let mut proposal = json!({"status":"pending","choice":"move","proposal_id":mint_random_hex(16)?,"next":"user",
        "candidate":state["candidate"],"boards":state["boards"],"epoch":m["epoch"],"agent":m["agent"],
        "reviewed_ms":now});
    if let Some(expiry) = m["policy"].get("expires_ms") {
        proposal["expires_ms"] = expiry.clone();
    }
    Ok(proposal)
}

fn differences(before: &Value, after: &Value) -> Vec<&'static str> {
    [
        "epoch",
        "authority",
        "manager",
        "available",
        "boards",
        "leaders",
        "people",
        "mandates",
        "candidate",
    ]
    .into_iter()
    .filter(|k| before[*k] != after[*k])
    .collect()
}

fn stale(changes: Vec<&str>) -> Value {
    json!({"status":"stale","changed":changes,"next":"user_or_leader"})
}

pub(super) fn move_order(
    tx: &Transaction<'_>,
    m: &Value,
    plan: &Value,
    auto: bool,
    installed: Option<&[&str]>,
) -> Result<ControlOutcome> {
    let c = &plan["candidate"];
    let name = field(c, "project")?;
    let p =
        Store::query_project(tx, name)?.ok_or_else(|| Error::Conflict("project_changed".into()))?;
    check_scope(tx, &m["policy"], &p)?;
    let mut b = Board::load_with_hosts(tx, &p, installed)?;
    if plan
        .get("expires_ms")
        .is_some_and(|v| v.as_i64().is_none_or(|until| until <= now_ms()))
        || m["epoch"] != plan["epoch"]
        || m["agent"] != plan["agent"]
        || m["policy"]["level"] == 0
        || (auto && m["policy"]["level"] != 2)
        || plan["boards"][name]["instance"] != knowledge::uid(tx, name)?
        || plan["boards"][name]["version"] != b.version
        || p.status != "active"
        || !b.enabled
    {
        return conflict("coordination_changed");
    }
    let op = json!({"action":"move","id":c["order"],"position":c["position"]});
    let o = &b.orders[b.index(field(c, "order")?)?];
    let gate = admission::Gate::load(tx, name, &b)?;
    if !can_delegate(&b, &p, &op)
        || o.owner != field(c, "owner")?
        || c["version"] != o.version
        || !gate.order(&b, o)
        || migration_pending(tx, name)?
    {
        return conflict("outside_delegation");
    }
    let before = b.resident_targets(&p);
    let actor = if auto { field(m, "agent")? } else { "0" };
    b.apply(&p, "0", &op)?;
    b.after_action(tx, &p, "0", &op)?;
    b.version += 1;
    b.save(tx, name)?;
    let id = field(plan, "proposal_id")?;
    let local =
        json!({"status":"applied","id":c["order"],"version":b.version,"position":c["position"]});
    log(
        tx,
        name,
        actor,
        &format!("internal:coordination-{id}"),
        &op,
        &local,
    )?;
    let receipt = json!({"status":"applied","choice":"move","proposal_id":id,"candidate":c,"mode":if auto{"automatic"}else{"confirmed"},
        "epoch":m["epoch"],"actor":actor,"version":b.version,"applied_ms":now_ms(),"next":"leader"});
    Ok(b.notify(&p, before, receipt))
}

pub(super) fn recommend(
    tx: &Transaction<'_>,
    m: &Value,
    row: &Value,
    checked: &Value,
    body: &mut Value,
    out: &mut ControlOutcome,
) -> Result<Value> {
    let state = stamp(tx, m, row, checked)?;
    if state["available"] != true {
        return Ok(
            json!({"status":"unavailable","reason":"model_or_member_unavailable","next":"user_or_leader"}),
        );
    }
    let changes = differences(&body["checks"], &state);
    if !changes.is_empty() {
        return Ok(stale(changes));
    }
    let plan = proposal(m, &state)?;
    if checked["reply"]["choice"] == "cross_once" {
        return priority::stage(tx, row, &checked["reply"], body, plan, out);
    }
    if checked["reply"]["choice"] == "move_once" {
        return once::stage(tx, row, plan, out);
    }
    // A manager asking for information has not finished confirming the facts.
    if m["policy"]["level"] == 2 && !body["contact"].is_object() {
        let mut applied = move_order(tx, m, &plan, true, installed(checked).as_deref())?;
        out.events.append(&mut applied.events);
        return Ok(applied.value);
    }
    Ok(plan)
}

pub(super) fn decide(
    tx: &Transaction<'_>,
    m: &Value,
    view: &Value,
    r: &Value,
    checked: &Value,
) -> Result<ControlOutcome> {
    let key = field(r, "problem")?;
    let id = field(r, "proposal_id")?;
    let approve = r["approve"]
        .as_bool()
        .ok_or_else(|| Error::Request("approve_required".into()))?;
    let Some(mut body) = load(tx, key)? else {
        return conflict("unknown_manager_proposal");
    };
    let old = &body["result"];
    if body["epoch"] != r["epoch"] || old["proposal_id"] != id {
        return conflict("stale_manager_proposal");
    }
    if old["status"] != "pending" {
        if (old["status"] == "applied" && old["mode"] == "confirmed" && approve)
            || (old["status"] == "withdrawn" && !approve)
        {
            return Ok(ControlOutcome::plain(public(&body)));
        }
        return conflict("stale_manager_proposal");
    }
    let mut rows = view["conflicts"].as_array().into_iter().flatten();
    let current = rows.clone().find(|row| row["problem"] == key);
    let mut result = ControlOutcome::plain(Value::Null);
    let mut replacement = None;
    let decision = if !approve {
        json!({"status":"withdrawn","proposal_id":id,"next":"user_or_leader"})
    } else if m["epoch"] != r["epoch"] || view["status"] != "active" {
        stale(vec!["epoch", "authority"])
    } else if old
        .get("expires_ms")
        .is_some_and(|v| v.as_i64().is_none_or(|until| until <= now_ms()))
    {
        stale(vec!["expired"])
    } else if let Some(row) = current {
        let state = stamp(tx, m, row, checked)?;
        let changes = differences(&body["checks"], &state);
        if !changes.is_empty() || state["available"] != true {
            if state["candidate"].is_object() && state["available"] == true {
                replacement = Some((proposal(m, &state)?, state));
            }
            stale(changes)
        } else {
            result = move_order(tx, m, old, false, None)?;
            result.value.clone()
        }
    } else {
        let mut changed = vec!["demand"];
        for (name, board) in body["checks"]["boards"].as_object().into_iter().flatten() {
            let current = view["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["project"] == *name);
            if current.is_none_or(|p| p["instance"] != board["instance"]) {
                changed.push("instance");
                break;
            }
            if current.is_some_and(|p| p["leader"] != body["checks"]["leaders"][name][0]) {
                changed.push("leaders");
                break;
            }
        }
        stale(changed)
    };
    let mut response = decision.clone();
    if let Some((mut plan, state)) = replacement {
        plan["changed"] = decision["changed"].clone();
        response["replacement"] = plan.clone();
        body["checks"] = state;
        body["result"] = plan;
    } else {
        body["result"] = decision;
        if response["status"] == "stale" {
            if let Some(row) =
                rows.find(|v| v["identity"] == body["source"]["conflict"]["identity"])
            {
                response["review_again"] = json!({"problem":row["problem"],"epoch":view["epoch"],"options":row["options"]});
            }
        }
    }
    save(tx, key, &body)?;
    result.value = if response["status"] == "stale" {
        response
    } else {
        public(&body)
    };
    Ok(result)
}
