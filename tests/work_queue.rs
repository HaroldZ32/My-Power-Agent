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
    assert_eq!(rows[1]["status"], "LOCKED");
    assert_eq!(rows[1]["blockers"], json!(["confirm_assignment"]));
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
    let submit = json!({"op":"project_plan","action":"submit","task_id":"api","revision":7,
        "submission_id":rows[1]["submission_id"],"request_id":"resubmit","evidence":"api checks"});
    assert_eq!(
        store.execute("2", &submit).unwrap_err().code(),
        "confirm_plan_assignment"
    );
    let mut confirm = retry.clone();
    confirm["confirm_owner"] = json!("2");
    let (again, _, events) = store.execute_with_events("3", &confirm).unwrap();
    assert_eq!(again, result);
    assert_eq!(events.len(), 1);
    assert!(store
        .execute_with_events("3", &confirm)
        .unwrap()
        .2
        .is_empty());
    let proof = store.execute("2", &submit).unwrap().0;
    store
        .execute(
            "3",
            &json!({"op":"project_plan","action":"accept","task_id":"api","revision":7,
        "delivery_id":proof["delivery_id"],"evidence":"api checked"}),
        )
        .unwrap();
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

use agent_channel::store::WorkCommand as W;
fn internal(s: &mut Store, cmd: W) -> Value {
    s.execute_control(ControlCommand::Work(cmd)).unwrap().value
}
fn user(s: &mut Store, p: &str, r: Value) -> Value {
    internal(
        s,
        W::User {
            project: p.into(),
            request: r,
        },
    )
}
fn write(s: &mut Store, p: &str, mut r: Value) -> Value {
    r["version"] = user(s, p, json!({"action":"list"}))["version"].clone();
    r["request_id"] = json!(mint_random_hex(8).unwrap());
    user(s, p, r)
}
fn automatic(s: &mut Store, p: &str) {
    s.execute_control(ControlCommand::CreateProject {
        name: p.into(),
        location: "/tmp".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    write(s, p, json!({"action":"enable"}));
    for id in ["1", "2"] {
        if s.execute_control(ControlCommand::GetAgent { id: id.into() })
            .is_err()
        {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: id.into(),
                token_hash: sha256_hex(id),
                credentials_path: "/unused".into(),
            })
            .unwrap();
        }
        write(s, p, json!({"action":"join","agent":id,"harness":"codex"}));
    }
    write(s, p, json!({"action":"leader","agent":"1"}));
    write(s, p, json!({"action":"automatic","on":true}));
}
fn complete(s: &mut Store, job: &Value, result: Value) -> Value {
    let run = job["run"].as_str().unwrap().to_owned();
    internal(
        s,
        W::Stage {
            run: run.clone(),
            result,
        },
    );
    internal(s, W::Finish { run })
}
fn goal() -> Value {
    json!({"action":"create","outcome":"parse","scope":"parser","acceptance":"verified"})
}

#[test]
fn legacy_questions_require_a_fresh_claim_but_keep_the_original_note() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let lead = internal(&mut s, W::Next);
    complete(
        &mut s,
        &lead,
        json!({"action":"wait","note":"review","actions":[
        {"action":"create","owner":"2","outcome":"login","scope":"login","acceptance":"test"}]}),
    );
    let worker = internal(&mut s, W::Next);
    complete(
        &mut s,
        &worker,
        json!({"action":"wait","note":"legacy prompt"}),
    );
    let old = internal(&mut s, W::Next);
    f.db()
        .execute(
            "UPDATE work_boards SET body=json_remove(body,'$.orders[1].question_id',
        '$.orders[1].questions') WHERE project='a'",
            [],
        )
        .unwrap();
    f.db()
        .execute(
            "UPDATE run_environments SET claim=json_remove(claim,'$.questions') WHERE run=?",
            [old["run"].as_str().unwrap()],
        )
        .unwrap();
    let answer = json!({"action":"wait","note":"done","actions":[
        {"action":"answer","id":worker["order_id"],"note":"verified answer"}]});
    assert_eq!(
        complete(&mut s, &old, answer.clone())["error"],
        "stale_child_question"
    );
    let fresh = internal(&mut s, W::Next);
    assert_eq!(
        fresh["board"]["orders"][1]["questions"][0]["question"],
        "legacy prompt"
    );
    assert_eq!(complete(&mut s, &fresh, answer)["state"], "WAITING");
    let result = internal(&mut s, W::Next);
    assert_eq!(result["order"]["questions"][0]["answer"], "verified answer");
}

#[test]
fn answer_is_bound_to_the_question_in_the_leader_claim_even_after_restart() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let lead = internal(&mut s, W::Next);
    complete(
        &mut s,
        &lead,
        json!({"action":"wait","note":"review","actions":[
        {"action":"create","owner":"2","outcome":"login","scope":"login","acceptance":"test"}]}),
    );
    let first = internal(&mut s, W::Next);
    let id = &first["order_id"];
    complete(
        &mut s,
        &first,
        json!({"action":"wait","note":"A: how many failures?"}),
    );
    let old = internal(&mut s, W::Next);
    assert_eq!(old["board"]["orders"][1]["note"], "A: how many failures?");
    write(
        &mut s,
        "a",
        json!({"action":"answer","id":id,"note":"five"}),
    );
    let second = internal(&mut s, W::Next);
    assert_eq!(second["order"]["note"], "five");
    complete(
        &mut s,
        &second,
        json!({"action":"wait","note":"B: what duration?"}),
    );
    internal(
        &mut s,
        W::Stage {
            run: old["run"].as_str().unwrap().into(),
            result: json!({
        "action":"wait","note":"answered","actions":[
            {"action":"create","owner":"2","outcome":"must roll back","scope":"x","acceptance":"test"},
            {"action":"answer","id":id,"note":"old answer to A"}]}),
        },
    );
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    let res = internal(
        &mut s,
        W::Finish {
            run: old["run"].as_str().unwrap().into(),
        },
    );
    let b = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(b["orders"][1]["state"], "WAITING", "{res}");
    assert_eq!(res["error"], "stale_child_question");
    assert_eq!(b["orders"].as_array().unwrap().len(), 2);
    let child = &b["orders"][1];
    assert_eq!(child["note"], "B: what duration?");
    assert_eq!(child["questions"][0]["question"], "A: how many failures?");
    assert_eq!(child["questions"][0]["answer"], "five");
    assert_eq!(child["questions"][0]["answered_by"], "0");
    assert_ne!(child["questions"][0]["id"], child["question_id"]);
    assert_eq!(child["questions"][1]["id"], child["question_id"]);
    let stale = ControlCommand::Work(W::User {
        project: "a".into(),
        request: json!({
        "action":"answer","id":id,"version":b["version"],"request_id":"wrong",
        "question_id":child["questions"][0]["id"],"note":"wrong target"}),
    });
    assert!(s.execute_control(stale).is_err());
    let fresh = internal(&mut s, W::Next);
    assert_eq!(fresh["owner"], "1");
    assert!(internal(&mut s, W::Next).is_null());
    write(&mut s, "a", json!({"action":"priority","priority":3}));
    complete(
        &mut s,
        &fresh,
        json!({"action":"wait","note":"answered","actions":[
        {"action":"answer","id":id,"note":"ten minutes"}]}),
    );
    drop(s);
    let got = internal(&mut f.open(), W::Next);
    assert_eq!(got["owner"], "2");
    let o = &got["order"];
    assert!(o["question_id"].is_null());
    assert_eq!(o["questions"][1]["question"], "B: what duration?");
    assert_eq!(o["questions"][1]["answer"], "ten minutes");
    assert_eq!(o["questions"][1]["answered_by"], "1");
    assert!(!o.to_string().contains("old answer to A"));
}

