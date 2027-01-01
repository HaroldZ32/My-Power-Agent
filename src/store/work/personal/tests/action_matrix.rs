//! Run by the opt-in V12 runner against isolated SQLite backups. Never start
//! workers, open external destinations or execute a plan in a copied lab.
use super::*;
use crate::control_plane::ControlPlaneHandle;
mod v26;

pub(super) fn check_pending(db: &mut Connection, r: &Value) -> &'static str {
    let mut approve = json!({"action":"personal.decide","decision":"approve",
        "id":r["id"],"revision":r["revision"],"review_id":r["review_id"]});
    if r["tool"] == "chat_staffing" && r["format"] == crate::secretary::staffing_protocol::FORMAT {
        // Present only the standalone seat format we inspected. Manager
        // proposals need a separate, explicit decision for every seat.
        assert_ne!(r["manager_proposal"], true);
        assert_eq!(r["effect"]["format"], r["format"]);
        assert_eq!(r["draft_ref"], r["effect"]["draft_ref"]);
        assert_eq!(r["draft_revision"], r["effect"]["draft_revision"]);
        approve["presented_format"] = json!(crate::secretary::staffing_protocol::FORMAT);
    }
    if r["tool"] == "chat_project" && r["assignment_ref"].is_string() {
        approve["presented_format"] = json!(crate::secretary::ASSIGNMENT_PROJECT_FORMAT);
        if r["effect"]["board_mode"] == "optional" {
            approve["enable_board"] = json!(true);
        }
    }
    if r["effect"]["secretary_direct"] == true && r["effect"]["bypassed_manager"].is_string() {
        assert_eq!(
            r["effect"]["direct_format"],
            crate::secretary::DIRECT_REVIEW_FORMAT
        );
        approve["presented_format"] = json!(crate::secretary::DIRECT_REVIEW_FORMAT);
    }
    if r["effect"]["share_project"] == true {
        approve["share_project"] = json!(true);
    }
    let id = r["id"].as_str().unwrap();
    // The service switch and the MCP catalog must agree for this exact plan.
    // Pass the settings directly, without changing the test process environment.
    for (plans, tools) in [(false, true), (true, false)] {
        let available = catalog::personal_chat_tools("personal_secretary", tools, plans);
        assert!(!available.iter().any(|schema| schema["name"] == r["tool"]));
        assert_eq!(
            ControlPlaneHandle::check_plan_decision(&approve, plans, tools)
                .unwrap_err()
                .code(),
            "chat_plans_disabled"
        );
    }
    ControlPlaneHandle::check_plan_decision(&approve, true, true).unwrap();
    // A denial only proves anything if the unaltered review was actionable.
    let tx = db.transaction().unwrap();
    let changes = tx.total_changes();
    let valid = approve_tx(&tx, &approve).unwrap().value;
    if r["tool"] == "chat_inquiry" && valid["state"] == "obsolete" {
        assert_eq!(valid["reason"], "project_facts_changed");
        tx.rollback().unwrap();
        return "invalidated";
    }
    let immediate = r["dispatch_protocol"] == 2 && r["reviewed_operation"] != true;
    if immediate && r["effect"]["input"]["action"] == "version.promote" {
        // This copy has no snapshot store. A valid first approval must request
        // the exact byte check and leave the decision to the live service.
        assert_eq!(r["tool"], "chat_goal");
        assert_eq!(r["existing_goal"], true);
        assert_eq!(r["effect"]["action"], "accept");
        let target = &r["effect"]["target"];
        let input = &r["effect"]["input"];
        let group = &r["effect"]["order"]["group"];
        assert_eq!(input["expected_instance"], target["instance"]);
        assert_eq!(input["snapshot_id"], group["snapshot_id"]);
        assert_eq!(input["verification_run"], group["verification"]["run"]);
        assert_eq!(
            valid,
            json!({"verify_submission":{
                "project":field(target, "project").unwrap(),
                "instance":field(target, "instance").unwrap(),
                "from":field(&target["baseline"], "snapshot_id").unwrap(),
                "to":field(group, "snapshot_id").unwrap()
            }})
        );
        assert_eq!(tx.total_changes(), changes);
        assert_eq!(requests::get(&tx, id).unwrap(), *r);
    } else if immediate {
        assert_eq!(requests::get(&tx, id).unwrap()["state"], "done");
        assert_eq!(valid["operation_id"], r["operation_id"]);
    } else {
        assert_eq!(valid["state"], "executing");
    }
    tx.rollback().unwrap();

    for (key, value, error) in [
        (
            "revision",
            json!(-1),
            if immediate {
                "stale_review"
            } else {
                "stale_chat_request"
            },
        ),
        ("review_id", json!("unrelated"), "stale_review"),
    ] {
        let mut stale = approve.clone();
        stale[key] = value;
        let tx = db.transaction().unwrap();
        assert_eq!(approve_tx(&tx, &stale).err().unwrap().code(), error);
        assert_eq!(requests::get(&tx, id).unwrap(), *r);
        tx.rollback().unwrap();
    }

    let tx = db.transaction().unwrap();
    let deny =
        json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],"decision":"deny"});
    let denied = requests::decide(&tx, &deny).unwrap();
    assert_eq!(denied["state"], "denied");
    assert!(approve_tx(&tx, &approve).is_err());
    let replay = requests::decide(&tx, &deny).unwrap();
    assert_eq!(replay["replay"], true);
    assert_eq!(replay["state"], "denied");
    assert_eq!(requests::get(&tx, id).unwrap()["receipt"], denied);
    tx.rollback().unwrap();

    let tx = db.transaction().unwrap();
    requests::revoke(
        &tx,
        &json!({"action":"personal.revoke","session":r["session"]}),
    )
    .unwrap();
    assert_eq!(requests::get(&tx, id).unwrap()["state"], "revoked");
    let code = approve_tx(&tx, &approve).err().unwrap().code().to_owned();
    if r["dispatch_protocol"] != 2 {
        assert_eq!(code, "inactive_chat_request");
    }
    assert_eq!(requests::get(&tx, id).unwrap()["state"], "revoked");
    tx.rollback().unwrap();

    crate::store::test_clock::at(r["expires_ms"].as_i64().unwrap() + 1, || {
        let tx = db.transaction().unwrap();
        requests::expire(&tx).unwrap();
        assert_eq!(requests::get(&tx, id).unwrap()["state"], "expired");
        assert!(approve_tx(&tx, &approve).is_err());
        tx.rollback().unwrap();
    });
    assert_eq!(requests::get(db, id).unwrap(), *r);
    "review"
}

