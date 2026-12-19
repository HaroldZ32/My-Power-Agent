//! Delivery decisions share the delivery writer with the admin API. The
//! transport can request a preview or answer it. It cannot supply a plan.
use super::*;

const REVIEW_MS: i64 = 3_600_000;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "delivery_reviews")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE delivery_reviews(
          uid TEXT NOT NULL,id TEXT NOT NULL,operation_id TEXT NOT NULL,
          serial INTEGER NOT NULL,review_id TEXT NOT NULL UNIQUE,
          board_version INTEGER NOT NULL,digest TEXT NOT NULL,expires_ms INTEGER NOT NULL,
          device_id TEXT,response TEXT,PRIMARY KEY(uid,operation_id,serial),
          FOREIGN KEY(uid,id) REFERENCES delivery_orders(uid,id),
          FOREIGN KEY(operation_id) REFERENCES delivery_steps(operation_id));",
    )?;
    // A single current card makes a pre-upgrade order discoverable without
    // rerunning its adapter or inferring a decision from a past receipt.
    {
        let mut st = tx.prepare(
            "SELECT d.body FROM delivery_orders d JOIN project_instances i USING(uid)
            WHERE json_extract(d.body,'$.project')=i.project ORDER BY d.rowid",
        )?;
        for row in st.query_map([], |r| stored_json(r.get(0)?))? {
            publish(&tx, &row?, "imported")?;
        }
    }
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::DELIVERY_REVIEW_WRITER; 2],
    )?;
    tx.commit()
}

// Keep an explicit projection. A delivery order also holds authorization,
// local filesystem identities, partial uploads and internal checkpoints.
fn card(o: &Value, event: &str) -> Value {
    let mut body = json!({"id":o["id"],"event":event,"version":o["serial"],"state":o["state"],
        "method":o["method"],"revision":o["source"]["revision"],"order_id":o["source"]["order_id"],
        "destination":o["destination"],"actions":steps::remaining_actions(o),"leader":o["leader"],"executor":o["executor"],
        "step":o["step"],"attempt":o["attempt"],"reason":o["reason"],"revoked":o["revoked"]});
    let auth = &o["authorization"];
    if auth["approved_ms"].is_number() {
        body["grant"] = json!({"actions":auth["actions"],"approved_ms":auth["approved_ms"],
            "expires_ms":auth["expires_ms"],"via_device":auth["device_id"].is_string()});
    }
    let r = if o["receipt"].is_object() {
        &o["receipt"]
    } else {
        &o["pushed"]
    };
    if r.is_object() {
        body["receipt"] = json!({"digest":r["digest"],"snapshot_id":r["snapshot_id"],
            "bytes":r["bytes"],"commit":r["commit"],"target_ref":r["target_ref"],
            "reconciled":r["reconciled"],"confirmed_ms":r["confirmed_ms"],
            "pull_request":r["pull_request"]["url"],"number":r["pull_request"]["number"]});
    }
    body
}

pub(super) fn publish(db: &Connection, o: &Value, event: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO secretary_messages(project,uid,origin,kind,op,body,created_ms)
         VALUES(?,?,'delivery','delivery',?,?,?)",
        params![
            o["project"].as_str(),
            o["uid"].as_str(),
            o["operation_id"].as_str(),
            card(o, event).to_string(),
            o["updated_ms"].as_i64()
        ],
    )?;
    Ok(())
}

// The authorization is still checked at claim and at the issue fence, not
// only when a phone submits the decision.
pub(super) fn live_grant(db: &Connection, uid: &str, id: &Value) -> Result<()> {
    let live: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_devices d
           WHERE d.uid=? AND d.id=? AND expires_ms>?
             AND (SELECT count(DISTINCT value) FROM json_each(d.permissions)
                   WHERE value IN ('read','delivery_read','delivery_confirm'))=3)",
        params![uid, id.as_str(), now_ms()],
        |r| r.get(0),
    )?;
    if !live {
        return conflict("delivery_device_revoked");
    }
    Ok(())
}

pub(in crate::store::work) fn unpair(db: &Connection, uid: &str, id: &str) -> Result<bool> {
    let mut changed = false;
    for mut o in pending(db, uid)? {
        if o["authorization"]["device_id"] == id && o["revoked"].is_null() {
            revoke(db, &mut o, "system", "delivery_device_revoked", false)?;
            changed = true;
        }
    }
    Ok(changed)
}

struct Review {
    id: String,
    board_version: i64,
    digest: String,
    expires_ms: i64,
    response: Option<Value>,
}

fn existing(db: &Connection, uid: &str, req: &Value) -> Result<Option<Review>> {
    Ok(db
        .query_row(
            "SELECT review_id,board_version,digest,expires_ms,response FROM delivery_reviews
        WHERE uid=? AND operation_id=? AND serial=?",
            params![uid, field(req, "operation_id")?, req["version"].as_i64()],
            |r| {
                Ok(Review {
                    id: r.get(0)?,
                    board_version: r.get(1)?,
                    digest: r.get(2)?,
                    expires_ms: r.get(3)?,
                    response: r
                        .get::<_, Option<String>>(4)?
                        .map(stored_json)
                        .transpose()?,
                })
            },
        )
        .optional()?)
}

