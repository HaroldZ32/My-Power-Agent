//! An optional operator limit on host turns for one immutable recipient.
//! A reservation in the queue holds a place. Only acquisition consumes it.
//! Never refund an acquired turn since the provider may have received it.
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

fn current_limit(db: &Connection, identity: &str) -> Result<(i64, Option<i64>, i64)> {
    Ok(db
        .query_row(
            "SELECT seq,turns,started FROM chat_budgets WHERE identity=? ORDER BY seq DESC LIMIT 1",
            [identity],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?
        .unwrap_or((0, None, 0)))
}

pub(super) fn view(db: &Connection, identity: &str) -> Result<Value> {
    let (version, turns, started) = current_limit(db, identity)?;
    let queued = db.query_row(
        "SELECT count(*) FROM personal_turns WHERE identity=? AND status='queued'",
        [identity],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(
        json!({"version":version,"turns":turns,"started":started,"queued":queued,
        "remaining":turns.map(|limit|(limit-started-queued).max(0))}),
    )
}

pub(super) fn set(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "request_id", "to", "turns", "expected"])?;
    let key = field(req, "request_id")?;
    validate_request_id(key)?;
    let digest = sha256_hex(&req.to_string());
    if let Some((version, prior)) = db
        .query_row(
            "SELECT seq,digest FROM chat_budgets WHERE request_id=?",
            [key],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        check_request_match(&prior, &digest)?;
        return Ok(json!({"version":version,"turns":req["turns"]}));
    }
    let identity = peer(db, req)?.address.identity;
    let turns = match req.get("turns") {
        Some(Value::Null) => None,
        v => Some(integer(v, 0, 10_000, "invalid_chat_budget")?),
    };
    if view(db, &identity)? != req["expected"] {
        return conflict("chat_budget_changed");
    }
    db.execute(
        "INSERT INTO chat_budgets(identity,request_id,digest,turns,created_ms) VALUES(?,?,?,?,?)",
        params![identity, key, digest, turns, now_ms()],
    )?;
    Ok(json!({"version":db.last_insert_rowid(),"turns":turns}))
}

pub(super) fn available(db: &Connection, identity: &str) -> Result<bool> {
    Ok(view(db, identity)?["remaining"] != 0)
}

pub(super) fn require(db: &Connection, identity: &str) -> Result<()> {
    if !available(db, identity)? {
        return conflict("chat_budget_exhausted");
    }
    Ok(())
}

// Called in the same transaction as the queued -> generating transition.
// A cap can be tightened while a message is waiting for a busy seat.
pub(super) fn acquire(db: &Connection, identity: &str) -> Result<()> {
    let (id, Some(limit), started) = current_limit(db, identity)? else {
        return Ok(());
    };
    if started >= limit
        || db.execute(
            "UPDATE chat_budgets SET started=started+1 WHERE seq=? AND started<turns",
            [id],
        )? != 1
    {
        return conflict("chat_budget_exhausted");
    }
    Ok(())
}