#[test]
fn hierarchy_permissions_and_idempotency() {
    let f = Fixture::new();
    let mut s = f.open();
    let mut r = goal();
    r["request_id"] = json!("g");
    r["version"] = json!(0);
    let g = user(&mut s, "demo", r.clone());
    assert_eq!(g, user(&mut s, "demo", r.clone()));
    r["request_id"] = json!("g2");
    assert!(s
        .execute_control(ControlCommand::Work(W::User {
            project: "demo".into(),
            request: r.clone()
        }))
        .is_err());
    let mcp = |q: Value| json!({"op":"project_plan","action":"work","request":q});
    r["version"] = json!(1);
    assert_eq!(
        s.execute("1", &mcp(r.clone())).unwrap_err().code(),
        "only_user_can_issue_goal"
    );
    r["parent"] = g["id"].clone();
    r["owner"] = json!("2");
    r["hold"] = json!(true);
    r["approval"] = json!(true);
    assert!(s.execute("2", &mcp(r.clone())).is_err());
    let child = s.execute("1", &mcp(r)).unwrap().0["id"].clone();
    let start = |v: u64| mcp(json!({"action":"start","id":child,"request_id":"start","version":v}));
    assert!(s.execute("2", &start(2)).is_err());
    write(&mut s, "demo", json!({"action":"release","id":child}));
    assert!(s.execute("2", &start(3)).is_err());
    write(&mut s, "demo", json!({"action":"approve","id":child}));
    s.execute("2", &start(4)).unwrap();
    s.execute("2",&mcp(json!({"action":"submit","id":child,"version":5,"request_id":"sub","evidence":"tested"}))).unwrap();
    let review =
        mcp(json!({"action":"rework","id":child,"version":6,"request_id":"review","note":"retry"}));
    assert!(s.execute("2", &review).is_err());
    s.execute("1", &review).unwrap();
    assert_eq!(
        user(&mut s, "demo", json!({"action":"list"}))["orders"][1]["state"],
        "READY"
    );
}
#[test]
fn scheduled_work_survives_offline_review_and_honors_dependencies() {
    let f = Fixture::new();
    let db = f.db();
    db.execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let mut held = goal();
    held["hold"] = json!(true);
    write(&mut s, "a", held);
    let root = write(&mut s, "a", goal());
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["id"], root["id"]);
    assert!(job.get("hub").is_none());
    assert!(!job.to_string().contains("/unused"));
    assert_eq!(internal(&mut s, W::Next), Value::Null);
    let r = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"children","actions":[
            {"action":"create","owner":"2","scope":"a","outcome":"impl","acceptance":"test","ref":"a"},
            {"action":"create","owner":"2","scope":"b","outcome":"test","acceptance":"test","depends_on":["a"]}
        ]}),
    );
    assert_eq!(r["state"], "WAITING", "{r}");
    let first = internal(&mut s, W::Next);
    assert_eq!(first["order"]["scope"], "a");
    let run = first["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"submit","evidence":"commit A"}),
        },
    );
    assert_eq!(
        user(&mut s, "a", json!({"action":"list"}))["active_runs"][0]["closing"],
        true
    );
    drop(s);
    let mut s = f.open();
    assert_eq!(
        internal(&mut s, W::Recover)[0]["reply"]["evidence"],
        "commit A"
    );
    internal(&mut s, W::Finish { run });
    let leader = internal(&mut s, W::Next);
    assert_eq!(leader["owner"], "1");
    assert_eq!(internal(&mut s, W::Next), Value::Null);
    complete(
        &mut s,
        &leader,
        json!({"action":"wait","note":"tests","actions":[{"action":"accept","id":first["order"]["id"],"note":"approved"}]}),
    );
    let second = internal(&mut s, W::Next);
    assert_eq!(second["order"]["scope"], "b");
    assert_eq!(second["dependencies"][0]["result"], "commit A");
    complete(
        &mut s,
        &second,
        json!({"action":"submit","evidence":"passed","commit":"a".repeat(40)}),
    );
    let lead = internal(&mut s, W::Next);
    let done = complete(
        &mut s,
        &lead,
        json!({"action":"submit","evidence":"all done","commit":"a".repeat(40),"actions":[{"action":"accept","id":second["order"]["id"],"note":"ok"}]}),
    );
    assert_eq!(done["state"], "SUBMITTED");
    write(
        &mut s,
        "a",
        json!({"action":"accept","id":root["id"],"note":"approved"}),
    );
    assert!(internal(&mut s, W::Next).is_null());
}
#[test]
fn globally_exclusive_and_fair_across_projects() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    for p in ["a", "b"] {
        automatic(&mut s, p);
        write(&mut s, p, goal());
        write(&mut s, p, goal());
    }
    let a = internal(&mut s, W::Next);
    assert_eq!(a["project"], "a");
    assert!(internal(&mut s, W::Next).is_null());
    complete(&mut s, &a, json!({"action":"submit","evidence":"done"}));
    let b = internal(&mut s, W::Next);
    assert_eq!(b["project"], "b");
    liveness::sent(&mut s, &b);
    let lost = internal(&mut s, W::Recover);
    assert!(lost[0]["reply"]["error"].is_string());
    let r = internal(
        &mut s,
        W::Finish {
            run: b["run"].as_str().unwrap().into(),
        },
    );
    assert_eq!(r["state"], "WAITING");
    assert_eq!(internal(&mut s, W::Next)["project"], "a");
}

