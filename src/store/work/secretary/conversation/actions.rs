//! Model-free business operations. Only this transaction constructs the
//! work request, pins origin and policy, and records the final scoped receipt.
use super::*;
use crate::store::action::{
    api::{Answer, Operation, CAPABILITY},
    Dispatch, MeetingWhen, Route, WriteLimits,
};
use crate::store::dispatch::Source;

pub(in crate::store::work) mod dispatch;
mod grants;
pub(super) mod review;
pub(super) mod roster;

fn validate_fields(req: &Value) -> Result<()> {
    models::check_fields(
        req,
        &[
            "action",
            "requires",
            "project",
            "expected_instance",
            "expected_policy_version",
            "request_id",
            "operation",
            "review_id",
            "operation_id",
            "revision",
            "approve",
        ],
    )?;
    if req["requires"] != CAPABILITY || !req["expected_policy_version"].is_u64() {
        return invalid("invalid_action_contract");
    }
    validate_request_id(field(req, "request_id")?)
}

// Authenticate again even on exact receipt replay. Project read access is
// required independently of both the device scope and the verb grant.
fn authorize(
    tx: &Connection,
    req: &Value,
    device: Option<&Device>,
    original: Option<&Value>,
) -> Result<(ProjectRecord, Operation)> {
    let project = field(req, "project")?;
    let instance = field(req, "expected_instance")?;
    if resolve(tx, project)? != instance || device.is_some_and(|d| d.instance != instance) {
        return conflict("secretary_project_changed");
    }
    let service = Service::load(tx)?;
    let op = Operation::decode(&req["operation"], instance)?;
    // A new operation (including the first submit of a preview) must use
    // today's policy version. Only a persisted request may replay its own
    // version or refresh the envelope against an uninterrupted grant.
    if let Some(input) = original {
        let valid = service.work_since(project, op.kind())..=service.version;
        if !input["expected_policy_version"]
            .as_i64()
            .is_some_and(|v| valid.contains(&v))
            || (req["expected_policy_version"] != input["expected_policy_version"]
                && req["expected_policy_version"] != service.version)
        {
            return conflict("secretary_policy_changed");
        }
    } else if req["expected_policy_version"] != service.version {
        return conflict("secretary_policy_changed");
    }
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if p.status != "active"
        || service.bindings["instances"][project] != instance
        || service
            .policy
            .roots
            .get(project)
            .is_none_or(|path| path != Path::new(&p.location))
    {
        return deny();
    }
    if op.kind() != "query" {
        if !service.policy.allow.contains(op.kind()) {
            return invalid("secretary_action_not_granted");
        }
        if let Some(d) = device {
            d.require(op.kind())?;
            if op.requires_confirmation() && req["action"] == "work.submit" {
                d.require("confirm")?;
            }
            if let Operation::Create(create) = &op {
                // A paired creation grant never delegates the local user's
                // authority to bypass an appointed dispatcher.
                if create.route == Route::Leader {
                    return deny();
                }
                if create.meeting_when != MeetingWhen::None || create.reserve_decision {
                    d.require("meeting_decide")?;
                }
            }
        }
    }
    Ok((p, op))
}

