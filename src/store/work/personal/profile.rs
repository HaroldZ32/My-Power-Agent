//! The human selects a versioned chat profile. A project appointment never
//! selects a billing source, even if the agent has exactly one seat.
use super::*;

const DEFAULT: &str = "organization";

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "chat_profiles")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE chat_profiles(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL, request_id TEXT NOT NULL UNIQUE,
        digest TEXT NOT NULL, body TEXT NOT NULL, created_ms INTEGER NOT NULL);
        CREATE INDEX chat_profile_scope ON chat_profiles(scope,seq);
        CREATE INDEX personal_unread ON personal_turns(identity,seq) WHERE seen_ms IS NULL AND status IN ('done','interrupted');
        CREATE INDEX personal_speaker ON personal_turns((body->>'$.to.id')) WHERE status='generating';")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CHAT_PROFILE_WRITER],
    )?;
    tx.commit()
}

pub(super) fn record(db: &Connection, scope: &str) -> Result<Value> {
    let r = db
        .query_row(
            "SELECT seq,body FROM chat_profiles WHERE scope=? ORDER BY seq DESC LIMIT 1",
            [scope],
            |row| {
                let mut v = stored_json(row.get(1)?)?;
                v["version"] = json!(row.get::<_, i64>(0)?);
                Ok(v)
            },
        )
        .optional()?;
    Ok(r.unwrap_or(json!({"version":0,"binding":null})))
}

pub(in crate::store::work) fn selected(
    db: &Connection,
    address: &address::Address,
) -> Result<(Value, Seat)> {
    let (version, origin, seat) = if address.id == secretary_id(db)? {
        let (version, seat) = roles::service_seat(db, "secretary")?;
        (json!(version), "secretary", seat)
    } else {
        let personal = record(db, &address.identity)?;
        let (scope, setting) = if personal["binding"].is_object() {
            ("person", personal)
        } else {
            ("default", record(db, DEFAULT)?)
        };
        if !setting["binding"].is_object() {
            return conflict("chat_profile_not_configured");
        }
        let binding = models::Binding::from_request(&setting["binding"])?;
        (setting["version"].clone(), scope, binding.resolve(db)?)
    };
    let fp_material = if origin == "secretary" {
        json!(["secretary", seat])
    } else {
        json!([version, seat])
    };
    let view = json!({"harness":seat.harness,"model":seat.model,"effort":seat.effort,
        "source":seat.source_ref.as_ref().map(|s| &s.source_id), "origin":origin,"binding":seat.profile,
        "fingerprint":sha256_hex(&fp_material.to_string()),"version":version});
    Ok((view, seat))
}

pub(in crate::store::work) fn legacy_secretary_fingerprint(
    selected: &Value,
    seat: &Seat,
) -> Option<String> {
    (selected["origin"] == "secretary")
        .then(|| sha256_hex(&json!([selected["version"], seat]).to_string()))
}

pub(in crate::store::work) fn fingerprint_matches(
    selected: &Value,
    seat: &Seat,
    candidate_fp: &str,
) -> bool {
    selected["fingerprint"].as_str() == Some(candidate_fp)
        || legacy_secretary_fingerprint(selected, seat).as_deref() == Some(candidate_fp)
}

pub(super) fn describe(db: &Connection, address: &address::Address) -> Result<Value> {
    if address.id == secretary_id(db)? {
        return match roles::service_seat(db, "secretary") {
            Ok((version, seat)) => Ok(json!({
                "state": "configured",
                "origin": "secretary",
                "inherited_from": Value::Null,
                "harness": seat.harness,
                "model": seat.model,
                "model_state": if seat.model.is_none() { "host_default" } else { "configured" },
                "effort": seat.effort,
                "profile_id": seat.profile.as_ref().map(|b| &b.profile_id),
                "revision": seat.profile.as_ref().map(|b| b.revision),
                "source_ref": seat.source_ref,
                "version": version,
            })),
            Err(e @ Error::Storage(_)) => Err(e),
            Err(_) => Ok(json!({
                "state": "unconfigured",
                "origin": "secretary",
                "inherited_from": Value::Null,
                "model_state": "unconfigured",
            })),
        };
    }
    let personal = record(db, &address.identity)?;
    let (origin, inherited_from, setting) = if personal["binding"].is_object() {
        ("person", Value::Null, personal)
    } else {
        let org = record(db, DEFAULT)?;
        if org["binding"].is_object() {
            ("organization_default", json!("organization"), org)
        } else {
            return Ok(json!({
                "state": "unconfigured",
                "origin": "none",
                "inherited_from": Value::Null,
                "model_state": "unconfigured",
            }));
        }
    };
    let binding = models::Binding::from_request(&setting["binding"])?;
    match binding.resolve(db) {
        Ok(seat) => Ok(json!({
            "state": "configured",
            "origin": origin,
            "inherited_from": inherited_from,
            "harness": seat.harness,
            "model": seat.model,
            "model_state": if seat.model.is_none() { "host_default" } else { "configured" },
            "effort": seat.effort,
            "profile_id": binding.profile_id,
            "revision": binding.revision,
            "source_ref": seat.source_ref,
            "version": setting["version"],
        })),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(e) => Ok(json!({
            "state": "unavailable",
            "origin": origin,
            "inherited_from": inherited_from,
            "model_state": "unavailable",
            "issue": e.code(),
            "profile_id": binding.profile_id,
            "revision": binding.revision,
            "version": setting["version"],
        })),
    }
}

