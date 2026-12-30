use super::*;

pub(super) fn retire(db: &Connection, seq: i64, key: Option<&str>, status: &str) -> Result<()> {
    db.execute(
        "UPDATE order_events SET state=?1 WHERE seq=?2",
        params![status, seq],
    )?;
    if let Some(key) = key {
        db.execute(
            "UPDATE personal_turns SET status='done',updated_ms=?1,
             body=json_remove(body,'$.answer','$.progress.wake','$.progress.wait','$.reason')
             WHERE request_id=?2 AND body->>'result_event'=?3",
            params![now_ms(), key, seq],
        )?;
    }
    Ok(())
}

fn publish(db: &Connection, e: &Event, models_enabled: bool) -> Result<()> {
    let Some(report) = e.resolve(db)? else {
        return retire(db, e.seq, None, "withheld");
    };
    let recipient = peer(db, &Value::Null)?;
    let identity = &recipient.address.identity;
    let mut body = json!({"reply_protocol":1,"result_event":e.seq,"source":"order_result","restricted":true,
        "to":recipient.address,"name":recipient.name,"text":"","prompt":"","manager":false,"business_reads":false});
    let mut status = "done";
    let now = now_ms();
    if models_enabled && report.route == Route::Secretary {
        match profile::selected(db, &recipient.address) {
            Ok((model, _)) => {
                // Never replace a revoked chat session just to send a report.
                let session = db
                    .query_row(
                        "SELECT session FROM chat_sessions WHERE identity=? AND fingerprint=?",
                        params![identity, model["fingerprint"].as_str()],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                if let Some(session) = session {
                    body["session"] = json!(session);
                    body["model"] = model;
                    body["progress"] = progress::initial(now);
                    body["progress"]["wake"] = json!("turn");
                    status = "queued";
                }
            }
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => {}
        }
    }
    let key = format!("report-{}", mint_random_hex(16)?);
    db.execute(
        "INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms,queue_seq)
             VALUES(?1,?2,?3,?4,?5,?6,?6,?7)",
        params![
            identity,
            key,
            sha256_hex(&json!(["order_result", e.seq]).to_string()),
            status,
            body.to_string(),
            now,
            next_queue_seq(db)?
        ],
    )?;
    if db.execute(
        "UPDATE order_events SET state='visible',visible_ref=? WHERE seq=? AND state='pending'",
        params![key, e.seq],
    )? != 1
    {
        return conflict("order_report_changed");
    }
    Ok(())
}

const PAGE: usize = 32;

/// The write of a personal receipt and the acknowledgment deliberately
/// happen in separate mailbox transactions. A crash after publish leaves
/// a visible event whose existing receipt is checked without another send.
pub(in crate::store::work) fn consume(tx: &Transaction<'_>, enabled: bool) -> Result<bool> {
    let mut read = tx.prepare(&format!(
        "{SELECT_EVENT} WHERE state=? AND {FILTER} ORDER BY seq LIMIT ?"
    ))?;
    let mut changed = false;
    for state in ["visible", "pending"] {
        let page = read
            .query_map(params![state, PAGE as i64], event)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        changed |= !page.is_empty();
        for e in page {
            if state == "pending" {
                publish(tx, &e, enabled)?;
                continue;
            }
            let recipient = peer(tx, &Value::Null)?;
            let key = e.key.as_deref();
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM personal_turns
                WHERE request_id=?1 AND body->>'result_event'=?2 AND body->>'source'='order_result'
                  AND identity=?3 AND body->>'$.to.identity'=?3)",
                params![key, e.seq, recipient.address.identity],
                |r| r.get(0),
            )?;
            if !exists {
                // A partial restore may lose a visible receipt. Repair the
                // local card without repeating a possibly sent model call.
                tx.execute("UPDATE order_events SET state='pending',visible_ref=NULL WHERE seq=? AND state='visible'",[e.seq])?;
                publish(tx, &e, false)?;
                continue;
            }
            if e.resolve(tx)?.is_none() {
                retire(tx, e.seq, key, "withheld")?;
                continue;
            }
            tx.execute(
                "UPDATE order_events SET state='acked',ack_ms=?1 WHERE seq=?2 AND state='visible'",
                params![now_ms(), e.seq],
            )?;
        }
    }
    Ok(changed)
}
