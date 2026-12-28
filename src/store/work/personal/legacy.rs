//! Read-only compatibility for receipts issued before writer 57.
//! Legacy columns also participate in backup and restore verification.
use super::*;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "chat_budgets")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE chat_budgets(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, identity TEXT NOT NULL,
        request_id TEXT NOT NULL UNIQUE, digest TEXT NOT NULL,
        turns INTEGER CHECK(turns IS NULL OR turns BETWEEN 0 AND 10000),
        started INTEGER NOT NULL DEFAULT 0 CHECK(started>=0 AND (turns IS NULL OR started<=turns)),
        created_ms INTEGER NOT NULL);
        CREATE INDEX chat_budget_owner ON chat_budgets(identity,seq);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CHAT_BUDGET_WRITER],
    )?;
    tx.commit()
}

pub(super) fn receipt(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "request_id", "to", "turns", "expected"])?;
    let key = field(req, "request_id")?;
    validate_request_id(key)?;
    let Some((version, prior, owner)) = db
        .query_row(
            "SELECT seq,digest,identity FROM chat_budgets WHERE request_id=?",
            [key],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return invalid("upgrade_client_chat_budget_retired");
    };
    check_request_match(&prior, &sha256_hex(&req.to_string()))?;
    if peer(db, req)?.address.identity != owner {
        return conflict("contact_changed");
    }
    Ok(json!({"version":version,"turns":req["turns"]}))
}