fn constraints(
    tx: &Connection,
    req: &Value,
    op: &Operation,
    p: &ProjectRecord,
    b: &Board,
    device: Option<&Device>,
) -> Result<Value> {
    let project = field(req, "project")?;
    let uid = field(req, "expected_instance")?;
    let execution = admission::project_execution(tx, project, b)?;
    let mut data = json!({"dispatch_protocol":2,"project":project,"policy_version":req["expected_policy_version"],
        "execution_authorized":execution});
    if matches!(op, Operation::Answer(_) | Operation::Rework { .. })
        && (b.dispatch.paused() || device.is_some() && !execution)
        || matches!(op, Operation::Automatic { on: true, .. }) && device.is_some() && !execution
    {
        return conflict("project_execution_authorization_required");
    }
    match op {
        Operation::Create(create) => {
            // A proposal can show a missing recipient. It cannot appoint
            // one or preauthorize a future, as yet unknown Leader.
            if b.leader.is_some() || req["action"] != "work.preview" {
                dispatch::bind(tx, &mut data, p, b, uid, device)?;
            }
            dispatch::ready(tx, uid, device, b, &create.after)?;
            let inbound = b
                .dispatch
                .allowed
                .clone()
                .unwrap_or_else(|| vec![".".to_owned()]);
            create.effective_scope(WriteLimits {
                inbound: &inbound,
                current: &inbound,
                parent: None,
                plan: None,
            })?;
            let bound = execution_scope::Bound::load(create, &inbound, p, b)?;
            data["execution_blocker"] = json!(if b.leader.is_none() {
                Some("leader_not_appointed")
            } else {
                bound.initial_blocker()
            });
            let office = director::appointment(tx)?;
            if create.route == Route::Appointed
                && director::authority::permits_dispatch(&office["policy"], project, uid, now_ms())
            {
                data["manager"] = office["agent"].clone();
                data["manager_epoch"] = office["epoch"].clone();
                let manager = field(&office, "agent")?;
                data["manager_identity"] = json!(address::person(tx, manager)?.address.identity);
                data["manager_version"] = req["expected_policy_version"].clone();
                data["manager_configured"] = json!(Service::load(tx)?.policy.manager.is_some());
            } else {
                data["manager"] = Value::Null;
            }
            if let Some(reference) = &create.assignee_ref {
                data["resolved_assignee"] = roster::resolve(tx, p, b, req, device, reference)?;
            }
            data["create"] = json!(create);
            data["create"]["project_ref"] = json!(uid);
            data["inbound"] = json!(inbound);
        }
        Operation::Answer(Answer::Question {
            question_id,
            revision,
            ..
        }) => {
            let q = Store::query_question(tx, project, question_id)?
                .ok_or_else(|| Error::Request("invalid_question".into()))?;
            if q.status != "pending"
                || q.kind == "alert"
                || q.submission_id.and_then(|i| u64::try_from(i).ok()) != Some(*revision)
            {
                return conflict("stale_question");
            }
        }
        Operation::Answer(Answer::Order {
            order_id,
            order_version,
            ..
        })
        | Operation::Move {
            order_id,
            order_version,
            ..
        } => {
            let o = &b.orders[b.index(order_id)?];
            if *order_version != o.version {
                return conflict("stale_work_order");
            }
            if let Operation::Move {
                board_version,
                position,
                ..
            } = op
            {
                if *board_version != b.version {
                    return conflict("stale_work_version");
                }
                if *position == 0 || *position > b.orders.len() as u64 {
                    return invalid("invalid_position");
                }
            } else if o.state != "WAITING"
                || !o.meeting_waits.is_empty()
                || o.meeting_review.is_some()
            {
                return conflict("not_waiting_for_answer");
            }
        }
        Operation::Rework {
            order_id,
            submission_version,
            ..
        } => {
            let o = &b.orders[b.index(order_id)?];
            if o.parent.is_some()
                || o.state != "SUBMITTED"
                || o.report_version != Some(*submission_version)
            {
                return conflict("stale_work_order");
            }
        }
        Operation::Automatic {
            expected_version, ..
        } if *expected_version != b.version => {
            return conflict("stale_work_version");
        }
        _ => {}
    }
    Ok(data)
}

pub(super) fn progress(b: &Board, req: &Value) -> Value {
    // Do not reuse the administrator's full board or expose raw documents,
    // private meeting/issue data, local paths or runtime configuration.
    let orders=b.orders.iter().enumerate().map(|(n,o)|json!({"order_id":o.id,"order_version":o.version,
        "position":n+1,"state":o.state,"root":o.parent.is_none(),"submission_version":o.report_version})).collect::<Vec<_>>();
    json!({"project":req["project"],"instance":req["expected_instance"],"status":"done",
        "request_id":req["request_id"],"board_version":b.version,"automatic":b.automatic,
        "paused":b.dispatch.paused(),"orders":orders})
}

