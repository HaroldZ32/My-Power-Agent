//! Cross-project waits live alongside local dependencies. The issue and all
//! affected orders are updated by the same mailbox writer transaction.
use super::*;
use knowledge::uid;

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS project_issues(
        id TEXT PRIMARY KEY, caller TEXT NOT NULL, provider TEXT NOT NULL, body TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS issues_out ON project_issues(caller);
        CREATE INDEX IF NOT EXISTS issues_in ON project_issues(provider);
        CREATE TABLE IF NOT EXISTS issue_events(
          seq INTEGER PRIMARY KEY, issue TEXT NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL, body TEXT NOT NULL, at_ms INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS issue_audit ON issue_events(issue,seq);")
}

pub(super) fn load(db: &Connection, id: &str, scope: &str) -> Result<Value> {
    db.query_row(
        "SELECT body FROM project_issues WHERE id=?1 AND ?2 IN(caller,provider)",
        params![id, scope],
        |row| stored_json(row.get(0)?),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound("unknown_issue".into()))
}
fn save(db: &Connection, v: &mut Value, actor: &str, op: &str) -> Result<()> {
    v["serial"] = json!(v["serial"].as_i64().unwrap_or(0) + 1);
    let id = field(v, "id")?;
    db.execute("INSERT INTO project_issues VALUES(?,?,?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
        params![id,field(v,"from")?,field(v,"to")?,v.to_string()])?;
    db.execute(
        "INSERT INTO issue_events(issue,actor,action,body,at_ms) VALUES(?,?,?,?,?)",
        params![id, actor, op, v.to_string(), now_ms()],
    )?;
    Ok(())
}
fn open(v: &Value) -> bool {
    !matches!(
        v["state"].as_str(),
        Some("RESOLVED" | "RISK_ACCEPTED" | "CANCELLED")
    )
}
fn authorized(db: &Connection, v: &Value) -> Result<Value> {
    let link = relation::live(db, field(v, "relation")?, field(v, "from")?)?;
    if link["to"] != v["to"] || !relation::enabled(&link, "report") {
        return conflict("relation_not_authorized");
    }
    Ok(link)
}
pub(super) fn project_view(db: &Connection, scope: &str, mut v: Value) -> Result<Value> {
    let caller = v["from"] == scope;
    let live = authorized(db, &v);
    if live.is_err() || caller && !relation::enabled(&live?, "receipt") {
        return Ok(
            json!({"id":v["id"],"serial":v["serial"],"round":v["round"],"state":"MANUAL","next":"0","relation":v["relation"]}),
        );
    }
    if v["reference"].is_object() {
        let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM project_knowledge WHERE uid=? AND id=? AND revision=? AND state='ACTIVE')",
            params![v["to"].as_str(),v["reference"]["id"].as_str(),v["reference"]["revision"].as_i64()],|row|row.get(0))?;
        v["reference_stale"] = json!(!valid);
    }
    let mut next = match v["state"].as_str() {
        Some("REPORTED" | "REOPENED" | "DISPUTED" | "CANCELLED") => "0",
        Some("FIXING" | "INVESTIGATING") => "provider",
        Some("VERIFYING" | "AWAITING_VERSION") => "caller",
        _ => "closed",
    };
    if matches!(next, "provider" | "caller") {
        let key = if next == "provider" {
            "repair"
        } else {
            "verification"
        };
        let available:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM work_boards b JOIN projects p ON b.project=p.name
            WHERE p.name=?1 AND p.status='active' AND json_extract(b.body,'$.leader') IS NOT NULL
            AND (?2 IS NULL OR EXISTS(SELECT 1 FROM json_each(b.body,'$.orders') o
                WHERE json_extract(o.value,'$.id')=?2 AND json_extract(o.value,'$.state')!='CANCELLED')))",
            params![v[next].as_str(),v[key].as_str()],|row|row.get(0))?;
        if !available || v["reference_stale"] == true {
            next = "0";
        }
    }
    v["next"] = json!(next);
    if caller {
        v.as_object_mut().unwrap().remove("repair");
        v.as_object_mut().unwrap().remove("implementers");
    } else {
        v.as_object_mut().unwrap().remove("blocked");
        v.as_object_mut().unwrap().remove("verification");
    }
    Ok(v)
}
/// Rebuild the release details for the current claim. The board stores only
/// the issue pointer, so expiry or revocation prevents future reuse.
pub(super) fn verification(db: &Connection, project: &str, o: &Order) -> Result<Option<Value>> {
    let Some(reference) = &o.verifying else {
        return Ok(None);
    };
    let scope = uid(db, project)?;
    let v = load(db, field(reference, "issue")?, &scope)?;
    match check_verification(db, &scope, o, &v) {
        Ok(()) => Ok(Some(json!({
            "issue":v["id"],"round":v["round"],"release":v["release"],"environment":v["environment"],"reproduce":v["reproduce"]
        }))),
        Err(e @ Error::Storage(_)) => Err(e),
        _ => Ok(None),
    }
}

