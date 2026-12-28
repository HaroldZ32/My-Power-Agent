//! Run by the opt-in V12 runner against isolated SQLite backups. Never start
//! workers, open external destinations or execute a plan in a copied lab.
use super::*;
use crate::control_plane::ControlPlaneHandle;

pub(super) fn check_pending(db: &mut Connection, r: &Value) -> &'static str {
    let mut approve = json!({"action":"personal.decide","decision":"approve",
        "id":r["id"],"revision":r["revision"],"review_id":r["review_id"]});
    if r["effect"]["share_project"] == true {
        approve["share_project"] = json!(true);
    }
    if r["envelope"]["cost_bound"]["advice_per_matter"] == true {
        approve["advice_per_matter"] = json!(true);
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
            "done" => {
                let tx = db.transaction().unwrap();
                let changes = tx.total_changes();
                // The canonical decision omits the presentation ID. A real
                // replay presents the originally reviewed envelope again.
                let mut decision = r["decision"].clone();
                if r["envelope"]["cost_bound"]["advice_per_matter"] == true {
                    assert_eq!(decision["advice_per_matter"], true);
                    assert_eq!(
                        requests::decide(&tx, &decision).unwrap_err().code(),
                        "explicit_advice_review_required"
                    );
                    decision["review_id"] = r["review_id"].clone();
                }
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
            }
        }
    }
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec(&results).unwrap(),
    )
    .unwrap();
}
