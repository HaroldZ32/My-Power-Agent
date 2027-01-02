//! Local, read-only discovery and preflight. A publication is never a work
//! dependency by itself. Nothing here grants a Run access, writes a receipt,
//! sends data to the prospective recipient, or signs off on the result.
use super::*;

const INVALID: &str = "invalid_publication_request";
const UNAVAILABLE: &str = "publication_unavailable";
const FIELDS: [&str; 3] = ["title", "content", "tests"];

pub(super) fn unavailable() -> Error {
    Error::Conflict(UNAVAILABLE.into())
}

// The two queries have the same authorization boundary. The catalog only
// reads field availability. A preview uses the full export primary key and
// selects values from that one export. Check the origin before disclosing
// a derived entry, including its existence in the catalog.
const PUBLICATIONS: &str = "
    FROM project_exports x JOIN project_knowledge k
      ON k.uid=?1 AND k.id=x.entry AND k.revision=x.revision AND k.state='ACTIVE'
    WHERE x.link=?2 AND x.body->>'relation'=x.link AND x.body->>'id'=x.entry
      AND x.body->>'revision'=x.revision AND x.body->>'$.entry.kind'=?3
      AND x.body->>'$.entry.module'=?4 AND x.body->>'$.entry.applies_to'=?5";

fn catalog(db: &Connection, link: &Value, req: &Value) -> Result<Value> {
    let offset = req
        .get("offset")
        .map(|v| integer(Some(v), 0, i64::MAX - 32, INVALID))
        .transpose()?
        .unwrap_or(0);
    let limit = req
        .get("limit")
        .map(|v| integer(Some(v), 1, 32, INVALID))
        .transpose()?
        .unwrap_or(12);
    let mut stmt = db.prepare(&format!(
        "SELECT x.entry,x.revision,
            json_type(x.body,'$.entry.title') IS 'text',
            json_type(x.body,'$.entry.content') IS 'text',
            json_type(x.body,'$.entry.tests') IS 'text' AND ?6
         {PUBLICATIONS} ORDER BY x.entry,x.revision"
    ))?;
    let mut rows = stmt.query(params![
        link["to"].as_str(),
        link["id"].as_str(),
        req["purpose"].as_str(),
        link["module"].as_str(),
        link["applies_to"].as_str(),
        enabled(link, "development")
    ])?;
    let mut skip = offset;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let revision: i64 = row.get(1)?;
        if !required::origin_current(db, field(link, "to")?, &id, revision)? {
            continue;
        }
        if skip > 0 {
            skip -= 1;
            continue;
        }
        let mut fields = Vec::new();
        for (i, &key) in FIELDS.iter().enumerate() {
            if row.get::<_, bool>(2 + i)? {
                fields.push(key);
            }
        }
        items.push(json!({"id":id,"revision":revision,"fields":fields}));
        if items.len() > limit as usize {
            break;
        }
    }
    let mut result = json!({});
    if items.len() > limit as usize {
        items.pop();
        result["next_offset"] = json!(offset + limit);
    }
    result["items"] = json!(items);
    Ok(result)
}

fn selected(req: &Value) -> Result<BTreeSet<&str>> {
    let malformed = || Error::Request(INVALID.into());
    let requested = req["fields"]
        .as_array()
        .filter(|items| (1..=FIELDS.len()).contains(&items.len()))
        .ok_or_else(malformed)?;
    let mut fields = BTreeSet::new();
    for item in requested {
        let key = item
            .as_str()
            .filter(|k| FIELDS.contains(k))
            .ok_or_else(malformed)?;
        if !fields.insert(key) {
            return invalid(INVALID);
        }
    }
    Ok(fields)
}