fn check_verification(db: &Connection, scope: &str, o: &Order, v: &Value) -> Result<()> {
    let link = authorized(db, v)?;
    if link["from"] != scope
        || !relation::enabled(&link, "receipt")
        || v["state"] != "VERIFYING"
        || v["verification"] != o.id
        || implementer(v, &o.owner)
        || o.verifying
            .as_ref()
            .is_none_or(|r| r["issue"] != v["id"] || r["round"] != v["round"])
    {
        return conflict("independent_review_required");
    }
    delivery::handoff::check(db, v)
}

fn implementer(v: &Value, actor: &str) -> bool {
    v["implementers"]
        .as_array()
        .is_none_or(|a| a.iter().any(|id| id == actor))
}

/// Reject an observation of the wrong package before accepting the test
/// order. It must remain available for rework on the installed version.
pub(super) fn review(db: &Connection, p: &ProjectRecord, o: &Order, actor: &str) -> Result<()> {
    let Some(reference) = &o.verifying else {
        return Ok(());
    };
    let here = uid(db, &p.name)?;
    let v = load(db, field(reference, "issue")?, &here)?;
    review_result(db, p, &here, o, actor, &v)
}

fn review_result(
    db: &Connection,
    p: &ProjectRecord,
    here: &str,
    o: &Order,
    actor: &str,
    v: &Value,
) -> Result<()> {
    if o.state != "ACCEPTED" || o.owner == actor || implementer(v, actor) {
        return conflict("independent_review_required");
    }
    check_verification(db, here, o, v)?;
    if p.snapshot_id.is_some() {
        composition::member(db, here, o)?;
    }
    let result = db
        .query_row(
            "SELECT result FROM work_runs WHERE id=? AND project=? AND order_id=?
           AND owner=? AND ended_ms IS NOT NULL AND result IS NOT NULL",
            params![o.delivery_run, p.name, o.id, o.owner],
            |r| stored_json(r.get(0)?),
        )
        .optional()?
        .unwrap_or_default();
    let observed = &o.observed;
    if result["action"] != "submit"
        || result["evidence"].as_str() != o.result.as_deref()
        || !observed["passed"].is_boolean()
        || ["version", "digest", "passed"]
            .iter()
            .any(|k| result["observed"][*k] != observed[*k])
        || observed["version"] != v["release"]["version"]
        || observed["digest"] != v["release"]["digest"]
    {
        return conflict("verification_mismatch");
    }
    Ok(())
}

pub(super) fn list(db: &Connection, scope: &str) -> Result<Vec<Value>> {
    let mut st = db.prepare(
        "SELECT body FROM project_issues WHERE ?1 IN(caller,provider) ORDER BY rowid DESC",
    )?;
    let rows = st.query_map([scope], |row| stored_json(row.get(0)?))?;
    rows.map(|row| project_view(db, scope, row?)).collect()
}

// IDs are generated by the daemon. Include local parent -> child and sibling
// dependencies even while goals sleep. Every new wait is checked before commit.
pub(super) fn cyclic(db: &Connection, p: &ProjectRecord, b: &Board) -> Result<bool> {
    if effective_waits::enabled() {
        return effective_waits::board_cycle(db, &p.name, b);
    }
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut waits = BTreeMap::new();
    let mut st = db.prepare("SELECT body FROM project_issues")?;
    for row in st.query_map([], |r| stored_json(r.get(0)?))? {
        let v = row?;
        if !open(&v) {
            continue;
        }
        if let Some(goal) = v["verification"].as_str().or(v["repair"].as_str()) {
            waits.insert(field(&v, "id")?.to_owned(), goal.to_owned());
        }
    }
    if waits.is_empty() {
        return Ok(false);
    }
    let mut add = |board: &Board| {
        for o in &board.orders {
            if matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED") {
                continue;
            }
            if let Some(parent) = &o.parent {
                graph.entry(parent.clone()).or_default().push(o.id.clone());
            }
            let edges = graph.entry(o.id.clone()).or_default();
            edges.extend(o.depends_on.iter().cloned());
            edges.extend(o.issues.iter().filter_map(|id| waits.get(id).cloned()));
        }
    };
    add(b);
    let mut st = db.prepare("SELECT body FROM work_boards WHERE project<>?")?;
    for row in st.query_map([&p.name], |r| r.get::<_, String>(0))? {
        add(&decode(row?)?);
    }
    let mut incoming = BTreeMap::<String, usize>::new();
    for (node, edges) in &graph {
        incoming.entry(node.clone()).or_default();
        for target in edges {
            *incoming.entry(target.clone()).or_default() += 1;
        }
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(k, _)| k.clone())
        .collect();
    while let Some(id) = ready.pop() {
        incoming.remove(&id);
        for target in graph.get(&id).into_iter().flatten() {
            let count = incoming.get_mut(target).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.push(target.clone());
            }
        }
    }
    Ok(!incoming.is_empty())
}

