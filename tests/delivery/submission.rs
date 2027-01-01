//! Protocol-only. Build a real immutable submission, then exercise the local
//! review boundary with opaque values and no personal host or conversation.
use super::*;
use agent_channel::admin_client::AdminClient;
use agent_channel::store::{mint_random_hex, ControlCommand, Store, WorkCommand};

#[track_caller]
fn secretary(store: &mut Store, request: Value) -> Value {
    store
        .execute_control(ControlCommand::Work(WorkCommand::Secretary { request }))
        .unwrap()
        .value
}

fn pending() -> (TestProject, Value, Value) {
    let p = TestProject::new();
    p.assignment(VERIFY);
    let mut daemon = p.start();
    p.setup("a");
    p.join("63");
    p.write(json!({"action":"automatic","on":true}));
    submitted(&p, 0);
    p.write(json!({"action":"automatic","on":false}));
    let board = p.board();
    daemon.stop();
    let mut store = Store::open(
        &p.ws.state_dir().join("mailbox.sqlite3"),
        256,
        Default::default(),
    )
    .unwrap();
    let uid = &board["instance"];
    let order = &board["orders"][0];
    let profile = secretary(
        &mut store,
        json!({"action":"profile","role":"secretary","version":0,
        "profile":{"harness":"pi","model":"fixture/bench"}}),
    );
    secretary(
        &mut store,
        json!({"action":"access","version":profile["version"],"project":"snap","instance":uid,"enabled":true}),
    );
    let page = secretary(&mut store, json!({"action":"personal.list"}));
    let key = mint_random_hex(16).unwrap();
    secretary(
        &mut store,
        json!({"action":"personal.send","request_id":key,"to":page["peer"]["address"],
        "fingerprint":page["model"]["fingerprint"],"dispatch_protocol":2,"text":mint_random_hex(12).unwrap()}),
    );
    let turn = secretary(
        &mut store,
        json!({"action":"personal.acquire","request_id":key}),
    );
    let proposal = secretary(
        &mut store,
        json!({"action":"personal.tool","tool":"chat_goal",
        "request_id":key,"attempt":turn["starts"],"actor":turn["to"]["id"],
        "args":{"action":"accept","project_ref":uid,"order_id":order["id"],"revision":order["version"],
                "note":mint_random_hex(8).unwrap()}}),
    );
    assert_eq!(proposal["state"], "needs_review", "{proposal}");
    secretary(
        &mut store,
        json!({"action":"personal.finish","request_id":key,"attempt":turn["starts"],
        "answer":mint_random_hex(16).unwrap()}),
    );
    let card = secretary(
        &mut store,
        json!({"action":"personal.request","id":proposal["request"]}),
    );
    let input = &card["effect"]["input"];
    assert_eq!(input["action"], "version.promote");
    assert_eq!(input["snapshot_id"], order["integration"]["snapshot_id"]);
    assert_eq!(
        input["verification_run"],
        order["integration"]["verification"]["run"]
    );
    let decision = json!({"action":"personal.decide","id":card["id"],"revision":card["revision"],
        "decision":"approve","review_id":card["review_id"]});
    let plan = secretary(&mut store, decision.clone());
    assert_eq!(
        plan,
        json!({"verify_submission":{
            "project":"snap", "instance":uid,
            "from":card["effect"]["target"]["baseline"]["snapshot_id"],
            "to":order["integration"]["snapshot_id"]
        }})
    );
    let current = secretary(
        &mut store,
        json!({"action":"personal.request","id":card["id"]}),
    );
    assert_eq!(current["state"], "pending");
    assert!(current["decision"].is_null());
    (p, board, decision)
}

