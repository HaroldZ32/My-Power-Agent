//! Local intake drafts never participate in a device conversation. A
//! reservation pins one snapshot operation across a crash or lost reply.
use super::*;

pub(in crate::store) fn initialize_drafts(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "intake_drafts")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE intake_drafts(
        id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL, updated_ms INTEGER NOT NULL);
        CREATE INDEX intake_recent ON intake_drafts(owner,updated_ms DESC,id);
        CREATE UNIQUE INDEX intake_pending ON intake_drafts(owner,json_extract(body,'$.pending.request.request_id'));
        CREATE TABLE intake_receipts(
        owner TEXT NOT NULL,request_id TEXT NOT NULL,digest TEXT NOT NULL,
        draft_id TEXT NOT NULL REFERENCES intake_drafts(id),reply TEXT NOT NULL,created_ms INTEGER NOT NULL,
        PRIMARY KEY(owner,request_id));")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::INTAKE_WRITER],
    )?;
    tx.commit()
}

pub(super) fn load(tx: &Connection, id: &str) -> Result<Value> {
    decode(
        tx.query_row(
            "SELECT body FROM intake_drafts WHERE owner='0' AND id=?",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound("intake_draft_not_found".into()))?,
    )
}

pub(super) fn save(tx: &Transaction<'_>, d: &Value) -> Result<()> {
    tx.execute("INSERT INTO intake_drafts VALUES(?1,'0',?2,?3)
        ON CONFLICT(id) DO UPDATE SET body=excluded.body, updated_ms=excluded.updated_ms WHERE owner='0'",
        params![field(d,"draft_id")?,d.to_string(),now_ms()])?;
    Ok(())
}

fn event(value: Value) -> ControlOutcome {
    let mut out = ControlOutcome::plain(value);
    out.events.push(StoreEvent {
        kind: "secretary_changed".into(),
        project_name: String::new(),
        agent_id: None,
        payload: json!({}),
    });
    out
}

fn replay(tx: &Connection, r: &Value) -> Result<Option<Value>> {
    let k = field(r, "request_id")?;
    validate_request_id(k)?;
    let entry: Option<(String, String)> = tx
        .query_row(
            "SELECT digest,reply FROM intake_receipts WHERE owner='0' AND request_id=?",
            [k],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((digest, value)) = entry {
        check_request_match(&digest, &sha256_hex(&r.to_string()))?;
        let cached: Value = decode(value)?;
        if let Some(uid) = cached["instance"].as_str() {
            if knowledge::uid(tx, field(&cached, "project")?)? != uid {
                return conflict("stale_project_instance");
            }
        }
        return Ok(Some(cached));
    }
    Ok(None)
}

fn record(tx: &Transaction<'_>, r: &Value, d: &Value) -> Result<ControlOutcome> {
    save(tx, d)?;
    tx.execute(
        "INSERT INTO intake_receipts VALUES('0',?,?,?,?,?)",
        params![
            field(r, "request_id")?,
            sha256_hex(&r.to_string()),
            field(d, "draft_id")?,
            d.to_string(),
            now_ms()
        ],
    )?;
    Ok(event(json!({"reply":d})))
}

fn recent(tx: &Connection) -> Result<Value> {
    let mut stmt = tx.prepare(
        "SELECT id,json_extract(body,'$.project'),json_extract(body,'$.next'),
        json_extract(body,'$.status'),json_extract(body,'$.revision'),updated_ms
        FROM intake_drafts WHERE owner='0' ORDER BY updated_ms DESC, id LIMIT 128",
    )?;
    let rows=stmt.query_map([],|r|Ok(json!({"draft_id":r.get::<_,String>(0)?,"project":r.get::<_,Option<String>>(1)?,
        "next":r.get::<_,String>(2)?,"status":r.get::<_,String>(3)?,"revision":r.get::<_,i64>(4)?,"updated_ms":r.get::<_,i64>(5)?})))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"drafts":rows}))
}