fn proposal(s: &mut Store, request: &Value, op: Value) -> W {
    let mut generated = internal(
        s,
        W::Director {
            device: None,
            request: request.clone(),
            generated: None,
        },
    );
    generated["version"] = generated["context"]["version"].clone();
    generated["reply"] = json!({"summary":"recommendation","operation":op});
    W::Director {
        device: None,
        request: request.clone(),
        generated: Some(generated),
    }
}
fn direct(r: Value) -> W {
    W::Director {
        device: None,
        request: r,
        generated: None,
    }
}
#[test]
fn manager_proposal_refresh_never_reuses_old_authority_or_loses_an_interrupted_suggestion() {
    let f = Fixture::new();
    let mut s = f.open();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "4".into(),
        name: "Manager".into(),
        token_hash: sha256_hex("4"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    internal(
        &mut s,
        direct(json!({"action":"appoint","agent":"4","projects":["demo"],
        "epoch":0,"level":2,"expires_ms":4102444800000i64})),
    );
    let first = write(&mut s, "demo", goal());
    let ask = json!({"action":"advise","project":"demo","request_id":"before","text":"reorder"});
    let op = json!({"action":"move","id":first["id"],"position":1});
    let initial = proposal(&mut s, &ask, op.clone());
    let other = write(&mut s, "demo", goal());
    let stale = internal(&mut s, initial);
    assert_eq!(stale["status"], "stale");
    assert_eq!(stale["reply"]["operation"], op);
    assert_eq!(stale["observed_version"], first["version"]);
    assert_eq!(stale["current_version"], other["version"]);
    let probe = internal(
        &mut s,
        direct(json!({"action":"inbox","project":"demo",
        "receipt_for":{"action":"advise","request_id":ask["request_id"]}})),
    );
    assert_eq!(probe["entries"][0]["decision"], stale);
    let refresh = |entry: &Value, key: &str| {
        let mut req = entry["refresh"].clone();
        req["request_id"] = json!(key);
        req
    };
    let fresh = refresh(&stale, "again");
    let call = proposal(&mut s, &fresh, op.clone());
    let pending = internal(&mut s, call);
    assert_eq!(pending["status"], "pending");
    assert_eq!(internal(&mut s, direct(fresh)), pending);
    write(&mut s, "demo", json!({"action":"hold","id":other["id"]}));
    let decide = |p: &Value| {
        direct(json!({"action":"decide","project":"demo","seq":p["seq"],"approve":true}))
    };
    let outdated = internal(&mut s, decide(&pending));
    assert_eq!(outdated["status"], "stale");
    assert_eq!(outdated["reply"]["operation"], op);
    let entry = refresh(&outdated, "next");
    drop(s);
    let mut s = f.open();
    let call = proposal(&mut s, &entry, op);
    let new = internal(&mut s, call);
    assert_ne!(new["seq"], pending["seq"]);
    assert_eq!(new["status"], "pending");
    assert_eq!(internal(&mut s, decide(&new))["status"], "approved");
    let inbox = internal(&mut s, direct(json!({"action":"inbox","project":"demo"})));
    assert_eq!(inbox["entries"].as_array().unwrap().len(), 3);
    assert_eq!(inbox["entries"][0]["status"], "stale");
    assert_eq!(inbox["entries"][1]["status"], "stale");
    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
    assert!(s
        .execute_control(ControlCommand::Work(direct(refresh(&outdated, "revoked"))))
        .is_err());
}

#[test]
fn human_retains_authority_over_independent_adviser_and_devices() {
    let f = Fixture::new();
    let mut s = f.open();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "4".into(),
        token_hash: sha256_hex("4"),
        name: "adviser".into(),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    let ask = json!({"action":"ask","request_id":"ask","project":"demo","text":"issue goal"});
    let command = proposal(&mut s, &ask, goal());
    let draft = internal(&mut s, command);
    assert_eq!(draft["status"], "pending");
    let decision =
        direct(json!({"action":"decide","seq":draft["seq"],"project":"demo","approve":true}));
    let accepted = internal(&mut s, decision.clone());
    assert_eq!(accepted["status"], "approved");
    assert_eq!(internal(&mut s, decision), accepted);
    assert!(s
        .execute_control(ControlCommand::Work(direct(
            json!({"action":"decide","project":"demo","approve":false,"seq":draft["seq"]})
        )))
        .is_err());
    let id = accepted["applied"]["id"].clone();
    let policy = |epoch, level| {
        direct(
            json!({"action":"appoint","agent":"4","projects":["demo"],"epoch":epoch,"level":level,"expires_ms":4102444800000i64}),
        )
    };
    internal(&mut s, policy(0, 1));
    let mut advise =
        json!({"action":"advise","project":"demo","text":"recommend","request_id":"advise"});
    let op = json!({"action":"move","id":id,"position":1});
    let command = proposal(&mut s, &advise, op.clone());
    let pending = internal(&mut s, command);
    assert_eq!(pending["status"], "pending");
    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
    assert!(s
        .execute_control(ControlCommand::Work(direct(
            json!({"action":"decide","project":"demo","approve":true,"seq":pending["seq"]})
        )))
        .is_err());
    internal(&mut s, policy(2, 2));
    advise["request_id"] = json!("new");
    let command = proposal(&mut s, &advise, op);
    let delegated = internal(&mut s, command);
    assert_eq!(delegated["status"], "delegated");
    let probe = internal(
        &mut s,
        direct(json!({"action":"inbox","project":"demo",
        "receipt_for":{"action":"advise","request_id":advise["request_id"]}})),
    );
    assert_eq!(probe["entries"][0]["decision"], delegated);
    assert!(!delegated["applied"].is_null());
    advise["request_id"] = json!("pause-ready");
    let command = proposal(&mut s, &advise, json!({"action":"hold","id":id}));
    assert_eq!(internal(&mut s, command)["status"], "delegated");
    advise["request_id"] = json!("release-held");
    let command = proposal(&mut s, &advise, json!({"action":"release","id":id}));
    assert_eq!(internal(&mut s, command)["status"], "pending");
    advise["request_id"] = json!("denied");
    let command = proposal(&mut s, &advise, json!({"action":"cancel","id":id}));
    assert_eq!(internal(&mut s, command)["status"], "pending");
    let token = internal(
        &mut s,
        direct(json!({"action":"pair","project":"demo","label":"desktop"})),
    );
    let check = W::Director {
        request: json!({"action":"inbox","project":"demo"}),
        generated: None,
        device: Some(sha256_hex(token["token"].as_str().unwrap())),
    };
    assert_eq!(internal(&mut s, check.clone())["board"]["project"], "demo");
    internal(
        &mut s,
        direct(json!({"action":"unpair","project":"demo","label":"desktop"})),
    );
    assert!(s.execute_control(ControlCommand::Work(check)).is_err());
}

#[test]
fn resident_plan_dispatch_alone_cannot_pass_review_and_unlock_dependents() {
    let f = Fixture::new();
    let mut s = f.open();
    let save = json!({"op":"project_plan","action":"save","revision":0,"tasks":tasks()});
    s.execute("1", &save).unwrap();
    let dispatch = json!({"op":"project_assign","task_id":"base","revision":1});
    let sent = s.execute("1", &dispatch).unwrap().0;
    let pending = |s: &mut Store, id: &str| {
        internal(
            s,
            W::ResidentPending {
                agent: id.into(),
                project: "demo".into(),
            },
        )["plan"]
            .clone()
    };
    assert_eq!(pending(&mut s, "2"), true);
    assert_eq!(pending(&mut s, "1"), false);
    let mut review = json!({"op":"project_plan","action":"accept","task_id":"base","revision":1,"evidence":"leader only"});
    assert_eq!(
        s.execute("1", &review).unwrap_err().code(),
        "task_delivery_required"
    );
    assert_eq!(queue(&mut s)["orders"][1]["status"], "LOCKED");
    let mut submit = json!({"op":"project_plan","action":"submit","task_id":"base","revision":1,
        "request_id":"submit-base","evidence":"checked empty input","submission_id":sent["thread_id"]});
    assert!(s.execute("3", &submit).is_err());
    assert!(s.execute("1", &submit).is_err());
    submit["submission_id"] = json!(0);
    assert!(s.execute("2", &submit).is_err());
    submit["submission_id"] = sent["thread_id"].clone();
    let (delivered, _, events) = s.execute_with_events("2", &submit).unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == "work_inbox" && e.agent_id.as_deref() == Some("1")));
    drop(s);
    let mut s = f.open();
    assert_eq!(pending(&mut s, "2"), false);
    assert_eq!(pending(&mut s, "1"), true);
    let (retry, _, events) = s.execute_with_events("2", &submit).unwrap();
    assert_eq!(delivered, retry);
    assert!(events.is_empty());
    submit["evidence"] = json!("changed");
    assert_eq!(
        s.execute("2", &submit).unwrap_err().code(),
        "request_id_conflict"
    );
    let rows = queue(&mut s);
    assert_eq!(rows["orders"][0]["status"], "NEEDS_REVIEW");
    assert_eq!(
        rows["orders"][0]["delivery"]["evidence"],
        "checked empty input"
    );
    assert_eq!(rows["orders"][1]["status"], "LOCKED");
    assert_eq!(s.execute("1", &dispatch).unwrap().0, sent);
    assert_eq!(
        s.execute("1", &review).unwrap_err().code(),
        "review_delivery_required"
    );
    review["delivery_id"] = json!("unseen");
    assert!(s.execute("1", &review).is_err());
    review["delivery_id"] = delivered["delivery_id"].clone();
    s.execute("1", &review).unwrap();
    assert_eq!(queue(&mut s)["orders"][1]["status"], "READY");
}

