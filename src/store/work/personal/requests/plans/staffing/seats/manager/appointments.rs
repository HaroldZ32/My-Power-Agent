//! Credential checks and appointments are independent facts. A completed
//! card, a roster count or a matching board version is not a seat receipt.
use super::*;

const RECONCILE: &str = "staffing_reconcile_required";

fn identity(p: &Value) -> Result<&str> {
    field(
        p,
        if p["create"] == true {
            "reference"
        } else {
            "identity"
        },
    )
}

fn confirmation(card: &Value, p: &Value) -> Result<Value> {
    Ok(
        json!({"kind":"credentials_confirmed","id":field(p,"id")?,"identity":identity(p)?,
        "seat_ref":field(p,"seat_ref")?,"operation_id":card["operation_id"],"draft_revision":card["draft_revision"]}),
    )
}

fn read_step(db: &Connection, id: &str, key: &str) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT body FROM chat_plan_steps WHERE request=? AND step=?",
            params![id, key],
            |r| stored_json(r.get(0)?),
        )
        .optional()?)
}

// The control plane verifies the current local credential again after
// every restart. A saved confirmation is history, never a new credential.
pub(in crate::store::work::personal) fn confirm(
    db: &Connection,
    card: &Value,
    p: &Value,
) -> Result<()> {
    let id = field(card, "id")?;
    let key = format!("confirmed:{}", field(p, "seat_ref")?);
    let body = confirmation(card, p)?;
    match read_step(db, id, &key)? {
        Some(old) if old != body => conflict(RECONCILE),
        Some(_) => Ok(()),
        None => register(db, id, &key, &body),
    }
}

fn issued(db: &Connection, card: &Value, p: &Value) -> Result<bool> {
    let id = field(card, "id")?;
    let agent = field(p, "id")?;
    let Some(fact) = read_step(db, id, agent)? else {
        return Ok(false);
    };
    if fact["kind"] != "created"
        || fact["id"] != agent
        || fact["identity"] != identity(p)?
        || fact["chat"] != p["chat"]["binding"]
        || fact["name"] != p["name"]
    {
        return conflict(RECONCILE);
    }
    Ok(true)
}

fn confirmed(db: &Connection, card: &Value, p: &Value) -> Result<bool> {
    let key = format!("confirmed:{}", field(p, "seat_ref")?);
    let Some(row) = read_step(db, field(card, "id")?, &key)? else {
        return Ok(false);
    };
    if row != confirmation(card, p)? {
        return conflict(RECONCILE);
    }
    Ok(true)
}