fn complete(tx: &Transaction<'_>, d: &mut Value) -> Result<Option<ControlOutcome>> {
    let project = field(d, "project")?;
    let pending = &d["pending"];
    let Some(digest) = pending["digest"].as_str() else {
        return Ok(None);
    };
    let key = field(pending, "key")?;
    let input = crate::snapshot::import_input(
        project,
        Path::new(field(d, "location")?),
        d["source"]["commit"].as_str(),
        digest,
    );
    // Public imports can alias equal inputs under another request ID.
    // Require the original baseline operation, not just an alias.
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT i.uid,i.id FROM snapshot_imports i
        JOIN snapshot_import_requests r ON i.name=r.name AND i.id=r.id
        JOIN snapshot_operations o ON i.uid=o.uid AND i.id=o.id
        WHERE i.name=? AND i.input=? AND r.request_id=? AND o.request_id=? AND i.state='created'",
            params![project, input, key, format!("baseline:{key}")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((uid, id)) = row else {
        return Ok(None);
    };
    if knowledge::uid(tx, project)? != uid {
        return conflict("stale_project_instance");
    }
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::Conflict("stale_project_instance".into()))?;
    let b = Board::load(tx, &p)?;
    let r = pending["request"].clone();
    let step = json!({"action":"import","request_id":r["request_id"],"instance":uid,"snapshot_id":id,"digest":digest,
        "created_directory":d["source"]["kind"]=="new"});
    d["steps"].as_array_mut().unwrap().push(step);
    d["instance"] = json!(uid);
    d["expected_version"] = json!(b.version);
    d["revision"] = json!(d["revision"].as_u64().unwrap() + 1);
    d["status"] = json!("imported");
    d["next"] = json!(if d["goal"].is_string() {
        "team"
    } else {
        "done"
    });
    d.as_object_mut().unwrap().remove("pending");
    record(tx, &r, d).map(Some)
}

pub(super) fn bump(d: &mut Value, r: &Value) -> Result<()> {
    if d["revision"] != r["revision"] {
        return conflict("stale_draft_revision");
    }
    if d["status"] == "cancelled" {
        return conflict("intake_cancelled");
    }
    d["revision"] = json!(d["revision"].as_u64().unwrap() + 1);
    Ok(())
}

fn reply(value: Value) -> Result<ControlOutcome> {
    Ok(ControlOutcome::plain(json!({"reply":value})))
}

