//! The model may read only the selected project metadata and prepare
//! a reviewable operation. It never sees an authorization or review token.
use super::*;
use crate::store::action::api::{Operation, CAPABILITY as WORK};

pub(super) fn call(
    tx: &Transaction<'_>,
    req: &Value,
    device: Option<&Device>,
    grant: &Grant,
    body: &mut Value,
) -> Result<Value> {
    let read = matches!(
        body["receipt"]["share"].as_str(),
        Some("project" | "history")
    );
    let allowed = if read { grant.allowed.as_slice() } else { &[] };
    match field(req, "action")? {
        "assist.check" => {
            Ok(json!({"ok":true,"lookup":read,"propose":!allowed.is_empty(),"allowed":allowed}))
        }
        "assist.lookup" if read => {
            let args = &req["args"];
            models::check_fields(args, &["view"])?;
            let b = Board::load(tx, &grant.project)?;
            match field(args, "view")? {
                "progress" => {
                    let page = actions::progress(&b, req);
                    Ok(json!({"view":"progress","board_version":b.version,
                        "automatic":b.automatic,"paused":b.dispatch.paused(),"orders":page["orders"]}))
                }
                "roster" => Ok(json!({"view":"roster","board_version":b.version,
                    "members":roster(tx,grant,&b)?})),
                _ => deny(),
            }
        }
        "assist.propose" if !allowed.is_empty() => {
            // A rejected reference must not become an existence oracle.
            match propose(tx, req, device, grant, body) {
                Err(e @ Error::Storage(_)) => Err(e),
                Err(_) => deny(),
                Ok(value) => Ok(value),
            }
        }
        _ => deny(),
    }
}

fn roster(db: &Connection, grant: &Grant, board: &Board) -> Result<Vec<Value>> {
    let mut members = Vec::new();
    for id in board.seats.keys() {
        let person = address::person(db, id)?;
        let leader = board.leader(id);
        let name = person
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(96)
            .collect::<String>();
        let mut member = json!({"name":name,"role":if leader {"leader"} else {"member"}});
        if !leader && grant.allowed.contains(&"create") {
            if let Some(term) = board.appointments.get(id) {
                member["assignee_ref"] = json!(sha256_hex(
                    &json!([grant.binding, id, person.address.identity, term]).to_string()
                ));
            }
        }
        members.push(member);
    }
    Ok(members)
}

fn propose(
    tx: &Transaction<'_>,
    req: &Value,
    device: Option<&Device>,
    grant: &Grant,
    body: &mut Value,
) -> Result<Value> {
    let args = &req["args"];
    models::check_fields(args, &["operation"])?;
    let operation = &args["operation"];
    let op = Operation::decode(operation, field(req, "expected_instance")?)?;
    if !grant.allowed.contains(&op.kind()) {
        return deny();
    }
    if let Operation::Create(create) = &op {
        if let Some(reference) = &create.assignee_ref {
            let b = Board::load(tx, &grant.project)?;
            if !roster(tx, grant, &b)?
                .iter()
                .any(|m| m["assignee_ref"] == *reference)
            {
                return deny();
            }
        }
    }
    let id = format!(
        "assist-{}",
        sha256_hex(&json!([req["operation_id"], operation]).to_string())
    );
    let work = json!({"action":"work.preview","requires":WORK,"project":req["project"],
        "expected_instance":req["expected_instance"],"expected_policy_version":grant.version,
        "request_id":id,"operation":operation});
    let mut card = actions::request(tx, work, device)?.value;
    let result = json!({"operation_id":card["operation_id"],"status":"review"});
    card["operation"] = operation.clone();
    let drafts = body["drafts"]
        .as_array_mut()
        .ok_or_else(|| Error::Conflict("assist_inactive".into()))?;
    if let Some(prior) = drafts.iter_mut().find(|p| p["request_id"] == id) {
        *prior = card;
    } else {
        drafts.push(card);
    }
    Ok(result)
}
