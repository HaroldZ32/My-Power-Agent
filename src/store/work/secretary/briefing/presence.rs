//! One local human, multiple foreground terminals. Only an authenticated
//! terminal request can enter the online state. The daemon never renews it.
use super::*;

const LEASE_MS: i64 = 45_000;
const GRACE_MS: i64 = 12_000;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "presence_state")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(include_str!("presence.sql"))?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::PRESENCE_WRITER],
    )?;
    tx.commit()
}

fn key(r: &Value) -> Result<String> {
    let token = field(r, "session")?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return invalid("invalid_presence_session");
    }
    Ok(sha256_hex(token))
}

fn live(db: &Connection, hash: &str, now: i64) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM presence_sessions WHERE digest=? AND expires_ms>?)",
        params![hash, now],
        |r| r.get(0),
    )?)
}

fn expire(db: &Connection, now: i64) -> Result<()> {
    let last: Option<i64> =
        db.query_row("SELECT max(expires_ms) FROM presence_sessions", [], |r| {
            r.get(0)
        })?;
    db.execute("DELETE FROM presence_sessions WHERE expires_ms<=?", [now])?;
    if let Some(last) = last.filter(|&v| v <= now) {
        db.execute("UPDATE presence_state SET left_ms=?1,after_seq=max(after_seq,coalesce(
            (SELECT max(seq) FROM briefing_sources WHERE created_ms<?1),0)) WHERE slot=1 AND left_ms IS NULL",[last])?;
    }
    Ok(())
}

fn issue(db: &Connection, now: i64) -> Result<Option<String>> {
    let (epoch, left, after): (i64, Option<i64>, i64) = db.query_row(
        "SELECT epoch,left_ms,after_seq FROM presence_state WHERE slot=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let upper = watermark(db)?;
    db.execute(
        "UPDATE presence_state SET epoch=epoch+1,left_ms=NULL,after_seq=? WHERE slot=1",
        [upper],
    )?;
    let Some(since) = left.filter(|v| now.saturating_sub(*v) >= GRACE_MS && upper > after) else {
        return Ok(None);
    };
    let id = format!("BR-{}", mint_random_hex(16)?);
    db.execute(
        "INSERT INTO briefings VALUES(?,?,?,?,?,?,NULL,NULL)",
        params![id, epoch, since, now, after, upper],
    )?;
    // Select the newest version within a stable upper boundary. An already
    // acknowledged private message must not cause another notification.
    let count = db.execute(
        "INSERT INTO briefing_entries(briefing,seq,changes)
        SELECT ?1,max(s.seq),count(*) FROM briefing_sources s
        LEFT JOIN briefing_settings g ON s.uid=g.uid
        WHERE s.seq>?2 AND s.seq<=?3 AND s.created_ms>=?4
        AND (g.enabled OR (s.kind='unread' AND EXISTS(SELECT 1 FROM briefing_settings WHERE enabled)
            AND EXISTS(SELECT 1 FROM direct_parties d WHERE d.identity='human:0'
                AND d.seq=s.version AND d.recipient=1 AND d.read_ms IS NULL)))
        GROUP BY s.uid,s.kind,s.object",
        params![id, after, upper, now - RETAIN_MS],
    )?;
    if count == 0 {
        db.execute("DELETE FROM briefings WHERE id=?", [id])?;
        return Ok(None);
    }
    Ok(Some(id))
}

fn last(db: &Connection, uid: Option<&str>) -> Result<Option<String>> {
    Ok(db.query_row("SELECT b.id FROM briefings b WHERE b.returned_ms>=? AND EXISTS(
        SELECT 1 FROM briefing_entries e JOIN briefing_sources s ON e.seq=s.seq
        LEFT JOIN briefing_settings g ON s.uid=g.uid
        WHERE e.briefing=b.id AND s.created_ms>=?1
        AND (?2 IS NULL OR (s.uid=?2 AND s.kind='order'))
        AND (g.enabled OR (s.kind='unread' AND EXISTS(SELECT 1 FROM briefing_settings WHERE enabled)
            AND EXISTS(SELECT 1 FROM direct_parties d WHERE d.identity='human:0' AND d.recipient=1
                       AND d.seq<=s.version AND d.read_ms IS NULL)))) ORDER BY b.epoch DESC LIMIT 1",
        params![now_ms()-RETAIN_MS,uid],|r|r.get(0)).optional()?)
}

