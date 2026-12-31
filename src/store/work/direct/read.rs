use super::*;

pub(in crate::store::work) fn unread(db: &Connection, identity: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM direct_parties WHERE identity=? AND recipient=1 AND read_ms IS NULL",
        [identity],
        |row| row.get(0),
    )?)
}

// References are live, narrowly scoped projections. Never copy the source
// into the envelope, even when the sender and recipient work together.
pub(in crate::store::work) fn reference(
    db: &Connection,
    actor: &str,
    source: &Value,
) -> Result<Option<Value>> {
    let name = field(source, "project")?;
    let id = field(source, "order_id")?;
    validate_project_name(name)?;
    let Some(p) = Store::query_project(db, name)?
        .filter(|p| matches!(p.status.as_str(), "active" | "paused"))
    else {
        return Ok(None);
    };
    if knowledge::uid(db, name)? != field(source, "instance")? {
        return Ok(None);
    }
    let board = Board::load(db, &p)?;
    let Some(order) = board
        .orders
        .iter()
        .find(|o| o.id == id && o.version == source["version"])
    else {
        return Ok(None);
    };
    if actor != "0"
        && !(board.seats.contains_key(actor) && (board.leader(actor) || order.owned_by(actor)))
    {
        let m = director::appointment(db)?;
        if m["agent"] != actor || director::check_scope(db, &m["policy"], &p).is_err() {
            return Ok(None);
        }
    }
    // Keep the same projected state as the board without copying private
    // dependency details or the rest of the project into the envelope.
    let state = if order.state == "READY" && !board.blockers(order, &p).is_empty() {
        "LOCKED"
    } else {
        &order.state
    };
    let mut result =
        json!({"source":source,"state":state,"outcome":order.outcome,"observed_ms":now_ms()});
    if actor == "0" {
        result["progress"] = secretary::overview::order_progress(db, &p, &board, order)?;
    }
    Ok(Some(result))
}

fn project(db: &Connection, me: &Contact, mut item: Value) -> Result<Value> {
    if !item["reference"].is_null() {
        item["reference"] = reference(db, &me.address.id, &item["reference"])?
            .unwrap_or_else(|| json!({"unavailable":true}));
    }
    let mut read = db
        .prepare("SELECT read_ms FROM direct_parties WHERE identity=? AND seq=? AND recipient=1")?;
    let seq = item["seq"].as_i64().unwrap();
    let sender = item["from"]["address"]["identity"] == me.address.identity;
    for to in item["to"]
        .as_array_mut()
        .ok_or_else(|| Error::Request("invalid_direct_record".into()))?
    {
        let identity = field(&to["address"], "identity")?.to_owned();
        if sender || me.address.identity == identity {
            let read_ms =
                read.query_row(params![identity, seq], |row| row.get::<_, Option<i64>>(0))?;
            to["read_ms"] = json!(read_ms);
        } else if to["address"]["role"] == "leader" {
            // Other recipients see whom they can reply to, not which
            // project or appointment was used to find the person.
            let address = &mut to["address"];
            *address = json!({"id":address["id"],"identity":identity,"role":"person"});
        }
    }
    Ok(item)
}

pub(super) fn view(db: &Connection, me: &Contact, r: &Value, action: &str) -> Result<Value> {
    let identity = &me.address.identity;
    match action {
        "inbox" => {
            fields(r, &[])?;
            return Ok(
                json!({"kind":"direct","pending":unread(db,identity)?,"observed_ms":now_ms()}),
            );
        }
        "get" => fields(r, &["message_id"])?,
        _ => fields(
            r,
            &["thread_id", "after", "before", "limit", "unread", "with"],
        )?,
    }
    let id = if action == "get" {
        Some(field(r, "message_id")?)
    } else {
        None
    };
    let thread = r
        .get("thread_id")
        .map(|_| field(r, "thread_id"))
        .transpose()?;
    let peer = r.get("with").map(|_| field(r, "with")).transpose()?;
    let after = r
        .get("after")
        .map(|v| integer(Some(v), 0, i64::MAX, "invalid_cursor"))
        .transpose()?
        .unwrap_or_default();
    let before = r
        .get("before")
        .map(|v| integer(Some(v), 1, i64::MAX, "invalid_cursor"))
        .transpose()?;
    if before.is_some() && r.get("after").is_some() {
        return invalid("invalid_cursor");
    }
    let only_unread = flag(r, "unread")?;
    let limit = r
        .get("limit")
        .map(|v| integer(Some(v), 1, 25, "invalid_limit"))
        .transpose()?
        .unwrap_or(15);
    let sort = if before.is_some() { "DESC" } else { "ASC" };
    let mut query=db.prepare(&format!(
        "SELECT d.seq,d.message_id,d.thread_id,d.created_ms,d.body,p.recipient,p.read_ms
         FROM direct_parties p JOIN direct_envelopes d USING(seq)
         WHERE p.identity=?1 AND p.seq>?2 AND (?3 IS NULL OR d.message_id=?3)
         AND (?4 IS NULL OR d.thread_id=?4) AND (NOT ?5 OR (p.recipient=1 AND p.read_ms IS NULL))
         AND (?6 IS NULL OR (EXISTS(SELECT 1 FROM direct_parties q WHERE q.identity=?6 AND q.seq=p.seq)
           AND json_array_length(d.body,'$.to')=1))
         AND (?8 IS NULL OR p.seq<?8) ORDER BY p.seq {sort} LIMIT ?7"))?;
    let mut items = Vec::new();
    let mut more = false;
    let rows = query.query_map(
        params![
            identity,
            after,
            id,
            thread,
            only_unread,
            peer,
            limit + 1,
            before
        ],
        |row| {
            let mut body = stored_json(row.get(4)?)?;
            body["seq"] = json!(row.get::<_, i64>(0)?);
            body["message_id"] = json!(row.get::<_, String>(1)?);
            body["thread_id"] = json!(row.get::<_, String>(2)?);
            body["created_ms"] = json!(row.get::<_, i64>(3)?);
            body["recipient"] = json!(row.get::<_, bool>(5)?);
            body["read_ms"] = json!(row.get::<_, Option<i64>>(6)?);
            body["kind"] = json!("direct");
            Ok(body)
        },
    )?;
    for row in rows {
        let item = row?;
        if items.len() == limit as usize {
            more = true;
            break;
        }
        items.push(project(db, me, item)?);
    }
    if action == "get" {
        return items
            .pop()
            .ok_or_else(|| Error::NotFound("direct_message_not_found".into()));
    }
    let through = items
        .last()
        .and_then(|v| v["seq"].as_i64())
        .unwrap_or(after);
    if before.is_some() {
        items.reverse();
    }
    Ok(
        json!({"kind":"direct","items":items,"through":through,"next":more.then_some(through),"observed_ms":now_ms()}),
    )
}