#[test]
#[ignore = "requires a disposable review snapshot from tests/e2e/action_matrix.py"]
fn snapshot_review() {
    let dir = std::env::var_os("MPA_V12_SNAPSHOT").unwrap();
    let root = Path::new(&dir);
    let mut db = Connection::open_with_flags(
        root.join("copy.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    // Connection-local views are not part of SQLite backup. These labs have
    // managed contacts only, with no external roster file.
    db.execute_batch(
        "CREATE TEMP VIEW contact_directory AS
        SELECT agent,identity,display_name FROM main.person_profiles;",
    )
    .unwrap();
    let ids: Vec<String> =
        serde_json::from_slice(&std::fs::read(root.join("ids.json")).unwrap()).unwrap();
    let mut results = Vec::new();
    if root.join("check-roots").is_file() {
        v26::root_replays(&mut db, &mut results);
        v26::order_replays(&mut db, &mut results);
    }
    for id in ids {
        let r = requests::get(&db, &id).unwrap();
        assert_eq!(r["kind"], "plan");
        // requests::read projects item_pending to pending. Keep the
        // collector on raw DB states and dispatch on the public state.
        let check = match r["state"].as_str().unwrap() {
            "pending" => check_pending(&mut db, &r),
            "done"
                if matches!(
                    r["decision"]["decision"].as_str(),
                    Some("dispatch" | "manager_execute")
                ) =>
            {
                // No public approval exists for a direct plan. Check the
                // original logged business write and replay only its completed
                // callback. Nothing can advance a pending plan in this branch.
                let tx = db.transaction().unwrap();
                let changes = tx.total_changes();
                let op = field(&r["input"], "action").unwrap();
                let key = match (field(&r, "tool").unwrap(), op) {
                    ("chat_goal", "create") => format!("chat-{id}-goal"),
                    ("chat_order", "create" | "reassign" | "move" | "priority") => {
                        format!("chat-{id}-order-{op}")
                    }
                    route => panic!("unexpected direct action {route:?}"),
                };
                let project = field(&r["effect"]["target"], "project").unwrap();
                let count:i64=tx.query_row("SELECT count(*) FROM work_log WHERE project=? AND actor='0' AND request_id=? AND request->>'action'=?",
                    params![project,key,op],|row|row.get(0)).unwrap();
                assert_eq!(count, 1);
                let replay = requests::plans::perform(&tx, &json!({"id":id}), 256).unwrap();
                assert_eq!(replay.value, r["receipt"]);
                assert!(replay.wake.is_none() && replay.events.is_empty());
                assert_eq!(tx.total_changes(), changes);
                "direct_replay"
            }
            "denied" => {
                let tx = db.transaction().unwrap();
                let changes = tx.total_changes();
                assert_eq!(r["decision"]["decision"], "deny");
                let mut repeated = requests::decide(&tx, &r["decision"]).unwrap();
                assert_eq!(repeated["replay"], true);
                repeated.as_object_mut().unwrap().remove("replay");
                assert_eq!(repeated, r["receipt"]);
                assert_eq!(tx.total_changes(), changes);
                "denied_replay"
            }
            "done" => {
                let tx = db.transaction().unwrap();
                let changes = tx.total_changes();
                // The canonical decision omits the presentation ID. A real
                // replay presents the originally reviewed envelope again.
                let mut decision = r["decision"].clone();
                decision["review_id"] = r["review_id"].clone();
                let mut replay = approve_tx(&tx, &decision).unwrap().value;
                assert_eq!(replay["replay"], true);
                replay.as_object_mut().unwrap().remove("replay");
                assert_eq!(replay, r["receipt"]);
                assert_eq!(tx.total_changes(), changes);
                "replay"
            }
            _ => panic!("unexpected snapshot state"),
        };
        for spec in catalog::USER_ACTION_CATALOG {
            if let catalog::HomeRoute::Connected {
                tool,
                selector_field,
                selector_values,
            } = spec.home_route
            {
                if tool != r["tool"] {
                    continue;
                }
                let selector = selector_field.and_then(|field| r["input"][field].as_str());
                if !selector_values.is_empty()
                    && !selector.is_some_and(|s| selector_values.contains(&s))
                {
                    continue;
                }
                results.push(json!([spec.code, tool, selector, check, id]));
            }
        }
    }
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec(&results).unwrap(),
    )
    .unwrap();
}
