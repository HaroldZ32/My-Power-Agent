//! Retain references, never copies of private mail or model output.
use super::*;
mod facts;
pub(in crate::store) mod presence;

const RETAIN_MS: i64 = 30 * 86_400_000;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "briefing_sources")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(include_str!("briefing.sql"))?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::BRIEFING_WRITER],
    )?;
    tx.commit()
}

pub(super) fn enabled(db: &Connection, uid: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM briefing_settings WHERE uid=? AND enabled)",
        [uid],
        |r| r.get(0),
    )?)
}

fn granted(service: &Service, project: &str, uid: &str) -> bool {
    service.policy.roots.contains_key(project) && service.bindings["instances"][project] == uid
}

fn forget(db: &Connection, uid: &str) -> Result<()> {
    db.execute("DELETE FROM briefing_sources WHERE uid=?", [uid])?;
    db.execute(
        "DELETE FROM briefing_sources WHERE uid IS NULL
        AND NOT EXISTS(SELECT 1 FROM briefing_settings WHERE enabled)",
        [],
    )?;
    Ok(())
}

pub(super) fn reconcile(db: &Connection, service: &Service) -> Result<()> {
    let mut stmt=db.prepare("SELECT g.uid,i.project FROM briefing_settings g JOIN project_instances i USING(uid) WHERE g.enabled")?;
    let revoked = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (uid, project) in revoked {
        if !granted(service, &project, &uid) {
            db.execute(
                "UPDATE briefing_settings SET enabled=0,version=version+1,updated_ms=? WHERE uid=?",
                params![now_ms(), uid],
            )?;
            forget(db, &uid)?;
        }
    }
    Ok(())
}

pub(super) fn collect(db: &Connection) -> Result<()> {
    db.execute(
        "DELETE FROM briefings WHERE id IN (SELECT id FROM briefings b WHERE
        returned_ms<? OR NOT EXISTS(SELECT 1 FROM briefing_entries e WHERE e.briefing=b.id)
        LIMIT 512)",
        [now_ms() - RETAIN_MS],
    )?;
    db.execute(
        "DELETE FROM briefing_sources WHERE seq IN
        (SELECT seq FROM briefing_sources WHERE created_ms<? ORDER BY created_ms LIMIT 512)",
        [now_ms() - RETAIN_MS],
    )?;
    Ok(())
}

pub(super) fn order(db: &Connection, uid: &str, o: &Order, board: u64) -> Result<()> {
    let mut source = json!({"board":board,"order_id":o.id,"delivery":o.delivery_run});
    if let Some(reference) = personal::reports::result_ref(o) {
        source["result_ref"] = reference;
    }
    db.execute(
        "INSERT INTO briefing_sources(uid,kind,object,version,source_ref,created_ms)
        VALUES(?,'order',?,?,?,?)",
        params![
            uid,
            o.id,
            i64::try_from(o.version)
                .map_err(|_| Error::Conflict("invalid_order_version".into()))?,
            source.to_string(),
            now_ms()
        ],
    )?;
    Ok(())
}

pub(in crate::store::work) fn unread(db: &Connection, seq: i64, at: i64) -> Result<()> {
    // No project linkage, sender, message text, message ID or thread ID.
    db.execute("INSERT INTO briefing_sources(uid,kind,object,version,source_ref,created_ms)
        SELECT NULL,'unread','inbox',?,'{}',? WHERE EXISTS(SELECT 1 FROM briefing_settings WHERE enabled)",
        params![seq,at])?;
    Ok(())
}

fn watermark(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name='briefing_sources'),0)",
        [],
        |r| r.get(0),
    )?)
}