fn unlock(b: &mut Board, id: &str) {
    for o in &mut b.orders {
        if o.issues.remove(id) {
            o.version += 1;
            if o.issues.is_empty() && o.issue_wait {
                if o.state == "WAITING" {
                    o.state = "READY".into();
                }
                o.issue_wait = false;
            }
        }
    }
}
fn report(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    r: &Value,
    parent: Option<&str>,
) -> Result<Value> {
    let here = uid(db, &p.name)?;
    let link = relation::live(db, field(r, "relation")?, &here)?;
    if link["from"] != here || !relation::enabled(&link, "report") {
        return invalid("outside_relation");
    }
    let id = format!("I-{}", mint_random_hex(12)?);
    let mut v = json!({"id":id,"relation":link["id"],"from":here,"to":link["to"],"caller":p.name,"provider":link["provider"],
        "module":link["module"],"contract":link["applies_to"],"state":"REPORTED","round":1,"category":field(r,"category")?,
        "reproduce":field(r,"reproduce")?,"expected":field(r,"expected")?,"actual":field(r,"actual")?,"impact":field(r,"impact")?});
    if let Some(reference) = r.get("reference") {
        let projection = relation::read(
            db,
            &here,
            &json!({"relation":link["id"],"id":field(reference,"id")?,"revision":integer(reference.get("revision"),1,i64::MAX,"invalid_revision")?}),
        )?;
        if projection["items"][0]["entry"]["kind"] != "contract" {
            return conflict("missing_contract");
        }
        v["reference"] = json!({"id":reference["id"],"revision":reference["revision"]});
    }
    let mut blocked = BTreeSet::new();
    if let Some(orders) = r.get("blocked") {
        for item in orders
            .as_array()
            .ok_or_else(|| Error::Request("invalid_orders".into()))?
        {
            let key = name(Some(item), "invalid_order")?;
            let i = b.index(key)?;
            let o = &mut b.orders[i];
            if o.parent.is_none()
                || parent.is_some() && o.parent.as_deref() != parent
                || matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED" | "SUBMITTED")
                || !blocked.insert(key)
            {
                return invalid("invalid_issue_order");
            }
            o.issues.insert(id.clone());
            if o.state == "WAITING" && r["consume_wait"] == key {
                o.issue_wait = true;
            }
            o.version += 1;
        }
    }
    v["blocked"] = json!(blocked);
    if !blocked.is_empty() {
        composition::invalidate(db, p, b)?;
    }
    save(db, &mut v, actor, "report")?;
    Ok(v)
}

fn active_goal(b: &Board, id: &str, parent: Option<&str>) -> Result<()> {
    let o = &b.orders[b.index(id)?];
    if o.parent.is_some()
        || parent.is_some_and(|p| p != id)
        || !matches!(o.state.as_str(), "READY" | "WAITING" | "RUNNING")
    {
        return conflict("inactive_parent");
    }
    Ok(())
}

