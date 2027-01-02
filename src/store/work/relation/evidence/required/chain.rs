//! Recheck the precise prerequisite pinned by the Run that authored a
//! revision. Never load a foreign Board (which would verify unrelated
//! orders too), fetch an upstream projection or propagate a review.
use super::*;

// Only daemon-owned origin keys participate in the join. A user seed has
// no Run. In particular, an entry's free-form source cannot create a link.
fn prerequisite(
    db: &Connection,
    provider: &str,
    entry: &str,
    revision: i64,
) -> Result<Option<(String, Input)>> {
    if db
        .prepare_cached(
            "SELECT 1 FROM project_knowledge WHERE uid=? AND id=? AND revision=? AND author='0'",
        )?
        .exists(params![provider, entry, revision])?
    {
        return Ok(None);
    }
    // Runs predating environment receipts could never pin an input. Treat
    // a missing receipt as legacy only for an order with no adoption history.
    let mut statement = db.prepare_cached(
        "SELECT w.order_id,e.claim->>'required_input_pin',
            CASE WHEN e.claim->>'required_input_pin' IS NOT NULL
              AND e.claim->>'owner_identity'=(SELECT identity FROM person_profiles WHERE agent=w.owner)
              AND NOT EXISTS(SELECT 1 FROM snapshot_projects WHERE uid=i.uid)
              AND NOT EXISTS(SELECT 1 FROM snapshot_migrations WHERE uid=i.uid
                  AND state IN ('paused','prepared','active'))
            THEN json_extract(b.body,'$.required_inputs.'||json_quote(w.order_id)) END
         FROM project_knowledge k
         JOIN project_instances i ON i.uid=k.uid
         JOIN work_runs w ON w.id=k.doc->>'$.origin.run' AND w.project=i.project
              AND w.order_id=k.doc->>'$.origin.order' AND w.owner=k.author AND w.ended_ms IS NOT NULL
         JOIN work_boards b ON b.project=i.project
         LEFT JOIN run_environments e ON e.run=w.id
         WHERE k.uid=? AND k.id=? AND k.revision=? AND (
            e.claim->>'instance'=i.uid OR (e.run IS NULL AND NOT EXISTS(
                SELECT 1 FROM publication_adoptions a WHERE a.consumer=i.uid AND a.order_id=w.order_id)))",
    )?;
    let (order, pin, raw) = statement
        .query_row(params![provider, entry, revision], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .optional()?
        .ok_or_else(unavailable)?;
    let Some(pin) = pin else {
        return Ok(None);
    };
    // A later release or replacement never authorizes an older delivery.
    let input: Input = decode(raw.ok_or_else(unavailable)?)?;
    if input.proof != pin {
        return Err(unavailable());
    }
    Ok(Some((order, input)))
}

pub(super) fn deadline(db: &Connection, saved: &Value) -> Result<i64> {
    let until = origin_deadline(
        db,
        field(saved, "provider")?,
        field(saved, "entry")?,
        positive(saved, "revision")?,
    )?;
    Ok(until.min(positive(saved, "expires_ms")?))
}

fn origin_deadline(db: &Connection, provider: &str, entry: &str, revision: i64) -> Result<i64> {
    let mut until = i64::MAX;
    let mut next = prerequisite(db, provider, entry, revision)?;
    let mut scope = provider.to_owned();
    let mut seen = BTreeSet::new();
    while let Some((order, input)) = next {
        // One prerequisite per step. Bound work on the mailbox writer and
        // fail closed if restored references are cyclic or excessively deep.
        if seen.len() >= 64 || !seen.insert(input.id.clone()) {
            return Err(unavailable());
        }
        until = until.min(input.expires_ms);
        let saved = input.source(db, &scope, &order)?;
        scope = field(&saved, "provider")?.to_owned();
        next = prerequisite(
            db,
            &scope,
            field(&saved, "entry")?,
            positive(&saved, "revision")?,
        )?;
    }
    Ok(until)
}

// Call only for an authorized revision. This check is separate from the
// direct link's expiry and never exposes a hidden provider or its deadline.
pub(in crate::store::work::relation) fn origin_current(
    db: &Connection,
    provider: &str,
    entry: &str,
    revision: i64,
) -> Result<bool> {
    match origin_deadline(db, provider, entry, revision) {
        Ok(until) => Ok(until > now_ms()),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(false),
    }
}