fn change(db: &Connection, r: &Value, now: i64) -> Result<Value> {
    let hash = key(r)?;
    expire(db, now)?;
    let mut issued = None;
    let action = field(r, "action")?;
    if action == "presence.close" {
        if db.execute("DELETE FROM presence_sessions WHERE digest=?", [&hash])? == 1 {
            db.execute(
                "UPDATE presence_state SET left_ms=?1,after_seq=?2 WHERE slot=1
                AND NOT EXISTS(SELECT 1 FROM presence_sessions)",
                params![now, watermark(db)?],
            )?;
        }
        return Ok(json!({"closed":true}));
    }
    let expires = now + LEASE_MS;
    if live(db, &hash, now)? {
        db.execute(
            "UPDATE presence_sessions SET expires_ms=? WHERE digest=?",
            params![expires, hash],
        )?;
    } else {
        if action != "presence.open" || r["client"] != "terminal" {
            return conflict("interactive_session_required");
        }
        let count: i64 =
            db.query_row("SELECT count(*) FROM presence_sessions", [], |r| r.get(0))?;
        if count >= 64 {
            return conflict("too_many_terminals");
        }
        if count == 0 {
            db.execute(
                "INSERT OR IGNORE INTO presence_state VALUES(1,0,NULL,0)",
                [],
            )?;
            issued = issue(db, now)?;
        }
        db.execute(
            "INSERT INTO presence_sessions VALUES(?,?,?)",
            params![hash, now, expires],
        )?;
    }
    let latest = last(db, None)?;
    let notify: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM briefings b,presence_state p
        WHERE b.id=? AND (b.epoch+1=p.epoch OR b.delivered_ms IS NULL) AND b.read_ms IS NULL)",
        [&latest],
        |r| r.get(0),
    )?;
    Ok(json!({"expires_ms":expires,"issued":issued,"latest":latest,"notify":notify}))
}

fn acknowledge(db: &Connection, r: &Value, now: i64) -> Result<Value> {
    if !live(db, &key(r)?, now)? {
        return conflict("interactive_session_required");
    }
    let id = field(r, "briefing_id")?;
    let read = r["action"] == "briefing.read";
    db.query_row("UPDATE briefings SET delivered_ms=coalesce(delivered_ms,?1),
        read_ms=CASE WHEN ?2 THEN coalesce(read_ms,?1) ELSE read_ms END
        WHERE id=?3 AND returned_ms>=?4 AND EXISTS(SELECT 1 FROM briefing_entries WHERE briefing=?3)
        RETURNING delivered_ms,read_ms",params![now,read,id,now-RETAIN_MS],
        |r|Ok(json!({"id":id,"delivered_ms":r.get::<_,i64>(0)?,"read_ms":r.get::<_,Option<i64>>(1)?})))
        .optional()?.ok_or_else(||Error::NotFound("briefing_not_found".into()))
}