pub(super) fn handle(
    tx: &Transaction<'_>,
    service: &Service,
    req: &Value,
) -> Result<ControlOutcome> {
    let r = &req["input"];
    let step = field(r, "step")?;
    if step == "list" {
        return reply(recent(tx)?);
    }
    if step != "get" {
        if let Some(v) = replay(tx, r)? {
            return reply(v);
        }
        let reserved: Option<String>=tx.query_row("SELECT id FROM intake_drafts WHERE owner='0' AND json_extract(body,'$.pending.request.request_id')=?",
            [field(r,"request_id")?],|row|row.get(0)).optional()?;
        if reserved.is_some() && (r["draft_id"] != json!(reserved) || step != "approve") {
            return conflict("request_id_conflict");
        }
    }
    let mut d = if step == "start" {
        json!({"owner":"0","draft_id":mint_random_hex(16)?,"revision":1,"original_request":r["request_id"],
            "text":r["text"],"write_paths":[],"steps":[],"members":[]})
    } else {
        load(tx, field(r, "draft_id")?)?
    };
    if d["pending"].is_object() {
        if let Some(out) = complete(tx, &mut d)? {
            if step == "get" || d["steps"][0]["request_id"] == r["request_id"] {
                if step != "get" {
                    replay(tx, r)?;
                }
                return Ok(out);
            }
            return conflict("stale_draft_revision");
        }
        let key = field(&d["pending"], "key")?;
        let pending: Option<String> = tx
            .query_row(
                "SELECT i.id FROM snapshot_imports i
            JOIN snapshot_operations o ON i.uid=o.uid AND i.id=o.id
            WHERE i.name=? AND o.request_id=? AND i.state='pending'",
                params![field(&d, "project")?, format!("baseline:{key}")],
                |row| row.get(0),
            )
            .optional()?;
        if step == "approve" {
            check_request_match(&d["pending"]["request"], r)?;
            if d["policy_version"] != service.version {
                return conflict("stale_secretary_policy");
            }
            if req["phase"] == "finish" {
                return conflict("intake_receipt_mismatch");
            }
            if req["phase"] == "prepared" {
                d["pending"]["directory_id"] = json!(field(req, "directory_id")?);
                save(tx, &d)?;
                return reply(d);
            }
            // Until the snapshot ledger has reserved the import we must
            // repeat the same source and name checks after a restart.
            if pending.is_none() && req["phase"] != "directory" {
                project_imports::available(tx, field(&d, "project")?, field(&d, "location")?)?;
                if !d["pending"]["directory_id"].is_string() {
                    if req["phase"] == "check" {
                        return Ok(ControlOutcome::plain(json!({"preview":d})));
                    }
                    if d["source"] != req["source"] {
                        return conflict("intake_source_changed");
                    }
                }
            }
            if req["phase"] == "directory" {
                d["pending"]["digest"] = json!(field(req, "digest")?);
                d["created_directory"] = json!(true);
                save(tx, &d)?;
            }
            return Ok(ControlOutcome::plain(json!({"work":d})));
        }
        if step != "get" {
            if let Some(id) = pending {
                if step != "cancel" {
                    return conflict("intake_import_in_flight");
                }
                snapshots::cancel_import(tx, field(&d, "project")?, &id)?;
            }
            let mut abandoned = d.clone();
            let pending = abandoned
                .as_object_mut()
                .unwrap()
                .remove("pending")
                .unwrap();
            abandoned["status"] = json!("abandoned");
            abandoned["next"] = json!("stop");
            record(tx, &pending["request"], &abandoned)?;
            d.as_object_mut().unwrap().remove("pending");
        }
    }
    if step == "get" {
        if let Some(uid) = d["instance"].as_str() {
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_instances WHERE project=? AND uid=?)",
                params![field(&d, "project")?, uid],
                |row| row.get::<_, bool>(0),
            )? {
                d["status"] = json!("stale");
                d["next"] = json!("stop");
            }
        }
        return reply(d);
    }
    if step == "cancel" {
        if d["status"] == "ordered" {
            return conflict("intake_already_completed");
        }
        bump(&mut d, r)?;
        d["status"] = json!("cancelled");
        d["next"] = json!("done");
        return record(tx, r, &d);
    }
    if !d["instance"].is_null() {
        return conflict("intake_already_imported");
    }
    if step == "approve" {
        if d["revision"] != r["revision"]
            || d["status"] != "review"
            || d["review_id"] != r["review_id"]
        {
            return conflict("stale_intake_review");
        }
        if d["policy_version"] != service.version {
            return conflict("stale_secretary_policy");
        }
        project_imports::available(tx, field(&d, "project")?, field(&d, "location")?)?;
        if req["phase"] != "reserve" {
            return Ok(ControlOutcome::plain(json!({"preview":d})));
        }
        if d["source"] != req["source"] {
            return conflict("intake_source_changed");
        }
        d["pending"] = json!({"request":r,"key":format!("internal:secretary:intake:{}",mint_random_hex(16)?),
            "digest":d["source"]["digest"]});
        bump(&mut d, r)?;
        d["status"] = json!("importing");
        d["next"] = json!("resume");
        save(tx, &d)?;
        return Ok(event(json!({"work":d})));
    }
    if step == "edit" {
        bump(&mut d, r)?;
    }
    if !matches!(step, "start" | "edit") {
        return invalid("invalid_intake_step");
    }
    for k in ["project", "location", "goal", "acceptance", "write_paths"] {
        if !r[k].is_null() {
            d[k] = r[k].clone();
        }
    }
    d["policy_version"] = json!(service.version);
    d.as_object_mut().unwrap().remove("review_id");
    d["source"] = Value::Null;
    let missing = if !d["project"].is_string() {
        Some("project")
    } else if !d["location"].is_string() {
        Some("location")
    } else {
        None
    };
    if let Some(k) = missing {
        d["next"] = json!(k);
        d["status"] = json!("clarify");
    } else {
        if req["phase"] != "save" {
            return Ok(ControlOutcome::plain(json!({"preview":d})));
        }
        d["source"] = req["source"].clone();
        d["location"] = d["source"]["location"].clone();
        if d["source"]["kind"] != "new" && !d["source"]["digest"].is_string() {
            d["status"] = json!("blocked");
            d["next"] = json!("source");
        } else {
            d["status"] = json!("review");
            d["next"] = json!("approve");
            d["review_id"] = json!(sha256_hex(&d.to_string()));
        }
    }
    record(tx, r, &d)
}
