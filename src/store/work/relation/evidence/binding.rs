//! An adoption selects one publication and one step. Do not cache values,
//! substitute a newer version or combine projections from separate grants.
use super::*;

fn projection(
    db: &Connection,
    scope: &str,
    b: &Board,
    target: &Value,
    source: &Value,
    step: &str,
) -> Result<Value> {
    if source["kind"] != "knowledge" {
        return version::project(db, scope, step, source);
    }
    only(
        source,
        &["kind", "relation", "purpose", "id", "revision", "fields"],
    )?;
    let view = adoption::inspect(
        db,
        scope,
        b,
        &json!({
            "action":"relation.adoption.preview","expected_instance":scope,
            "version":target["version"],"order_id":target["order_id"],
            "order_version":target["order_version"],"owner":target["owner"],
            "relation":source["relation"],"purpose":source["purpose"],"id":source["id"],
            "revision":source["revision"],"fields":source["fields"]
        }),
    )?;
    if view["state"] != "preview" {
        return Err(unavailable());
    }
    Ok(view)
}

fn proof(step: &str, source: &Value, view: &Value) -> String {
    sha256_hex(&json!([step, source, view["source"], view["entry"]]).to_string())
}

pub(super) fn bind(db: &Connection, scope: &str, b: &Board, req: &Value) -> Result<String> {
    let step = step_digest(db, scope, b, req)?;
    let source = &req["source"];
    let view = projection(db, scope, b, req, source, &step)?;
    let origin = &view["source"];
    let kind = field(source, "kind")?;
    let id = field(source, "id")?;
    let (entry, revision, grant) = if kind == "knowledge" {
        (Some(id), Some(positive(source, "revision")?), None)
    } else {
        (None, None, Some(id))
    };
    let expires = positive(origin, "expires_ms")?;
    let adoption = format!("PA-{}", mint_random_hex(16)?);
    let now = now_ms();
    if expires <= now {
        return Err(unavailable());
    }
    db.execute(
        "INSERT INTO publication_adoptions(id,link,provider,consumer,kind,purpose,entry,revision,
            grant_id,order_id,order_version,step_digest,fields,proof,created_ms,expires_ms)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            adoption,
            field(origin, "relation")?,
            field(origin, "provider_instance")?,
            scope,
            kind,
            field(origin, "purpose")?,
            entry,
            revision,
            grant,
            field(req, "order_id")?,
            positive(req, "order_version")?,
            step,
            source["fields"].to_string(),
            proof(&step, source, &view),
            now,
            expires
        ],
    )?;
    Ok(adoption)
}

// Only the consumer's durable reference. A record with no permanent
// invalidation is not evidence that the current step or source is usable.
pub(super) fn status(db: &Connection, scope: &str, id: &str) -> Result<Value> {
    let (order, version, expires, invalid) = db
        .query_row(
            "SELECT order_id,order_version,expires_ms,invalid
         FROM publication_adoptions WHERE consumer=? AND id=?",
            params![scope, id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(unavailable)?;
    let (state, reason) = match invalid.as_deref() {
        Some("cancelled") => ("cancelled", None),
        Some(reason @ ("relation_revoked" | "version_revoked" | "revision_inactive")) => {
            ("needs_review", Some(reason))
        }
        Some(_) => return Err(unavailable()),
        None if expires <= now_ms() => ("needs_review", Some("expired")),
        None => ("recorded", None),
    };
    Ok(
        json!({"id":id,"order_id":order,"order_version":version,"expires_ms":expires,
        "state":state,"reason":reason}),
    )
}

pub(super) fn saved(db: &Connection, scope: &str, id: &str) -> Result<Value> {
    db.query_row(
        "SELECT link,provider,kind,purpose,entry,revision,grant_id,order_id,order_version,
                step_digest,fields,proof,expires_ms
         FROM publication_adoptions WHERE id=? AND consumer=? AND invalid IS NULL AND expires_ms>?",
        params![id, scope, now_ms()],
        |row| {
            Ok(
                json!({"relation":row.get::<_,String>(0)?,"provider":row.get::<_,String>(1)?,
            "kind":row.get::<_,String>(2)?,"purpose":row.get::<_,String>(3)?,
            "entry":row.get::<_,Option<String>>(4)?,"revision":row.get::<_,Option<i64>>(5)?,
            "grant":row.get::<_,Option<String>>(6)?,"order_id":row.get::<_,String>(7)?,
            "order_version":row.get::<_,i64>(8)?,"step":row.get::<_,String>(9)?,
            "fields":stored_json(row.get(10)?)?,"proof":row.get::<_,String>(11)?,
            "expires_ms":row.get::<_,i64>(12)?}),
            )
        },
    )
    .optional()?
    .ok_or_else(unavailable)
}

pub(super) fn knowledge_source(saved: &Value) -> Value {
    json!({"kind":"knowledge","fields":saved["fields"],"id":saved["entry"],
        "purpose":saved["purpose"],"revision":saved["revision"],"relation":saved["relation"]})
}

pub(super) fn check(db: &Connection, scope: &str, b: &Board, req: &Value) -> Result<Value> {
    let id = field(req, "id")?;
    let saved = saved(db, scope, id)?;
    let order = &b.orders[b.index(field(&saved, "order_id")?).map_err(hidden)?];
    let required = b.reviewed_binding(order, id)?;
    let version = if required {
        json!(order.version)
    } else {
        saved["order_version"].clone()
    };
    let target = json!({"expected_instance":scope,"version":b.version,"order_id":order.id,
        "order_version":version,"owner":order.owner});
    let step = if required {
        // Recheck today's authority. The immutable reference and the
        // separately reviewed semantic step were verified on board load.
        adoption::step(db, scope, b, &target).map_err(hidden)?;
        field(&saved, "step")?.to_owned()
    } else {
        step_digest(db, scope, b, &target).map_err(hidden)?
    };
    if saved["step"] != step {
        return Err(unavailable());
    }
    let kind = field(&saved, "kind")?;
    let mut source = json!({"kind":kind,"fields":saved["fields"]});
    if kind == "knowledge" {
        source = knowledge_source(&saved);
    } else {
        source["id"] = saved["grant"].clone();
    }
    if kind == "candidate" {
        source["environment"] = req["environment"].clone();
        source["input_digest"] = req["input_digest"].clone();
    } else if req.get("environment").is_some() || req.get("input_digest").is_some() {
        return invalid(INVALID);
    }
    let view = projection(db, scope, b, &target, &source, &step).map_err(hidden)?;
    let origin = &view["source"];
    if origin["provider_instance"] != saved["provider"]
        || origin["relation"] != saved["relation"]
        || origin["purpose"] != saved["purpose"]
        || origin["expires_ms"] != saved["expires_ms"]
        || saved["proof"] != proof(&step, &source, &view)
        || positive(&saved, "expires_ms")? <= now_ms()
    {
        return Err(unavailable());
    }
    Ok(
        json!({"state":"available","id":id,"kind":kind,"order_id":order.id,
        "order_version":order.version,"expires_ms":saved["expires_ms"],"entry":view["entry"]}),
    )
}
