//! M71 could commit the result before it updated a parked order follow-up.
//! Migrate only an outstanding, authorized local receipt. Never resume the
//! old host or use its permissions to create a new model call.
use super::*;

pub(in crate::store::work::personal) fn recover_waits(db: &Connection) -> Result<()> {
    let now = now_ms();
    let mut st = db.prepare(&format!(
        "{SELECT} WHERE status='waiting' AND body->>'$.progress.wake'='order'
         AND body->>'$.progress.wait.kind'='order' AND body->>'$.progress.wait.expires_ms'>?1
         AND body->>'$.to.identity'=identity AND body->>'order_receipt' IS NULL
         AND coalesce(body->>'cancelling',0)=0
         AND EXISTS (SELECT 1 FROM chat_requests r WHERE r.id=personal_turns.body->>'$.progress.wait.id'
             AND r.identity=personal_turns.identity AND r.session=personal_turns.body->>'session'
             AND r.kind='plan' AND r.state='done')"
    ))?;
    let parked = st
        .query_map([now], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for turn in parked {
        // An expired identity, a deleted project or an incomplete old
        // receipt cannot block upgrade or grant permission to deliver.
        match unreported(db, &turn, now) {
            Ok(Some((uid, fact))) => {
                fact.enqueue(db, &uid)?;
                db.execute(
                    "UPDATE personal_turns SET status='done',updated_ms=?,
                        body=json_remove(body,'$.progress.wake','$.progress.wait')
                        WHERE request_id=? AND status='waiting'",
                    params![now, field(&turn, "request_id")?],
                )?;
            }
            Err(Error::Storage(e)) => return Err(Error::Storage(e)),
            _ => {}
        }
    }
    Ok(())
}

fn unreported(db: &Connection, turn: &Value, now: i64) -> Result<Option<(String, Fact)>> {
    let wait = &turn["progress"]["wait"];
    let before = &wait["order"];
    let request = requests::get(db, field(wait, "id")?)?;
    let receipt = &request["receipt"];
    if turn["progress"]["protocol"] != 1
        || turn["business_reads"] != true
        || turn["model"]["origin"] != "secretary"
        || turn["to"]["role"] != "secretary"
        || wait["expires_ms"]
            .as_i64()
            .is_none_or(|expires| expires <= now)
        || request["requester"] != turn["to"]
        || request["revision"] != wait["revision"]
        || before["revision"] != wait["revision"]
        || before["request"] != request["id"]
        || receipt["confirmed"] != true
        || receipt["reconcile_required"] == true
    {
        return Ok(None);
    }
    current(db, turn)?;
    let target = &request["effect"]["target"];
    let project = field(target, "project")?;
    let uid = field(target, "instance")?;
    let result = &receipt["result"];
    let (root, version) = match result["kind"].as_str() {
        Some("goal") => (field(result, "goal")?, &result["version"]),
        Some("order") => (field(result, "order_id")?, &result["order_version"]),
        _ => return Ok(None),
    };
    if before["project"] != project
        || before["instance"] != uid
        || before["order_id"] != root
        || before["version"] != *version
        || before["status"] != result["state"]
        || matches!(
            before["status"].as_str(),
            Some("ACCEPTED" | "SUBMITTED" | "CANCELLED" | "FAILED")
        )
    {
        return Ok(None);
    }
    requests::project_ref(db, project, uid)?;
    let Some(p) = Store::query_project(db, project)?.filter(|p| p.status == "active") else {
        return Ok(None);
    };
    let board = Board::load(db, &p)?;
    if audience::access(db, uid, &p, root, &board)? != Some(Route::LocalOnly) {
        return Ok(None);
    }
    let order = &board.orders[board.index(root)?];
    let Some(fact) = reference(order).filter(|f| {
        f.root == root
            && matches!(f.kind.as_str(), SUBMITTED | FAILED)
            && version.as_u64().is_some_and(|v| v < f.version)
    }) else {
        return Ok(None);
    };
    // A second parked turn must not replay a version already reported by
    // M71. New-version duplicate receipts use the ordinary event unique key.
    let delivered = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM personal_turns WHERE identity=?1
            AND body->>'$.order_receipt.instance'=?2 AND body->>'$.order_receipt.order_id'=?3
            AND body->>'$.order_receipt.version'=?4 AND body->>'$.order_receipt.status'=?5)",
        params![
            field(&turn["to"], "identity")?,
            uid,
            root,
            i64::try_from(order.version)
                .map_err(|_| Error::Conflict("invalid_order_version".into()))?,
            order.state
        ],
        |r| r.get::<_, bool>(0),
    )?;
    Ok((!delivered).then(|| (uid.to_owned(), fact)))
}