#[test]
fn resident_plan_submission_is_scoped_to_membership_and_revision() {
    let f = Fixture::new();
    let mut s = f.open();
    let mut save = json!({"op":"project_plan","action":"save","revision":0,"tasks":tasks()});
    s.execute("1", &save).unwrap();
    let dispatch = json!({"op":"project_assign","task_id":"base","revision":1});
    let sent = s.execute("1", &dispatch).unwrap().0;
    let mut submit = json!({"op":"project_plan","action":"submit","task_id":"base","revision":1,
        "request_id":"old","evidence":"tested","submission_id":sent["thread_id"]});
    f.db()
        .execute(
            "UPDATE project_members SET hired_ms=hired_ms+1 WHERE agent_id='2'",
            [],
        )
        .unwrap();
    assert_eq!(
        s.execute("2", &submit).unwrap_err().code(),
        "stale_plan_assignment"
    );
    assert_eq!(
        queue(&mut s)["orders"][0]["blockers"],
        json!(["revise_assignment"])
    );
    save["revision"] = json!(1);
    s.execute("1", &save).unwrap();
    assert_eq!(
        s.execute("2", &submit).unwrap_err().code(),
        "stale_plan_revision"
    );
    submit["revision"] = json!(2);
    assert!(s.execute("2", &submit).is_err());
}

#[test]
fn plan_acceptance_survives_reordering_but_not_changed_prerequisites() {
    let f = Fixture::new();
    let mut s = f.open();
    let save = |revision, tasks: Value| json!({"op":"project_plan","action":"save","revision":revision,"tasks":tasks});
    s.execute("1", &save(0, tasks())).unwrap();
    for id in ["base", "api", "test", "docs"] {
        let dispatch = s
            .execute(
                "1",
                &json!({"op":"project_assign","revision":1,"task_id":id}),
            )
            .unwrap()
            .0;
        let owner = if id == "docs" { "3" } else { "2" };
        let proof = s
            .execute(
                owner,
                &json!({"op":"project_plan","action":"submit","revision":1,
            "task_id":id,"submission_id":dispatch["thread_id"],"request_id":format!("proof-{id}"),
            "evidence":format!("verified {id}")}),
            )
            .unwrap()
            .0;
        s.execute(
            "1",
            &json!({"op":"project_plan","action":"accept","revision":1,"task_id":id,
            "delivery_id":proof["delivery_id"],"evidence":format!("reviewed {id}")}),
        )
        .unwrap();
    }
    let mut revised = tasks();
    revised.as_array_mut().unwrap().rotate_right(1);
    let saved = s.execute("1", &save(1, revised.clone())).unwrap().0;
    assert_eq!(saved["accepted"].as_object().unwrap().len(), 4);
    revised[1]["outcome"] = json!("different");
    let changed = s.execute("1", &save(2, revised)).unwrap().0;
    assert_eq!(changed["accepted"], json!({"docs":"reviewed docs"}));
    assert_eq!(queue(&mut s)["orders"][3]["status"], "LOCKED");
}