pub(in crate::store::work::secretary) fn view(
    db: &Connection,
    r: &Value,
    scope: Option<&str>,
) -> Result<Value> {
    let offset = match r.get("offset") {
        None => 0,
        Some(v) if r["briefing_id"].is_string() => v
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| Error::Request("invalid_briefing_offset".into()))?,
        _ => return invalid("invalid_briefing_offset"),
    };
    let limit = match r.get("limit") {
        None => 50,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| Error::Request("invalid_briefing_limit".into()))?
            as usize,
    };
    if r.get("briefing_id").is_some_and(|v| !v.is_string()) {
        return invalid("invalid_briefing_id");
    }
    let id = match r["briefing_id"].as_str() {
        Some(id) => id.to_owned(),
        None => match last(db, scope)? {
            Some(id) => id,
            None => return Ok(json!({"items":[]})),
        },
    };
    let event = match r.get("event_id") {
        None => None,
        Some(v) if scope.is_none() && r["briefing_id"].is_string() && offset == 0 => Some(
            v.as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| Error::Request("invalid_event_id".into()))?,
        ),
        _ => return invalid("invalid_event_id"),
    };
    let missing = || Error::NotFound("briefing_not_found".into());
    let (mut b, through) = db
        .query_row(
            "SELECT since_ms,returned_ms,delivered_ms,read_ms,through_seq FROM briefings
        WHERE id=? AND returned_ms>=?",
            params![id, now_ms() - RETAIN_MS],
            |r| {
                let meta = json!({
                    "id":id,"since_ms":r.get::<_,i64>(0)?,"returned_ms":r.get::<_,i64>(1)?,
                    "delivered_ms":r.get::<_,Option<i64>>(2)?,"read_ms":r.get::<_,Option<i64>>(3)?});
                Ok((meta, r.get::<_, i64>(4)?))
            },
        )
        .optional()?
        .ok_or_else(missing)?;
    // Withdrawing a project deletes its entries, even on pages already read.
    // Resume local readers by distance from the original event ceiling. Devices
    // see only one project's orders and must not learn gaps in the global log.
    let (ceiling, skip) = if scope.is_some() {
        (through, offset)
    } else {
        (through.saturating_sub(offset), 0)
    };
    let service = Service::load(db)?;
    let mut stmt = db.prepare(
        "SELECT s.seq,s.kind,s.object,s.version,s.source_ref,s.created_ms,
        i.project,s.uid,e.changes FROM briefing_entries e JOIN briefing_sources s USING(seq)
        LEFT JOIN project_instances i ON i.uid=s.uid LEFT JOIN briefing_settings g ON g.uid=s.uid
        WHERE e.briefing=?1 AND (?2 IS NULL OR (s.uid=?2 AND s.kind='order')) AND s.created_ms>=?3
        AND (g.enabled OR (s.uid IS NULL AND EXISTS(SELECT 1 FROM briefing_settings WHERE enabled)))
        AND (?5 IS NULL OR e.seq=?5) AND e.seq<=?6 ORDER BY e.seq DESC LIMIT -1 OFFSET ?4",
    )?;
    let mut rows = stmt.query(params![
        id,
        scope,
        now_ms() - RETAIN_MS,
        skip,
        event,
        ceiling
    ])?;
    let mut items = Vec::new();
    let mut next = None;
    let mut scanned = skip;
    while let Some(row) = rows.next()? {
        scanned += 1;
        let project: Option<String> = row.get(6)?;
        let uid: Option<String> = row.get(7)?;
        if let Some(uid) = &uid {
            if !project.as_ref().is_some_and(|p| granted(&service, p, uid)) {
                continue;
            }
        }
        let kind: String = row.get(1)?;
        let version: i64 = row.get(3)?;
        let mut item = json!({"kind":kind,"object":row.get::<_,String>(2)?,
            "created_ms":row.get::<_,i64>(5)?,"project":project,"instance":uid,
            "changes":row.get::<_,i64>(8)?});
        if kind == "unread" {
            let unread: i64 = db.query_row(
                "SELECT count(*) FROM direct_parties WHERE identity='human:0'
                AND recipient=1 AND read_ms IS NULL AND seq<=?",
                [version],
                |r| r.get(0),
            )?;
            if unread == 0 {
                continue;
            }
            item["pending"] = json!(unread);
        } else {
            item["version"] = json!(version);
        }
        if scope.is_none() {
            item["event_id"] = json!(row.get::<_, i64>(0)?);
            item["source"] = stored_json(row.get(4)?)?;
        }
        if items.len() == limit {
            next = Some(if scope.is_some() {
                scanned - 1
            } else {
                through - row.get::<_, i64>(0)?
            });
            break;
        }
        items.push(item);
    }
    if items.is_empty() {
        return if r["briefing_id"].is_string() {
            Err(missing())
        } else {
            Ok(json!({"items":[]}))
        };
    }
    if scope.is_some() {
        // No acknowledgement metadata or offline times on paired devices.
        b = json!({"id":id});
    } else {
        facts::annotate(db, &mut items)?;
    }
    b["next"] = json!(next);
    b["items"] = json!(items);
    Ok(b)
}

pub(in crate::store::work::secretary) fn request(
    db: &Connection,
    r: &Value,
) -> Result<ControlOutcome> {
    let now = now_ms();
    let op = field(r, "action")?;
    let allowed: &[&str] = match op {
        "presence.open" => &["session", "client"],
        "presence.close" | "presence.pulse" => &["session"],
        "briefing.get" => &["briefing_id", "limit", "offset", "event_id"],
        "briefing.received" | "briefing.read" => &["session", "briefing_id"],
        _ => return invalid("invalid_presence_action"),
    };
    if r.as_object().is_none_or(|o| {
        o.keys()
            .any(|k| k != "action" && !allowed.contains(&k.as_str()))
    }) || (op == "presence.open" && r["client"] != "terminal")
    {
        return invalid("invalid_presence_request");
    }
    let value = match op {
        "briefing.get" => view(db, r, None)?,
        "briefing.received" | "briefing.read" => acknowledge(db, r, now)?,
        _ => change(db, r, now)?,
    };
    Ok(ControlOutcome::plain(value))
}