pub(super) fn edit(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    r: &Value,
    parent: Option<&str>,
) -> Result<Value> {
    let op = field(r, "action")?;
    if op == "issue.report" {
        return report(db, p, b, actor, r, parent);
    }
    let here = uid(db, &p.name)?;
    let id = field(r, "id")?;
    let mut v = load(db, id, &here)?;
    let caller = v["from"] == here;
    let state = field(&v, "state")?.to_owned();
    if v["round"] != r["round"] || v["serial"] != r["serial"] {
        return conflict("stale_issue");
    }
    if actor == "0"
        && caller
        && matches!(op, "issue.risk" | "issue.cancel")
        && (open(&v) || state == "CANCELLED")
    {
        v["reason"] = json!(field(r, "note")?);
        v["state"] = if op == "issue.risk" {
            unlock(b, id);
            json!("RISK_ACCEPTED")
        } else {
            json!("CANCELLED")
        };
        save(db, &mut v, actor, op)?;
        return Ok(v);
    }
    let link = authorized(db, &v)?;
    if !open(&v) || !relation::enabled(&link, "receipt") {
        return conflict("issue_not_actionable");
    }
    let before = v.clone();
    let board_before = b.clone();
    match op {
        "issue.triage" if !caller && state == "REPORTED" => {
            v["state"] = json!("INVESTIGATING");
            v["assessment"] = json!(field(r, "note")?);
        }
        "issue.authorize" | "issue.bind"
            if !caller
                && matches!(
                    state.as_str(),
                    "REPORTED" | "REOPENED" | "INVESTIGATING" | "DISPUTED"
                ) =>
        {
            if state == "DISPUTED" {
                if actor != "0" {
                    return invalid("requires_user");
                }
                v["round"] = json!(v["round"].as_i64().unwrap() + 1);
                for key in ["verification", "release", "environment", "implementers"] {
                    v.as_object_mut().unwrap().remove(key);
                }
            }
            let goal = if op == "issue.authorize" {
                if actor != "0" && !actor.starts_with("manager:") {
                    return invalid("requires_user");
                }
                let mut task = json!({"scope":v["module"],"outcome":format!("Investigate {}: {}",id,field(&v,"actual")?),"acceptance":v["expected"]});
                if r.get("additional_acceptance").is_some() {
                    if actor != "0" {
                        return invalid("requires_user");
                    }
                    // Provider-only instructions belong to the reviewed order.
                    // Do not change the issue shared with the caller.
                    let original = field(&v, "expected")?;
                    let extra = field(r, "additional_acceptance")?;
                    task["acceptance"] = json!(format!("{original}\n{extra}"));
                }
                if actor == "0" && p.snapshot_id.is_some() && r.get("write_paths").is_some() {
                    task["write_paths"] = r["write_paths"].clone();
                }
                b.create(actor, &task)?
            } else {
                let goal = field(r, "goal")?;
                active_goal(b, goal, parent)?;
                if parent.is_none() {
                    b.wake_parent(goal);
                }
                goal.to_owned()
            };
            v["repair"] = json!(goal);
            v["state"] = json!("FIXING");
        }
        "issue.deliver" if !caller && state == "FIXING" => {
            let root = field(&v, "repair")?;
            let repair = &b.orders[b.index(root)?];
            if repair.state != "ACCEPTED" {
                return conflict("repair_not_accepted");
            }
            let mut actors = BTreeSet::from([repair.owner.clone()]);
            if let Some(submitter) = db
                .query_row(
                    "SELECT owner FROM work_runs WHERE id=?",
                    [repair.delivery_run.as_deref()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            {
                actors.insert(submitter);
            }
            for o in &b.orders {
                if o.parent.as_deref() == Some(root) && o.state == "ACCEPTED" {
                    actors.insert(o.owner.clone());
                }
            }
            if r.get("receipt").is_some() {
                return invalid("use_delivery_id");
            }
            if r.get("delivery_id").is_some() {
                if p.snapshot_id.is_none() || repair.commit.is_some() {
                    return conflict("wrong_repair_version");
                }
                v["release"] = delivery::handoff::bind(db, &v, repair, r, &mut actors)?;
            } else {
                v["release"] = json!({"version":field(r,"release")?,"digest":field(r,"digest")?,"tests":field(r,"tests")?,"commit":repair.commit});
                if p.snapshot_id.is_some() && repair.commit.is_none() {
                    let receipt = promotion::approved(db, &here, r)?;
                    if receipt["order_id"] != repair.id
                        || receipt["delivery_run"] != json!(repair.delivery_run)
                        || receipt["root"] != r["digest"]
                    {
                        return conflict("wrong_repair_version");
                    }
                    v["release"]["snapshot_id"] = receipt["snapshot_id"].clone();
                    v["release"]["revision"] = r["revision"].clone();
                }
            }
            v["implementers"] = json!(actors);
            v["state"] = json!("AWAITING_VERSION");
            let other = Store::query_project(db, field(&v, "caller")?)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let mut calling = Board::load(db, &other)?;
            let parents: BTreeSet<_> = calling
                .orders
                .iter()
                .filter(|o| o.issues.contains(id))
                .filter_map(|o| o.parent.clone())
                .collect();
            for goal in parents {
                calling.wake_parent(&goal);
            }
            calling.version += 1;
            calling.save(db, &other.name)?;
        }
        "issue.verify" if caller && state == "AWAITING_VERSION" => {
            delivery::handoff::check(db, &v)?;
            if r["release"] != v["release"]["version"] || r["digest"] != v["release"]["digest"] {
                return conflict("wrong_release");
            }
            let i = b.index(field(r, "order")?)?;
            let o = &b.orders[i];
            if o.parent.is_none()
                || parent.is_some() && o.parent.as_deref() != parent
                || o.state != "READY"
                || o.verifying.is_some()
                || o.snapshot_id.is_some()
                || o.snapshot_base.is_some()
                || o.resolution.is_some()
                || o.integration_check.is_some()
                || o.delivery_run.is_some()
                || implementer(&v, &o.owner)
                || !b.blockers(o, p).is_empty()
                || !o.depends_on.is_empty()
            {
                return conflict("independent_test_required");
            }
            v["verification"] = json!(o.id);
            v["environment"] = json!(field(r, "environment")?);
            b.orders[i].verifying = Some(json!({"issue":id,"round":v["round"]}));
            v["state"] = json!("VERIFYING");
        }
        "issue.resolve" | "issue.reopen" if caller && state == "VERIFYING" => {
            let o = &b.orders[b.index(field(&v, "verification")?)?];
            if parent.is_some() && o.parent.as_deref() != parent {
                return conflict("independent_review_required");
            }
            review_result(db, p, &here, o, actor, &v)?;
            if o.observed["passed"] != (op == "issue.resolve") {
                return conflict("verification_mismatch");
            }
            v["evidence"] = json!(field(r, "note")?);
            if op == "issue.resolve" {
                v["state"] = json!("RESOLVED");
                unlock(b, id);
            } else {
                v["round"] = json!(v["round"].as_i64().unwrap() + 1);
                v["state"] = json!("REOPENED");
                for key in [
                    "repair",
                    "verification",
                    "release",
                    "environment",
                    "implementers",
                ] {
                    v.as_object_mut().unwrap().remove(key);
                }
            }
        }
        "issue.dispute" => {
            v["reason"] = json!(field(r, "note")?);
            v["state"] = json!("DISPUTED");
        }
        _ => return invalid("invalid_issue_transition"),
    }
    let check = matches!(op, "issue.bind" | "issue.verify" | "issue.authorize");
    if check {
        db.execute(
            "UPDATE project_issues SET body=? WHERE id=?",
            params![v.to_string(), id],
        )?;
    }
    let rejected = check
        && if effective_waits::enabled() {
            // The issue row above is already staged. Its target is a new
            // wait even when the order holding the original lock is unchanged.
            effective_waits::issue_cycle(db, &here, b, &v)?
        } else {
            cyclic(db, p, b)?
        };
    if rejected {
        *b = board_before;
        v = before;
        v["state"] = json!("DISPUTED");
        v["reason"] = json!("circular_wait");
        save(db, &mut v, actor, "cycle_rejected")?;
    } else {
        save(db, &mut v, actor, op)?;
    }
    project_view(db, &here, v)
}

pub(super) fn history(db: &Connection, scope: &str, r: &Value) -> Result<Value> {
    let id = field(r, "id")?;
    load(db, id, scope)?;
    let mut st=db.prepare("SELECT seq,action,body,at_ms FROM issue_events WHERE issue=? AND seq>? ORDER BY seq LIMIT 32")?;
    let rows = st.query_map(params![id, r["after"].as_i64().unwrap_or(0)], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            stored_json(row.get(2)?)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    let mut events = vec![];
    for row in rows {
        let (seq, action, value, at) = row?;
        let view = project_view(db, scope, value)?;
        if view["state"] == "MANUAL" {
            return conflict("relation_not_authorized");
        }
        events.push(json!({"seq":seq,"action":action,"issue":view,"at_ms":at}));
    }
    Ok(json!({"events":events}))
}

pub(super) fn delegate(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    r: &Value,
    policy: &Value,
) -> Result<Value> {
    let v = load(db, field(r, "id")?, &uid(db, &p.name)?)?;
    if project_view(db, field(&v, "to")?, v.clone())?["reference_stale"] == true {
        return conflict("contract_needs_review");
    }
    let caller = Store::query_project(db, field(&v, "caller")?)?
        .ok_or_else(|| Error::Conflict("outside_delegation".into()))?;
    if caller.status != "active" {
        return conflict("outside_delegation");
    }
    if !director::authority::permits_issue(policy, &v, &p.name, now_ms()) {
        return conflict("outside_delegation");
    }
    let mut result = edit(db, p, b, &format!("manager:{actor}"), r, None)?;
    result["delegated_by"] = json!("0");
    Ok(result)
}