#[tokio::test]
async fn personal_version_approval_commits_the_exact_submission_and_review_once() {
    let (p, before, decision) = pending();
    let mut daemon = p.start();
    let admin = AdminClient::connect_unix(p.ws.state_dir().join("admin.sock"));
    let db = p.db();
    db.execute_batch(
        "CREATE TRIGGER interrupt_decision BEFORE UPDATE OF decision ON chat_requests
        WHEN NEW.state='done' AND EXISTS(SELECT 1 FROM snapshot_versions)
        BEGIN SELECT RAISE(ABORT,'receipt interruption'); END;",
    )
    .unwrap();
    assert!(admin.secretary(decision.clone()).await.is_err());
    let after = p.board();
    assert_eq!(after["project_version"], before["project_version"]);
    assert_eq!(after["orders"][0]["state"], "SUBMITTED");
    db.execute("DROP TRIGGER interrupt_decision", []).unwrap();
    let approved = admin.secretary(decision.clone()).await.unwrap();
    assert_eq!(approved["order_state"], "ACCEPTED");
    assert_eq!(approved["approved_revision"], 2);
    let head = p.board();
    assert_eq!(head["orders"][0]["state"], "ACCEPTED");
    assert_eq!(
        head["project_version"]["snapshot_id"],
        before["orders"][0]["integration"]["snapshot_id"]
    );
    daemon.stop();
    let _restart = p.start();
    let replay = admin.secretary(decision).await.unwrap();
    assert_eq!(replay["replay"], true);
    assert_eq!(replay["operation_id"], approved["operation_id"]);
    assert_eq!(p.board()["project_version"], head["project_version"]);
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshot_versions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn personal_version_approval_rechecks_the_grant_after_preflight() {
    let (p, before, decision) = pending();
    let _daemon = p.start();
    let admin = AdminClient::connect_unix(p.ws.state_dir().join("admin.sock"));
    let service = admin.secretary(json!({"action":"status"})).await.unwrap();
    admin.secretary(json!({"action":"access","version":service["version"],"project":"snap","instance":before["instance"],"enabled":false})).await.unwrap();
    assert!(admin.secretary(decision).await.is_err());
    let after = p.board();
    assert_eq!(after["project_version"], before["project_version"]);
    assert_eq!(after["orders"][0]["state"], "SUBMITTED");
}

#[test]
fn report_matches_the_verified_candidate_to_the_run_output() {
    let (p, board, _) = pending();
    let mut store = Store::open(
        &p.ws.state_dir().join("mailbox.sqlite3"),
        256,
        Default::default(),
    )
    .unwrap();
    secretary(&mut store, json!({"action":"tick","reports":true}));
    let order = &board["orders"][0];
    let submission = |store: &mut Store| {
        let page = secretary(store, json!({"action":"personal.list"}));
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| {
                t["order_receipt"]["order_id"] == order["id"]
                    && t["order_receipt"]["kind"] == "root_submitted"
            })
            .expect("current submission")["order_receipt"]["submission"]
            .clone()
    };
    let first = submission(&mut store);
    assert_eq!(first["snapshot"], order["snapshot_id"]);
    let proof = &order["integration"]["verification"];
    assert_ne!(proof["snapshot_id"], first["snapshot"]);
    assert_eq!(
        first["verified_candidate"],
        json!({"snapshot":proof["snapshot_id"],
        "root":proof["root"],"same_tree_as_output":true})
    );

    // Missing or inconsistent evidence must not suppress the underlying report.
    let db = p.db();
    let run = order["delivery_run"].as_str().unwrap();
    assert_eq!(
        db.execute(
            "UPDATE snapshot_runs SET seal=json_set(seal,'$.root',?1) WHERE run=?2",
            rusqlite::params![mint_random_hex(32).unwrap(), run]
        )
        .unwrap(),
        1
    );
    let stale = submission(&mut store);
    assert_eq!(stale["snapshot"], first["snapshot"]);
    assert!(stale.get("verified_candidate").is_none());
    assert_eq!(
        db.execute("UPDATE snapshot_runs SET seal=NULL WHERE run=?", [run])
            .unwrap(),
        1
    );
    let missing = submission(&mut store);
    assert_eq!(missing["snapshot"], first["snapshot"]);
    assert!(missing.get("verified_candidate").is_none());
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshot_versions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn delivery_output_indexes_only_the_current_local_selection() {
    let (p, mut daemon, version) = ready();
    daemon.stop();
    let mut store = Store::open(
        &p.ws.state_dir().join("mailbox.sqlite3"),
        256,
        Default::default(),
    )
    .unwrap();
    let profile = secretary(
        &mut store,
        json!({"action":"profile","role":"secretary","version":0,
            "profile":{"harness":"pi","model":"fixture/bench"}}),
    );
    secretary(
        &mut store,
        json!({"action":"access","version":profile["version"],"project":"snap",
            "instance":version["uid"],"enabled":true}),
    );
    let page = secretary(&mut store, json!({"action":"personal.list"}));
    let key = mint_random_hex(16).unwrap();
    let path = p.ws.root.join(mint_random_hex(12).unwrap());
    secretary(
        &mut store,
        json!({"action":"personal.send","request_id":key,"to":page["peer"]["address"],
            "fingerprint":page["model"]["fingerprint"],"dispatch_protocol":2,
            "text":mint_random_hex(12).unwrap(),"local_sources":[path]}),
    );
    let turn = secretary(
        &mut store,
        json!({"action":"personal.acquire","request_id":key}),
    );
    let propose = |store: &mut Store, output: u8| {
        secretary(
            store,
            json!({"action":"personal.tool","tool":"chat_delivery",
                "request_id":key,"attempt":turn["starts"],"actor":turn["to"]["id"],
                "args":{"action":"prepare","project":"snap","goal":version["order_id"],
                    "method":"directory","output":output}}),
        )
    };
    let absent = propose(&mut store, 2);
    assert_eq!(absent["state"], "unavailable", "{absent}");
    assert_eq!(absent["reason"], "supply_local_output");
    assert!(absent["next_steps"][0]
        .as_str()
        .unwrap()
        .contains("Add local source"));
    assert!(absent["request"].is_null());
    assert!(!absent.to_string().contains(path.to_str().unwrap()));

    // The store hands the selected path to the local inspector. Only the
    // control plane can check this destination before a review is offered.
    let found = propose(&mut store, 1);
    let local = &found["local_inspection"];
    assert_eq!(local["operation"], "delivery_local");
    assert_eq!(local["order"]["destination"], json!(path));
    assert_eq!(local["order"]["source"]["revision"], 2);
    assert!(found["request"].is_null());
    assert!(!path.exists());
    assert_eq!(
        p.db()
            .query_row("SELECT count(*) FROM delivery_orders", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
