//! A review is a short-lived capability held only by this mailbox
//! connection. Restart invalidates outstanding previews, never receipts.
use super::*;

pub(super) fn check(
    tx: &Transaction<'_>,
    req: &Value,
    binding: &Value,
    device: Option<&Device>,
    confirm: bool,
) -> Result<Value> {
    let preview = req["action"] == "work.preview";
    let has_ticket = req.get("review_id").is_some();
    let decision = req.get("approve").is_some();
    let identity = req.get("operation_id").is_some() || req.get("revision").is_some();
    if preview && (has_ticket || decision || identity)
        || !preview && (decision != confirm || decision && !req["approve"].is_boolean())
        || (!has_ticket && (decision || identity))
    {
        return invalid("invalid_action_review");
    }
    if !preview && !has_ticket {
        return Ok(json!({"operation_id":mint_random_hex(16)?,"revision":1}));
    }
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS work_previews(
         digest TEXT PRIMARY KEY,review_id TEXT NOT NULL,operation_id TEXT NOT NULL,
         expires_ms INTEGER NOT NULL)",
    )?;
    let now = now_ms();
    let digest = sha256_hex(&binding.to_string());
    if preview {
        let expires = (now + 600_000).min(device.map_or(i64::MAX, |d| d.expires));
        tx.execute("DELETE FROM temp.work_previews WHERE expires_ms<=?", [now])?;
        // No drafts, operation bodies or credentials enter the cache.
        tx.execute(
            "INSERT OR IGNORE INTO temp.work_previews VALUES(?,?,?,?)",
            params![digest, mint_random_hex(16)?, mint_random_hex(16)?, expires],
        )?;
        tx.execute(
            "DELETE FROM temp.work_previews WHERE rowid IN (
            SELECT rowid FROM temp.work_previews ORDER BY rowid DESC LIMIT -1 OFFSET 4096)",
            [],
        )?;
    }
    let ticket = tx.query_row(
        "SELECT review_id,operation_id,expires_ms FROM temp.work_previews WHERE digest=? AND expires_ms>?",
        params![digest,now],|r|Ok(json!({"review_id":r.get::<_,String>(0)?,
            "operation_id":r.get::<_,String>(1)?,"revision":1,"expires_ms":r.get::<_,i64>(2)?})))
        .optional()?.ok_or_else(|| Error::Conflict("action_review_changed".into()))?;
    if !preview
        && (ticket["review_id"] != req["review_id"]
            || (identity || decision)
                && (ticket["operation_id"] != req["operation_id"]
                    || ticket["revision"] != req["revision"]))
    {
        return conflict("action_review_changed");
    }
    Ok(ticket)
}
