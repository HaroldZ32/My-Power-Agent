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
    let Some(fact) = reference(order)
        .filter(|f| f.root == root && version.as_u64().is_some_and(|v| v < f.version))
    else {
        return Ok(None);
    };
    match fact.kind.as_str() {
        SUBMITTED | FAILED => {}
        QUESTION if verified_question(db, turn, &p, &board, order)? => {}
        _ => return Ok(None),
    }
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

// A wait note alone is not a subscription. Match the original successful
// follow call and its exact baseline before restoring an unanswered question.
fn verified_question(
    db: &Connection,
    turn: &Value,
    project: &ProjectRecord,
    board: &Board,
    order: &Order,
) -> Result<bool> {
    // Board::load has already distinguished M71's implicit child waits.
    let Some(q) = order.reportable_question() else {
        return Ok(false);
    };
    if order.parent.is_some()
        || order.merged_into.is_some()
        || !board.leader(&order.owner)
        || !order.owned_by(field(&q, "asked_by")?)
        || q["version"] != order.version
        || q["question"] != order.note
    {
        return Ok(false);
    }
    let options = &q["options"];
    if options.is_null() {
        // Plain questions have no explicit choices to distinguish them
        // from a yield to an internal prerequisite.
        if board.dispatch.paused()
            || !board.dispatch.permits(order)
            || !board.blockers(order, project).is_empty()
            || order.integration.as_ref().is_some_and(|g| {
                matches!(
                    g["state"].as_str(),
                    Some("queued" | "building" | "conflict")
                )
            })
        {
            return Ok(false);
        }
    } else if questions::options(&options["choices"], options)? != *options {
        return Ok(false);
    }
    let wait = &turn["progress"]["wait"];
    let call: Option<Value> = db
        .query_row(
            "SELECT result FROM chat_calls WHERE id=? AND turn=? AND session=?
         AND tool='chat_follow' AND args->>'action'='status' AND args->>'request'=?
         AND json_type(args,'$.wait_for_change')='true' AND result->>'state'='waiting_for_order'",
            params![
                turn["progress"]["reference"].as_str(),
                field(turn, "request_id")?,
                field(turn, "session")?,
                field(wait, "id")?
            ],
            |r| stored_json(r.get(0)?),
        )
        .optional()?;
    Ok(call.is_some_and(|r| {
        r["request"] == wait["id"]
            && r["revision"] == wait["revision"]
            && r["order"] == wait["order"]
    }))
}

#[test]
fn v25_legacy_question_requires_the_same_follow_call_and_a_current_user_decision() {
    let mut s = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let mut b = Board {
        leader: Some("8381".into()),
        ..Board::default()
    };
    b.seats.insert("8381".into(), Seat::native("pi", None));
    let id = b
        .create(
            "0",
            &json!({"outcome":"Check","scope":"src","acceptance":"Verified"}),
        )
        .unwrap();
    let before = json!({"order_id":id,"version":1,"status":"READY"});
    let turn = json!({"request_id":"follow","session":"original","progress":{"reference":"call",
        "wait":{"id":"plan","revision":1,"order":before}}});
    let result = json!({"state":"waiting_for_order","request":"plan","revision":1,"order":before});
    s.db.execute(
        "INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
         VALUES('call','original','follow','chat_follow','local',?,?,1)",
        params![
            json!({"action":"status","request":"plan","wait_for_change":true}).to_string(),
            result.to_string()
        ],
    )
    .unwrap();
    let check = |board: &Board, t: &Value| {
        verified_question(&s.db, t, &project, board, &board.orders[0]).unwrap()
    };
    let root = &mut b.orders[0];
    root.state = "WAITING".into();
    root.version += 1;
    root.note = "Which format?".into();
    root.reconcile_question(false);
    assert!(check(&b, &turn));
    for cause in [
        "dependency",
        "integration",
        "hold",
        "identity",
        "new_version",
    ] {
        let mut locked = b.clone();
        let o = &mut locked.orders[0];
        match cause {
            "dependency" => o.depends_on.push("missing".into()),
            "integration" => o.integration = Some(json!({"state":"queued"})),
            "hold" => o.hold = true,
            "identity" => o.owner_verified = false,
            _ => o.version += 1,
        }
        assert!(!check(&locked, &turn), "{cause}");
    }
    b.orders[0]
        .attach_options(&json!({"options":["JSON","CSV"],"recommended":1}))
        .unwrap();
    assert!(check(&b, &turn));
    for change in [
        "/request_id",
        "/session",
        "/progress/reference",
        "/progress/wait/order/order_id",
    ] {
        let mut other = turn.clone();
        *other.pointer_mut(change).unwrap() = json!("other");
        assert!(!check(&b, &other), "{change}");
    }
}
