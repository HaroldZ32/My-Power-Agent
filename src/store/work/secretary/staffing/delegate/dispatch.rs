//! One dispatch per new shortage. A lost reply cannot re-open the slot.
use super::*;

fn in_scope(d: &Value, need: &Value) -> Result<()> {
    if !rows(&d["roles"]).contains(&need["role"]) {
        return conflict("role_outside_delegation");
    }
    let count = need["remaining"].as_u64().unwrap_or_default();
    if count == 0
        || count + d["people_used"].as_u64().unwrap_or(0) > d["max_people"].as_u64().unwrap_or(0)
    {
        return conflict("delegation_people_limit");
    }
    Ok(())
}

fn installed(r: &Value) -> Vec<&str> {
    rows(&r["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect()
}

fn candidates(
    db: &Connection,
    d: &Value,
    hosts: Option<&[&str]>,
    report: &Value,
) -> Result<Vec<Value>> {
    let mut out = vec![];
    for approved in rows(&d["pool"]) {
        let id = field(approved, "agent")?;
        if rows(&d["added"]).contains(&approved["agent"]) {
            continue;
        }
        let Ok(p) = person(report, id) else { continue };
        if p["identity"] != approved["identity"]
            || p["eligible"] != true
            || p["availability"] != "idle"
        {
            continue;
        }
        let seat: Seat = decode(approved["runtime"].to_string())?;
        if hosts.is_some_and(|h| !h.contains(&seat.harness.as_str()))
            || (d["snapshot_id"].is_string() && !seat.snapshot_allowed())
        {
            continue;
        }
        match seat.available(db) {
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => continue,
            Ok(()) => {}
        }
        // A saved seat can keep an older revision, but changing the
        // approved catalog entry requires a new delegation before adding
        // anyone. Check again after a paid turn as well as at admission.
        if let Some(binding) = &seat.profile {
            let approved_rev = approved["catalog_revision"]
                .as_i64()
                .unwrap_or(binding.revision);
            if binding.latest(db)? != approved_rev {
                continue;
            }
        }
        out.push(json!({"id":id,"name":p["display_name"]}));
    }
    Ok(out)
}

// Called in the Leader's original completion transaction. A later mandate
// can never pick up an earlier request, even if the manager is unchanged.
pub(in crate::store::work) fn admit(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    need: &Value,
) -> Result<()> {
    let uid = field(need, "instance")?;
    let Some(d) = active(db, uid, b)? else {
        return Ok(());
    };
    let mut entry = json!({"delegation_id":d["delegation_id"],"instance":uid,"project":p.name,
         "agent":d["agent"],"epoch":d["epoch"],"need_id":need["id"],"goal":need["goal"],"role":need["role"],
         "count":need["remaining"],"need_version":need["version"],"state":"pending","created_ms":now_ms()});
    let permitted = (|| {
        in_scope(&d, need)?;
        if d["calls_used"].as_i64() >= d["max_calls"].as_i64() {
            return conflict("delegation_call_limit");
        }
        let report =
            availability::snapshot(db, &json!({"project":p.name,"expected_instance":uid}), None)?;
        let people = candidates(db, &d, None, &report)?;
        if people.len() < need["remaining"].as_u64().unwrap_or_default() as usize {
            return conflict("no_idle_approved_staff");
        }
        entry["offered"] = json!(people.iter().map(|p| &p["id"]).collect::<Vec<_>>());
        Ok(())
    })();
    match permitted {
        Err(e @ Error::Storage(_)) => return Err(e),
        Err(e) => {
            entry["state"] = json!("manual");
            entry["reason"] = json!(e.code());
        }
        Ok(()) => {}
    }
    db.execute(
        "INSERT INTO staffing_decisions VALUES(?,?,?,?,?,?)",
        params![
            uid,
            field(need, "id")?,
            field(&d, "delegation_id")?,
            field(&entry, "state")?,
            entry.to_string(),
            entry["created_ms"].as_i64()
        ],
    )?;
    Ok(())
}

fn persist(db: &Connection, v: &Value) -> Result<()> {
    if db.execute("UPDATE staffing_decisions SET state=?,body=? WHERE uid=? AND need_id=? AND delegation_id=? AND state IN ('pending','unknown')",
        params![field(v,"state")?,v.to_string(),field(v,"instance")?,field(v,"need_id")?,field(v,"delegation_id")?])? != 1 {
        return conflict("staffing_decision_changed")
    }
    Ok(())
}

fn read(db: &Connection, context: &Value) -> Result<Value> {
    decode(db.query_row(
        "SELECT body FROM staffing_decisions WHERE uid=? AND need_id=? AND delegation_id=?",
        params![
            field(context, "instance")?,
            field(&context["need"], "id")?,
            field(context, "delegation_id")?
        ],
        |r| r.get(0),
    )?)
}

fn public(mut entry: Value) -> Value {
    entry.as_object_mut().unwrap().remove("context");
    entry
}

fn validate(review: &Review<'_>, b: &Board, d: &Value, entry: &Value) -> Result<Value> {
    if d["delegation_id"] != entry["delegation_id"]
        || review.p.status != "active"
        || !review.p.members.is_empty()
        || !b.enabled
        || !b.leader(field(d, "leader")?)
    {
        return conflict("delegation_context_changed");
    }
    let info = review.manager_info()?;
    if info["available"] != true
        || info["host"] != d["manager_runtime"]
        || d["policy_version"] != review.service.version
    {
        return conflict("manager_runtime_changed");
    }
    if (review.p.snapshot_id.is_some() != d["snapshot_id"].is_string())
        || migration_pending(review.tx, &review.p.name)?
        || review.closing()?
    {
        return conflict("staffing_wait_for_run");
    }
    let need = shortages::review(review.tx, b, review.uid, field(entry, "need_id")?)?;
    if need["version"] != entry["need_version"] || need["remaining"] != entry["count"] {
        return conflict("staffing_need_changed");
    }
    in_scope(d, &need)?;
    let mut people = candidates(review.tx, d, Some(review.installed), &review.availability)?;
    people.retain(|p| rows(&entry["offered"]).contains(&p["id"]));
    let count = need["remaining"].as_u64().unwrap_or_default();
    if people.len() < count as usize {
        return conflict("no_idle_approved_staff");
    }
    Ok(
        json!({"project":review.p.name,"instance":review.uid,"delegation_id":d["delegation_id"],"staffing":true,
         "version":b.version,"policy_version":review.service.version,"epoch":d["epoch"],"author":d["agent"],
         "request_id":entry["need_id"],"candidates":people,
         "need":{"id":need["id"],"role":need["role"],"count":count,"reason":need["reason"],"priority":need["priority"]}}),
    )
}

fn load(db: &Connection, entry: &Value) -> Result<(ProjectRecord, Board, Option<Value>)> {
    let name = field(entry, "project")?;
    let p = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let uid = field(entry, "instance")?;
    if knowledge::uid(db, name)? != uid {
        return conflict("stale_project_instance");
    }
    let b = Board::load(db, &p)?;
    let d = active(db, uid, &b)?.filter(|d| d["delegation_id"] == entry["delegation_id"]);
    Ok((p, b, d))
}

pub(in crate::store::work::secretary) fn check(
    tx: &Transaction<'_>,
    service: &Service,
    r: &Value,
) -> Result<Value> {
    let ctx = &r["context"];
    let entry = read(tx, ctx)?;
    let (p, b, d) = load(tx, &entry)?;
    let d = d.ok_or_else(|| Error::Conflict("delegation_not_active".into()))?;
    let hosts = installed(r);
    let review = Review::load(tx, &p, field(&entry, "instance")?, service, &hosts)?;
    if entry["state"] != "unknown"
        || entry["context"] != *ctx
        || validate(&review, &b, &d, &entry)? != *ctx
    {
        return conflict("stale_staffing_dispatch");
    }
    Ok(json!({"eligible":true}))
}

fn manual(db: &Connection, entry: &mut Value, reason: &str) -> Result<()> {
    entry["state"] = json!("manual");
    entry["reason"] = json!(reason);
    entry["closed_ms"] = json!(now_ms());
    persist(db, entry)
}

fn claim(tx: &Transaction<'_>, service: &Service, r: &Value) -> Result<ControlOutcome> {
    let hosts = installed(r);
    // Do not charge the manager while the project is draining a Run.
    // Finish publishes work_changed, which will wake the manager again.
    loop {
        let raw:Option<String>=tx.query_row(
            "SELECT a.body FROM staffing_decisions a JOIN project_instances i ON i.uid=a.uid
             WHERE a.state='pending' AND NOT EXISTS(SELECT 1 FROM work_runs w WHERE w.project=i.project AND w.ended_ms IS NULL)
             ORDER BY a.created_ms,a.rowid LIMIT 1",[],|r|r.get(0)).optional()?;
        let Some(raw) = raw else {
            return Ok(ControlOutcome::plain(Value::Null));
        };
        let mut entry: Value = decode(raw)?;
        let (p, b, d) = load(tx, &entry)?;
        let Some(mut d) = d else {
            // active() may have closed the request along with the mandate.
            tx.execute("UPDATE staffing_decisions SET state='manual',body=json_set(body,'$.state','manual','$.reason','delegation_not_active') WHERE uid=? AND need_id=? AND state='pending'",
                params![field(&entry,"instance")?,field(&entry,"need_id")?])?;
            continue;
        };
        let calls = d["calls_used"].as_i64().unwrap_or_default();
        if calls >= d["max_calls"].as_i64().unwrap_or_default() {
            manual(tx, &mut entry, "delegation_call_limit")?;
            continue;
        }
        let review = Review::load(tx, &p, field(&entry, "instance")?, service, &hosts)?;
        let context = match validate(&review, &b, &d, &entry) {
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(e) => {
                manual(tx, &mut entry, e.code())?;
                continue;
            }
            Ok(v) => v,
        };
        d["calls_used"] = json!(calls + 1);
        save(tx, &d)?;
        entry["state"] = json!("unknown");
        entry["charged_ms"] = json!(now_ms());
        entry["call_number"] = json!(calls + 1);
        entry["context"] = context.clone();
        persist(tx, &entry)?;
        return Ok(ControlOutcome::plain(json!({"context":context})));
    }
}

// Only select frozen IDs. Never execute an operation, model choice, path
// or other setting received from the model.
fn choose(
    review: &Review<'_>,
    b: &mut Board,
    d: &Value,
    entry: &Value,
    answer: &Value,
) -> Result<Value> {
    let context = validate(review, b, d, entry)?;
    if entry["context"] != context {
        return conflict("staffing_context_changed");
    }
    if answer.is_null() {
        return conflict("manager_output_unknown");
    }
    fields(answer, &["members"])?;
    let ids = rows(&answer["members"]);
    if ids.is_empty() || ids.len() != entry["count"].as_u64().unwrap_or(0) as usize {
        return invalid("manager_declined_or_wrong_count");
    }
    let mut add = vec![];
    let mut seen = BTreeSet::new();
    for id in ids {
        if !id.is_string()
            || !seen.insert(id.as_str().unwrap())
            || !rows(&context["candidates"]).iter().any(|p| p["id"] == *id)
        {
            return conflict("unapproved_member");
        }
        let seat = rows(&d["pool"])
            .iter()
            .find(|p| p["agent"] == *id)
            .ok_or_else(|| Error::Conflict("unapproved_member".into()))?;
        let runtime = &seat["runtime"];
        let mut item = json!({"agent":id,"harness":runtime["harness"]});
        if runtime["profile_id"].is_string() {
            item["profile_id"] = runtime["profile_id"].clone();
            item["revision"] = runtime["revision"].clone();
        } else {
            item["model"] = runtime["model"].clone();
            if let Some(level) = runtime.get("effort") {
                item["effort"] = level.clone();
            }
        }
        add.push(item);
    }
    let mut effect = review.team(b, &json!({"kind":"team","add":add}))?;
    for id in ids {
        let saved = rows(&d["pool"]).iter().find(|p| p["agent"] == *id).unwrap();
        if json!(b.seats.get(id.as_str().unwrap())) != saved["runtime"] {
            return conflict("runtime_binding_changed");
        }
    }
    effect["need"] = shortages::review(review.tx, b, review.uid, field(entry, "need_id")?)?;
    Ok(effect)
}

fn finish(tx: &Transaction<'_>, service: &Service, r: &Value) -> Result<ControlOutcome> {
    let ctx = &r["ticket"]["context"];
    let mut entry = read(tx, ctx)?;
    if !matches!(entry["state"].as_str(), Some("pending" | "unknown")) {
        return Ok(ControlOutcome::plain(public(entry)));
    }
    if entry["state"] != "unknown" || entry["context"] != *ctx {
        return conflict("invalid_staffing_ticket");
    }
    let (p, mut b, d) = load(tx, &entry)?;
    let Some(mut d) = d else {
        return Ok(ControlOutcome::plain(public(read(tx, ctx)?)));
    };
    let hosts = installed(r);
    let review = Review::load(tx, &p, field(&entry, "instance")?, service, &hosts)?;
    let before = b.resident_targets(&p);
    let outcome = match choose(&review, &mut b, &d, &entry, &r["answer"]) {
        Err(e @ Error::Storage(_)) => return Err(e),
        Err(e) => {
            manual(tx, &mut entry, e.code())?;
            ControlOutcome::plain(public(entry))
        }
        Ok(mut effect) => {
            shortages::settle(tx, &p.name, &mut b, &mut effect)?;
            b.version += 1;
            b.save(tx, &p.name)?;
            let added = rows(&effect["added"]);
            d["people_used"] =
                json!(d["people_used"].as_u64().unwrap_or_default() + added.len() as u64);
            d["added"].as_array_mut().unwrap().extend_from_slice(added);
            entry["state"] = json!("added");
            entry["added"] = effect["added"].clone();
            entry["closed_ms"] = json!(now_ms());
            entry["version"] = json!(b.version);
            persist(tx, &entry)?;
            log(
                tx,
                &p.name,
                field(&d, "agent")?,
                &format!("internal:staffing:{}", field(&entry, "need_id")?),
                &json!({"action":"staffing.delegated","delegation_id":d["delegation_id"],"epoch":d["epoch"]}),
                &json!({"added":added,"version":b.version,"need_id":entry["need_id"]}),
            )?;
            b.notify(&p, before, public(entry))
        }
    };
    if d["calls_used"] == d["max_calls"] || d["people_used"] == d["max_people"] {
        close(tx, &mut d, "exhausted")?;
    } else {
        save(tx, &d)?;
    }
    Ok(outcome)
}

pub(in crate::store::work::secretary) fn dispatch(
    tx: &Transaction<'_>,
    service: &Service,
    r: &Value,
) -> Result<ControlOutcome> {
    if r["action"] == "staffing_claim" {
        claim(tx, service, r)
    } else {
        finish(tx, service, r)
    }
}
