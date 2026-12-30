//! A card can commit before the process finishes. Hold the identity until
//! the matching teardown task or an independent exit observation releases it.
use super::*;

pub(super) fn reserve(db: &Connection, turn: &Value) -> Result<()> {
    db.execute(
        "INSERT INTO personal_host_slots(identity,request_id,round,attempt,phase,host_ref)
        VALUES(?,?,?,?,'starting',?)",
        params![
            field(&turn["to"], "identity")?,
            field(turn, "request_id")?,
            turn["round"].as_i64().unwrap_or_default(),
            turn["starts"].as_i64(),
            mint_random_hex(16)?
        ],
    )?;
    Ok(())
}

pub(super) fn stopping(db: &Connection, key: &str, attempt: i64) -> Result<()> {
    db.execute(
        "UPDATE personal_host_slots SET phase='stopping'
        WHERE request_id=? AND attempt=? AND phase IN ('starting','running')",
        params![key, attempt],
    )?;
    Ok(())
}

pub(super) fn before_finish(db: &Connection, turn: &Value) -> Result<bool> {
    let key = field(turn, "request_id")?;
    let attempt = turn["starts"].as_i64();
    // An error during policy resolution or before launch cannot leave a
    // process. Once launch was authorized, only exit evidence can release it.
    db.execute(
        "DELETE FROM personal_host_slots WHERE request_id=? AND attempt=? AND process_ref IS NULL",
        params![key, attempt],
    )?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM personal_host_slots WHERE request_id=? AND attempt=?)",
        params![key, attempt],
        |r| r.get(0),
    )?)
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    db.execute(
        "DELETE FROM personal_host_slots WHERE process_ref IS NULL",
        [],
    )?;
    db.execute(
        "UPDATE personal_host_slots SET phase='reconcile',next_check_ms=?",
        [now_ms()],
    )?;
    Ok(())
}

fn slot(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"identity":r.get::<_,String>(0)?,"request_id":r.get::<_,String>(1)?,
        "round":r.get::<_,i64>(2)?,"attempt":r.get::<_,i64>(3)?,"host_ref":r.get::<_,String>(4)?,
        "process_ref":stored_json(r.get(5)?)?}),
    )
}

pub(super) fn handle(db: &Connection, req: &Value) -> Result<Value> {
    let now = now_ms();
    if req["action"] == "personal.host_pending" {
        let mut read = db.prepare(
            "SELECT identity,request_id,round,attempt,host_ref,process_ref FROM personal_host_slots
            WHERE phase='reconcile' AND next_check_ms<=? ORDER BY next_check_ms LIMIT 64",
        )?;
        let rows = read
            .query_map([now], slot)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next: Option<i64> = db.query_row(
            "SELECT min(next_check_ms) FROM personal_host_slots WHERE phase='reconcile'",
            [],
            |r| r.get(0),
        )?;
        return Ok(json!({"slots":rows,"next_ms":next}));
    }
    if req["action"] == "personal.host_launch" {
        let key = field(req, "request_id")?;
        let turn = receipt(db, key)?;
        current(db, &turn)?;
        if turn["status"] != "generating"
            || turn["cancelling"] == true
            || turn["starts"] != req["attempt"]
        {
            return conflict("personal_turn_inactive");
        }
        return db.query_row("UPDATE personal_host_slots SET process_ref='{}' WHERE request_id=?1 AND attempt=?2
             AND phase='starting' AND process_ref IS NULL RETURNING identity,request_id,round,attempt,host_ref,process_ref",
            params![key,req["attempt"].as_i64()],slot).optional()?.ok_or_else(||Error::Conflict("personal_turn_inactive".into()));
    }
    let s = &req["slot"];
    let key = field(s, "request_id")?;
    let attempt = s["attempt"].as_i64();
    let selector = params![
        field(s, "identity")?,
        key,
        s["round"].as_i64(),
        attempt,
        field(s, "host_ref")?
    ];
    let changed=match field(req,"action")? {
        "personal.host_running"=>{
            db.execute("UPDATE personal_host_slots SET process_ref=?6,phase=CASE WHEN phase='starting' THEN 'running' ELSE phase END
                WHERE identity=?1 AND request_id=?2 AND round=?3 AND attempt=?4 AND host_ref=?5 AND process_ref='{}'",
                params![s["identity"].as_str(),key,s["round"].as_i64(),attempt,s["host_ref"].as_str(),req["process"].to_string()])?
        }
        "personal.host_stopping"=>db.execute("UPDATE personal_host_slots SET phase='stopping'
            WHERE identity=? AND request_id=? AND round=? AND attempt=? AND host_ref=? AND phase IN ('starting','running')",selector)?,
        "personal.host_reconcile"=>db.execute("UPDATE personal_host_slots SET phase='reconcile',next_check_ms=?6
            WHERE identity=?1 AND request_id=?2 AND round=?3 AND attempt=?4 AND host_ref=?5",
            params![s["identity"].as_str(),key,s["round"].as_i64(),attempt,s["host_ref"].as_str(),
                req["delay_ms"].as_i64().map(|d|now.saturating_add(d))])?,
        "personal.host_exit"=>{
            let released=db.execute("DELETE FROM personal_host_slots WHERE identity=? AND request_id=? AND round=? AND attempt=? AND host_ref=?",selector)?;
            if released==1 {
                let cancelling:bool=db.query_row("SELECT status='generating' AND coalesce(body->>'cancelling',0)=1 FROM personal_turns WHERE request_id=?",[key],|r|r.get(0))?;
                if cancelling {
                    finish(db,&json!({"action":"personal.finish","request_id":key,"attempt":attempt,"reason":"service_interrupted"}))?;
                }
            }
            released
        }
        _=>return invalid("invalid_host_action"),
    };
    Ok(json!(changed == 1))
}