pub(super) fn options(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "to"])?;
    let contact = peer(db, req)?;
    let directory = models::list(db, models::version(db)?)?;
    Ok(
        json!({"peer":contact,"secretary":contact.address.id==secretary_id(db)?,
        "person":record(db,&contact.address.identity)?,"default":record(db,DEFAULT)?,
        "profiles":directory["profiles"]}),
    )
}

pub(super) fn bind(db: &Connection, req: &Value) -> Result<Value> {
    save_binding(db, req, true)
}

// A new contact may inherit a pinned default. The plan was rechecked
// in this transaction. Interactive profile edits still require the head.
pub(super) fn inherit(db: &Connection, req: &Value) -> Result<Value> {
    save_binding(db, req, false)
}

fn save_binding(db: &Connection, req: &Value, require_latest: bool) -> Result<Value> {
    models::check_fields(
        req,
        &["action", "to", "scope", "version", "binding", "request_id"],
    )?;
    let key = field(req, "request_id")?;
    validate_request_id(key)?;
    let digest = sha256_hex(&req.to_string());
    if let Some((saved, seq, mut body)) = db
        .query_row(
            "SELECT digest,seq,body FROM chat_profiles WHERE request_id=?",
            [key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    stored_json(r.get(2)?)?,
                ))
            },
        )
        .optional()?
    {
        check_request_match(&saved, &digest)?;
        body["version"] = json!(seq);
        return Ok(body);
    }
    let contact = peer(db, req)?;
    let scope = match field(req, "scope")? {
        "person" if contact.address.id != secretary_id(db)? => &contact.address.identity,
        "default" => DEFAULT,
        _ => return invalid("invalid_chat_profile_scope"),
    };
    if req["version"] != record(db, scope)?["version"] {
        return conflict("chat_profile_changed");
    }
    let binding = match req.get("binding") {
        Some(Value::Null) => None,
        Some(v) => {
            models::check_fields(v, &["profile_id", "revision"])?;
            let binding = models::Binding::from_request(v)?;
            if require_latest && binding.latest(db)? != binding.revision {
                return conflict("stale_model_revision");
            }
            binding.resolve(db)?;
            Some(binding)
        }
        None => return invalid("missing_chat_profile"),
    };
    let mut body = json!({"binding":binding,"scope":req["scope"],"request_id":key});
    db.execute(
        "INSERT INTO chat_profiles(scope,request_id,digest,body,created_ms) VALUES(?,?,?,?,?)",
        params![scope, key, digest, body.to_string(), now_ms()],
    )?;
    body["version"] = json!(db.last_insert_rowid());
    Ok(body)
}

pub(in crate::store::work) fn references(
    db: &Connection,
    id: &str,
    out: &mut Vec<Value>,
) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT c.agent,p.body->>'$.binding.revision'
        FROM chat_profiles p LEFT JOIN contact_directory c ON c.identity=p.scope
        WHERE p.seq=(SELECT max(seq) FROM chat_profiles WHERE scope=p.scope)
            AND (p.scope=? OR c.agent IS NOT NULL) AND p.body->>'$.binding.profile_id'=?",
    )?;
    let rows=stmt.query_map(params![DEFAULT,id],|r|Ok(json!({"kind":"chat","agent":r.get::<_,Option<String>>(0)?,"revision":r.get::<_,i64>(1)?})))?;
    for r in rows {
        out.push(r?)
    }
    Ok(())
}
