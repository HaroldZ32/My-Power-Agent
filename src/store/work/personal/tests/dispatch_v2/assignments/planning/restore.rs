//! Replay the original, authenticated protocol envelopes against a real
//! isolated restore. No scheduler or model is started by this test.
use super::*;
use crate::memory::store::SharedKbStore;
use crate::storage::{backup, restore, StorageGuard};
use crate::store::work::assignment;
use std::fs;
use std::os::unix::fs::DirBuilderExt;

pub(super) fn stage(root: &Path) -> (Store, Value, Value) {
    let hub = root.join("data/workspaces/delta/hub.git");
    let state = root.join("state");
    let shared = root.join("memory/shared");
    for dir in [&hub, &state, &shared] {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(dir)
            .unwrap();
    }
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "-q"])
        .arg(&hub)
        .status()
        .unwrap()
        .success());
    SharedKbStore::open(&shared.join("kb.sqlite3")).unwrap();
    let (store, turn, id) = empty(&state.join("mailbox.sqlite3"), true);
    store
        .db
        .execute(
            "UPDATE projects SET hub_git_path=? WHERE name='delta'",
            [hub.to_str().unwrap()],
        )
        .unwrap();
    (store, turn, id)
}

fn prepare(s: &Store, t: &Value, args: &Value) -> Result<()> {
    let mut effect = json!({"project":"river","workspace_mode":"local_git_hub","source_index":1});
    assignment::creation::prepare(
        &s.db,
        field(t, "request_id")?,
        field(&t["to"], "identity")?,
        field(t, "session")?,
        args,
        None,
        &mut effect,
    )
}

// A matching pathname on the newer installation cannot attest to the
// original selection, even if the database has the exact same turn.
fn select(s: &mut Store, first: &Value, path: &Path) -> (Value, Value) {
    finish(&s.db,&json!({"request_id":first["request_id"],"attempt":first["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    let key = mint_random_hex(12).unwrap();
    let mut req = message(&s.db, &key);
    req["dispatch_protocol"] = json!(2);
    req["text"] = json!(mint_random_hex(8).unwrap());
    req["local_sources"] = json!([path]);
    s.secretary(&req).unwrap();
    let turn = launch(&s.db, &key).unwrap();
    let create = invoke(
        &turn,
        "assignment_create",
        &json!({
        "item":1,"intent":"create","new_project":"river","goal":mint_random_hex(12).unwrap(),
        "constraints":{"restrictions":mint_random_hex(12).unwrap()},"source_indices":[1]}),
    );
    let reply = s.secretary(&create).unwrap().value;
    let args = json!({"assignment_ref":reply["assignment_ref"],"expected_revision":1});
    prepare(s, &turn, &args).unwrap();
    (turn, args)
}

#[tokio::test]
async fn assignment_restore_rejects_late_tickets_and_local_source_rebinding() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let original = root.join("state/mailbox.sqlite3");
    let source = root.join("checkout");
    fs::create_dir(&source).unwrap();
    let marker = source.join("content");
    fs::write(&marker, b"one").unwrap();
    let (mut s, first, id) = stage(&root);
    let old = claim(&mut s);
    starts(&mut s, &old);
    let (turn, args) = select(&mut s, &first, &source);
    let node = assignment::origin(&s.db).unwrap();
    assert_eq!(old["ticket"]["node"], node);
    drop(s);

    let bundle = root.join("bundle");
    let saved = StorageGuard::backup(
        &root.join("state"),
        Some(&root.join("data")),
        Some(&root.join("memory")),
        &bundle,
    )
    .unwrap();
    let digest = saved["sha256"].as_str().unwrap();
    backup::verify(&bundle, Some(digest)).unwrap();
    // The original host produces a valid result *after* the backup point.
    let mut original = Store::open(&original, 32, Default::default()).unwrap();
    assert_eq!(assignment::origin(&original.db).unwrap(), node);
    prepare(&original, &turn, &args).unwrap();
    let accepted = call(&mut original, "submit", &old).unwrap();
    assert_eq!(accepted["accepted"], true);
    call(&mut original, "host_exit", &old).unwrap();
    drain(&mut original);
    assert_eq!(detail(&mut original, &id)["handoff"], accepted);
    drop(original);

    let dest = root.join("rescue");
    let report = restore::restore(&bundle, &dest, digest).await.unwrap();
    assert_eq!(report["phase"], "isolated");
    assert_eq!(report["audit"]["counts"]["assignment_attempts"], 1);
    assert_eq!(report["audit"]["counts"]["assignment_hosts"], 1);
    assert_eq!(
        restore::restore(&bundle, &dest, digest).await.unwrap(),
        report
    );
    let copy = dest.join("copy/state/mailbox.sqlite3");
    assert!(!copy.with_extension("sqlite3.installation").exists());
    // Exercise the storage/runtime boundary on this isolated copy only.
    // No transfer receipt or permission to restart the service is created.
    let mut restored = Store::open(&copy, 32, Default::default()).unwrap();
    let current = assignment::origin(&restored.db).unwrap();
    assert_ne!(current, node);
    // Exercise identical bytes first so a content change cannot explain
    // the rejection. Re-open with a different file at the same path too.
    for pass in 0..2 {
        assert_eq!(assignment::origin(&restored.db).unwrap(), current);
        if pass == 0 {
            assert_eq!(fs::read(&marker).unwrap(), b"one");
        } else {
            fs::write(&marker, b"two").unwrap();
        }
        for phase in [
            "permit",
            "host_running",
            "send",
            "renew",
            "submit",
            "host_exit",
        ] {
            let error = call(&mut restored, phase, &old).unwrap_err();
            assert_eq!(error.code(), "stale_assignment_attempt", "{phase}");
        }
        assert_eq!(
            prepare(&restored, &turn, &args).unwrap_err().code(),
            "assignment_creation_changed"
        );
        call(&mut restored, "recover", &Value::Null).unwrap();
        drain(&mut restored);
        assert!(call(&mut restored, "claim", &Value::Null)
            .unwrap()
            .is_null());
        assert!(detail(&mut restored, &id)["handoff"].is_null());
        let n: i64 = restored
            .db
            .query_row(
                "SELECT count(*) FROM assignment_attempts a
            JOIN assignment_hosts h USING(attempt_id) WHERE a.node_id=? AND a.revoked_ms IS NOT NULL
            AND a.receipt IS NULL AND h.released_ms IS NULL AND h.exit_evidence IS NULL",
                [&node],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        let audit = StorageGuard::test_inventory_copy(&restored.db);
        let [attempt] = audit["planning"].as_array().unwrap().as_slice() else {
            panic!("expected one saved host reservation")
        };
        assert_eq!(attempt["attempt"], old["ticket"]["attempt"]);
        assert_eq!(attempt["host"], old["ticket"]["host_ref"]);
        assert_eq!(attempt["sent"], 1);
        assert_eq!(attempt["revoked"], 1);
        assert_eq!(attempt["receipt"], 0);
        assert_eq!(attempt["exit_proof"], 0);
        let d = audit["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["assignment"] == id)
            .unwrap();
        assert_eq!(d["disposition"]["owner"], "runtime");
        assert_eq!(d["disposition"]["reason"], "verify_host_exit");
        assert!(d["order_id"].is_null());
        assert_eq!(count(&restored.db, "assignment_attempts"), 1);
        assert_eq!(count(&restored.db, "projects"), 1);
        no_work(&restored);
        if pass == 0 {
            drop(restored);
            restored = Store::open(&copy, 32, Default::default()).unwrap();
        }
    }
    assert_eq!(fs::read(&marker).unwrap(), b"two");
}
