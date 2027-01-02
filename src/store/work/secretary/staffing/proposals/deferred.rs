//! A parked draft remains owned by user 0 and bound to the original project
//! incarnation. The active slot and its receipts retain their v0.7 schema.
//! An older writer cannot overwrite a parked draft when editing the active one.
use super::*;

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS secretary_deferred_drafts(
         uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
         owner TEXT NOT NULL, id TEXT NOT NULL, revision INTEGER NOT NULL,
         body TEXT NOT NULL, updated_ms INTEGER NOT NULL, PRIMARY KEY(uid,owner,id));
         CREATE INDEX IF NOT EXISTS secretary_deferred_order
         ON secretary_deferred_drafts(uid,owner,updated_ms DESC,id);",
    )
}

pub(super) fn list(db: &Connection, uid: &str, input: &Value, current: &Value) -> Result<Value> {
    let total: i64 = db.query_row(
        "SELECT count(*) FROM secretary_deferred_drafts WHERE uid=? AND owner='0'",
        [uid],
        |r| r.get(0),
    )?;
    let offset = input.get("offset").map_or(Ok(0), |v| {
        integer(Some(v), 0, total, "invalid_draft_offset")
    })?;
    let mut q = db.prepare(
        "SELECT id,revision,updated_ms,substr(body->>'original',1,160),
         body->>'status',coalesce(body->>'origin','local'),json_array_length(body,'$.steps')
         FROM secretary_deferred_drafts WHERE uid=? AND owner='0'
         ORDER BY updated_ms DESC,id LIMIT 6 OFFSET ?",
    )?;
    let items = q
        .query_map(params![uid, offset], |row| {
            Ok(json!({
                "draft_id":row.get::<_,String>(0)?,"revision":row.get::<_,i64>(1)?,
                "deferred_ms":row.get::<_,i64>(2)?,"original":row.get::<_,String>(3)?,
                "previous_status":row.get::<_,String>(4)?,"origin":row.get::<_,String>(5)?,
                "completed_steps":row.get::<_,Option<i64>>(6)?,"status":"deferred"
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = offset + items.len() as i64;
    let selected = active(current)
        .then(|| json!({"draft_id":current["draft_id"],"revision":current["revision"]}));
    Ok(
        json!({"project":input["project"],"instance":uid,"status":"drafts","current":selected,
        "offset":offset,"total":total,"items":items,"next":(next<total).then_some(next)}),
    )
}

pub(super) fn park(tx: &Transaction<'_>, uid: &str, current: &Value) -> Result<()> {
    if !active(current) {
        return conflict("stale_draft_revision");
    }
    if current["operation"]["plan"]["kind"] == "people" {
        let key = format!(
            "manual:{uid}:{}",
            field(&current["operation"]["plan"], "agent")?
        );
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_plan_steps WHERE request=?)",
            [key],
            |r| r.get::<_, bool>(0),
        )? {
            // An interrupted issuance must finish with its original step keys.
            return conflict("resume_partial_staffing_first");
        }
    }
    let id = field(current, "draft_id")?;
    let revision = current["revision"].as_i64();
    let moved = tx.execute(
        "INSERT INTO secretary_deferred_drafts(uid,owner,id,revision,body,updated_ms)
         SELECT uid,owner,id,revision,body,? FROM secretary_drafts
         WHERE uid=? AND owner='0' AND id=? AND revision=?",
        params![now_ms(), uid, id, revision],
    )?;
    if moved != 1 {
        return conflict("stale_draft_revision");
    }
    tx.execute(
        "DELETE FROM secretary_drafts WHERE uid=? AND owner='0' AND id=? AND revision=?",
        params![uid, id, revision],
    )?;
    Ok(())
}

// Fetch without moving either row. The preview may need to release the DB
// lock to discover models. Only swap after successful validation.
pub(super) fn selected(db: &Connection, uid: &str, input: &Value) -> Result<Value> {
    let key = params![
        uid,
        field(input, "selected_id")?,
        input["selected_revision"].as_i64()
    ];
    let raw: String = db
        .query_row(
            "SELECT body FROM secretary_deferred_drafts
         WHERE uid=? AND owner='0' AND id=? AND revision=?",
            key,
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("stale_draft_revision".into()))?;
    let d: Value = decode(raw)?;
    if !active(&d)
        || d["draft_id"] != input["selected_id"]
        || d["revision"] != input["selected_revision"]
        || d["owner"] != "0"
        || d["instance"] != uid
        || d["project"] != input["project"]
    {
        return conflict("stale_draft_revision");
    }
    Ok(d)
}

pub(super) fn activate(
    tx: &Transaction<'_>,
    uid: &str,
    input: &Value,
    current: &Value,
) -> Result<()> {
    if active(current) {
        park(tx, uid, current)?;
    }
    if input["step"] == "select" {
        let removed = tx.execute(
            "DELETE FROM secretary_deferred_drafts
             WHERE uid=? AND owner='0' AND id=? AND revision=?",
            params![
                uid,
                field(input, "selected_id")?,
                input["selected_revision"].as_i64()
            ],
        )?;
        if removed != 1 {
            return conflict("stale_draft_revision");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ControlCommand, WorkCommand};

    fn request(store: &mut Store, mut input: Value) -> Result<Value> {
        input["action"] = json!("draft");
        input["project"] = json!("demo");
        input["expected_instance"] = json!(knowledge::uid(&store.db, "demo")?);
        store
            .execute_control(ControlCommand::Work(WorkCommand::Secretary {
                request: json!({"action":"staffing","input":input,"installed":["codex","pi"]}),
            }))
            .map(|out| out.value)
    }

    fn writer(store: &Store) -> i64 {
        store
            .db
            .query_row(
                "SELECT min_writer FROM mpa_format WHERE slot=1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn writer_54_preserves_one_legacy_draft_and_its_receipt_without_the_optional_table() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Store::open(&dir.path().join("queue.db"), 16, Default::default()).unwrap();
        let mut store = open();
        store
            .execute_control(ControlCommand::CreateProject {
                name: "demo".into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        // Recreate the v0.7 writer-54 schema in this disposable database.
        store
            .db
            .execute_batch(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/remove-writer-68.sql"
            )))
            .unwrap();
        store
            .db
            .execute_batch(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/remove-writer-67.sql"
            )))
            .unwrap();
        store
            .db
            .execute_batch(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/remove-writer-66.sql"
            )))
            .unwrap();
        store
            .db
            .execute_batch(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/remove-writer-65.sql"
            )))
            .unwrap();
        store
            .db
            .execute_batch(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/remove-writer-64.sql"
            )))
            .unwrap();
        store
            .db
            .execute_batch(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/remove-writer-61.sql"
            )))
            .unwrap();
        store
            .db
            .execute_batch(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/remove-writer-60.sql"
            )))
            .unwrap();
        store
            .db
            .execute("DROP TABLE dispatch_call_items", [])
            .unwrap();
        for table in database::dispatch::TABLES.iter().rev() {
            store
                .db
                .execute(&format!("DROP TABLE {table}"), [])
                .unwrap();
        }
        store
            .db
            .execute_batch("DROP TABLE direct_reply_scopes; DROP TABLE secretary_deferred_drafts; DROP TABLE chat_progress_facts; UPDATE mpa_format SET min_writer=54")
            .unwrap();
        assert_eq!(writer(&store), 54);
        let edit = json!({"step":"edit","text":"opaque","intent":{"count":1,"leader":true,"harness":"codex"},"request_id":"original"});
        let old = request(&mut store, edit).unwrap();
        let uid = knowledge::uid(&store.db, "demo").unwrap();
        let original = load(&store.db, &uid).unwrap();
        // Preserve a writer-54 text-only request digest. New text-only
        // requests are rejected, but exact historical replays still work.
        let edit = json!({"action":"draft","project":"demo","expected_instance":uid,"step":"edit","request_id":"original","text":"opaque"});
        let digest = sha256_hex(&edit.to_string());
        assert_eq!(store.db.execute("UPDATE secretary_draft_receipts SET digest=? WHERE uid=? AND owner='0' AND request_id='original'",params![digest,uid]).unwrap(),1);
        drop(store);
        let mut store = open();
        assert_eq!(writer(&store), database::MAILBOX_WRITER);
        assert_eq!(request(&mut store, json!({"step":"current"})).unwrap(), old);
        assert_eq!(
            request(&mut store, json!({"step":"list"})).unwrap()["total"],
            0
        );
        assert_eq!(load(&store.db, &uid).unwrap(), original);
        let parked = json!({"step":"defer","request_id":"defer","draft_id":old["draft_id"],"revision":old["revision"]});
        let receipt = request(&mut store, parked.clone()).unwrap();
        drop(store);
        let mut store = open();
        assert_eq!(request(&mut store, parked).unwrap(), receipt);
        assert_eq!(request(&mut store, edit).unwrap(), old);
        assert!(request(&mut store, json!({"step":"current"}))
            .unwrap()
            .is_null());
        assert_eq!(
            request(&mut store, json!({"step":"list"})).unwrap()["total"],
            1
        );
        let select = json!({"project":"demo","step":"select","selected_id":old["draft_id"],"selected_revision":old["revision"],"request_id":"resume"});
        assert_eq!(selected(&store.db, &uid, &select).unwrap(), original);
        let fresh = request(&mut store, select.clone()).unwrap();
        assert_eq!(fresh["draft_id"], old["draft_id"]);
        assert_ne!(fresh["revision"], old["revision"]);
        assert_eq!(request(&mut store, select).unwrap(), fresh);
        assert_eq!(
            request(&mut store, json!({"step":"list"})).unwrap()["total"],
            0
        );
        assert_eq!(writer(&store), database::MAILBOX_WRITER);
    }

    #[test]
    fn stale_selection_and_failed_new_draft_do_not_displace_the_focused_draft() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("queue.db"), 16, Default::default()).unwrap();
        store
            .execute_control(ControlCommand::CreateProject {
                name: "demo".into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        let intent = json!({"count":1,"leader":true,"harness":"codex"});
        let mut current = request(
            &mut store,
            json!({"step":"edit","request_id":"one","text":"opaque","intent":intent}),
        )
        .unwrap();
        for i in 0..7 {
            current=request(&mut store,json!({"step":"new","draft_id":current["draft_id"],"revision":current["revision"],"request_id":format!("new-{i}"),"text":"opaque","intent":intent})).unwrap();
        }
        let page = request(&mut store, json!({"step":"list"})).unwrap();
        assert_eq!(page["next"], 6);
        assert_eq!(page["total"], 7);
        let last = request(&mut store, json!({"step":"list","offset":page["next"]})).unwrap();
        assert_eq!(rows(&last["items"]).len(), 1);
        assert!(last["next"].is_null());
        let item = &last["items"][0];
        let mut stale = json!({"step":"select","request_id":"choose","selected_id":item["draft_id"],
            "selected_revision":item["revision"],"draft_id":current["draft_id"],"revision":current["revision"]});
        stale["selected_revision"] = json!(99);
        assert_eq!(
            request(&mut store, stale).unwrap_err().code(),
            "stale_draft_revision"
        );
        let invalid = json!({"step":"new","draft_id":current["draft_id"],"revision":current["revision"],"request_id":"not-an-edit","text":"opaque"});
        assert_eq!(
            request(&mut store, invalid).unwrap_err().code(),
            "structured_draft_required"
        );
        assert_eq!(request(&mut store, json!({"step":"list"})).unwrap(), page);
        assert_eq!(
            request(&mut store, json!({"step":"current"})).unwrap(),
            current
        );
    }
}
