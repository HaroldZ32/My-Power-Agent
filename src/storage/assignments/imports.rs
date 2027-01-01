//! An import has its own operation key. A chat approval can link it to
//! assignment history, but only via its original intake receipt and step.
use super::*;
use std::collections::BTreeSet;

fn disposition(row: &Value) -> Disposition {
    match (row["state"].as_str(), row["receipt"].as_i64()) {
        (Some("created"), Some(1)) if row["uid"].is_string() && row["matched"] == 1 => {
            recorded("import_receipt")
        }
        (Some("cancelled"), Some(0)) => closed("import_cancelled"),
        (Some("pending" | "initializing" | "ready"), Some(0)) => {
            reconcile("intake", "unfinished_import")
        }
        _ => reconcile("intake", "import_receipt_mismatch"),
    }
}

fn linked(db: &Connection) -> Result<BTreeSet<(String, String, String)>> {
    for table in [
        "chat_requests",
        "chat_plan_steps",
        "intake_receipts",
        "snapshot_imports",
    ] {
        if !has_table(db, table)? {
            return Ok(BTreeSet::new());
        }
    }
    // Never associate imports by path, project label or time. The historical
    // snapshot may have been superseded by a later promotion.
    let mut st=db.prepare(
        "SELECT q.id,i.uid,i.id
        FROM chat_requests q
        JOIN chat_plan_steps s ON s.request=q.id AND s.step='import'
        JOIN intake_receipts r ON r.owner='0' AND r.draft_id=q.body->>'$.import_approval.draft_id'
          AND r.request_id=q.body->>'$.import_approval.request_id'
        JOIN snapshot_imports i ON i.id=s.body->>'snapshot_id' AND i.uid=s.body->>'instance'
        WHERE q.body->>'tool'='chat_import' AND s.body->>'kind'='imported'
          AND r.reply->>'status'='imported' AND r.reply->>'draft_id'=r.draft_id
          AND r.reply->>'review_id'=q.body->>'$.import_approval.review_id'
          AND r.reply->>'instance'=i.uid AND r.reply->>'$.steps[0].action'='import'
          AND r.reply->>'$.steps[0].request_id'=r.request_id
          AND r.reply->>'$.steps[0].snapshot_id'=i.id AND r.reply->>'$.steps[0].instance'=i.uid
          AND q.receipt->>'$.completed[0].snapshot_id'=i.id AND q.receipt->>'$.completed[0].instance'=i.uid"
    )?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn bind(db: &Connection, audit: &mut Value) -> Result<()> {
    let mut snapshots = BTreeSet::new();
    for kind in ["snapshots", "projects"] {
        for row in audit[kind].as_array_mut().ok_or("missing_imports")? {
            let state = disposition(row);
            if kind == "snapshots" && state.status == "receipt_only" {
                snapshots.insert((
                    key(row, "uid")?.to_owned(),
                    key(row, "operation")?.to_owned(),
                ));
            }
            row["disposition"] = json!(state);
        }
    }
    let links = linked(db)?;
    let mut imports = BTreeMap::new();
    for step in list(audit, "steps")
        .iter()
        .filter(|s| s["step"] == "import")
    {
        imports.insert(
            key(step, "request")?.to_owned(),
            (step["uid"].clone(), step["snapshot"].clone()),
        );
    }
    for r in audit["reviews"]
        .as_array_mut()
        .ok_or("missing_reviews")?
        .iter_mut()
        .filter(|r| r["tool"] == "chat_import")
    {
        let req = key(r, "request")?.to_owned();
        if let Some((uid, id)) = imports.get(&req) {
            r["import_step"] = json!(true);
            let (Some(u), Some(i)) = (uid.as_str(), id.as_str()) else {
                continue;
            };
            r["snapshot"] = id.clone();
            if snapshots.contains(&(u.into(), i.into()))
                && links.contains(&(req, u.into(), i.into()))
                && (r["uid"].is_null() || r["uid"] == *uid)
                && approvals::approved(r)
            {
                r["import_bound"] = json!(true);
                r["uid"] = uid.clone();
            }
        }
    }
    Ok(())
}
