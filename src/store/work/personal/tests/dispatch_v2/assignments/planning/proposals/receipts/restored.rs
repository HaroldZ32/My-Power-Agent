//! Exercise issuance on the original installation, then verify the
//! restored copy can only replay the completed result.
use super::super::super::restore::stage;
use super::*;
use crate::storage::{backup, restore, StorageGuard};

#[tokio::test]
async fn assignment_restore_keeps_one_root_after_an_interrupted_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("state/mailbox.sqlite3");
    let (s, _, id) = stage(&root);
    let (mut s, q) = finalize_team(&path, s, "execute", false);
    let ticket = decision(&mut s, &q);
    authorize_goal(&mut s, &ticket).unwrap();
    // Interrupt the root link in the issuance transaction. The response
    // must survive but not a partial order or a second reservation.
    s.db.execute_batch(
        "CREATE TEMP TRIGGER interrupt_root BEFORE INSERT ON order_dispatch
        BEGIN SELECT RAISE(ABORT,'interrupted root commit'); END",
    )
    .unwrap();
    let interrupted = s
        .secretary(&json!({"action":"manager.queue","phase":"finish","ticket":ticket}))
        .unwrap_err();
    assert!(
        matches!(interrupted,crate::store::Error::Storage(
        rusqlite::Error::SqliteFailure(_,Some(ref cause))) if cause=="interrupted root commit"),
        "{interrupted:?}"
    );
    assert!(s.db.prepare("SELECT 1 FROM dispatch_attempts WHERE action='manager'
        AND operation=? AND attempt=? AND state='sent' AND receipt->>'$.submission.operation_id'=operation")
        .unwrap().exists(params![ticket["operation_id"].as_str().unwrap(),ticket["attempt"].as_str().unwrap()]).unwrap());
    assert_eq!(count(&s.db, "order_dispatch"), 0);
    assert_eq!(count(&s.db, "dispatch_attempts"), 1);
    assert_eq!(count(&s.db, "work_runs"), 0);
    assert_eq!(
        s.db.query_row(
            "SELECT json_array_length(body,'$.orders') FROM work_boards WHERE project='delta'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    drop(s);

    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    let completed = queue(&mut s, "finish", &ticket);
    let order = &completed["update"]["goal"];
    assert!(order.is_string(), "{completed}");
    drain(&mut s);
    assert_eq!(detail(&mut s, &id)["order_id"], *order);
    let before = StorageGuard::test_inventory_copy(&s.db);
    let op = &ticket["operation_id"];
    let data = |inventory: &Value| {
        let d = inventory["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["operation"] == *op)
            .unwrap();
        assert_eq!(d["disposition"]["reason"], "issued_root");
        assert_eq!(d["order_id"], *order);
        assert_eq!(inventory["roots"].as_array().unwrap().len(), 1);
        assert_eq!(inventory["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(inventory["runs"].as_array().unwrap().len(), 0);
        json!([
            inventory["operations"],
            inventory["attempts"],
            inventory["reviews"],
            inventory["appointments"],
            inventory["slots"],
            inventory["roots"],
            inventory["steps"],
            inventory["planning"],
            inventory["notifications"]
        ])
    };
    let expected = data(&before);
    drop(s);
    let bundle = root.join("completed");
    let saved = StorageGuard::backup(
        &root.join("state"),
        Some(&root.join("data")),
        Some(&root.join("memory")),
        &bundle,
    )
    .unwrap();
    let digest = saved["sha256"].as_str().unwrap();
    backup::verify(&bundle, Some(digest)).unwrap();
    let dest = root.join("rescue");
    let audit = restore::restore(&bundle, &dest, digest).await.unwrap();
    assert_eq!(audit["phase"], "isolated");
    assert_eq!(audit["audit"]["counts"]["order_dispatch"], 1);
    let copy = dest.join("copy/state/mailbox.sqlite3");
    for _ in 0..2 {
        let mut s = Store::open(&copy, 32, Default::default()).unwrap();
        s.secretary(&json!({"action":"recover_turns"})).unwrap();
        call(&mut s, "recover", &Value::Null).unwrap();
        drain(&mut s);
        assert_eq!(queue(&mut s, "pending", &Value::Null), json!([]));
        let replay = queue(&mut s, "finish", &ticket);
        assert_eq!(replay["replay"], true);
        assert_eq!(replay["update"]["goal"], *order);
        assert_eq!(data(&StorageGuard::test_inventory_copy(&s.db)), expected);
    }
    // Restoring cannot reopen legacy creation. Test an old sender and an
    // authenticated current turn that tries the retired creation operation.
    let mut s = Store::open(&copy, 32, Default::default()).unwrap();
    let key = mint_random_hex(16).unwrap();
    let before_counts = |store: &Store| {
        [
            "secretary_requests",
            "personal_turns",
            "chat_budgets",
            "dispatch_sources",
            "order_dispatch",
            "work_runs",
        ]
        .map(|name| count(&store.db, name))
    };
    let counts = before_counts(&s);
    for action in ["send", "preview"] {
        let req = json!({"action":action,"request_id":key,"project":"delta",
            "text":mint_random_hex(12).unwrap(),"use_host":false});
        assert_eq!(
            s.secretary(&req).unwrap_err().code(),
            "structured_action_required"
        );
    }
    let budget = json!({"action":"personal.budget","request_id":key,"turns":1});
    assert_eq!(
        s.secretary(&budget).unwrap_err().code(),
        "upgrade_client_chat_budget_retired"
    );
    let mut send = message(&s.db, &key);
    send["text"] = json!(mint_random_hex(12).unwrap());
    assert_eq!(
        s.secretary(&send).unwrap_err().code(),
        "upgrade_required_dispatch_v2"
    );
    assert_eq!(before_counts(&s), counts);
    send["dispatch_protocol"] = json!(2);
    s.secretary(&send).unwrap();
    let turn = launch(&s.db, &key).unwrap();
    let spec = json!({"action":"create","project_ref":knowledge::uid(&s.db,"delta").unwrap(),
        "outcome":mint_random_hex(16).unwrap(),"work_kind":"read_only"});
    assert_eq!(
        s.secretary(&tool(&turn, &spec)).unwrap_err().code(),
        "assignment_intake_required"
    );
    assert_eq!(data(&StorageGuard::test_inventory_copy(&s.db)), expected);
}
