//! An unnamed follow-up can refer to the report the user just accepted.
//! Neither the model's choice of a project nor the text in a report grants
//! permission to start work. Recheck the same evidence before each effect.
use super::*;

/// None leaves ordinary explicit assignments alone. A failed report check
/// must not fall through to a project name that happens to occur in the task.
pub(super) fn authority(db: &Connection, turn: &Value, plan: &Value) -> Result<Option<bool>> {
    if plan["kind"] != "goal"
        || turn["model"]["origin"] != "secretary"
        || turn["to"]["role"] != "secretary"
        || !intent::report_instruction(turn)
    {
        return Ok(None);
    }
    let name = field(&plan["target"], "project")?;
    let uid = field(&plan["target"], "instance")?;
    verified(db, turn, name, uid).map(Some)
}

fn verified(db: &Connection, turn: &Value, name: &str, uid: &str) -> Result<bool> {
    let prompt = field(turn, "prompt")?.to_lowercase();
    let mut others = db.prepare("SELECT name FROM projects WHERE name!=?")?;
    for other in others.query_map([name], |r| r.get::<_, String>(0))? {
        let other = other?;
        if intent::contains_target_token(&prompt, &other)
            || initials(&other).is_some_and(|short| intent::contains_target_token(&prompt, &short))
        {
            return Ok(false);
        }
    }
    let key = field(turn, "request_id")?;
    let session = field(turn, "session")?;
    // Pick the immediately preceding turn *before* filtering by action.
    // Skipping an intervening topic could silently choose an older project.
    let accepted = db
        .query_row(
            "SELECT step.body FROM personal_turns t
         JOIN chat_requests r ON r.id=t.body->>'decision_id' AND r.turn=t.request_id
         JOIN chat_plan_steps step ON step.request=r.id AND step.step='goal'
         WHERE t.seq=(SELECT max(seq) FROM personal_turns WHERE identity=?1 AND
                       seq < (SELECT seq FROM personal_turns WHERE request_id=?2))
           AND t.status='done' AND t.body->>'source'='local_human_composer'
           AND t.body->>'session'=?3 AND r.session=?3 AND r.identity=?1
           AND r.kind='plan' AND r.state='done' AND r.body->>'tool'='chat_goal'
           AND r.decision->>'decision'='approve' AND r.receipt->>'confirmed'=1
           AND step.body->>'action'='accept' AND step.body->>'state'='ACCEPTED'
           AND step.body->>'project'=?4 AND step.body->>'instance'=?5
           AND step.body->>'delivery_run' IS NOT NULL",
            params![field(&turn["to"], "identity")?, key, session, name, uid],
            |row| stored_json(row.get(0)?),
        )
        .optional()?;
    let Some(accepted) = accepted else {
        return Ok(false);
    };
    // The current human turn must have verified the exact submitted
    // evidence. A stale session topic or an unrelated lookup cannot do so.
    let evidence = db
        .query_row(
            "SELECT result FROM chat_calls WHERE turn=? AND session=? AND tool='chat_lookup'
         AND result->>'state'='verified' AND result->>'reused' IS NOT 1
         ORDER BY seq DESC LIMIT 1",
            params![key, session],
            |row| stored_json(row.get(0)?),
        )
        .optional()?;
    let Some(evidence) = evidence else {
        return Ok(false);
    };
    let source = &evidence["source"];
    Ok(source["view"] == "reports"
        && source["project"] == name
        && source["instance"] == uid
        && evidence["input_version"] == turn["round"].as_u64().unwrap_or_default() + 1
        && entries(&evidence["items"]).iter().any(|item| {
            item["source"] == "submitted_evidence"
                && item["state"] == "ACCEPTED"
                && item["order_id"] == accepted["id"]
                && item["version"] == accepted["version"]
                && item["run"] == accepted["delivery_run"]
        })
        && lookup_reusable(db, turn, &evidence)?)
}