fn settings(db: &Connection, service: &Service, project: &str) -> Result<Value> {
    let uid = knowledge::uid(db, project)?;
    let (enabled, version) = db
        .query_row(
            "SELECT enabled,version FROM briefing_settings WHERE uid=?",
            [&uid],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    Ok(
        json!({"project":project,"instance":uid,"enabled":enabled && granted(service,project,&uid),
        "granted":granted(service,project,&uid),"version":version,"policy_version":service.version}),
    )
}

fn set(db: &Connection, service: &Service, r: &Value) -> Result<Value> {
    let key = field(r, "request_id")?;
    validate_request_id(key)?;
    if let Some((request, receipt)) = lookup(db, key)? {
        check_request_match(&request, r)?;
        return Ok(receipt);
    }
    let project = field(r, "project")?;
    let current = settings(db, service, project)?;
    let uid = field(&current, "instance")?;
    let on = r["enabled"]
        .as_bool()
        .ok_or_else(|| Error::Request("invalid_briefing_setting".into()))?;
    if r["expected_instance"] != uid
        || r["version"] != current["version"]
        || r["policy_version"] != current["policy_version"]
    {
        return conflict("stale_briefing_settings");
    }
    if on && current["granted"] != true {
        return conflict("secretary_authority_changed");
    }
    // A project may have disappeared by cascade while the daemon was stopped.
    // Never carry a previous inbox hint across a gap in all opt-ins.
    if on {
        db.execute(
            "DELETE FROM briefing_sources WHERE uid IS NULL AND NOT EXISTS
            (SELECT 1 FROM briefing_settings WHERE enabled)",
            [],
        )?;
    }
    let time = now_ms();
    db.execute(
        "INSERT INTO briefing_settings VALUES(?,?,1,?) ON CONFLICT(uid) DO UPDATE SET
        enabled=excluded.enabled,version=version+1,updated_ms=excluded.updated_ms",
        params![uid, on, time],
    )?;
    if !on {
        forget(db, uid)?;
    }
    let mut receipt = settings(db, service, project)?;
    receipt["request_id"] = json!(key);
    db.execute(
        "INSERT INTO secretary_requests VALUES(?,?,?,?,?)",
        params![
            format!("briefing-{}", mint_random_hex(16)?),
            key,
            r.to_string(),
            receipt.to_string(),
            time
        ],
    )?;
    Ok(receipt)
}

// Group over a fixed event range BEFORE seeking the next page. A newer change
// after 'through' must not move an object out of an in-flight briefing.
fn sources(db: &Connection, service: &Service, r: &Value) -> Result<Value> {
    let bound = watermark(db)?;
    let through = r.get("through").map_or(Ok(bound), |v| {
        integer(Some(v), 0, bound, "invalid_briefing_bound")
    })?;
    let after = r.get("after").map_or(Ok(0), |v| {
        integer(Some(v), 0, through, "invalid_briefing_bound")
    })?;
    let limit = r.get("limit").map_or(Ok(50), |v| {
        integer(Some(v), 1, 100, "invalid_briefing_limit")
    })?;
    let mut stmt = db.prepare(
        "WITH latest AS (
        SELECT max(seq) AS seq, count(*) AS changes FROM briefing_sources
        WHERE seq<=? AND created_ms>=? GROUP BY uid,kind,object)
        SELECT s.seq,s.uid,i.project,s.kind,s.object,s.version,s.source_ref,s.created_ms,l.changes
        FROM latest l JOIN briefing_sources s ON s.seq=l.seq
        LEFT JOIN briefing_settings g ON g.uid=s.uid LEFT JOIN project_instances i ON i.uid=s.uid
        WHERE s.seq>? AND (g.enabled OR (s.uid IS NULL AND EXISTS(SELECT 1 FROM briefing_settings WHERE enabled)))
        ORDER BY s.seq LIMIT ?",
    )?;
    let mut rows = stmt.query(params![through, now_ms() - RETAIN_MS, after, limit + 1])?;
    let mut items = Vec::new();
    let mut next = None;
    while let Some(row) = rows.next()? {
        let uid: Option<String> = row.get(1)?;
        let name: Option<String> = row.get(2)?;
        if let Some(uid) = &uid {
            if !name.as_ref().is_some_and(|p| granted(service, p, uid)) {
                continue;
            }
        }
        if items.len() == limit as usize {
            next = items.last().map(|v: &Value| v["event_id"].clone());
            break;
        }
        items.push(
            json!({"event_id":row.get::<_,i64>(0)?,"instance":uid,"project":name,
            "kind":row.get::<_,String>(3)?,"object":row.get::<_,String>(4)?,
            "version":row.get::<_,i64>(5)?,"source":stored_json(row.get(6)?)?,
            "created_ms":row.get::<_,i64>(7)?,"changes":row.get::<_,i64>(8)?}),
        );
    }
    Ok(json!({"through":through,"items":items,"next":next}))
}