fn remember(
    db: &Connection,
    o: &Value,
    mut preview: Value,
    automatic: bool,
    prior: Option<Review>,
) -> Result<Value> {
    let now = now_ms();
    let (key, expiry) = if let Some(row) = prior.filter(|row| {
        row.expires_ms > now
            && preview["version"] == row.board_version
            && preview["digest"] == row.digest
            && row.response.is_none()
    }) {
        (row.id, row.expires_ms)
    } else {
        let key = mint_random_hex(16)?;
        let expires = now + REVIEW_MS;
        if db.execute("INSERT INTO delivery_reviews(uid,id,operation_id,serial,review_id,board_version,digest,expires_ms)
            VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(uid,operation_id,serial) DO UPDATE SET
                review_id=excluded.review_id,board_version=excluded.board_version,
                digest=excluded.digest,expires_ms=excluded.expires_ms
            WHERE response IS NULL",
            params![field(o,"uid")?,field(o,"id")?,field(o,"operation_id")?,o["serial"].as_i64(),
                key,preview["version"].as_i64(),field(&preview,"digest")?,expires])? != 1 {
            return conflict("delivery_review_changed");
        }
        (key, expires)
    };
    preview["review_id"] = json!(key);
    preview["expires_ms"] = json!(expiry);
    preview["board_version"] = preview["version"].take();
    preview["version"] = o["serial"].clone();
    preview["automatic"] = json!(automatic);
    preview["instance"] = o["uid"].clone();
    for k in ["method", "destination", "baseline", "step"] {
        preview[k] = o[k].clone();
    }
    Ok(preview)
}

fn decide(
    db: &Connection,
    p: &ProjectRecord,
    mut o: Value,
    review: &Review,
    req: &Value,
) -> Result<ControlOutcome> {
    let uid = field(&o, "uid")?.to_owned();
    let approve = req["approve"]
        .as_bool()
        .ok_or_else(|| Error::Request("invalid_decision".into()))?;
    let device = req["_device"].as_str();
    let project = &p.name;
    if approve {
        let checked = &req["_preview"];
        if checked["digest"] != review.digest || checked["version"] != review.board_version {
            return conflict("delivery_review_changed");
        }
        let auth = json!({"action":"delivery.authorize","id":o["id"],"operation_id":o["operation_id"],
            "serial":o["serial"],"expected_instance":uid,"digest":review.digest,"actions":checked["actions"],
            "version":review.board_version,"expires_ms":review.expires_ms,"request_id":format!("delivery-review-{}",review.id)});
        steps::inspect(db, p, &uid, &auth, Some(&checked["plan"]), device)?;
    } else {
        revoke(db, &mut o, "0", "declined", true)?;
        let mut b = Board::load(db, p)?;
        b.version += 1;
        b.save(db, project)?;
    }
    let (seq,body)=db.query_row(
        "SELECT seq,body FROM secretary_messages WHERE uid=? AND op=? AND kind='delivery' ORDER BY seq DESC LIMIT 1",
        params![uid,field(&o,"operation_id")?],|r| Ok((r.get::<_,i64>(0)?,stored_json(r.get(1)?)?))
    )?;
    let result = json!({"approved":approve,"project":project,"instance":uid,"operation_id":o["operation_id"],
        "review_id":review.id,"version":req["version"],"message_id":seq,"state":body["state"]});
    if db.execute(
        "UPDATE delivery_reviews SET response=?,device_id=? WHERE review_id=? AND response IS NULL",
        params![result.to_string(), device, review.id],
    )? != 1
    {
        return conflict("delivery_review_changed");
    }
    Ok(changed(project, result))
}

// The actor runs this twice around potentially slow filesystem or network
// work. A concurrent decision can win between the two calls, so replay is
// checked before the live serial on both paths.
pub(in crate::store::work) fn request(
    db: &Connection,
    project: &str,
    uid: &str,
    req: &Value,
) -> Result<ControlOutcome> {
    let decision = req["action"] == "delivery_decide";
    let prior = existing(db, uid, req)?;
    let answer = if decision {
        let review = prior
            .as_ref()
            .filter(|r| req["review_id"] == r.id)
            .ok_or_else(|| Error::Conflict("delivery_review_changed".into()))?;
        if let Some(result) = &review.response {
            if result["approved"] != req["approve"] {
                return conflict("delivery_decision_conflict");
            }
            return Ok(ControlOutcome::plain(result.clone()));
        }
        if review.expires_ms <= now_ms() {
            return conflict("delivery_review_expired");
        }
        Some(review)
    } else {
        None
    };
    let op = field(req, "operation_id")?;
    let id = db
        .query_row(
            "SELECT id FROM delivery_steps WHERE uid=? AND operation_id=?",
            params![uid, op],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("delivery_review_changed".into()))?;
    let o = load(db, uid, &id)?;
    if o["operation_id"] != op
        || o["serial"] != req["version"]
        || o["project"] != project
        || !matches!(
            o["state"].as_str(),
            Some("WAITING_APPROVAL" | "FAILED" | "REVOKED")
        )
    {
        return conflict("delivery_review_changed");
    }
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(db, &p)?;
    if let Some(review) = answer {
        if Some(review.board_version) != i64::try_from(b.version).ok() {
            return conflict("stale_work_version");
        }
        if req["approve"] == false {
            return decide(db, &p, o, review, req);
        }
    }
    let Some(preview) = req.get("_preview") else {
        return Ok(ControlOutcome::plain(json!({"inspect_delivery":{
            "action":"delivery.preview","id":id,"expected_instance":uid,"serial":o["serial"],"operation_id":op
        }})));
    };
    if preview["version"] != b.version
        || preview["operation_id"] != op
        || preview["serial"] != o["serial"]
    {
        return conflict("delivery_review_changed");
    }
    if let Some(review) = answer {
        decide(db, &p, o, review, req)
    } else {
        Ok(ControlOutcome::plain(remember(
            db,
            &o,
            preview.clone(),
            b.automatic,
            prior,
        )?))
    }
}