fn person(db: &Connection, id: &str) -> Result<String> {
    db.query_row(
        "SELECT identity FROM person_profiles WHERE agent=?",
        [id],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .filter(|s| !s.is_empty())
    .ok_or_else(|| Error::Conflict(RECONCILE.into()))
}

fn live(db: &Connection, board: &Value, id: &str) -> Result<Value> {
    let term = field(&board["appointments"], id)?;
    if !board["seats"][id].is_object() {
        return conflict(RECONCILE);
    }
    Ok(json!({"id":id,"identity":person(db,id)?,"appointment":term}))
}

// Read the post-commit representation inside the same SQLite transaction
// as team application, and use the same check for every later projection.
pub(in crate::store::work::personal) fn snapshot(db: &Connection, card: &Value) -> Result<Value> {
    let e = &card["effect"];
    let target = &e["target"];
    let uid = field(target, "instance")?;
    let project = field(target, "project")?;
    let leader = field(target, "leader")?;
    let board = db
        .query_row(
            "SELECT b.body FROM project_instances i JOIN work_boards b USING(project)
        WHERE i.uid=? AND i.project=? AND b.body->>'enabled'=1 AND b.body->>'leader'=?",
            params![uid, project, leader],
            |r| stored_json(r.get(0)?),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict(RECONCILE.into()))?;
    let head = live(db, &board, leader)?;
    let old = &e["proposal"];
    if old["leader"].is_string()
        && (old["leader"] != leader || old["appointment"] != head["appointment"])
    {
        return conflict(RECONCILE);
    }
    let mut appointments = vec![];
    let mut seen = BTreeSet::new();
    for p in entries(&e["people"]) {
        let agent = field(p, "id")?;
        let mut fact = live(db, &board, agent)?;
        let runtime = &p["runtime"];
        let seat = &board["seats"][agent];
        if !seen.insert(agent)
            || fact["identity"] != identity(p)?
            || (agent == leader) != (p["role"] == "leader")
            || binding(seat) != runtime["binding"]
            || ["harness", "model", "effort"]
                .iter()
                .any(|key| seat[*key] != runtime[*key])
            || p["create"] == true && (!issued(db, card, p)? || !confirmed(db, card, p)?)
        {
            return conflict(RECONCILE);
        }
        fact["seat_ref"] = json!(field(p, "seat_ref")?);
        fact["role"] = p["role"].clone();
        fact["profile"] = binding(seat);
        appointments.push(fact);
    }
    if appointments.is_empty() || old["leader"].is_null() && !seen.contains(leader) {
        return conflict(RECONCILE);
    }
    let mut verified = json!({"request":card["id"],"review_id":card["review_id"],"draft_ref":card["draft_ref"],"draft_revision":card["draft_revision"],
        "operation_id":card["operation_id"],"assignment_ref":card["assignment_ref"],"assignment_revision":card["assignment_revision"],
        "project_ref":uid,"leader":head,"seats":appointments});
    if old.get("execution").is_some() {
        seat_decision::check_proposal(card, &card["decision"])?;
        // Commit this exact choice with the actual appointments. A subsequent
        // edit to either side must not turn a narrower choice into execution.
        verified["execution"] = card["decision"]["execution"].clone();
        verified["grant"] = old["execution"].clone();
    }
    Ok(verified)
}

// Never manufacture an appointment for historic cards from today's team.
// A result with no immutable proof remains a reconciliation case.
pub(in crate::store::work) fn inspect(db: &Connection, id: &str) -> Result<Value> {
    let q = get(db, id)?;
    let d = Draft::for_card(db, &q)?;
    let e = &q["effect"];
    let proof = &e["proposal"];
    if d.data["card"] != id
        || proof != &d.data["proposal"]
        || proof["project_ref"] != d.uid
        || proof["assignment_ref"] != q["assignment_ref"]
        || proof["assignment_revision"] != q["assignment_revision"]
        || proof["manager_epoch"] != d.data["manager_version"]
        || e["draft_ref"] != d.id
        || e["draft_revision"] != d.rev
        || !proof.is_object()
        || q["manager_proposal"] != true
        || q["tool"] != "chat_staffing"
        || q["decision"]["decision"] != "approve"
        || q["decision"]["presented_format"] != FORMAT
    {
        return conflict(RECONCILE);
    }
    seat_decision::check_proposal(&q, &q["decision"])?;
    if proof.get("execution").is_some() {
        if q["decision"]["id"] != q["id"] || q["decision"]["revision"] != q["revision"] {
            return conflict(RECONCILE);
        }
        staffing_history::verify(db, &q, &receipt(db, field(&q, "turn")?)?)?;
        linked::verify_execution(db, &q)?;
    }
    let steps = summary(db, id)?;
    let done = q["state"] == "done";
    let mut expected = usize::from(done);
    let mut seats = vec![];
    for p in entries(&e["people"]) {
        let agent = field(p, "id")?;
        let status = if p["create"] == true {
            let created = issued(db, &q, p)?;
            let verified = confirmed(db, &q, p)?;
            expected += usize::from(created) + usize::from(verified);
            if created {
                if person(db, agent)? != identity(p)? {
                    return conflict(RECONCILE);
                }
                if verified {
                    "confirmed"
                } else {
                    "issued"
                }
            } else {
                if verified || Store::query_agent(db, agent)?.is_some() {
                    return conflict(RECONCILE);
                }
                "not_issued"
            }
        } else {
            if person(db, agent)? != identity(p)? {
                return conflict(RECONCILE);
            }
            "transfer"
        };
        seats.push(json!({"seat_ref":p["seat_ref"],"id":agent,"role":p["role"],"profile":status}));
    }
    if expected != steps.len()
        || steps.iter().any(|s| s["request"] != id)
        || seats.len() != d.seats.len()
        || seats.is_empty()
    {
        return conflict(RECONCILE);
    }
    let mut result = json!({"request":id,"draft_ref":d.id,"draft_revision":d.rev,"operation_id":d.op,
        "profiles":seats,"partial":!done && expected>0});
    if done {
        let saved = read_step(db, id, "team")?.ok_or_else(|| Error::Conflict(RECONCILE.into()))?;
        let current = snapshot(db, &q)?;
        if saved["appointments"].is_object()
            && saved["appointments"] == q["receipt"]["result"]["appointments"]
            && saved["appointments"] != current
        {
            return conflict("staffing_appointment_changed");
        }
        if d.phase != "applied"
            || q["receipt"]["confirmed"] != true
            || q["receipt"]["state"] != "done"
            || saved["kind"] != "joined"
            || saved["instance"] != d.uid
            || saved["project"] != d.data["project"]
            || saved["appointments"] != current
            || q["receipt"]["result"]["appointments"] != current
        {
            return conflict(RECONCILE);
        }
        result["appointments"] = current;
    }
    Ok(result)
}