#[test]
fn priorities_do_not_preempt_and_pausing_preserves_delivery() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    for p in ["a", "b"] {
        automatic(&mut s, p);
        write(&mut s, p, goal());
        write(&mut s, p, goal());
    }
    write(&mut s, "b", json!({"action":"priority","priority":3}));
    let job = internal(&mut s, W::Next);
    assert_eq!(job["project"], "b");
    write(&mut s, "a", json!({"action":"priority","priority":4}));
    assert!(internal(&mut s, W::Next).is_null());
    let status = |p: &str, status: &str| ControlCommand::SetProjectStatus {
        project_name: p.into(),
        status: status.into(),
    };
    s.execute_control(status("b", "paused")).unwrap();
    let done = complete(
        &mut s,
        &job,
        json!({"action":"submit","evidence":"delivered"}),
    );
    assert_eq!(done["state"], "SUBMITTED");
    let job = internal(&mut s, W::Next);
    assert_eq!(job["project"], "a");
    s.execute_control(status("a", "aborted")).unwrap();
    let done = complete(&mut s, &job, json!({"action":"submit","evidence":"late"}));
    assert_eq!(done["state"], "CANCELLED");
    assert!(user(&mut s, "a", json!({"action":"list"}))["orders"]
        .as_array()
        .unwrap()
        .iter()
        .all(|o| o["state"] == "CANCELLED"));
    assert!(internal(&mut s, W::Next).is_null());
    s.execute_control(status("b", "active")).unwrap();
    assert_eq!(internal(&mut s, W::Next)["project"], "b");
}

#[test]
fn shared_agent_switches_role_without_inheriting_project_context() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    automatic(&mut s, "b");
    write(&mut s, "b", json!({"action":"leader","agent":"2"}));
    internal(
        &mut s,
        direct(
            json!({"action":"share_skill","project":"a","agent":"1","slug":"testing","content":"general skill"}),
        ),
    );
    write(&mut s, "a", goal());
    let a = internal(&mut s, W::Next);
    assert_eq!(a["leader"], true);
    complete(
        &mut s,
        &a,
        json!({"action":"submit","evidence":"private to a"}),
    );
    write(&mut s, "b", goal());
    let b = internal(&mut s, W::Next);
    complete(
        &mut s,
        &b,
        json!({"action":"wait","note":"review","actions":[{"action":"create","owner":"1","outcome":"check","scope":"t","acceptance":"verified"}]}),
    );
    let member = internal(&mut s, W::Next);
    assert_eq!(member["owner"], "1");
    assert_eq!(member["leader"], false);
    assert_eq!(member["skills"], a["skills"]);
    assert_eq!(member["skills"][0]["content"], "general skill");
    assert!(!member.to_string().contains("private to a"));
    assert_eq!(member["board"]["orders"].as_array().unwrap().len(), 1);
    let failed = complete(
        &mut s,
        &member,
        json!({"action":"submit","evidence":"fake","actions":[{"action":"accept","id":member["order_id"],"note":"invalid"}]}),
    );
    assert_eq!(failed["state"], "FAILED");
}

#[test]
fn secretary_proposes_plain_text_answer_with_no_git_authority() {
    let f = Fixture::new();
    let mut s = f.open();
    let q = s
        .execute(
            "1",
            &json!({"op":"ask_human","prompt":"Which branch?","request_id":"question"}),
        )
        .unwrap()
        .0;
    let ask =
        json!({"action":"ask","project":"demo","request_id":"answer","text":"please use main"});
    let ctx = internal(&mut s, direct(ask.clone()));
    assert_eq!(ctx["questions"][0]["id"], q["question_id"]);
    let proposed = proposal(
        &mut s,
        &ask,
        json!({"action":"answer_question","id":q["question_id"],"note":"main","grant_git_once":true}),
    );
    let seq = internal(&mut s, proposed)["seq"].clone();
    let decide = direct(json!({"action":"decide","project":"demo","approve":true,"seq":seq}));
    let out = s
        .execute_control(ControlCommand::Work(decide.clone()))
        .unwrap();
    assert_eq!(out.value["applied"]["delivered_to"], "1");
    assert!(out.value["applied"]["git_grant"].is_null());
    assert!(out.wake.is_some());
    let replay = s.execute_control(ControlCommand::Work(decide)).unwrap();
    assert_eq!(replay.value, out.value);
    assert!(replay.wake.is_none() && replay.events.is_empty());
}

#[test]
fn revising_a_goal_invalidates_only_affected_deliveries() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let first = write(&mut s, "a", goal());
    let mut dependent = goal();
    dependent["depends_on"] = json!([first["id"]]);
    write(&mut s, "a", dependent);
    write(&mut s, "a", goal());
    for _ in 0..3 {
        let job = internal(&mut s, W::Next);
        complete(&mut s, &job, json!({"action":"submit","evidence":"done"}));
        write(
            &mut s,
            "a",
            json!({"action":"accept","id":job["order_id"],"note":"ok"}),
        );
    }
    let revised = write(
        &mut s,
        "a",
        json!({"action":"revise","id":first["id"],"outcome":"fix","acceptance":"retest"}),
    );
    assert_eq!(revised["affected"].as_array().unwrap().len(), 2);
    let orders = user(&mut s, "a", json!({"action":"list"}))["orders"].clone();
    assert_eq!(orders[0]["state"], "READY");
    assert_eq!(orders[1]["state"], "LOCKED");
    assert_eq!(orders[2]["state"], "ACCEPTED");
}

#[test]
fn leader_cannot_claim_a_commit_without_an_accepted_child() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let job = internal(&mut s, W::Next);
    let finished = complete(
        &mut s,
        &job,
        json!({"action":"submit","evidence":"other branch","commit":"b".repeat(40)}),
    );
    assert_eq!(finished["state"], "FAILED");
    assert_eq!(finished["error"], "commit_not_from_accepted_child");
}

