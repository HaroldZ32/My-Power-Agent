//! Compare live scheduling with offline inspection of a writer 55 copy.
use super::*;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::process::Command;

include!("../fixtures/previous_writer.rs");

pub(crate) fn offline_inventory(f: &Fixture, project: &str) -> Value {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let data = temp.path().join("data");
    let memory = temp.path().join("memory");
    for path in [&state, &memory.join("shared")] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .unwrap();
    }
    agent_channel::memory::store::SharedKbStore::open(&memory.join("shared/kb.sqlite3")).unwrap();
    // Copy the committed board and its ledgers together, including WAL.
    // Replace fixture paths only on the copy, preserving each project's mode.
    let mailbox = state.join("mailbox.sqlite3");
    f.db()
        .execute("VACUUM INTO ?", [mailbox.to_str().unwrap()])
        .unwrap();
    let db = Connection::open(&mailbox).unwrap();
    let paths = |sql| {
        db.prepare(sql)
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    for name in paths("SELECT name FROM projects WHERE hub_git_path!=''") {
        let hub = data.join("workspaces").join(&name).join("hub.git");
        assert!(Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&hub)
            .status()
            .unwrap()
            .success());
        db.execute(
            "UPDATE projects SET hub_git_path=? WHERE name=?",
            params![hub.to_str().unwrap(), name],
        )
        .unwrap();
    }
    for uid in paths("SELECT uid FROM snapshot_projects") {
        let dir = data.join("snapshots").join(format!("{uid}.git"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("mpa-uid"), &uid).unwrap();
        db.execute(
            "UPDATE snapshot_projects SET data=? WHERE uid=?",
            params![data.canonicalize().unwrap().to_str().unwrap(), uid],
        )
        .unwrap();
    }
    previous_writer(&db, 55);
    drop(db);

    let report = |mode: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_agent-channel"))
            .arg("--state-dir")
            .arg(&state)
            .arg(mode)
            .arg("--data-dir")
            .arg(&data)
            .arg("--memory-dir")
            .arg(&memory)
            .env("HOME", temp.path())
            .env("MPA_HOST_MODE", "off")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let snapshot = || {
        fs::read_dir(&state)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();
    let preview = report("storage-check");
    assert!(snapshot() == before, "storage-check changed the mailbox");
    assert_eq!(preview["databases"][0]["min_writer"], 55);
    let migrated = report("storage-migrate");
    assert_eq!(migrated["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(
        preview["dispatch_inventory"],
        migrated["dispatch_inventory"]
    );
    assert_eq!(
        migrated["dispatch_inventory"],
        report("storage-check")["dispatch_inventory"]
    );
    preview["dispatch_inventory"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["project"] == project)
        .unwrap()
        .clone()
}

#[test]
fn v25_dispatch_inventory_snapshot_migration_fences_work_until_cancelled() {
    let (f, mut store) = setup();
    let id = write(&mut store, "a", goal())["id"].clone();
    let db = f.db();
    db.execute(
        "INSERT INTO snapshot_migrations(id,uid,request_id,state,enabled,automatic,created_ms)
         SELECT 'm',uid,'pause','paused',1,1,1 FROM project_instances WHERE project='a'",
        [],
    )
    .unwrap();
    for phase in ["paused", "prepared"] {
        db.execute("UPDATE snapshot_migrations SET state=?", [phase])
            .unwrap();
        assert!(internal(&mut store, W::Next).is_null());
        let inventory = offline_inventory(&f, "a");
        assert_eq!(inventory["project_stopped"], false);
        assert_eq!(inventory["continue"], json!([]), "{phase} {inventory}");
        assert_eq!(inventory["held"][0]["id"], id);
        assert_eq!(inventory["held"][0]["reason"], "migration_paused");
    }
    db.execute("UPDATE snapshot_migrations SET state='cancelled'", [])
        .unwrap();
    assert_eq!(offline_inventory(&f, "a")["continue"][0]["id"], id);
    assert_eq!(internal(&mut store, W::Next)["order_id"], id);
}

#[test]
fn v25_dispatch_inventory_snapshot_composition_requires_all_inputs() {
    let f = Fixture::new();
    let db = f.db();
    db.execute("DELETE FROM project_members", []).unwrap();
    let mut store = f.open();
    let baseline = snapshot_project(&f, &mut store, "a");
    let first = write(&mut store, "a", goal());
    let second = write(&mut store, "a", goal());
    let mut combined = goal();
    combined["depends_on"] = json!([first["id"], second["id"]]);
    let target = write(&mut store, "a", combined);

    // Cutover can map distinct commits to the same tree. With one mapping
    // missing the target needs both composition and a dependency snapshot.
    let left = "a".repeat(40);
    let right = "b".repeat(40);
    db.execute(
        "UPDATE work_boards SET body=json_set(body,
         '$.orders[0].state','ACCEPTED','$.orders[0].commit',?,
         '$.orders[1].state','ACCEPTED','$.orders[1].commit',?) WHERE project='a'",
        [&left, &right],
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshot_migrations(id,uid,request_id,state,enabled,automatic,created_ms,prepared)
         SELECT 'm',uid,'switch','active',1,1,1,json_object('mapping',json_object(?,?))
         FROM project_instances WHERE project='a'",
        [&left, &baseline],
    )
    .unwrap();
    let missing = format!("missing_snapshot:{}", second["id"].as_str().unwrap());
    assert_eq!(
        list(&mut store, "a")["orders"][2]["blockers"],
        json!(["requires_integration", missing])
    );
    assert!(internal(&mut store, W::Next).is_null());
    let blocked = offline_inventory(&f, "a");
    assert_eq!(blocked["continue"], json!([]), "{blocked}");
    assert_eq!(blocked["held"][0]["id"], target["id"]);
    assert_eq!(blocked["held"][0]["reason"], missing);

    db.execute(
        "UPDATE snapshot_migrations SET prepared=json_object('mapping',json_object(?,?,?,?))",
        [&left, &baseline, &right, &baseline],
    )
    .unwrap();
    assert_eq!(
        list(&mut store, "a")["orders"][2]["blockers"],
        json!(["requires_integration"])
    );
    let ready = offline_inventory(&f, "a");
    let job = internal(&mut store, W::Next);
    assert_eq!(job["composition"]["plan"]["target"], target["id"], "{job}");
    assert_eq!(ready["continue"][0]["id"], target["id"], "{ready}");
    assert_eq!(ready["held"], json!([]));
}

#[test]
fn v25_dispatch_inventory_rechecks_release_verification() {
    release_workflow(Some(|f, mut s, link| {
        let normal = write(
            &mut s,
            "a",
            json!({"action":"create","outcome":"independent",
            "scope":"unrelated","acceptance":"verified"}),
        );
        for revoked in [false, true] {
            if revoked {
                write(&mut s, "a", json!({"action":"relation.revoke","id":link}));
            }
            let board = list(&mut s, "a");
            let order = board["orders"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["verifying"].is_object())
                .unwrap();
            let reason = "verification_requires_coordination";
            // The user view projects a blocked READY order as LOCKED.
            assert_eq!(order["state"], if revoked { "LOCKED" } else { "READY" });
            assert_eq!(
                order["blockers"],
                if revoked { json!([reason]) } else { json!([]) }
            );
            let inventory = offline_inventory(&f, "a");
            let ready = inventory["continue"].as_array().unwrap();
            let continues = |id: &Value| ready.iter().any(|o| o["id"] == *id);
            assert!(continues(&normal["id"]), "{inventory}");
            let held = inventory["held"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["id"] == order["id"]);
            assert_eq!(
                (
                    continues(&order["id"]),
                    held.and_then(|o| o["reason"].as_str())
                ),
                (!revoked, revoked.then_some(reason)),
                "revoked={revoked}, verification={}, {inventory}",
                order["id"]
            );
        }
    }));
}
