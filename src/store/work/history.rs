//! Offline migration never makes either decision. The local operator must
//! name the exact root and project instance after inspecting the old receipts.
use super::*;

pub(super) fn decide(
    db: &Connection,
    p: &ProjectRecord,
    board: &mut Board,
    request: &Value,
) -> Result<Value> {
    let merge = request["action"] == "merge_history";
    models::check_fields(
        request,
        &[
            "action",
            "version",
            "request_id",
            "expected_instance",
            "id",
            "note",
            if merge { "into" } else { "reconciled" },
        ],
    )?;
    if p.status != "active" || migration_pending(db, &p.name)? {
        return conflict("project_not_active");
    }
    let note = field(request, "note")?;
    if note.trim().is_empty() || note.len() > 2048 {
        return invalid("history_decision_note_required");
    }
    let id = field(request, "id")?;
    let idx = board.index(id)?;
    let source = &board.orders[idx];
    let intent = board.dispatch.intent(source);
    if source.parent.is_some()
        || source.merged_into.is_some()
        || !matches!(intent, "historical" | "reconcile")
        || matches!(source.state.as_str(), "CANCELLED" | "ACCEPTED")
    {
        return conflict("not_pending_history");
    }
    // Include old hosts that started before the attempt ledger existed.
    let mut active =
        db.prepare("SELECT order_id FROM work_runs WHERE project=? AND ended_ms IS NULL")?;
    let running = active
        .query_map([&p.name], |r| r.get(0))?
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    let family = |o: &&Order| o.id == id || o.parent.as_deref() == Some(id);
    if board.orders.iter().filter(family).any(|o| {
        o.state == "RUNNING"
            || o.run.is_some()
            || o.reconciliation.is_some()
            || running.contains(&o.id)
    }) {
        return conflict("unsettled_work_attempt");
    }
    if intent == "reconcile" && (merge || request["reconciled"] != true) {
        return conflict("check_prior_receipts_before_resume");
    }
    let mut result = json!({"id":id, "previous_intent":intent});
    if merge {
        let into = field(request, "into")?;
        let survivor = &board.orders[board.index(into)?];
        if into == id
            || survivor.parent.is_some()
            || survivor.state == "CANCELLED"
            || survivor.merged_into.is_some()
        {
            return conflict("invalid_history_target");
        }
        // Do not lose a decision, break a dependency, chase chains of aliases
        // or alter the destination's scope, authority or execution state.
        if source.state != "READY"
            || source.hold
            || source.approval
            || !source.issues.is_empty()
            || !source.staffing_waits.is_empty()
            || !source.meeting_waits.is_empty()
            || source.scope_request["status"] == "pending"
            || board.orders.iter().any(|o| {
                o.merged_into.as_deref() == Some(id)
                    || ((o.parent.as_deref() == Some(id) || o.depends_on.iter().any(|d| d == id))
                        && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED"))
            })
        {
            return conflict("historical_order_in_use");
        }
        board.orders[idx].merged_into = Some(into.into());
        result["merged_into"] = json!(into);
    } else {
        board.dispatch.release(id, "resume");
        result["dispatch_intent"] = json!("execute");
    }
    board.orders[idx].version += 1;
    Ok(result)
}

#[test]
fn m76_history_requires_instance_and_reconciliation_preserves_survivor() {
    let mut s = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let uid = knowledge::uid(&s.db, &p.name).unwrap();
    let mut b = Board {
        leader: Some("8381".into()),
        ..Board::default()
    };
    b.seats.insert("8381".into(), Seat::native("pi", None));
    let mut ids = Vec::new();
    for intent in ["historical", "reconcile", "hold"] {
        let id = b
            .create(
                "0",
                &json!({"scope":"s","acceptance":"a","outcome":mint_random_hex(8).unwrap()}),
            )
            .unwrap();
        ids.push(id.clone());
        s.db.execute(
            "INSERT INTO order_dispatch(uid,order_id,intent,created_ms,updated_ms)
            VALUES(?,?,?,1,1)",
            params![uid, id, intent],
        )
        .unwrap();
    }
    s.db.execute(
        "INSERT INTO work_boards(project,body) VALUES(?,?)
        ON CONFLICT(project) DO UPDATE SET body=excluded.body",
        params![p.name, json!(b).to_string()],
    )
    .unwrap();
    let mut req = json!({"action":"merge_history","version":b.version,"id":ids[0],"into":ids[2],"note":"m","request_id":"m"});
    assert!(s.work_request("delta", "0", &req).is_err());
    req["expected_instance"] = json!(uid);
    assert!(s.work_request("delta", "8381", &req).is_err());
    let first = s.work_request("delta", "0", &req).unwrap().value;
    assert_eq!(first["merged_into"], ids[2]);
    assert_eq!(first, s.work_request("delta", "0", &req).unwrap().value);
    let b = Board::load(&s.db, &p).unwrap();
    assert_eq!(
        b.dispatch.reason(&b.orders[0]),
        Some("historical_order_merged")
    );
    assert_eq!(b.dispatch.intent(&b.orders[2]), "hold");
    for (i, success) in [(0, false), (1, true)] {
        let mut req = json!({"action":"resume","version":b.version,"expected_instance":uid,"id":ids[i],
            "note":"r","request_id":"r"});
        assert!(s.work_request("delta", "0", &req).is_err());
        req["reconciled"] = json!(true);
        assert_eq!(s.work_request("delta", "0", &req).is_ok(), success);
    }
    let b = Board::load(&s.db, &p).unwrap();
    assert_eq!(b.dispatch.intent(&b.orders[1]), "execute");
    assert_eq!(b.dispatch.intent(&b.orders[2]), "hold");
}
