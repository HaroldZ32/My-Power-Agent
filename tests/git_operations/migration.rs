//! The fixture uses a real daemon, disposable project, Hub and Git delivery.
use super::*;
use serde_json::json;

fn snap(f: &Fixture, action: &str, mut fields: Value) -> Value {
    fields["action"] = json!(action);
    fields["project"] = json!("demo");
    f.ok(&["snapshots", &fields.to_string()])
}
fn deny(f: &Fixture, action: &str, mut fields: Value, code: &str) {
    fields["action"] = json!(action);
    fields["project"] = json!("demo");
    f.error(&["snapshots", &fields.to_string()], code);
}
fn db(f: &Fixture) -> Connection {
    let db = Connection::open(f.root.join("state/mailbox.sqlite3")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    db
}
fn pause(f: &Fixture, key: &str) -> Value {
    let status = snap(f, "migration_status", json!({}));
    let req = json!({"uid":status["uid"],"request_id":key});
    let a = snap(f, "pause_migration", req.clone());
    assert_eq!(a, snap(f, "pause_migration", req));
    assert_eq!(a["state"], "paused");
    json!({"uid":a["uid"],"id":a["id"]})
}
fn approve(f: &Fixture, mut key: Value) -> Value {
    let view = snap(f, "preview_migration", key.clone());
    assert!(view["digest"].is_string(), "{view}");
    key["digest"] = view["digest"].clone();
    key
}
fn prepare(f: &Fixture, req: &Value) -> Value {
    let ready = snap(f, "import_migration", req.clone());
    assert_eq!(ready["state"], "prepared");
    assert_eq!(ready, snap(f, "import_migration", req.clone()));
    ready
}

#[test]
fn migration_restores_two_hub_commits_and_survives_interrupted_activation() {
    let mut f = Fixture::new();
    let branch = git(&f.worker, &["rev-parse", "HEAD"]);
    let op = f.plan("delivery", TARGET, false);
    f.approve(&op);
    let receipt = f.execute(&op);
    f.push("B");
    let newer = git(&f.worker, &["rev-parse", "HEAD"]);
    let original = git(&f.origin, &["rev-parse", "HEAD"]);
    fs::write(f.origin.join("base"), "private dirty origin").unwrap();
    let index = fs::read(f.origin.join(".git/index")).unwrap();
    let refs = f.refs();
    let old = git(&f.hub, &["for-each-ref"]);
    // An older run and a handover refer to a now non-tip commit.
    let sql = db(&f);
    let result =
        json!({"action":"submit","commit":branch,"evidence":"tested","handoff":"private handoff"});
    sql.execute(
        "INSERT INTO work_runs VALUES('past','demo','1','build',1,?,2)",
        [result.to_string()],
    )
    .unwrap();
    let board = json!({"enabled":true,"automatic":false,"leader":null,"seats":{},"version":3,
    "orders":[
        {"id":"build","issuer":"0","owner":"1","outcome":"build","scope":"result","acceptance":"test","depends_on":[],"hold":false,"approval":false,"state":"ACCEPTED","note":"","commit":branch,"delivery_run":"past","version":3},
        {"id":"test","issuer":"0","owner":"1","outcome":"check","scope":"test","acceptance":"test","depends_on":["build"],"hold":false,"approval":false,"state":"WAITING","note":"","handover":{"commit":newer},"version":2}
    ]});
    sql.execute(
        "INSERT OR REPLACE INTO work_boards VALUES('demo',?)",
        [board.to_string()],
    )
    .unwrap();
    let key = pause(&f, "legacy-1");
    let view = snap(&f, "preview_migration", key.clone());
    assert!(view["digest"].is_string(), "{view}");
    assert!(!view.to_string().contains("private handoff"));
    assert_eq!(view["baseline"], original);
    let req = approve(&f, key.clone());
    let ready = prepare(&f, &req);
    let map = &ready["mapping"];
    assert_eq!(map.as_object().unwrap().len(), 3);
    for (sha, expected) in [(&branch, "A"), (&newer, "B")] {
        let path = snap(&f, "restore", json!({"id":map[sha],"request_id":"inspect"}));
        assert_eq!(
            fs::read_to_string(Path::new(path["path"].as_str().unwrap()).join("result")).unwrap(),
            expected
        );
    }
    for kind in ["order", "dependency", "handover", "run", "delivery"] {
        assert!(
            ready["references"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["kind"] == kind),
            "{kind}: {ready}"
        );
    }
    assert!(f.ok(&["status", "--name", "demo"])["project"]["snapshot_id"].is_null());
    // Cancel after import. The next attempt deduplicates by Hub identity and commit.
    assert_eq!(
        snap(&f, "cancel_migration", key.clone())["state"],
        "cancelled"
    );
    deny(&f, "activate_migration", req, "migration_closed");
    let key = pause(&f, "legacy-2");
    let req = approve(&f, key.clone());
    let second = prepare(&f, &req);
    assert_eq!(second["mapping"], *map);
    sql.execute_batch("CREATE TRIGGER migration_cut BEFORE INSERT ON snapshot_projects BEGIN SELECT RAISE(ABORT,'power loss'); END;").unwrap();
    assert!(!f.cli(&["snapshots",&json!({"action":"activate_migration","project":"demo","uid":key["uid"],"id":key["id"],"digest":req["digest"]}).to_string()]).status.success());
    assert_eq!(snap(&f, "migration_status", json!({}))["state"], "prepared");
    f.stop();
    sql.execute_batch("DROP TRIGGER migration_cut").unwrap();
    f.start();
    let active = snap(&f, "activate_migration", req.clone());
    assert_eq!(active["state"], "active");
    assert_eq!(active, snap(&f, "activate_migration", req));
    assert_eq!(active["uid"], key["uid"]);
    assert_eq!(active["head"], map[&original]);
    assert_eq!(
        f.ok(&["status", "--name", "demo"])["project"]["snapshot_id"],
        active["head"]
    );
    assert_eq!(f.execute(&op), receipt);
    assert_eq!(f.refs(), refs);
    assert_eq!(git(&f.hub, &["for-each-ref"]), old);
    assert_eq!(fs::read(f.origin.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read(f.origin.join("base")).unwrap(),
        b"private dirty origin"
    );
    sql.execute("UPDATE snapshot_operations SET updated_ms=0", [])
        .unwrap();
    assert_eq!(snap(&f, "preview_gc", json!({}))["ids"], json!([]));
    let rollback = snap(&f, "preview_rollback", key.clone());
    let mut roll = key.clone();
    roll["digest"] = rollback["digest"].clone();
    let preview = snap(&f, "preview", json!({}));
    let added = snap(
        &f,
        "capture",
        json!({"request_id":"addition","uid":key["uid"],"expected_root":preview["root"]}),
    );
    // Copying the SQLite records into a new database can reassign implicit
    // rowids. A replay still has to protect the new snapshot by its stable ID.
    sql.execute(
        "UPDATE snapshot_operations SET rowid=0 WHERE id=?",
        [added["id"].as_str().unwrap()],
    )
    .unwrap();
    deny(&f, "rollback_migration", roll.clone(), "rollback_changed");
    let preview = snap(&f, "preview_rollback", key.clone());
    assert_eq!(preview["retain"], json!([added["id"]]));
    roll["digest"] = preview["digest"].clone();
    let done = snap(&f, "rollback_migration", roll.clone());
    assert_eq!(done["state"], "rolled_back");
    assert_eq!(snap(&f, "rollback_migration", roll), done);
    assert!(f.ok(&["status", "--name", "demo"])["project"]["snapshot_id"].is_null());
    snap(&f, "release", json!({"id":added["id"]}));
    sql.execute("UPDATE snapshot_operations SET updated_ms=0", [])
        .unwrap();
    assert_eq!(snap(&f, "preview_gc", json!({}))["ids"], json!([]));
    assert_eq!(snap(&f, "verify", json!({"id":added["id"]})), added);
    assert_eq!(f.refs(), refs);
}

#[test]
fn migration_separates_workspace_issues_and_detects_ref_drift() {
    let f = Fixture::new();
    let dir = f.hub.parent().unwrap().join("agents/2");
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    git(
        &f.root,
        &[
            "clone",
            "--no-local",
            f.hub.to_str().unwrap(),
            dir.to_str().unwrap(),
        ],
    );
    fs::write(dir.join("base"), "local").unwrap();
    git(&dir, &["commit", "-qam", "unsynced"]);
    let local = git(&dir, &["rev-parse", "HEAD"]);
    fs::write(dir.join("base"), "staged only").unwrap();
    git(&dir, &["add", "base"]);
    fs::write(dir.join("base"), "local").unwrap();
    let index = fs::read(dir.join(".git/index")).unwrap();
    let sql = db(&f);
    let missing = "a".repeat(40);
    sql.execute(
        "INSERT INTO work_runs VALUES('orphan','demo','2','x',1,?,2)",
        [json!({"action":"submit","commit":missing}).to_string()],
    )
    .unwrap();
    let key = pause(&f, "audit");
    let report = snap(&f, "preview_migration", key.clone());
    assert!(report["digest"].is_null(), "{report}");
    assert!(report["unsynced"].to_string().contains(&local), "{report}");
    assert!(report["dirty"].to_string().contains("base"), "{report}");
    assert!(report["missing"].to_string().contains(&missing), "{report}");
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(dir.join("base")).unwrap(), b"local");
    // Simulate repairing the reference in this disposable historical fixture.
    git(&dir, &["push", "origin", "HEAD:refs/heads/legacy"]);
    git(&dir, &["add", "base"]);
    sql.execute(
        "UPDATE work_runs SET result=? WHERE id='orphan'",
        [json!({"action":"submit","commit":local}).to_string()],
    )
    .unwrap();
    let req = approve(&f, key.clone());
    f.push("new tip");
    deny(&f, "import_migration", req, "migration_changed");
    let req = approve(&f, key.clone());
    prepare(&f, &req);
    fs::write(dir.join("untracked"), "untouched").unwrap();
    deny(&f, "activate_migration", req.clone(), "migration_changed");
    assert!(f.ok(&["status", "--name", "demo"])["project"]["snapshot_id"].is_null());
    fs::rename(dir.join("untracked"), f.root.join("aside")).unwrap();
    assert_eq!(snap(&f, "activate_migration", req)["state"], "active");
    sql.execute(
        "UPDATE work_boards SET body=json_set(body,'$.version',42)",
        [],
    )
    .unwrap();
    deny(&f, "preview_rollback", key, "migration_has_new_work");
}

#[test]
fn migration_holds_new_claims_drains_work_and_blocks_old_git_writes() {
    let mut f = Fixture::new();
    let op = f.plan("prepared", TARGET, false);
    f.approve(&op);
    let before = f.refs();
    let sql = db(&f);
    sql.execute(
        "INSERT INTO work_runs VALUES('busy','demo','1','task',1,NULL,NULL)",
        [],
    )
    .unwrap();
    let key = pause(&f, "first");
    let blocked = snap(&f, "preview_migration", key.clone());
    assert!(blocked["digest"].is_null());
    assert!(
        blocked["waiting"]["runs"].to_string().contains("busy"),
        "{blocked}"
    );
    f.reject(&op, "migration_paused");
    assert_eq!(before, f.refs());
    sql.execute(
        "UPDATE work_runs SET result='{}',ended_ms=2 WHERE id='busy'",
        [],
    )
    .unwrap();
    let mut wrong = key.clone();
    wrong["uid"] = json!("0".repeat(32));
    deny(&f, "cancel_migration", wrong, "snapshot_project_changed");
    f.stop();
    f.start();
    assert_eq!(snap(&f, "migration_status", json!({}))["state"], "paused");
    let available = approve(&f, key.clone());
    assert!(available["digest"].is_string());
    f.reject(&op, "migration_paused");
    assert_eq!(
        snap(&f, "cancel_migration", key.clone())["state"],
        "cancelled"
    );
    assert_eq!(snap(&f, "cancel_migration", key)["state"], "cancelled");
    assert_eq!(f.execute(&op)["state"], "applied");
}

#[test]
fn migration_includes_the_actual_external_merge_without_copying_the_checkout() {
    let f = Fixture::new();
    git(&f.origin, &["checkout", "-qb", "integration"]);
    fs::write(f.origin.join("external"), "destination only").unwrap();
    git(&f.origin, &["add", "external"]);
    git(&f.origin, &["commit", "-qm", "independent target"]);
    git(&f.origin, &["checkout", "-q", "develop"]);
    let op = f.plan("merge", "refs/heads/integration", true);
    f.approve(&op);
    let applied = f.execute(&op);
    let merged = applied["receipt"]["commit"].as_str().unwrap();
    let input = applied["receipt"]["source_commit"].as_str().unwrap();
    assert_ne!(merged, input);
    let before = f.refs();
    fs::write(f.origin.join("private"), "untracked").unwrap();
    let key = pause(&f, "merge");
    let req = approve(&f, key);
    let ready = prepare(&f, &req);
    assert!(ready["mapping"][merged].is_string());
    assert_ne!(ready["mapping"][merged], ready["mapping"][input]);
    assert_eq!(ready["sources"][merged]["kind"], "legacy_delivery");
    let actual = snap(
        &f,
        "restore",
        json!({"id":ready["mapping"][merged],"request_id":"merge"}),
    );
    let restored = Path::new(actual["path"].as_str().unwrap());
    assert_eq!(
        fs::read(restored.join("external")).unwrap(),
        b"destination only"
    );
    assert_eq!(fs::read(restored.join("result")).unwrap(), b"A");
    assert!(!restored.join("private").exists());
    let saved = f.root.join("saved");
    fs::rename(&f.origin, &saved).unwrap();
    git(
        &f.root,
        &[
            "clone",
            "--quiet",
            "--no-local",
            saved.to_str().unwrap(),
            f.origin.to_str().unwrap(),
        ],
    );
    deny(&f, "activate_migration", req.clone(), "migration_changed");
    fs::rename(&f.origin, f.root.join("copy")).unwrap();
    fs::rename(saved, &f.origin).unwrap();
    assert_eq!(snap(&f, "activate_migration", req)["state"], "active");
    assert_eq!(f.refs(), before);
    assert_eq!(f.status(&op), applied);
    assert_eq!(fs::read(f.origin.join("private")).unwrap(), b"untracked");
}

#[test]
fn migration_rechecks_stored_baseline_and_lists_an_unborn_hub() {
    let f = Fixture::new();
    let key = pause(&f, "baseline");
    let name = git(&f.hub, &["symbolic-ref", "HEAD"]);
    git(&f.hub, &["symbolic-ref", "HEAD", "refs/heads/absent"]);
    let incomplete = snap(&f, "preview_migration", key.clone());
    assert!(incomplete["digest"].is_null());
    assert!(incomplete["missing"].to_string().contains("HEAD"));
    git(&f.hub, &["symbolic-ref", "HEAD", &name]);
    let req = approve(&f, key);
    let ready = prepare(&f, &req);
    let other = git(&f.worker, &["rev-parse", "HEAD"]);
    assert_ne!(other, ready["baseline"]);
    let sql = db(&f);
    sql.execute(
        "UPDATE snapshot_migrations SET prepared=json_set(prepared,'$.baseline',?)",
        [other],
    )
    .unwrap();
    deny(&f, "activate_migration", req, "migration_changed");
    assert!(f.ok(&["status", "--name", "demo"])["project"]["snapshot_id"].is_null());
}
