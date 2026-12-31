//! An obsolete approval cannot run again. Its durable step receipts are still
//! authoritative for the same operation. Never copy them to a later card.
use super::*;
use crate::secretary::staffing_protocol::FORMAT;

const RECONCILE: &str = "staffing_reconcile_required";

pub(super) fn verify(db: &Connection, card: &Value, parent: &Value) -> Result<()> {
    check_plan_turn(db, parent, card)?;
    let call = Call {
        db,
        turn: parent,
        args: &card["input"],
        tool: "chat_staffing",
        id: field(card, "call_id")?.into(),
    };
    if !seat_decision::formatted(card) || card["tool"]!="chat_staffing" || card["reviewed_operation"]!=true
        || !card["envelope"].is_object()
        || card["review_id"]!=review_id_with_envelope(&call,&card["effect"],Some(&card["envelope"]))
        || !db.prepare("SELECT 1 FROM staffing_drafts d JOIN dispatch_call_items m
            ON m.operation_id=d.operation_id AND m.source_id=d.source_id AND d.op_kind=m.op_kind AND d.item=m.item
            WHERE d.draft_ref=? AND d.draft_revision=? AND d.identity=? AND d.session=?
              AND d.operation_id=? AND d.parent_turn=? AND d.root_question_id=? AND d.instance=? AND d.audience='human:0'")?
            .exists(params![card["draft_ref"].as_str(),card["draft_revision"].as_i64(),parent["to"]["identity"].as_str(),
                card["session"].as_str(),card["operation_id"].as_str(),card["turn"].as_str(),card["root_question_id"].as_str(),
                card["effect"]["target"]["instance"].as_str()])?{
        return conflict(RECONCILE);
    }
    Ok(())
}

fn check_live(
    db: &Connection,
    key: &str,
    fact: &Value,
    old: &Value,
    current: &Value,
) -> Result<()> {
    if let Some(slug) = key.strip_prefix("profile:") {
        let find = |e: &Value| {
            entries(&e["create_profiles"])
                .iter()
                .find(|x| x["profile_id"] == slug)
                .cloned()
        };
        let original = find(old).ok_or_else(|| Error::Conflict(RECONCILE.into()))?;
        if fact["kind"] != "profile"
            || fact["profile_id"] != slug
            || fact["revision"] != 1
            || ["harness", "model", "effort", "name", "account"]
                .iter()
                .any(|k| original[*k] != fact[*k])
            || find(current).is_some_and(|new| {
                ["source_ref", "model", "harness", "effort", "name"]
                    .iter()
                    .any(|k| new["spec"][*k] != original["spec"][*k])
            })
        {
            return conflict(RECONCILE);
        }
        let live = models::Binding::from_request(&staffing::binding(fact))?.resolve(db)?;
        if original["harness"] != live.harness
            || original["model"] != json!(live.model)
            || original["effort"] != json!(live.effort)
            || original["spec"]["source_ref"] != json!(live.source_ref)
        {
            return conflict(RECONCILE);
        }
    } else {
        let find = |e: &Value| {
            entries(&e["people"])
                .iter()
                .find(|x| x["id"] == key)
                .cloned()
        };
        let original = find(old).ok_or_else(|| Error::Conflict(RECONCILE.into()))?;
        let live = address::person(db, key)?;
        if fact["kind"] != "created"
            || fact["id"] != key
            || fact["identity"] != live.address.identity
            || fact["name"] != live.name
            || original["reference"] != fact["identity"]
            || original["create"] != true
            || original["name"] != fact["name"]
            || original["chat"]["binding"] != fact["chat"]
            || profile::selected(db, &live.address)?.0["binding"] != fact["chat"]
            || !original["seat_ref"].is_string()
            || find(current).is_none_or(|new| {
                new["reference"] != original["reference"]
                    || new["seat_ref"] != original["seat_ref"]
                    || new["chat"]["binding"] != fact["chat"]
                    || new["name"] != fact["name"]
            })
        {
            return conflict(RECONCILE);
        }
    }
    Ok(())
}

// Summary reads the facts even when their live bindings have drifted.
// A lookup for execution additionally checks the exact step and live state.
pub(super) fn facts(db: &Connection, id: &str, key: Option<&str>) -> Result<Option<Vec<Value>>> {
    if !db
        .prepare_cached(
            "SELECT 1 FROM chat_requests WHERE id=? AND kind='plan' AND body->>'format'=?",
        )?
        .exists(params![id, FORMAT])?
    {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(
        "SELECT q.id,s.step,s.body
        FROM chat_requests a JOIN chat_requests q ON q.identity=a.identity AND q.session=a.session
          AND q.turn=a.turn AND q.body->>'operation_id'=a.body->>'operation_id'
        JOIN chat_plan_steps s ON s.request=q.id
        WHERE a.id=?1 AND q.kind='plan' AND q.seq<=a.seq AND (?2 IS NULL OR s.step=?2)
        ORDER BY q.seq,s.rowid",
    )?;
    let mut rows = stmt.query(params![id, key])?;
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut source = Value::Null;
    let mut current = Value::Null;
    while let Some(row) = rows.next()? {
        let request: String = row.get(0)?;
        let step: String = row.get(1)?;
        let mut fact = stored_json(row.get(2)?)?;
        if !seen.insert(step.clone()) || !fact.is_object() {
            return conflict(RECONCILE);
        }
        if source["id"] != request {
            source = get(db, &request)?;
            if current.is_null() {
                current = get(db, id)?;
            }
            let parent = receipt(db, field(&current, "turn")?)?;
            verify(db, &source, &parent)?;
            if source["decision"]["decision"] != "approve"
                || source["decision"]["presented_format"] != FORMAT
            {
                return conflict(RECONCILE);
            }
            if request != id {
                verify(db, &current, &parent)?;
                if source["state"]!="obsolete" || source["draft_ref"]!=current["draft_ref"]
                    || source["root_question_id"]!=current["root_question_id"]
                    || source["effect"]["target"]["instance"]!=current["effect"]["target"]["instance"]
                    || !db.prepare("SELECT 1 FROM personal_control_receipts c JOIN personal_turns p ON p.request_id=c.resume_id
                        WHERE c.action_kind='repreview' AND c.card_ref=? AND c.draft_ref=? AND c.draft_revision=?
                        AND p.body->>'operation_id'=? AND p.body->>'resume_decision_id'=c.control_id
                        AND p.body->>'trigger_kind'='repreview' AND p.body->>'repreview_card'=c.card_ref
                        AND p.identity=c.identity AND p.body->>'session'=c.session AND p.body->>'parent_turn'=c.parent_turn")?
                    .exists(params![request,source["draft_ref"].as_str(),source["draft_revision"].as_i64(),source["operation_id"].as_str()])? {
                    return conflict(RECONCILE);
                }
            }
        }
        if key.is_some() {
            check_live(db, &step, &fact, &source["effect"], &current["effect"])?;
        }
        fact["request"] = json!(request);
        fact["step"] = json!(step);
        result.push(fact);
    }
    Ok(Some(result))
}
