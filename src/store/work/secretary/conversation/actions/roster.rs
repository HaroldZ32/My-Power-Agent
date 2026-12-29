//! Both model-free clients and scoped assistants use the same short-lived
//! references. Only the mailbox may expand one to an execution grant.
use super::*;

struct Member {
    public: Value,
    grant: Value,
}

fn directory(
    db: &Connection,
    p: &ProjectRecord,
    board: &Board,
    req: &Value,
    device: Option<&Device>,
    selectable: bool,
) -> Result<Vec<Member>> {
    let mut members = Vec::new();
    let scope = json!([
        req["expected_instance"],
        req["expected_policy_version"],
        device.map(|d| (&d.id, &d.permissions, d.expires))
    ]);
    for id in board.seats.keys() {
        let person = address::person(db, id)?;
        let leader = board.leader(id);
        let name = person
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(96)
            .collect::<String>();
        let mut public = json!({"name":name,"role":if leader {"leader"} else {"member"}});
        let mut grant = Value::Null;
        if !leader && selectable {
            let term = if board.enabled {
                json!(board.appointments.get(id))
            } else {
                json!(p
                    .members
                    .iter()
                    .find(|m| m.agent_id == *id && !m.is_leader)
                    .map(|m| m.hired_ms))
            };
            if !term.is_null() {
                let identity = person.address.identity;
                let reference = sha256_hex(
                    &json!(["project-assignee-v2", scope, id, identity, term]).to_string(),
                );
                public["assignee_ref"] = json!(reference);
                grant = json!({"agent":id,"identity":identity,"appointment":term,"assignee_ref":reference,"name":name});
            }
        }
        members.push(Member { public, grant });
    }
    Ok(members)
}

pub(in crate::store::work::secretary::conversation) fn visible(
    db: &Connection,
    p: &ProjectRecord,
    board: &Board,
    req: &Value,
    device: Option<&Device>,
    selectable: bool,
) -> Result<Vec<Value>> {
    Ok(directory(db, p, board, req, device, selectable)?
        .into_iter()
        .map(|row| row.public)
        .collect())
}

pub(super) fn resolve(
    db: &Connection,
    p: &ProjectRecord,
    board: &Board,
    req: &Value,
    device: Option<&Device>,
    reference: &str,
) -> Result<Value> {
    directory(db, p, board, req, device, true)?
        .into_iter()
        .find(|row| row.grant["assignee_ref"] == reference)
        .map(|row| row.grant)
        .ok_or_else(|| Error::Conflict("stale_appointment".into()))
}