#[path = "work_queue/projects.rs"]
mod projects;

fn delegation(request: Value) -> W {
    W::Secretary { request }
}

fn accept_team(s: &mut Store, plan: &Value) -> Value {
    assert_eq!(plan["status"], "confirm", "{plan}");
    assert_eq!(plan["personnel_changes"][0]["to"], "leader");
    let change = &plan["personnel_changes"][0];
    assert!(change["before"].is_null() && change["after"]["identity"].is_string());
    assert_eq!(change["after"]["role"], "leader");
    let request = delegation(
        json!({"action":"confirm","operation_id":plan["operation_id"],"version":plan["version"],"approve":true}),
    );
    let accepted = internal(s, request.clone());
    assert_eq!(internal(s, request), accepted);
    accepted
}

fn step(plan: &Value) -> W {
    delegation(
        json!({"action":"advance","operation_id":plan["operation_id"],"step":plan["next"]["id"]}),
    )
}

#[test]
fn secretary_commits_team_and_goal_separately_and_rechecks_version_after_restart() {
    let fixture = Fixture::new();
    let mut s = fixture.open();
    s.execute_control(ControlCommand::CreateProject {
        name: "app".into(),
        location: "/source".into(),
        hub_git_path: "/work".into(),
    })
    .unwrap();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "81".into(),
        name: "Leader".into(),
        token_hash: sha256_hex("agent-81"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    let policy = json!({"roots":{"app":"/source"},"team":[{"agent":"81","harness":"codex"}],"allow":["team","create","move","rework","answer","automatic"]});
    internal(
        &mut s,
        delegation(json!({"action":"configure","version":0,"policy":policy})),
    );
    let request = delegation(
        json!({"action":"delegate","project":"app","request_id":"take","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":"o1"}),
    );
    let pending = internal(&mut s, request.clone());
    assert_eq!(internal(&mut s, step(&pending)), pending);
    let first = accept_team(&mut s, &pending);
    let second = internal(&mut s, step(&first));
    assert_eq!(second["next"]["action"], "create");
    assert_eq!(second["steps"][0]["receipt"]["leader"], "81");
    assert_ne!(first["next"]["id"], second["next"]["id"]);
    drop(s);
    let mut s = fixture.open();
    assert_eq!(internal(&mut s, request.clone()), second);
    assert_eq!(internal(&mut s, step(&first)), second);
    let done = internal(&mut s, step(&second));
    assert_eq!(done["status"], "done");
    assert_eq!(internal(&mut s, step(&second)), done);
    assert_eq!(internal(&mut s, request), done);
    let report =
        delegation(json!({"action":"send","project":"app","request_id":"report","text":"r1"}));
    assert!(
        matches!(s.execute_control(ControlCommand::Work(report)), Err(e) if e.code()=="structured_action_required")
    );
    let b = user(&mut s, "app", json!({"action":"list"}));
    let target = &b["orders"][0];
    let stale = internal(
        &mut s,
        delegation(
            json!({"action":"delegate","project":"app","request_id":"stale","expected_policy_version":1,"operation":{"kind":"move","position":1,"board_version":b["version"],"order_id":target["id"],"order_version":target["version"]}}),
        ),
    );
    write(&mut s, "app", goal());
    assert!(s
        .execute_control(ControlCommand::Work(step(&stale)))
        .is_err());
    let pending = internal(
        &mut s,
        delegation(
            json!({"action":"delegate","project":"app","request_id":"new","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change"},"text":"o1"}),
        ),
    );
    internal(
        &mut s,
        delegation(json!({"action":"configure","version":1,"policy":{}})),
    );
    assert!(s
        .execute_control(ControlCommand::Work(step(&pending)))
        .is_err());
    assert_eq!(
        user(&mut s, "app", json!({"action":"list"}))["orders"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let db = fixture.db();
    let n: i64 = db
        .query_row(
            "SELECT count(*) FROM work_log WHERE actor=(SELECT agent FROM secretary_service)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 2);
}

#[test]
fn secretary_answers_resident_questions_once_and_never_grants_git() {
    let f = Fixture::new();
    let mut s = f.open();
    internal(
        &mut s,
        delegation(json!({"action":"configure","version":0,
        "policy":{"roots":{"demo":"/unused"},"allow":["answer"]}})),
    );
    let question = s
        .execute(
            "1",
            &json!({"op":"ask_human","prompt":"q1","request_id":"which"}),
        )
        .unwrap()
        .0;
    let req = delegation(
        json!({"action":"delegate","project":"demo","request_id":"answer","expected_policy_version":1,"operation":{"kind":"answer_question","question_id":question["question_id"],"revision":question["submission_id"]},"text":"n1"}),
    );
    let plan = internal(&mut s, req);
    assert_eq!(plan["next"]["action"], "answer", "{plan}");
    let outcome = s
        .execute_control(ControlCommand::Work(step(&plan)))
        .unwrap();
    assert!(outcome.wake.is_some());
    assert_eq!(
        outcome.value["steps"][0]["receipt"]["question_id"],
        question["question_id"]
    );
    let retry = s
        .execute_control(ControlCommand::Work(step(&plan)))
        .unwrap();
    assert!(retry.wake.is_none());
    assert_eq!(outcome.value, retry.value);
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM git_grants", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[path = "work_queue/continuity.rs"]
mod continuity;

#[test]
fn migration_fences_only_its_own_project_and_does_not_change_automatic_preference() {
    let f = Fixture::new();
    let db = f.db();
    db.execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    automatic(&mut s, "b");
    write(&mut s, "a", goal());
    write(&mut s, "b", goal());
    db.execute(
        "INSERT INTO snapshot_migrations(id,uid,request_id,state,enabled,automatic,created_ms)
        SELECT 'm',uid,'pause','paused',1,1,1 FROM project_instances WHERE project='a'",
        [],
    )
    .unwrap();
    let a = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(a["automatic"], true);
    assert_eq!(a["migration_paused"], true);
    let live = internal(&mut s, W::Next);
    assert_eq!(live["project"], "b");
    complete(&mut s, &live, json!({"action":"wait","note":"pending"}));
    db.execute("UPDATE snapshot_migrations SET state='prepared'", [])
        .unwrap();
    drop(s);
    let mut s = f.open();
    assert!(internal(&mut s, W::Next).is_null());
    db.execute("UPDATE snapshot_migrations SET state='cancelled'", [])
        .unwrap();
    assert_eq!(internal(&mut s, W::Next)["project"], "a");
}

fn snapshot_project(f: &Fixture, s: &mut Store, project: &str) -> String {
    automatic(s, project);
    let db = f.db();
    let uid: String = db
        .query_row(
            "SELECT uid FROM project_instances WHERE project=?",
            [project],
            |r| r.get(0),
        )
        .unwrap();
    let id = mint_random_hex(16).unwrap();
    let source =
        json!({"order_id":null,"order_version":null,"run":null,"evidence":null,"external":null});
    let snap = json!({"id":id,"uid":uid,"format":"mpa-tree-v1-sha256","root":"0".repeat(64),"parents":[],"purpose":"baseline","source":source,"created_ms":1});
    db.execute(
        "INSERT INTO snapshot_operations VALUES(?,?,'baseline','input',?,'available',1)",
        params![id, uid, snap.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshots VALUES(?,?,'mpa-tree-v1-sha256',?,'[]','baseline',?,1)",
        params![id, uid, snap["root"].as_str(), source.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshot_projects VALUES(?,?,?,1,'{}')",
        params![uid, id, id],
    )
    .unwrap();
    db.execute(
        "UPDATE projects SET hub_git_path='' WHERE name=?",
        [project],
    )
    .unwrap();
    id
}

#[test]
fn snapshot_claim_freezes_order_and_input_and_keeps_global_agent_exclusion() {
    let f = Fixture::new();
    let db = f.db();
    db.execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    let baseline = snapshot_project(&f, &mut s, "a");
    automatic(&mut s, "b");
    let mut request = goal();
    request["write_paths"] = json!(["src"]);
    write(&mut s, "a", request);
    write(&mut s, "b", goal());
    let job = internal(&mut s, W::Next);
    assert_eq!(job["project"], "a");
    assert_eq!(job["snapshot"]["input"], baseline);
    assert_eq!(job["snapshot"]["baseline"], baseline);
    assert_eq!(job["snapshot"]["order_version"], job["order"]["version"]);
    assert_eq!(
        job["snapshot"]["write_paths"],
        json!([]),
        "leader has no write access"
    );
    assert!(job.get("hub").is_none());
    assert!(internal(&mut s, W::Next).is_null());
    let run = job["run"].as_str().unwrap().to_owned();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshot_pins WHERE binding=? AND id=?",
            params![run, baseline],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"submit","evidence":"claim","_changed_paths":[],"snapshot_id":baseline}),
        },
    );
    assert!(
        s.execute_control(ControlCommand::Work(W::Finish { run: run.clone() }))
            .is_err(),
        "a staged reply cannot bypass capture"
    );
    drop(s);
    let mut s = f.open();
    let pending = internal(&mut s, W::Recover);
    assert_eq!(pending[0]["snapshot"]["input"], baseline);
    assert!(
        pending[0]["reply"]["error"].is_string(),
        "unconfirmed stop must not deliver"
    );
    assert_eq!(internal(&mut s, W::Finish { run })["state"], "FAILED");
    assert_eq!(internal(&mut s, W::Next)["project"], "b");
}

#[test]
fn snapshot_missing_accepted_input_blocks_only_that_order() {
    let f = Fixture::new();
    let db = f.db();
    db.execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    let head = snapshot_project(&f, &mut s, "a");
    let id = write(&mut s, "a", goal())["id"].clone();
    let mut after = goal();
    after["depends_on"] = json!([id]);
    write(&mut s, "a", after);
    db.execute("UPDATE work_boards SET body=json_set(body,'$.orders[0].state','ACCEPTED') WHERE project='a'",[]).unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    let third = write(&mut s, "a", goal())["id"].clone();
    let blocked = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(blocked["orders"][1]["state"], "LOCKED");
    let screen = availability::people(&mut s);
    assert_eq!(availability::person(&screen, "1")["blocked"], 1);
    assert_eq!(availability::person(&screen, "1")["queued"], 1);
    assert_eq!(internal(&mut s, W::Next)["order_id"], third);
    assert!(
        db.query_row(
            "SELECT count(*) FROM snapshot_pins WHERE id=?",
            [head],
            |r| r.get::<_, i64>(0)
        )
        .unwrap()
            > 0
    );
}

#[path = "work_queue/contacts.rs"]
mod contacts;
#[path = "work_queue/direct_messages.rs"]
mod direct_messages;
#[path = "work_queue/environment.rs"]
mod environment;
#[path = "work_queue/meetings.rs"]
mod meetings;

#[test]
fn directory_resolves_on_demand_leaders_and_members_once_across_projects() {
    fn roles(s: &mut Store) -> Vec<(String, String)> {
        let people = s
            .execute_control(ControlCommand::People(json!({"action":"list"})))
            .unwrap()
            .value;
        people["people"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["role"] != "secretary")
            .map(|p| {
                (
                    p["id"].as_str().unwrap().to_string(),
                    p["role"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }
    let f = Fixture::new();
    let mut s = f.open();
    let expected = vec![
        ("1".into(), "leader".into()),
        ("2".into(), "member".into()),
        ("3".into(), "member".into()),
    ];
    assert_eq!(roles(&mut s), expected);
    f.db().execute("DELETE FROM project_members", []).unwrap();
    automatic(&mut s, "a");
    let mut appointments = expected;
    appointments[2].1 = "agent".into();
    assert_eq!(roles(&mut s), appointments);
    automatic(&mut s, "b");
    write(&mut s, "b", json!({"action":"leader","agent":"2"}));
    appointments[1].1 = "leader".into();
    assert_eq!(roles(&mut s), appointments);
    write(&mut s, "b", json!({"action":"leader","agent":"1"}));
    appointments[1].1 = "member".into();
    assert_eq!(roles(&mut s), appointments);
}

#[path = "work_queue/cards.rs"]
mod cards;

#[path = "work_queue/availability.rs"]
mod availability;

#[path = "work_queue/dispatch.rs"]
mod dispatch;

#[path = "work_queue/staffing.rs"]
mod staffing;

#[path = "work_queue/workspace.rs"]
mod workspace;

#[path = "work_queue/groups.rs"]
mod groups;

#[path = "work_queue/overview.rs"]
mod overview;
#[path = "work_queue/work_links.rs"]
mod work_links;

#[test]
fn git_verification_cannot_be_independent_of_its_transitive_author() {
    let fixture = Fixture::new();
    fixture
        .db()
        .execute("DELETE FROM project_members", [])
        .unwrap();
    let mut s = fixture.open();
    automatic(&mut s, "deps");
    write(
        &mut s,
        "deps",
        json!({"action":"join","agent":"3","harness":"codex"}),
    );
    let mut root = goal();
    root["require_independent"] = json!(true);
    write(&mut s, "deps", root);
    let lead = internal(&mut s, W::Next);
    complete(
        &mut s,
        &lead,
        json!({"action":"wait","note":"dependents","actions":[
            {"action":"create","ref":"a","owner":"2","scope":"first","outcome":"schema","acceptance":"test"},
            {"action":"create","ref":"b","owner":"3","scope":"second","outcome":"server","acceptance":"test","depends_on":["a"]},
            {"action":"create","owner":"3","scope":"third","outcome":"package","acceptance":"test","depends_on":["b"]}
        ]}),
    );
    for (step, sha) in ["a", "b", "c"].into_iter().enumerate() {
        let child = internal(&mut s, W::Next);
        let result = complete(
            &mut s,
            &child,
            json!({"action":"submit","evidence":"test","commit":sha.repeat(40)}),
        );
        assert_eq!(result["state"], "SUBMITTED", "{result}");
        let lead = internal(&mut s, W::Next);
        let id = &child["order"]["id"];
        let mut actions = vec![json!({"action":"accept","id":id,"note":"accepted"})];
        if step == 2 {
            actions.push(json!({"action":"create","owner":"2","scope":"check","outcome":"verify","acceptance":"tests",
             "verify_order":id,"verify_run":child["run"],"independent":true}));
        }
        complete(
            &mut s,
            &lead,
            json!({"action":"wait","note":"checking","actions":actions}),
        );
    }
    let board = user(&mut s, "deps", json!({"action":"list"}));
    assert_eq!(
        board["orders"][0]["note"],
        "independent_verification_required"
    );
    assert_eq!(board["orders"].as_array().unwrap().len(), 4);
    assert_eq!(board["orders"][3]["state"], "SUBMITTED");
}

#[path = "work_queue/interactive.rs"]
mod interactive;
#[path = "work_queue/liveness.rs"]
mod liveness;
#[path = "work_queue/scope.rs"]
mod scope;

#[path = "work_queue/continuation.rs"]
mod continuation;

#[path = "work_queue/briefing.rs"]
mod briefing;

#[path = "work_queue/coordination.rs"]
mod coordination;

#[test]
fn resident_choice_is_scoped_replayable_and_cannot_grant_git() {
    let fixture = Fixture::new();
    let mut s = fixture.open();
    let q = s
        .execute(
            "1",
            &json!({"op":"ask_human","kind":"git_push","question_id":"choice-a",
        "prompt":"Where should we review?","options":["alpha","beta"],
        "metadata":{"recommended":1,"private":"do not show"}}),
        )
        .unwrap()
        .0;
    let inbox = internal(&mut s, direct(json!({"action":"inbox","project":"demo"})));
    let item = &inbox["questions"][0];
    assert!(!item.to_string().contains("do not show"));
    assert_eq!(item["options"]["recommended"], 1);
    let mut reply = json!({"action":"question.respond","project":"demo","expected_instance":inbox["board"]["instance"],
        "question_id":q["question_id"],"revision":item["revision"],"choices":[2]});
    let answer = |s: &mut Store, r: Value| s.execute_control(ControlCommand::Work(direct(r)));
    for (key, value) in [
        ("revision", json!(1000)),
        ("choices", json!([0])),
        ("choices", json!([1, 2])),
        ("grant_git_once", json!(true)),
        ("expected_instance", json!("retired")),
    ] {
        let mut changed = reply.clone();
        changed[key] = value;
        assert!(answer(&mut s, changed).is_err());
    }
    let accepted = answer(&mut s, reply.clone()).unwrap();
    assert!(accepted.wake.is_some());
    drop(s);
    let mut s = fixture.open();
    let twice = answer(&mut s, reply.clone()).unwrap();
    assert!(twice.wake.is_none());
    assert_eq!(twice.value, accepted.value);
    reply["choices"] = json!([1]);
    assert!(answer(&mut s, reply).is_err());
    let db = fixture.db();
    let (count, body): (i64, String) = db
        .query_row(
            "SELECT count(*),payload FROM submissions WHERE destination='1' AND sender='0'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(count, 1);
    let payload: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(payload["answer"], "beta");
    assert!(payload["git_grant"].is_null());
}

#[test]
fn a_structured_member_wait_is_bound_to_the_current_claim() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let lead = internal(&mut s, W::Next);
    complete(
        &mut s,
        &lead,
        json!({"action":"wait","note":"review","actions":[
        {"action":"create","owner":"2","outcome":"export","scope":"format","acceptance":"test"}]}),
    );
    let first = internal(&mut s, W::Next);
    complete(
        &mut s,
        &first,
        json!({"action":"wait","note":"Which formats?","options":["CSV","TXT","JSON"],"multiple":true}),
    );
    let b = user(&mut s, "a", json!({"action":"list"}));
    let child = &b["orders"][1];
    let answer = json!({"action":"answer","id":child["id"],"question_id":child["question_id"],"choices":[1,3]});
    for bad in [json!([0]), json!([3, 3]), json!([4]), json!([])] {
        let mut wrong = answer.clone();
        wrong["choices"] = bad;
        wrong["version"] = b["version"].clone();
        wrong["request_id"] = json!("invalid");
        assert!(s
            .execute_control(ControlCommand::Work(W::User {
                project: "a".into(),
                request: wrong
            }))
            .is_err());
    }
    let fresh = internal(&mut s, W::Next);
    assert_eq!(fresh["owner"], "1");
    complete(
        &mut s,
        &fresh,
        json!({"action":"wait","note":"assigned","actions":[answer]}),
    );
    let resumed = internal(&mut f.open(), W::Next);
    assert_eq!(resumed["order"]["id"], first["order_id"]);
    assert_eq!(resumed["order"]["questions"][0]["answer"], "CSV\nJSON");
    assert_eq!(resumed["order"]["questions"][0]["answered_by"], "1");
}

#[path = "work_queue/secretary_dispatch.rs"]
mod secretary_dispatch;