// Bind the real step and the current person/appointment, not a user-supplied
// deliverable or a displayed name. Ordinary waiting does not preclude a read.
pub(super) fn step(db: &Connection, uid: &str, b: &Board, req: &Value) -> Result<Value> {
    let changed = || Error::Conflict("adoption_step_changed".into());
    let order_id = field(req, "order_id")?;
    let o = b
        .orders
        .iter()
        .find(|o| o.id == order_id)
        .ok_or_else(changed)?;
    if req["expected_instance"] != uid
        || req["version"].as_u64() != Some(b.version)
        || req["order_version"].as_u64() != Some(o.version)
        || o.owner == "0"
        || !o.owned_by(field(req, "owner")?)
        || b.needs_transfer(o)
        || o.parent.is_none() && !b.leader(&o.owner)
        || o.planning
        || [&o.outcome, &o.scope, &o.acceptance]
            .iter()
            .any(|s| s.trim().is_empty())
        || o.hold
        || o.approval
        || !matches!(o.state.as_str(), "READY" | "RUNNING" | "WAITING")
        || b.dispatch.reason(o).is_some()
        || o.parent.as_ref().is_some_and(|id| {
            !b.orders.iter().any(|root| {
                root.id == *id
                    && root.parent.is_none()
                    && root.owner_verified
                    && b.leader(&root.owner)
                    && !b.needs_transfer(root)
                    && !root.planning
                    && !root.hold
                    && !root.approval
                    && matches!(root.state.as_str(), "READY" | "RUNNING" | "WAITING")
                    && b.dispatch.reason(root).is_none()
            })
        })
    {
        return Err(changed());
    }
    let (identity, revision) = db
        .query_row(
            "SELECT identity,revision FROM person_profiles WHERE agent=?",
            [&o.owner],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?
        .ok_or_else(changed)?;
    if b.owner_identity(o) != Some(identity.as_str()) {
        return Err(changed());
    }
    let recipient = b
        .member_ref(uid, &o.owner, &identity, revision)
        .ok_or_else(changed)?;
    Ok(
        json!({"order_id":o.id,"order_version":o.version,"recipient":recipient,
        "deliverable":o.outcome,"scope":o.scope,"acceptance":o.acceptance}),
    )
}

fn preview(db: &Connection, link: &Value, b: &Board, req: &Value) -> Result<Value> {
    let id = field(req, "id")?;
    let revision = integer(req.get("revision"), 1, i64::MAX, INVALID)?;
    let fields = selected(req)?;
    let step = step(db, field(link, "from")?, b, req)?;
    if !db
        .prepare_cached("SELECT 1 FROM project_exports WHERE link=? AND entry=? AND revision=?")?
        .exists(params![link["id"].as_str(), id, revision])?
        || !required::origin_current(db, field(link, "to")?, id, revision)?
    {
        return Err(unavailable());
    }
    let sql = format!(
        "SELECT CASE WHEN ?8 THEN x.body->>'$.entry.title' END,
                CASE WHEN ?9 THEN x.body->>'$.entry.content' END,
                CASE WHEN ?10 THEN x.body->>'$.entry.tests' END
         {PUBLICATIONS} AND x.entry=?6 AND x.revision=?7"
    );
    db.query_row(
        &sql,
        params![
            link["to"].as_str(),
            link["id"].as_str(),
            req["purpose"].as_str(),
            link["module"].as_str(),
            link["applies_to"].as_str(),
            id,
            revision,
            fields.contains("title"),
            fields.contains("content"),
            fields.contains("tests") && enabled(link, "development"),
        ],
        |row| {
            let mut entry = json!({});
            let mut missing = Vec::new();
            for (i, &key) in FIELDS.iter().enumerate() {
                if fields.contains(key) {
                    if let Some(value) = row.get::<_, Option<String>>(i)? {
                        entry[key] = json!(value);
                    } else {
                        missing.push(key);
                    }
                }
            }
            if !missing.is_empty() {
                // No partial content or hints about unpublished fields.
                return Ok(json!({"state":"missing_fields","missing_fields":missing}));
            }
            Ok(json!({"state":"preview","step":step,"entry":entry,
            "publication":{"id":id,"revision":revision,"fields":req["fields"]}}))
        },
    )
    .optional()?
    .ok_or_else(unavailable)
}

pub(in crate::store::work) fn inspect(
    db: &Connection,
    uid: &str,
    b: &Board,
    req: &Value,
) -> Result<Value> {
    let args: &[&str] = match req["action"].as_str() {
        Some("relation.sources") => &[
            "action",
            "expected_instance",
            "relation",
            "purpose",
            "offset",
            "limit",
        ],
        Some("relation.adoption.preview") => &[
            "action",
            "expected_instance",
            "relation",
            "purpose",
            "id",
            "revision",
            "fields",
            "order_id",
            "order_version",
            "owner",
            "version",
        ],
        _ => return invalid(INVALID),
    };
    models::check_fields(req, args).map_err(|_| Error::Request(INVALID.into()))?;
    if req["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let purpose = field(req, "purpose")?;
    if !matches!(purpose, "contract" | "issue" | "development") {
        return invalid(INVALID);
    }
    let relation = field(req, "relation")?;
    let link = authorized(db, uid, relation, purpose)?;
    let mut result = if req["action"] == "relation.sources" {
        catalog(db, &link, req)?
    } else {
        preview(db, &link, b, req)?
    };
    if link["expires_ms"]
        .as_i64()
        .is_none_or(|until| until <= now_ms())
    {
        return Err(unavailable());
    }
    if result["state"] != "missing_fields" {
        result["version"] = json!(b.version);
        result["source"] = json!({
            "relation":relation,"consumer_instance":uid,"provider_instance":link["to"],
            "purpose":purpose,"module":link["module"],"applies_to":link["applies_to"],
            "expires_ms":link["expires_ms"]});
    }
    Ok(result)
}

pub(super) fn authorized(
    db: &Connection,
    uid: &str,
    relation: &str,
    purpose: &str,
) -> Result<Value> {
    let link = live(db, relation, uid).map_err(|err| match err {
        Error::Storage(_) => err,
        _ => unavailable(),
    })?;
    // Check direction before consulting the provider. Unknown, incoming,
    // inactive, expired and unauthorized links expose the same failure.
    if link["from"] != uid
        || link["id"] != relation
        || !enabled(&link, purpose)
        || !db
            .prepare(
                "SELECT 1 FROM project_links l JOIN project_instances i ON i.uid=l.provider
             JOIN projects p ON p.name=i.project JOIN work_boards b ON b.project=p.name
             WHERE l.id=? AND l.caller=? AND l.provider=? AND l.expires=?
             AND p.status='active' AND b.body->>'enabled'=1",
            )?
            .exists(params![
                relation,
                uid,
                link["to"].as_str(),
                link["expires_ms"].as_i64()
            ])?
    {
        return Err(unavailable());
    }
    Ok(link)
}
