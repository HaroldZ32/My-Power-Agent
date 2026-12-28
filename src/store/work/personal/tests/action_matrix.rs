//! Run by the V26 compatibility matrix against isolated SQLite backups. Never start
//! workers, open external destinations or execute a plan in a copied lab.
use super::*;
use crate::control_plane::ControlPlaneHandle;

pub(super) fn check_pending(db: &mut Connection, r: &Value) -> &'static str {
    let mut approve = json!({"action":"personal.decide","decision":"approve",
        "id":r["id"],"revision":r["revision"],"review_id":r["review_id"]});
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
    let valid = requests::decide(&tx, &approve).unwrap();
    if r["tool"] == "chat_inquiry" && valid["state"] == "obsolete" {
        assert_eq!(valid["reason"], "project_facts_changed");
        tx.rollback().unwrap();
        return "invalidated";
    }
    assert_eq!(valid["state"], "executing");
    tx.rollback().unwrap();

    for (key, value, error) in [
        ("revision", json!(-1), "stale_chat_request"),
        ("review_id", json!("unrelated"), "stale_review"),
    ] {
        let mut stale = approve.clone();
        stale[key] = value;
        let tx = db.transaction().unwrap();
        assert_eq!(requests::decide(&tx, &stale).unwrap_err().code(), error);
        assert_eq!(requests::get(&tx, id).unwrap(), *r);
        tx.rollback().unwrap();
    }

    let tx = db.transaction().unwrap();
    let deny =
        json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],"decision":"deny"});
    let denied = requests::decide(&tx, &deny).unwrap();
    assert_eq!(denied["state"], "denied");
    assert!(requests::decide(&tx, &approve).is_err());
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
    assert_eq!(
        requests::decide(&tx, &approve).unwrap_err().code(),
        "inactive_chat_request"
    );
    tx.rollback().unwrap();

    let tx = db.transaction().unwrap();
    tx.execute("UPDATE chat_requests SET expires_ms=0 WHERE id=?", [id])
        .unwrap();
    assert_eq!(requests::decide(&tx, &approve).unwrap()["state"], "expired");
    assert_eq!(requests::get(&tx, id).unwrap()["state"], "expired");
    tx.rollback().unwrap();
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
    for id in ids {
        let r = requests::get(&db, &id).unwrap();
        assert_eq!(r["kind"], "plan");
        let check = match r["state"].as_str().unwrap() {
            "pending" => check_pending(&mut db, &r),
            // A manager consultation alone does not prove delivery. Capture
            // and replay the business action it produced, on its own id.
            "done" if r["effect"]["action"] == "consult_manager" => continue,
            "done"
                if matches!(
                    r["decision"]["decision"].as_str(),
                    Some("dispatch" | "manager_execute")
                ) =>
            {
                let tx = db.transaction().unwrap();
                let before = tx.total_changes();
                let receipt = &r["receipt"];
                assert_eq!(receipt["state"], "done", "{id}");
                assert!(receipt["result"].is_object(), "{id}");
                if r["effect"]["kind"] == "goal" && r["effect"]["action"] == "create" {
                    let order = receipt["result"]["goal"].as_str().unwrap();
                    let instance = r["effect"]["target"]["instance"].as_str().unwrap();
                    let n:i64=tx.query_row("SELECT count(*) FROM order_dispatch d JOIN dispatch_actions a
                         USING(uid,source,slot) JOIN dispatch_attempts t USING(action,attempt,operation)
                         WHERE d.uid=? AND d.order_id=? AND a.action='root' AND t.state='completed'
                         AND t.receipt->>'goal'=d.order_id",params![instance,order], |row|row.get(0)).unwrap();
                    assert_eq!(n, 1, "{id}");
                }
                let replay =
                    perform(&tx, &json!({"action":"personal.perform","id":id}), 16).unwrap();
                assert_eq!(replay.value, *receipt, "{id}");
                assert_eq!(before, tx.total_changes());
                tx.rollback().unwrap();
                "direct"
            }
            "denied" => {
                let tx = db.transaction().unwrap();
                let before = tx.total_changes();
                let mut replay = requests::decide(&tx, &r["decision"]).unwrap();
                assert_eq!(replay["state"], "denied");
                assert_eq!(replay["replay"], true);
                replay.as_object_mut().unwrap().remove("replay");
                assert_eq!(replay, r["receipt"]);
                assert_eq!(before, tx.total_changes());
                tx.rollback().unwrap();
                "denied"
            }
            "done" => {
                let tx = db.transaction().unwrap();
                let changes = tx.total_changes();
                // The canonical decision omits the presentation ID. A real
                // replay presents the originally reviewed envelope again.
                let mut decision = r["decision"].clone();
                decision["review_id"] = r["review_id"].clone();
                let mut replay = requests::decide(&tx, &decision).unwrap();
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
                if check == "review" {
                    // check_pending denied this exact review, replayed the denial,
                    // tried stale approval and rolled back the disposable copy.
                    results.push(json!([spec.code, tool, selector, "deny_replay", id]));
                }
            }
        }
    }
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec(&results).unwrap(),
    )
    .unwrap();
}

/// The matrix reads the emitted selectors only after exercising the real tool
/// dispatcher. An old write must not even allocate a new decision or receipt.
#[test]
fn v26_retired_selectors_have_no_schema_or_write_path() {
    let s = store();
    let start = message(&s.db, "legacy-tools");
    begin(&s.db, &start).unwrap();
    launch(&s.db, "legacy-tools").unwrap();
    let schemas = catalog::personal_chat_tools("personal_secretary", true, true);
    let changes = s.db.total_changes();
    let mut checked = Vec::new();
    for (tool, action) in [
        ("chat_goal", "run"),
        ("chat_order", "grant_pause"),
        ("chat_order", "grant_stop"),
    ] {
        let schema = schemas.iter().find(|item| item["name"] == tool).unwrap();
        let props = &schema["inputSchema"]["properties"];
        assert!(!props["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == action));
        for key in [
            "max_calls",
            "minutes",
            "grant_id",
            "meetings",
            "children",
            "assistant_limit",
        ] {
            assert!(props.get(key).is_none(), "{tool}.{key}");
        }
        for args in [
            json!({"action":action,"project":"alpha","goal":"WO-old"}),
            json!({"action":action,"project":"alpha","order":"WO-old","grant_id":"G-old","max_calls":12,"minutes":60}),
        ] {
            let req = json!({"request_id":"legacy-tools","actor":start["to"]["id"],"attempt":1,"tool":tool,"args":args,"platform":{}});
            assert_eq!(
                requests::tool(&s.db, &req).unwrap_err().code(),
                "goal_execution_grants_retired_upgrade_client"
            );
            assert_eq!(s.db.total_changes(), changes);
        }
        checked.push(format!("{tool}.{action}"));
    }
    println!(
        "retired-selectors {}",
        serde_json::to_string(&checked).unwrap()
    );
}
