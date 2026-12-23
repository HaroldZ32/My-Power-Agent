//! Minimal, read-only inputs to a private review. Use the same roster,
//! authority, question and transition checks as the project meeting form.
use super::*;

pub(in crate::store::work) fn active_questions(db: &Connection, uid: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare("SELECT body FROM requirement_meetings WHERE uid=? AND phase NOT IN ('CLOSED','CANCELLED') ORDER BY created_ms,id")?;
    let mut rows = stmt.query([uid])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let m: Meeting = decode(row.get(0)?)?;
        out.push(json!({"id":m.id,"goal":m.goal,"revision":m.revision,"topic":m.topic,"phase":m.phase,"question":m.question}));
    }
    Ok(out)
}

pub(in crate::store::work) fn review(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    input: &mut Value,
    installed: &[&str],
) -> Result<Value> {
    let op = field(input, "action")?.to_owned();
    let open = op == "meeting.open";
    let mut m = if open {
        Meeting::new(db, p, b, "0", input, None)?
    } else {
        Meeting::load(
            db,
            field(input, "expected_instance")?,
            field(input, "meeting_id")?,
        )?
    };
    if !open && (m.terminal() || !m.targets_match(b) || !m.valid_authority(db, b)?) {
        return conflict("meeting_changed");
    }
    let mut review = m.preview(db, b, Some(installed))?;
    review["names"] = json!(m.display_names);
    let gate = grants::Gate::load(db, &p.name, b)?;
    review["eligible"] = json!(gate.meeting(b, &m.goal, m.targets.keys()));
    review["grant"] = json!(gate.summary());
    review["automatic"] = json!(b.automatic);
    if open {
        input["preview"] = review["preview"].clone();
    } else {
        review["prior"] =
            json!({"id":m.id,"revision":m.revision,"question":m.question,"phase":m.phase});
        // The caller runs the original edit under a rollback-only savepoint.
        // Only the final meeting request may publish an invitation or decision.
        let result = m.edit(db, p, b, input, "0", &op)?;
        if op == "meeting.decide" {
            review["selection"] = result["selection"].clone();
        }
    }
    Ok(review)
}
