use agent_channel::store::{mint_random_hex, sha256_hex, ControlCommand, Store};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::PathBuf;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("mpa-queue-{}", mint_random_hex(12).unwrap()));
        std::fs::create_dir(&root).unwrap();
        let fixture = Self(root.join("queue.db"));
        let mut store = fixture.open();
        store
            .execute_control(ControlCommand::CreateProject {
                name: "demo".into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        for id in ["1", "2", "3"] {
            store
                .execute_control(ControlCommand::SpawnAgent {
                    id: id.into(),
                    name: format!("Agent {id}"),
                    token_hash: sha256_hex(id),
                    credentials_path: "/unused".into(),
                })
                .unwrap();
            store
                .execute_control(ControlCommand::HireAgent {
                    agent_id: id.into(),
                    project_name: "demo".into(),
                    harness: "codex".into(),
                    is_leader: id == "1",
                    role: String::new(),
                    model: None,
                    sub_model: None,
                    workspace_path: "/unused".into(),
                    branch_name: format!("agent-{id}"),
                })
                .unwrap();
        }
        fixture
    }
    fn open(&self) -> Store {
        Store::open(&self.0, 16, Default::default()).unwrap()
    }
    fn db(&self) -> Connection {
        Connection::open(&self.0).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn tasks() -> Value {
    json!([
        {"id":"base","owner":"2","outcome":"Base","acceptance":"Reviewed","scope":"a","depends_on":[]},
        {"id":"api","owner":"2","outcome":"API","acceptance":"Reviewed","scope":"b","depends_on":["base"]},
        {"id":"test","owner":"2","outcome":"Test","acceptance":"Reviewed","scope":"c","depends_on":["api","base"]},
        {"id":"docs","owner":"3","outcome":"Docs","acceptance":"Reviewed","scope":"d","depends_on":[]}
    ])
}

fn queue(store: &mut Store) -> Value {
    let result = store
        .execute_control(ControlCommand::GetWorkQueue {
            name: "demo".into(),
        })
        .unwrap();
    assert!(result.wake.is_none() && result.events.is_empty());
    result.value
}

#[test]
fn legacy_plan_backfill_reopens_and_hands_off_without_redelivery() {
    let fixture = Fixture::new();
    // Only legacy records exist for this project. Use the original wire format
    // and request ID, independent of the new write path.
    let db = fixture.db();
    let created: i64 = db
        .query_row(
            "SELECT created_ms FROM projects WHERE name='demo'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let plan = json!({"revision":7,"tasks":tasks(),"accepted":{"base":"verified base"}});
    db.execute(
        "INSERT INTO project_plans VALUES('demo',?)",
        [plan.to_string()],
    )
    .unwrap();
    let payload = json!({"kind":"project_assignment","revision":7,"task":tasks()[1]});
    let key = format!(
        "plan-{}",
        sha256_hex(&json!(["demo", created, 7, "api"]).to_string())
    );
    db.execute(
        "INSERT INTO submissions(sender,request_id,destination,payload,created_ms,project_name)
        VALUES('1',?,'2',?,?,'demo')",
        params![key, payload.to_string(), created],
    )
    .unwrap();
    db.execute(
        "INSERT INTO messages(submission,recipient) VALUES(?,'2')",
        [db.last_insert_rowid()],
    )
    .unwrap();
    let mut store = fixture.open();
    let snapshot = queue(&mut store);
    let rows = &snapshot["orders"];
    assert_eq!(snapshot["revision"], 7);
    assert_eq!(rows[0]["status"], "ACCEPTED");
    assert_eq!(rows[0]["evidence"], "verified base");
    assert_eq!(rows[1]["status"], "NEEDS_REVIEW");
    assert_eq!(rows[1]["assigned_by"], "1");
    assert_eq!(rows[2]["status"], "LOCKED");
    assert_eq!(rows[2]["pending_dependencies"], json!(["api"]));
    assert_eq!(rows[3]["status"], "READY");
    let own = store
        .execute(
            "3",
            &json!({"op":"project_plan","action":"queue","owner":"2"}),
        )
        .unwrap()
        .0;
    assert_eq!(own["orders"], json!([rows[3]]));
    assert_eq!(
        store
            .execute("1", &json!({"op":"project_plan","action":"read"}))
            .unwrap()
            .0,
        plan
    );
    drop(store);
    let mut store = fixture.open();
    assert_eq!(queue(&mut store), snapshot);
    store
        .execute_control(ControlCommand::SetProjectLeader {
            project_name: "demo".into(),
            agent_id: "3".into(),
        })
        .unwrap();
    let after = queue(&mut store);
    assert_eq!(after["orders"][1], rows[1]);
    assert_eq!(after["orders"][3]["blockers"], json!(["owner_not_member"]));
    let retry = json!({"op":"project_assign","task_id":"api","revision":7});
    let (result, wake, events) = store.execute_with_events("3", &retry).unwrap();
    assert!(events.is_empty() && wake.is_none());
    assert_eq!(result["thread_id"], rows[1]["submission_id"]);
    assert_eq!(
        store.execute("1", &retry).unwrap_err().code(),
        "only_leader_can_manage_plan"
    );
    let pending: i64 = db
        .query_row(
            "SELECT count(*) FROM messages WHERE read_ms IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pending, 1);
    store.execute("3",&json!({"op":"project_plan","action":"accept","task_id":"api","revision":7,"evidence":"api checked"})).unwrap();
    drop(store);
    let updated = queue(&mut fixture.open());
    assert_eq!(updated["orders"][1]["assigned_by"], "1");
    assert_eq!(updated["orders"][1]["evidence"], "api checked");
    assert_eq!(updated["orders"][2]["status"], "READY");
}

#[test]
fn revision_order_identity_and_atomic_rollback() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    assert_eq!(queue(&mut store)["orders"], json!([]));
    let mut save = json!({"op":"project_plan","action":"save","revision":0,"tasks":tasks()});
    store.execute("1", &save).unwrap();
    let old = queue(&mut store);
    assert_eq!(
        old["orders"][2]["pending_dependencies"],
        json!(["api", "base"])
    );
    save["revision"] = json!(1);
    save["tasks"].as_array_mut().unwrap().rotate_right(1);
    let db = fixture.db();
    db.execute_batch(
        "CREATE TRIGGER reject_save BEFORE UPDATE ON project_plans
        BEGIN SELECT RAISE(ABORT,'simulated failure'); END;",
    )
    .unwrap();
    assert!(store.execute("1", &save).is_err());
    assert_eq!(queue(&mut store), old);
    db.execute_batch("DROP TRIGGER reject_save").unwrap();
    store.execute("1", &save).unwrap();
    store
        .execute_control(ControlCommand::SetProjectStatus {
            project_name: "demo".into(),
            status: "paused".into(),
        })
        .unwrap();
    let new = queue(&mut store);
    assert_eq!(new["revision"], 2);
    assert_eq!(new["orders"][0]["position"], 1);
    assert_eq!(
        new["orders"][0]["work_order_id"],
        old["orders"][3]["work_order_id"]
    );
    assert_eq!(new["orders"][0]["blockers"], json!(["project_paused"]));
    assert_eq!(
        new["orders"][3]["blockers"],
        json!(["project_paused", "dependencies_pending"])
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM work_order_versions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        8
    );
}

#[test]
fn old_binary_acceptance_without_revision_bump_is_reconciled() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let plan = store
        .execute(
            "1",
            &json!({
                "op":"project_plan","action":"save","revision":0,"tasks":tasks()
            }),
        )
        .unwrap()
        .0;
    store
        .execute(
            "1",
            &json!({"op":"project_assign","revision":1,"task_id":"base"}),
        )
        .unwrap();
    let before = queue(&mut store);
    drop(store);

    let mut previous = plan;
    previous["accepted"]["base"] = json!("reviewed on old daemon");
    fixture
        .db()
        .execute(
            "UPDATE project_plans SET plan=? WHERE project_name='demo'",
            [previous.to_string()],
        )
        .unwrap();
    let after = queue(&mut fixture.open());
    assert_eq!(before["revision"], after["revision"]);
    assert_eq!(
        after["orders"][0]["work_order_id"],
        before["orders"][0]["work_order_id"]
    );
    assert_eq!(after["orders"][0]["status"], "ACCEPTED");
    assert_eq!(after["orders"][0]["evidence"], "reviewed on old daemon");
    assert_eq!(after["orders"][1]["status"], "READY");
}