pub(super) fn request(
    tx: &Transaction<'_>,
    mut req: Value,
    device: Option<&Device>,
) -> Result<ControlOutcome> {
    validate_fields(&req)?;
    let preview = req["action"] == "work.preview";
    let key = request_key(device, field(&req, "request_id")?);
    let previous = lookup(tx, &key)?;
    let (p, op) = authorize(tx, &req, device, previous.as_ref().map(|(input, _)| input))?;
    let origin = device.map_or("local-admin", |d| d.id.as_str());
    if device.is_some() {
        req["_device"] = json!(origin);
    }
    if let Some((mut input, body)) = previous {
        if body["dispatch_protocol"] != 2 || body["device"] != origin {
            return conflict("request_id_conflict");
        }
        input["expected_policy_version"] = req["expected_policy_version"].clone();
        if req["revision"] == 2 || preview && body["receipt"]["status"] == "needs_review" {
            return dispatch::decide(tx, &input, &body, &req, device);
        }
        if preview {
            return conflict("request_id_conflict");
        }
        check_request_match(&input, &req)?;
        return Ok(ControlOutcome::plain(body["receipt"].clone()));
    }
    let b = Board::load(tx, &p)?;
    let expected = constraints(tx, &req, &op, &p, &b, device)?;
    let binding = json!([
        origin,
        device.map(|d| &d.permissions),
        device.map(|d| d.expires),
        req["expected_instance"],
        req["request_id"],
        req["operation"],
        b.version,
        expected
    ]);
    let mut ticket = review::check(tx, &req, &binding, device, op.requires_confirmation())?;
    if preview {
        let mut card = req["operation"].clone();
        card["action"] = json!(op.kind());
        if let Some(name) = expected["resolved_assignee"]["name"].as_str() {
            card["assignee_name"] = json!(name);
        }
        card["automatic"] = json!(b.automatic);
        card["may_start"] = json!(
            expected["execution_authorized"] == true
                && expected["manager"].is_null()
                && expected["execution_blocker"].is_null()
                && matches!(&op,Operation::Create(c) if c.dispatch==Dispatch::Execute && c.after.is_empty())
        );
        if expected["execution_blocker"].is_string() {
            card["blocked"] = expected["execution_blocker"].clone();
        }
        ticket["project"] = json!(p.name);
        ticket["instance"] = req["expected_instance"].clone();
        ticket["policy_version"] = req["expected_policy_version"].clone();
        ticket["request_id"] = req["request_id"].clone();
        ticket["status"] = json!("review");
        ticket["board_version"] = json!(b.version);
        ticket["requires_confirm"] = json!(op.requires_confirmation());
        ticket["card"] = card;
        return Ok(ControlOutcome::plain(ticket));
    }
    if matches!(op, Operation::Query {}) {
        let mut response = progress(&b, &req);
        if device.is_none_or(|d| d.permissions.contains("create"))
            && Service::load(tx)?.policy.allow.contains("create")
        {
            response["candidates"] = json!(roster::visible(tx, &p, &b, &req, device, true)?
                .into_iter()
                .filter(|row| row["assignee_ref"].is_string())
                .collect::<Vec<_>>());
        }
        return Ok(ControlOutcome::plain(response));
    }
    let operation = field(&ticket, "operation_id")?;
    let uid = field(&req, "expected_instance")?;
    let original = req.to_string();
    let source = Source {
        issuer: "0",
        device: origin,
        request: field(&req, "request_id")?,
        audience: uid,
        session: uid,
        original: &original,
    }
    .record(tx)?;
    let mut body = json!({"dispatch_protocol":2,"source_id":source,"issuer":"0","device":origin,
        "request_id":req["request_id"],"session":uid,"audience":uid,"instance":uid,"project":p.name,
        "operation_id":operation,"status":"work_receipt"});
    tx.execute(
        "INSERT INTO secretary_requests(op,request_id,input,body,created_ms) VALUES(?,?,?,?,?)",
        params![operation, key, original, body.to_string(), now_ms()],
    )?;
    if tx.execute(
        "UPDATE dispatch_sources SET sealed=1 WHERE id=? AND sealed=0",
        [&source],
    )? != 1
    {
        return conflict("dispatch_source_changed");
    }
    let (kind, item) = match &op {
        Operation::Create(c) => ("root", c.item),
        _ => (op.kind(), 1),
    };
    tx.execute(
        "INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,api_ref)
        VALUES(?,2,?,?,?4,?4)",
        params![source, kind, item, operation],
    )?;
    let mut out = if req["approve"] == false {
        ControlOutcome::plain(json!({"status":"declined"}))
    } else if let Operation::Create(c) = &op {
        if tx.execute(
            "INSERT INTO dispatch_items(uid,source,slot,evidence,constraints_json)
           SELECT ?1,m.source_id,m.item-1,m.operation_id,?2 FROM dispatch_call_items m
           JOIN secretary_requests a ON m.api_ref=a.op
           JOIN dispatch_sources s ON s.id=m.source_id AND s.sealed=1 AND s.original=a.input
           WHERE m.operation_id=?3 AND m.op_kind='root' AND m.source_id=?4 AND s.audience=?1",
            params![uid, expected.to_string(), operation, source],
        )? != 1
        {
            return conflict("unbound_dispatch_item");
        }
        if !c.after.is_empty() {
            effective_waits::check_dispatch(tx, operation)?;
        }
        dispatch::start(tx, &source, operation, &expected, c, &b, device)?
    } else if device.is_some() && matches!(op, Operation::Automatic { on: true, .. }) {
        // Already running under independent authority. A device confirmation
        // must never clear a pause or release queued roots as the administrator.
        ControlOutcome::plain(json!({"version":b.version,"automatic":true}))
    } else {
        execute(tx, &p, &b, uid, &op, operation)?
    };
    let result = &mut out.value;
    if !result["status"].is_string() {
        result["status"] = json!("done");
    }
    if result["goal"].is_string() {
        result["order_id"] = result["goal"].clone();
    }
    result["operation_id"] = json!(operation);
    result["request_id"] = req["request_id"].clone();
    result["revision"] = ticket["revision"].clone();
    result["project"] = json!(p.name);
    result["instance"] = json!(uid);
    result["kind"] = json!(op.kind());
    if req.get("approve").is_some() {
        result["approved"] = req["approve"].clone();
    }
    if let Some(id) = req.get("review_id") {
        result["review_id"] = id.clone();
    }
    body["receipt"] = result.clone();
    tx.execute(
        "UPDATE secretary_requests SET body=? WHERE op=?",
        params![body.to_string(), operation],
    )?;
    if matches!(op, Operation::Automatic { on: true, .. })
        && device.is_none()
        && req["approve"] == true
    {
        dispatch::advance(tx, &mut out)?;
    }
    Ok(out)
}

fn execute(
    tx: &Transaction<'_>,
    p: &ProjectRecord,
    b: &Board,
    uid: &str,
    op: &Operation,
    operation: &str,
) -> Result<ControlOutcome> {
    let mut step = match op {
        Operation::Answer(Answer::Question {
            question_id,
            revision,
            note,
        }) => {
            return questions::respond(
                tx,
                p,
                &json!({"action":"question.respond","project":p.name,
                "expected_instance":uid,"question_id":question_id,"revision":revision,"text":note,"choices":[]}),
            );
        }
        Operation::Answer(Answer::Order { order_id, note, .. })
        | Operation::Rework { order_id, note, .. } => json!({"id":order_id,"note":note}),
        Operation::Move {
            order_id, position, ..
        } => json!({"id":order_id,"position":position}),
        Operation::Automatic { on, .. } => json!({"on":on}),
        _ => return invalid("invalid_work_operation"),
    };
    step["action"] = json!(op.kind());
    step["version"] = json!(b.version);
    step["request_id"] = json!(format!("dispatch-{operation}"));
    step["expected_instance"] = json!(uid);
    Store::work_tx(tx, &p.name, "0", &step, None)
}
