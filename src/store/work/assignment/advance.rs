//! A single advance, its children, and its completion share one short
//! transaction. No host, network, filesystem, or model work belongs here.
use super::*;

fn advance(db: &Connection, id: &str) -> Result<Value> {
    let mut current = facts::load(db, id)?;
    if !supported(&current.ceiling["capability"]) {
        return conflict("assignment_consumer_upgrade_required");
    }
    let mut facts = current.facts(db)?;
    if decide::decide(&facts) == Step::BindProject && current.ceiling["capability"] == CAPABILITY {
        creation::bind(db, &current)?;
        current = facts::load(db, id)?;
        facts = current.facts(db)?;
    }
    if current.ceiling["capability"] != "intake" {
        if approval::advance(db, &current, &facts)? {
            return Ok(json!({"revision":current.revision,"checked":true,"direct_review":true}));
        }
        if dispatch_capable(&current.ceiling["capability"])
            && issuance::advance(db, &current, &facts)?
        {
            if current.revision == 1 {
                coordinated::reserve_siblings(db, id)?;
            }
            return Ok(json!({"revision":current.revision,"checked":true,"manager_queue":true}));
        }
        planning::advance(db, &current, &facts)?;
        return Ok(json!({"revision":current.revision,"checked":true}));
    }
    let step = decide::decide(&facts);
    // Intake-only assignments have no signing or planning capability.
    // Persist only the fact that we checked a revision. A later read
    // recomputes status, so this receipt can never authorize an action.
    let effect_unavailable = matches!(
        step,
        Step::BindProject | Step::Plan | Step::ReserveManager | Step::Issue
    );
    Ok(json!({"revision":current.revision,"checked":true,"intake_only":effect_unavailable}))
}

fn apply(tx: &Transaction<'_>, key: &str, version: i64) -> Result<bool> {
    let (id, target, after, upper) = tx.query_row(
        "SELECT assignment_id,target,cursor,upper_bound FROM assignment_outbox
        WHERE kind='advance' AND dedup=? AND version=? AND state='pending'",
        params![key, version],
        |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                stored_json(r.get(1)?)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        },
    )?;
    let receipt = if let Some(id) = id {
        let receipt = advance(tx, &id)?;
        planning::refresh_attention(tx, &id, now_ms())?;
        receipt
    } else {
        if !outbox::expand(
            tx,
            key,
            version,
            &target,
            after.ok_or_else(|| Error::Conflict("missing_assignment_cursor".into()))?,
            upper.ok_or_else(|| Error::Conflict("missing_assignment_bound".into()))?,
        )? {
            return Ok(false);
        }
        json!({"expanded":true})
    };
    tx.execute(
        "UPDATE assignment_outbox SET state='done',receipt=?,failures=0,error=NULL
        WHERE kind='advance' AND dedup=? AND version=? AND state='pending'",
        params![receipt.to_string(), key, version],
    )?;
    Ok(receipt["manager_queue"] == true)
}

pub(super) fn backoff(
    db: &Connection,
    key: &str,
    version: i64,
    time: i64,
    code: &str,
) -> Result<()> {
    db.execute("UPDATE assignment_outbox SET failures=failures+1,error=?1,due_ms=?2+min(300000,500*(1<<min(failures,10)))
        WHERE kind='advance' AND dedup=?3 AND version=?4 AND state='pending'",params![code,time,key,version])?;
    Ok(())
}

pub(in crate::store) fn consume(db: &mut Connection, time: i64) -> Result<Value> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let signal = planning::signal(&tx, time)?;
    let mut reply = signal.clone().unwrap_or_default();
    if signal.is_some() {
        tx.commit()?;
    } else {
        let item=tx.query_row("SELECT dedup,version FROM assignment_outbox WHERE kind='advance' AND state='pending' AND target->>'consumer' IN ('intake','manager_plan','manager_dispatch','manager_projects') AND due_ms<=?
        ORDER BY due_ms,dedup LIMIT 1",[time],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?;
        if let Some((key, version)) = item {
            match apply(&tx, &key, version).and_then(|wake| {
                tx.commit()?;
                Ok(wake)
            }) {
                Ok(wake) => {
                    reply = json!({"advanced":true,"manager_queue":wake});
                }
                Err(error) => {
                    // Failed SQL or a failed commit rolls back only this consumer.
                    // Another fact can supersede this version before the retry.
                    backoff(db, &key, version, time, error.code())?;
                }
            }
        } else {
            tx.commit()?;
        }
    }
    reply["due_ms"] = json!(outbox::next(db)?
        .into_iter()
        .chain(planning::next(db)?)
        .min());
    Ok(reply)
}
