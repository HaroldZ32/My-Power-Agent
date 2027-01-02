//! A caller may only read explicit projections of a provider's live revisions.
use super::*;
use knowledge::uid;
pub(super) mod adoption;
pub(super) mod evidence;
pub(super) use evidence::required;

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS project_links(
            id TEXT PRIMARY KEY, caller TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
            provider TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
            body TEXT NOT NULL, expires INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS links_out ON project_links(caller);
        CREATE INDEX IF NOT EXISTS links_in ON project_links(provider);
        CREATE TABLE IF NOT EXISTS project_exports(
            link TEXT REFERENCES project_links(id) ON DELETE CASCADE,
            entry TEXT, revision INTEGER, body TEXT NOT NULL,PRIMARY KEY(link,entry,revision));")
}

pub(super) fn enabled(r: &Value, op: &str) -> bool {
    r["permissions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == op))
}

pub(super) fn live(db: &Connection, id: &str, scope: &str) -> Result<Value> {
    db.query_row(
        "SELECT body FROM project_links WHERE id=?1 AND ?2 IN (caller,provider) AND expires>?3",
        params![id, scope, now_ms()],
        |row| stored_json(row.get(0)?),
    )
    .optional()?
    .ok_or_else(|| Error::Conflict("relation_not_authorized".into()))
}

pub(super) fn list(db: &Connection, scope: &str) -> Result<Vec<Value>> {
    let mut st=db.prepare("SELECT body FROM project_links WHERE ?1 IN (caller,provider) AND expires>?2 ORDER BY rowid DESC")?;
    let items = st.query_map(params![scope, now_ms()], |row| stored_json(row.get(0)?))?;
    Ok(items.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn edit(db: &Connection, p: &ProjectRecord, actor: &str, r: &Value) -> Result<Value> {
    let here = uid(db, &p.name)?;
    match field(r, "action")? {
        "relation.grant" if actor == "0" => {
            let target = field(r, "provider")?;
            let other = Store::query_project(db, target)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if target == p.name || !Board::load(db, &other)?.enabled || other.status != "active" {
                return invalid("invalid_provider");
            }
            let provider = uid(db, target)?;
            let until = integer(
                r.get("expires_ms"),
                now_ms() + 1,
                i64::MAX,
                "invalid_expiry",
            )?;
            if !r["permissions"].as_array().is_some_and(|a| {
                a.iter().all(|v| {
                    matches!(
                        v.as_str(),
                        Some("contract" | "issue" | "development" | "report" | "receipt")
                    )
                })
            }) {
                return invalid("invalid_permissions");
            }
            let id = format!("R-{}", mint_random_hex(12)?);
            let link = json!({"id":id,"caller":p.name,"provider":target,"from":here,"to":provider,
                "module":field(r,"module")?,"applies_to":field(r,"applies_to")?,"group":r["group"].as_str(),
                "permissions":r["permissions"],"expires_ms":until});
            db.execute(
                "INSERT INTO project_links VALUES(?,?,?,?,?)",
                params![id, here, provider, link.to_string(), until],
            )?;
            Ok(link)
        }
        "relation.revoke" if actor == "0" => {
            let id = field(r, "id")?;
            if db.execute(
                "DELETE FROM project_links WHERE id=? AND caller=?",
                params![id, here],
            )? != 1
            {
                return invalid("unknown_relation");
            }
            Ok(json!({"id":id}))
        }
        "relation.publish" => {
            let id = field(r, "relation")?;
            let link = live(db, id, &here)?;
            let key = field(r, "id")?;
            let rev = integer(r.get("revision"), 1, i64::MAX, "invalid_revision")?;
            let doc:Value=db.query_row("SELECT doc FROM project_knowledge WHERE uid=? AND id=? AND revision=? AND state='ACTIVE'",
                params![here,key,rev],|row|stored_json(row.get(0)?)).optional()?.ok_or_else(||Error::Conflict("revision_not_active".into()))?;
            let entry = &doc["entry"];
            if link["to"] != here
                || !enabled(&link, field(entry, "kind")?)
                || link["applies_to"] != entry["applies_to"]
                || !entry["modules"]
                    .as_array()
                    .is_some_and(|items| items.contains(&link["module"]))
            {
                return invalid("outside_relation");
            }
            if !required::origin_current(db, &here, key, rev)? {
                return conflict(required::BLOCKED);
            }
            let mut public = json!({"kind":entry["kind"],"applies_to":entry["applies_to"],"module":link["module"]});
            for key in r["fields"]
                .as_array()
                .filter(|a| !a.is_empty())
                .ok_or_else(|| Error::Request("fields_required".into()))?
            {
                let Some(k @ ("title" | "content" | "tests")) = key.as_str() else {
                    return invalid("private_field");
                };
                if k == "tests" && !enabled(&link, "development") {
                    return invalid("outside_relation");
                }
                public[k] = json!(field(entry, k)?);
            }
            let export = json!({"id":key,"revision":rev,"relation":id,"entry":public});
            let inserted = db.execute(
                "INSERT INTO project_exports VALUES(?,?,?,?) ON CONFLICT DO NOTHING",
                params![id, key, rev, export.to_string()],
            )?;
            if inserted == 0 {
                return conflict("revision_already_published");
            }
            Ok(export)
        }
        _ => invalid("invalid_relation_action"),
    }
}

pub(super) fn read(db: &Connection, scope: &str, r: &Value) -> Result<Value> {
    let id = field(r, "relation")?;
    let link = live(db, id, scope)?;
    if link["from"] != scope {
        return invalid("outside_relation");
    }
    let mut st=db.prepare("SELECT x.entry,x.revision FROM project_exports x JOIN project_knowledge k ON k.uid=? AND k.id=x.entry AND k.revision=x.revision
        WHERE x.link=? AND k.state='ACTIVE' AND (?3 IS NULL OR x.entry=?3) AND (?4 IS NULL OR x.revision=?4)
        ORDER BY x.rowid DESC")?;
    let mut projection = db.prepare_cached(
        "SELECT body FROM project_exports WHERE link=?1 AND entry=?2 AND revision=?3
        AND instr(lower(body),lower(?4))>0 AND (?5 IS NULL OR json_extract(body,'$.entry.kind')=?5)
        AND (?6 IS NULL OR json_extract(body,'$.entry.module')=?6)",
    )?;
    let provider = field(&link, "to")?;
    let rows = st.query_map(
        params![provider, id, r["id"].as_str(), r["revision"].as_i64()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
    )?;
    let limit = r["limit"].as_i64().unwrap_or(12).clamp(1, 32) as usize;
    let mut skip = r["offset"].as_i64().unwrap_or(0).max(0);
    let mut items = Vec::new();
    for row in rows {
        let (entry, revision) = row?;
        if !required::origin_current(db, provider, &entry, revision)? {
            continue;
        }
        let Some(item) = projection
            .query_row(
                params![
                    id,
                    entry,
                    revision,
                    r["query"].as_str().unwrap_or_default(),
                    r["kind"].as_str(),
                    r["module"].as_str()
                ],
                |row| stored_json(row.get(0)?),
            )
            .optional()?
        else {
            continue;
        };
        if skip > 0 {
            skip -= 1;
            continue;
        }
        items.push(item);
        if items.len() == limit {
            break;
        }
    }
    Ok(json!({"items":items}))
}
