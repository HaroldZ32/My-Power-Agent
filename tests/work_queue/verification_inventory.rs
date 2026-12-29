//! Compare the live release workflow with offline inspection of a v55 copy.
use super::*;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::process::Command;

include!("../fixtures/previous_writer.rs");

fn offline_inventory(f: &Fixture) -> Value {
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
    // Copy the committed board, issue, and relationship together, including WAL.
    // Only the queue fixture's placeholder Hub paths need real Git workspaces.
    let mailbox = state.join("mailbox.sqlite3");
    f.db()
        .execute("VACUUM INTO ?", [mailbox.to_str().unwrap()])
        .unwrap();
    let db = Connection::open(&mailbox).unwrap();
    for project in ["demo", "a", "b"] {
        let hub = data.join("workspaces").join(project).join("hub.git");
        assert!(Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&hub)
            .status()
            .unwrap()
            .success());
        db.execute(
            "UPDATE projects SET hub_git_path=? WHERE name=?",
            params![hub.to_str().unwrap(), project],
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
        .find(|p| p["project"] == "a")
        .unwrap()
        .clone()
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
            let inventory = offline_inventory(&f);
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