pub(super) fn request(tx: &Transaction<'_>, r: &Value) -> Result<ControlOutcome> {
    let allowed: &[&str] = match field(r, "action")? {
        "briefing.settings" => &["project"],
        "briefing.track" => &[
            "briefing_id",
            "event_id",
            "project",
            "expected_instance",
            "order_id",
            "version",
        ],
        "briefing.set" => &[
            "project",
            "expected_instance",
            "enabled",
            "policy_version",
            "version",
            "request_id",
        ],
        "briefing.sources" => &["through", "after", "limit"],
        _ => return invalid("invalid_briefing_action"),
    };
    if r.as_object().is_none_or(|map| {
        map.keys()
            .any(|k| k != "action" && !allowed.contains(&k.as_str()))
    }) {
        return invalid("invalid_briefing_request");
    }
    let service = Service::load(tx)?;
    let result = match field(r, "action")? {
        "briefing.settings" => settings(tx, &service, field(r, "project")?)?,
        "briefing.track" => facts::track(tx, &service, r)?,
        "briefing.set" => set(tx, &service, r)?,
        "briefing.sources" => sources(tx, &service, r)?,
        _ => return invalid("invalid_briefing_action"),
    };
    Ok(ControlOutcome::plain(result))
}

// Use the same instance-only projection as a paired order reader. No
// presence timestamps, global counters, private messages or acknowledgments.
pub(in crate::store::work) fn chat(
    db: &Connection,
    scope: &Value,
    cursor: &Value,
    version: u64,
) -> Result<Value> {
    let project = field(scope, "project")?;
    let uid = field(scope, "instance")?;
    let mut response = json!({"project":project,"version":version,"items":[]});
    if !enabled(db, uid)? || !granted(&Service::load(db)?, project, uid) {
        response["availability"] = json!("briefing_not_enabled");
        return Ok(response);
    }
    let mut req = json!({"limit":24});
    if !cursor.is_null() {
        models::check_fields(cursor, &["revision", "offset"])?;
        req["briefing_id"] = json!(field(cursor, "revision")?);
        req["offset"] = json!(integer(
            cursor.get("offset"),
            1,
            i64::MAX,
            "invalid_cursor"
        )?);
    }
    let mut page = presence::view(db, &req, Some(uid))?;
    if page["id"].is_null() {
        return Ok(response);
    }
    response["briefing"] = page["id"].clone();
    if page["next"].is_number() {
        response["cursor"] = json!({"revision":page["id"],"offset":page["next"]});
    }
    if let Some(items) = page["items"].as_array_mut() {
        facts::annotate(db, items)?;
        for item in items.iter_mut() {
            let v = &item["current"];
            *item = json!({"id":item["object"],"version":v["version"],"source_version":item["version"],
                "category":item["category"],"title":v["outcome"],"phase":v["phase"],"next":v["next"],
                "changed_since":item["changed_since"],"updates":item["changes"],"observed_ms":item["created_ms"]});
        }
        response["items"] = json!(items);
    }
    Ok(response)
}

pub(in crate::store::work) fn verify_chat_scope(db: &Connection, r: &Value) -> Result<()> {
    if r["topic"] == "briefing" && r["briefing"].is_string() {
        let uid = field(&r["source"], "instance")?;
        let project = field(&r["source"], "project")?;
        if !enabled(db, uid)? || !granted(&Service::load(db)?, project, uid) {
            return conflict("briefing_access_changed");
        }
        presence::view(
            db,
            &json!({"briefing_id":r["briefing"],"limit":1}),
            Some(uid),
        )?;
    }
    Ok(())
}

// Separate project-scoped configuration from the private terminal's inbox,
// presence and delivery state. A disabled briefing can still have alerts.
pub(in crate::store::work) fn chat_settings(db: &Connection, project: &str) -> Result<Value> {
    settings(db, &Service::load(db)?, project)
}

pub(in crate::store::work) fn chat_subscriptions(db: &Connection, project: &str) -> Result<Value> {
    let mut rows = events::subscriptions(db, &json!({"project":project}))?["subscriptions"].take();
    for row in rows.as_array_mut().into_iter().flatten() {
        // Never disclose gaps in the global event or notification logs.
        if let Some(fields) = row.as_object_mut() {
            fields.remove("after_seq");
            fields.remove("notified_seq");
        }
    }
    Ok(rows)
}

// Resolve a displayed order locally. Its global source sequence is never
// supplied by, or sent back to, the model.
pub(in crate::store::work) fn order_event(
    db: &Connection,
    uid: &str,
    briefing: &str,
    order: &str,
) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT s.seq FROM briefing_entries e JOIN briefing_sources s USING(seq)
         JOIN briefings b ON b.id=e.briefing
         WHERE e.briefing=?1 AND s.uid=?2 AND s.kind='order' AND s.object=?3
           AND s.created_ms>=?4 AND b.returned_ms>=?4",
            params![briefing, uid, order, now_ms() - RETAIN_MS],
            |row| row.get(0),
        )
        .optional()?)
}
