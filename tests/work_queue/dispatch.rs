//! A dispatch is for one root and its descendants. No test turns on
//! project-wide execution as a prerequisite for the first claim.
use super::*;

include!("../fixtures/previous_writer.rs");

fn project(s: &mut Store, p: &str, leader: &str) {
    s.execute_control(ControlCommand::CreateProject {
        name: p.into(),
        location: "/tmp".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    write(s, p, json!({"action":"enable"}));
    for id in ["1", "2", "3"] {
        write(s, p, json!({"action":"join","agent":id,"harness":"codex"}));
    }
    write(s, p, json!({"action":"leader","agent":leader}));
}
fn setup() -> (Fixture, Store) {
    let f = Fixture::new();
    f.db()
        .execute_batch("DELETE FROM project_members; UPDATE projects SET leader_id=NULL;")
        .unwrap();
    let mut s = f.open();
    project(&mut s, "a", "1");
    (f, s)
}
fn board(s: &mut Store) -> Value {
    user(s, "a", json!({"action":"list"}))
}
fn task(outcome: &str) -> Value {
    json!({"action":"create","outcome":outcome,"scope":"app","acceptance":"checks","dispatch_intent":"execute","write_paths":["src","tests"]})
}
fn next(s: &mut Store) -> Value {
    internal(s, W::Next)
}
fn submit(s: &mut Store, job: &Value) {
    let receipt = complete(
        s,
        job,
        json!({"action":"submit","evidence":"reproduced and verified"}),
    );
    assert_eq!(receipt["state"], "SUBMITTED", "{receipt}");
}
fn call(s: &mut Store, request: Value) -> Result<Value, String> {
    s.execute_control(ControlCommand::Work(W::User {
        project: "a".into(),
        request,
    }))
    .map(|o| o.value)
    .map_err(|e| e.code().to_owned())
}
fn count(f: &Fixture, sql: &str) -> i64 {
    f.db().query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn v09_claim_lands_with_the_attempt_and_does_not_enable_the_project() {
    let (f, mut s) = setup();
    let before = board(&mut s);
    assert_eq!(before["automatic"], false);
    assert_eq!(before["stopped"], false);
    let mut request = task("new work");
    request["request_id"] = json!("once");
    request["version"] = before["version"].clone();
    let issued = call(&mut s, request.clone()).unwrap();
    assert_eq!(issued, call(&mut s, request).unwrap());
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
    f.db().execute_batch("CREATE TRIGGER abort_claim BEFORE INSERT ON order_attempts BEGIN SELECT RAISE(ABORT,'disk fault'); END").unwrap();
    assert!(s.execute_control(ControlCommand::Work(W::Next)).is_err());
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
    assert_eq!(count(&f, "SELECT count(*) FROM run_environments"), 0);
    f.db().execute_batch("DROP TRIGGER abort_claim").unwrap();
    let job = next(&mut s);
    assert_eq!(job["order_id"], issued["id"]);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts a JOIN work_runs w ON w.id=a.run
        JOIN run_environments e ON e.run=w.id WHERE a.order_id=w.order_id AND a.owner=w.owner
        AND e.claim->>'owner_identity'=a.identity AND e.claim->>'order_version'=a.input_version
        AND a.state='claimed' AND a.ended_ms IS NULL"
        ),
        1
    );
    assert!(next(&mut s).is_null());
    submit(&mut s, &job);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts WHERE state='completed' AND ended_ms IS NOT NULL"
        ),
        1
    );
    assert_eq!(board(&mut s)["automatic"], false);
    assert!(next(&mut s).is_null());
}

#[test]
fn v04_leader_completes_a_read_only_plan_before_authorizing_any_writes() {
    for (kind, ceiling, chosen, ok) in [
        ("change", json!([]), json!(["src/app"]), true),
        ("change", json!(["src"]), json!(["src/lib"]), true),
        ("change", json!(["src"]), json!(["tests"]), false),
        ("read_only", json!([]), json!(["src"]), false),
        ("read_only", json!([]), json!([]), true),
    ] {
        let (_f, mut s) = setup();
        write(
            &mut s,
            "a",
            json!({"action":"create","outcome":"inspect the parser","work_kind":kind,"planning":true,
            "write_paths":ceiling,"dispatch_intent":"execute"}),
        );
        let leader = next(&mut s);
        assert_eq!(leader["order"]["planning"], true);
        let reply = json!({"action":"wait","note":"member work",
            "plan":{"scope":"parser","acceptance":"two cases","verification":"cargo test","write_paths":chosen},
            "actions":[{"action":"create","owner":"2","outcome":"evidence","scope":"fixture","acceptance":"report","write_paths":chosen}]});
        let result = complete(&mut s, &leader, reply);
        if ok {
            assert_eq!(result["state"], "WAITING", "{result}");
            let job = next(&mut s);
            assert_eq!(job["owner"], "2");
            assert_eq!(job["order"]["parent"], leader["order_id"]);
            let root = &board(&mut s)["orders"][0];
            assert!(root.get("planning").is_none());
            assert!(root["acceptance"].as_str().unwrap().contains("cargo test"));
            if kind == "read_only" {
                assert!(job["order"]["write_paths"].is_null());
                let denied = complete(
                    &mut s,
                    &job,
                    json!({"action":"scope.request","reason":"expand","write_paths":["."]}),
                );
                assert_eq!(denied["error"], "read_only_assignment");
            }
        } else {
            assert_eq!(result["state"], "FAILED", "{result}");
            assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
            assert!(next(&mut s).is_null());
        }
    }
}

#[test]
fn v04_planning_never_grants_implicit_writes_or_ignores_a_configured_empty_allowlist() {
    for supplied in [false, true] {
        let (f, mut s) = setup();
        f.db()
            .execute(
                "UPDATE secretary_service SET policy=json_set(policy,'$.snapshots.a',json(?))",
                [json!({"digest":"ro","write_paths":[]}).to_string()],
            )
            .unwrap();
        write(
            &mut s,
            "a",
            json!({"action":"create","outcome":"inspect the parser","work_kind":"change","planning":true,
            "write_paths":["src"],"dispatch_intent":"execute"}),
        );
        let job = next(&mut s);
        let mut r = json!({"action":"wait","note":"new work","actions":[{"action":"create","owner":"2",
            "outcome":"work","scope":"new","acceptance":"proof","write_paths":["src"]}]});
        if supplied {
            r["plan"] =
                json!({"scope":"x","acceptance":"ok","verification":"test","write_paths":["src"]});
        }
        assert_eq!(complete(&mut s, &job, r)["state"], "FAILED");
        assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn v10_releasing_one_root_preserves_history_and_other_scheduling_locks() {
    let (f, mut s) = setup();
    let old = write(&mut s, "a", goal())["id"].clone();
    f.db().execute("DELETE FROM order_dispatch", []).unwrap();
    let queued = write(&mut s, "a", goal())["id"].clone();
    for id in [&old, &queued] {
        write(&mut s, "a", json!({"action":"hold","id":id}));
        write(&mut s, "a", json!({"action":"release","id":id}));
    }
    let b = board(&mut s);
    assert_eq!(b["orders"][0]["dispatch_blocker"], "historical_hold");
    assert_eq!(b["orders"][1]["dispatch_blocker"], "queued");
    assert!(next(&mut s).is_null());
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let job = next(&mut s);
    assert_eq!(job["order_id"], queued);
    submit(&mut s, &job);
    assert!(next(&mut s).is_null());
}

#[test]
fn v10_resident_attempt_survives_a_root_hold_but_a_child_cannot_start() {
    let f = Fixture::new();
    let mut s = f.open();
    let id = write(&mut s, "demo", goal())["id"].clone();
    let act = |s: &mut Store, actor: &str, mut request: Value| {
        request["version"] = user(s, "demo", json!({"action":"list"}))["version"].clone();
        request["request_id"] = json!(mint_random_hex(8).unwrap());
        s.execute(
            actor,
            &json!({"op":"project_plan","action":"work","request":request}),
        )
        .map(|v| v.0)
    };
    let claim = act(&mut s, "1", json!({"action":"start","id":id})).unwrap();
    assert!(claim["attempt"].is_string());
    write(&mut s, "demo", json!({"action":"hold","id":id}));
    let scope = internal(
        &mut s,
        W::ResidentScope {
            project: "demo".into(),
            agent: "1".into(),
        },
    );
    assert_eq!(scope["run"], claim["attempt"]);
    let child = act(
        &mut s,
        "1",
        json!({"action":"create","parent":id,"owner":"2",
        "scope":"app","outcome":"docs","acceptance":"proof"}),
    )
    .unwrap()["id"]
        .clone();
    act(
        &mut s,
        "1",
        json!({"action":"wait","id":id,"attempt":claim["attempt"],"note":"checking"}),
    )
    .unwrap();
    assert!(act(&mut s, "1", json!({"action":"release","id":id})).is_err());
    assert!(act(&mut s, "2", json!({"action":"start","id":child})).is_err());
    write(&mut s, "demo", json!({"action":"release","id":id}));
    assert!(act(&mut s, "2", json!({"action":"start","id":child})).unwrap()["attempt"].is_string());
}

#[test]
fn v10_project_stop_and_manual_holds_are_independent_across_restarts() {
    let (f, mut s) = setup();
    let a = write(&mut s, "a", task("in flight"));
    let job = next(&mut s);
    assert_eq!(job["order_id"], a["id"]);
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    submit(&mut s, &job);
    let b = write(&mut s, "a", task("ordinary"));
    for intent in ["draft", "hold"] {
        let mut r = task(intent);
        r["dispatch_intent"] = json!(intent);
        write(&mut s, "a", r);
    }
    let c = write(&mut s, "a", task("cancelled"));
    write(&mut s, "a", json!({"action":"cancel","id":c["id"]}));
    drop(s);
    let mut s = f.open();
    assert_eq!(board(&mut s)["stopped"], true);
    assert!(next(&mut s).is_null());
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let ordinary = next(&mut s);
    assert_eq!(ordinary["order_id"], b["id"]);
    submit(&mut s, &ordinary);
    assert!(next(&mut s).is_null());
    let board = board(&mut s);
    assert_eq!(board["orders"][2]["state"], "DRAFT");
    assert_eq!(board["orders"][3]["blockers"], json!(["manual"]));
    assert_eq!(board["orders"][4]["state"], "CANCELLED");
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 2);
}

#[test]
fn v11_conflicting_subtrees_queue_while_distinct_members_can_finish_out_of_order() {
    for path in ["src/mod", "tests"] {
        let (f, mut s) = setup();
        write(&mut s, "a", task("concurrent"));
        let leader = next(&mut s);
        let result = complete(
            &mut s,
            &leader,
            json!({"action":"wait","note":"building","actions":[
                {"action":"create","owner":"2","outcome":"A","scope":"A","acceptance":"evidence","write_paths":["src"]},
                {"action":"create","owner":"3","outcome":"B","scope":"B","acceptance":"evidence","write_paths":[path]}
            ]}),
        );
        assert_eq!(result["state"], "WAITING");
        let a = next(&mut s);
        assert_eq!(a["owner"], "2");
        let mut b = next(&mut s);
        if path == "tests" {
            assert_eq!(b["owner"], "3");
            submit(&mut s, &b);
            assert_eq!(count(&f,"SELECT count(*) FROM work_runs a,work_runs b WHERE a.owner='2' AND b.owner='3' AND a.ended_ms IS NULL AND b.ended_ms IS NOT NULL"),1);
            submit(&mut s, &a);
        } else {
            assert!(b.is_null(), "{b}");
            assert_eq!(
                board(&mut s)["orders"][2]["blockers"],
                json!(["write_conflict"])
            );
            submit(&mut s, &a);
            b = next(&mut s);
            if b["owner"] == "1" {
                b = next(&mut s);
            }
            assert_eq!(b["owner"], "3");
        }
    }
}

#[test]
fn v11_an_occupied_owner_cannot_hide_a_different_project_or_starve_it() {
    let (_f, mut s) = setup();
    project(&mut s, "b", "1");
    project(&mut s, "c", "3");
    write(&mut s, "a", json!({"action":"priority","priority":3}));
    for i in 0..8 {
        write(&mut s, "a", task(&format!("high-{i}")));
    }
    write(&mut s, "b", task("low"));
    write(&mut s, "c", task("independent"));
    let a = next(&mut s);
    assert_eq!(a["project"], "a");
    let c = next(&mut s);
    assert_eq!(c["project"], "c");
    assert_eq!(c["owner"], "3");
    submit(&mut s, &c);
    assert!(next(&mut s).is_null());
    submit(&mut s, &a);
    let mut seen = false;
    for _ in 0..5 {
        let job = next(&mut s);
        if job["project"] == "b" {
            seen = true;
            break;
        }
        submit(&mut s, &job);
    }
    assert!(seen);
}

#[test]
fn v12_rework_and_verified_subtasks_continue_beyond_old_limits() {
    let (f, mut s) = setup();
    let id = write(&mut s, "a", task("long"))["id"].clone();
    for n in 0..7 {
        let job = next(&mut s);
        assert_eq!(job["order_id"], id);
        let wait = complete(
            &mut s,
            &job,
            json!({"action":"wait","note":"review the evidence","actions":[
                {"action":"create","outcome":format!("step {n}"),"owner":"2","scope":format!("work {n}"),"acceptance":"test"}
            ]}),
        );
        assert_eq!(wait["state"], "WAITING", "{wait}");
        let member = next(&mut s);
        assert_eq!(member["owner"], "2");
        if n == 3 {
            assert_eq!(
                complete(&mut s, &member, json!({"error":"member failure"}))["state"],
                "FAILED"
            );
            let lead = next(&mut s);
            let retry = complete(
                &mut s,
                &lead,
                json!({"action":"wait","note":"recover","actions":[{"action":"retry","id":member["order_id"]}]}),
            );
            assert_eq!(retry["state"], "WAITING", "{retry}");
            let retry = next(&mut s);
            assert_eq!(retry["order_id"], member["order_id"]);
            submit(&mut s, &retry);
        } else {
            submit(&mut s, &member);
        }
        let review = next(&mut s);
        assert_eq!(review["owner"], "1");
        let accepted = complete(
            &mut s,
            &review,
            json!({"action":"submit","evidence":"verified","actions":[
                {"action":"accept","id":member["order_id"],"note":"verified","delivery_run":member["run"],"version":2}
            ]}),
        );
        assert_eq!(accepted["state"], "SUBMITTED", "{accepted}");
        if n < 6 {
            write(
                &mut s,
                "a",
                json!({"action":"rework","id":id,"note":"next case"}),
            );
        }
    }
    assert!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts WHERE ended_ms IS NOT NULL"
        ) > 12
    );
    assert_eq!(count(&f, "SELECT count(*) FROM goal_grants"), 0);
}

#[test]
fn v12_a_long_history_is_preserved_and_does_not_displace_the_next_claim() {
    let (f, mut s) = setup();
    write(&mut s, "a", task("seed"));
    let mut raw: Value = serde_json::from_str(
        &f.db()
            .query_row("SELECT body FROM work_boards WHERE project='a'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    let mut seed = raw["orders"][0].clone();
    seed["state"] = json!("ACCEPTED");
    let mut rows = Vec::new();
    for i in 0..1025 {
        seed["id"] = json!(format!("WO-legacy-{i}"));
        rows.push(seed.clone());
    }
    raw["orders"] = json!(rows);
    f.db()
        .execute(
            "UPDATE work_boards SET body=? WHERE project='a'",
            [raw.to_string()],
        )
        .unwrap();
    let created = write(&mut s, "a", task("fresh"));
    let before = board(&mut s);
    let invalid = s.execute_control(ControlCommand::Work(W::User {
        project: "a".into(),
        request: json!({"action":"move","id":created["id"],"position":1027,
            "version":before["version"],"request_id":"outside-current-queue"}),
    }));
    assert!(invalid
        .err()
        .unwrap()
        .to_string()
        .contains("invalid_position"));
    assert_eq!(board(&mut s)["version"], before["version"]);
    write(
        &mut s,
        "a",
        json!({"action":"move","id":created["id"],"position":1025}),
    );
    assert_eq!(board(&mut s)["orders"][1024]["id"], created["id"]);
    let job = next(&mut s);
    assert_eq!(job["order_id"], created["id"]);
    submit(&mut s, &job);
    let current = board(&mut s);
    assert_eq!(current["orders"].as_array().unwrap().len(), 1026);
    assert_eq!(current["orders"][1025]["id"], "WO-legacy-1024");
}

#[test]
fn v25_writer56_registered_receipts_are_normalized_without_rebinding_the_source() {
    use agent_channel::store::dispatch::{seal, Action, Item, Source};
    for expected in ["execute", "historical", "reconcile", "draft"] {
        let (f, mut s) = setup();
        if matches!(expected, "execute" | "reconcile") {
            write(&mut s, "a", json!({"action":"automatic","on":true}));
        }
        let mut request = goal();
        request["draft"] = json!(expected == "draft");
        let id = write(&mut s, "a", request)["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let uid = board(&mut s)["instance"].as_str().unwrap().to_owned();
        drop(s);

        // The writer-56 secretary committed Item::complete before the
        // per-order admission layer existed. Exercise that exact SQL path.
        let mut db = f.db();
        let tx = db.transaction().unwrap();
        tx.execute("DELETE FROM order_dispatch", []).unwrap();
        let source = Source {
            issuer: "0",
            device: "local",
            request: "legacy",
            audience: "secretary",
            session: "old",
            original: "Register the parse goal in project a",
        }
        .record(&tx)
        .unwrap();
        let item = Item {
            uid: &uid,
            source: &source,
            slot: 0,
        };
        item.freeze(&tx, "parse", &json!({"scope":"parser"}))
            .unwrap();
        seal(&tx, &source).unwrap();
        item.reserve(&tx, Action::Root, "legacy-root", "r1")
            .unwrap();
        let receipt = json!({"goal":id});
        item.complete(&tx, Action::Root, "r1", &receipt).unwrap();
        if expected == "reconcile" {
            tx.execute(
                "INSERT INTO goal_grants VALUES(?1,'legacy',?2,'exhausted',0,'{}',0)",
                params![uid, id],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        previous_writer(&db, 56);
        assert_eq!(
            count(
                &f,
                "SELECT count(*) FROM order_dispatch WHERE intent='registered'"
            ),
            1
        );
        for _ in 0..2 {
            let _reopened = f.open();
            let preserved = db.query_row(
                "SELECT intent FROM order_dispatch WHERE uid=? AND order_id=? AND source=? AND slot=0
                 AND constraints_json->>'scope'='parser'",
                params![uid,id,source], |r| r.get::<_,String>(0),
            ).unwrap();
            assert_eq!(preserved, expected);
            assert_eq!(
                item.lookup(&db, Action::Root)
                    .unwrap()
                    .unwrap()
                    .receipt
                    .as_ref(),
                Some(&receipt)
            );
        }
        let mut s = f.open();
        if expected != "execute" {
            assert!(next(&mut s).is_null());
            write(&mut s, "a", json!({"action":"automatic","on":true}));
            assert!(next(&mut s).is_null());
            let action = if expected == "draft" {
                "publish"
            } else {
                "resume"
            };
            write(
                &mut s,
                "a",
                json!({"action":action,"expected_instance":uid,"id":id,"note":"reviewed explicitly",
                       "reconciled":expected=="reconcile"}),
            );
        }
        let job = next(&mut s);
        assert_eq!(job["order_id"], id, "{expected}");
        assert!(next(&mut s).is_null());
    }
}

#[test]
fn v25_historical_pauses_survive_new_work_and_a_project_resume() {
    let (f, mut s) = setup();
    let old = write(&mut s, "a", goal());
    let limited = write(&mut s, "a", task("previous limited approval"));
    let uid = board(&mut s)["instance"].clone();
    f.db().execute_batch("DELETE FROM order_dispatch;").unwrap();
    f.db()
        .execute(
            "INSERT INTO goal_grants VALUES(?1,'legacy',?2,'exhausted',0,'{}',0)",
            params![uid.as_str(), limited["id"].as_str()],
        )
        .unwrap();
    let new = write(&mut s, "a", task("fresh"));
    let job = next(&mut s);
    assert_eq!(job["order_id"], new["id"]);
    submit(&mut s, &job);
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    assert!(next(&mut s).is_null());
    assert_eq!(
        board(&mut s)["orders"][0]["dispatch_blocker"],
        "historical_hold"
    );
    assert_eq!(
        board(&mut s)["orders"][1]["dispatch_blocker"],
        "pending_reconciliation"
    );
    write(
        &mut s,
        "a",
        json!({"action":"resume","expected_instance":uid,"id":old["id"],"note":"user selected this one"}),
    );
    let resumed = next(&mut s);
    assert_eq!(resumed["order_id"], old["id"]);
    submit(&mut s, &resumed);
    assert!(next(&mut s).is_null());
}

#[test]
fn v26_only_old_read_receipts_survive_and_no_client_can_mint_a_grant() {
    let (f, mut s) = setup();
    let uid = board(&mut s)["instance"].clone();
    let grant = json!({"action":"grant.apply","expected_instance":uid,"goal":"old","max_calls":12,"request_id":"old"});
    for action in [
        "grant.list",
        "grant.preview",
        "grant.apply",
        "grant.stop",
        "grant.pause",
    ] {
        let mut request = grant.clone();
        request["action"] = json!(action);
        assert_eq!(
            call(&mut s, request).unwrap_err(),
            "goal_execution_grants_retired_upgrade_client"
        );
    }
    f.db().execute("INSERT INTO work_log(project,actor,request_id,request,response,created_ms) VALUES('a','0','old',?,'{\"receipt\":\"historical\"}',1)",
        [grant.to_string()]).unwrap();
    assert_eq!(
        call(&mut s, grant.clone()).unwrap()["receipt"],
        "historical"
    );
    let command = json!({"op":"project_plan","action":"work","project":"a","request":grant});
    assert!(s.execute("1", &command).is_err());
    let pair = internal(
        &mut s,
        W::Conversation {
            request: json!({"action":"pair","project":"a","label":"create and confirm",
        "permissions":["read","create","confirm"]}),
            device: None,
        },
    );
    let device = Some(sha256_hex(pair["token"].as_str().unwrap()));
    let mut request = grant;
    request["project"] = json!("a");
    assert!(s
        .execute_control(ControlCommand::Work(W::Conversation { request, device }))
        .is_err());
    assert_eq!(count(&f, "SELECT count(*) FROM goal_grants"), 0);
    assert!(next(&mut s).is_null());
}

#[test]
fn v25_legacy_wait_upgrades_without_replaying_or_losing_the_leaders_question() {
    for kind in ["child", "text", "choices", "later_child"] {
        let (f, mut s) = setup();
        write(&mut s, "a", json!({"action":"automatic","on":true}));
        let root = write(&mut s, "a", task("upgrade"));
        let leader = next(&mut s);
        let mut child = json!({"action":"create","owner":"2","outcome":"child",
            "scope":"src","acceptance":"tested","write_paths":["src"]});
        let mut wait = json!({"action":"wait","note":"What happens next?"});
        if kind != "later_child" {
            wait["actions"] = json!([child]);
        }
        match kind {
            "text" => wait["options"] = json!([]),
            "choices" => wait["options"] = json!(["Yes", "No"]),
            _ => {}
        }
        assert_eq!(complete(&mut s, &leader, wait)["state"], "WAITING");
        if kind == "later_child" {
            child["parent"] = root["id"].clone();
            write(&mut s, "a", child);
        }
        drop(s);
        let db = f.db();
        db.execute("UPDATE work_boards SET body=json_remove(body,'$.orders[0].questions[0].internal') WHERE project='a'", []).unwrap();
        previous_writer(&db, 55);
        let read = || {
            db.query_row("SELECT body FROM work_boards WHERE project='a'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
        };
        let original = read();
        let raw: Value = serde_json::from_str(&original).unwrap();
        let qid = &raw["orders"][0]["question_id"];
        assert!(qid.is_string());
        for _ in 0..2 {
            let mut s = f.open();
            let current = board(&mut s);
            assert_eq!(current["orders"][0]["state"], "WAITING");
            let view = super::overview::overview(
                &mut s,
                json!({"view":"order","project":"a","instance":current["instance"],"order_id":root["id"]}),
            );
            let item = &view["order"];
            let question = kind != "child";
            assert_eq!(item["decision"], question, "{kind} {item}");
            assert_eq!(item["attention"], question, "{kind} {item}");
            assert_eq!(read(), original);
            assert_eq!(
                count(
                    &f,
                    "SELECT count(*) FROM order_events WHERE kind='root_question'"
                ),
                0
            );
        }
        let mut s = f.open();
        let job = next(&mut s);
        assert_eq!(job["owner"], "2", "{kind} {job}");
        submit(&mut s, &job);
        drop(s);
        let mut s = f.open();
        let restored = board(&mut s);
        if kind == "child" {
            assert_eq!(restored["orders"][0]["state"], "READY");
            assert_eq!(next(&mut s)["order_id"], root["id"]);
        } else {
            assert_eq!(restored["orders"][0]["state"], "WAITING", "{kind}");
            assert_eq!(&restored["orders"][0]["question_id"], qid);
            assert!(next(&mut s).is_null());
            write(
                &mut s,
                "a",
                json!({"action":"answer","id":root["id"],"question_id":qid,"note":"Continue."}),
            );
            assert_eq!(next(&mut s)["order_id"], root["id"]);
        }
        assert_eq!(
            count(
                &f,
                "SELECT count(*) FROM order_events WHERE kind='root_question'"
            ),
            0
        );
    }
}

#[test]
fn v25_legacy_wait_linked_followups_keep_real_decisions_and_subscription_cursors() {
    let clock = 1_910_000_000_000i64;
    for (version, pending, decision) in [
        (54, false, false),
        (55, true, false),
        (55, false, true),
        (54, true, true),
    ] {
        let (f, mut s) = setup();
        let api = |s: &mut Store, r| internal(s, delegation(r));
        write(&mut s, "a", json!({"action":"automatic","on":true}));
        let root = write(&mut s, "a", task("upgrade follow-up"));
        let leader = next(&mut s);
        api(
            &mut s,
            json!({"action":"subscribe","request_id":"sub","project":"a","kind":"blocked","enabled":true}),
        );
        let follow = api(
            &mut s,
            json!({"action":"track","request_id":"follow","project":"a","order_id":root["id"],"text":"Status","due_ms":clock}),
        );
        let mut wait = json!({"action":"wait","note":"What happens next?","actions":[
            {"action":"create","owner":"2","outcome":"child","scope":"src","acceptance":"tested","write_paths":["src"]}
        ]});
        if decision {
            wait["options"] = json!([]);
        }
        assert_eq!(complete(&mut s, &leader, wait)["state"], "WAITING");
        let explicit = api(
            &mut s,
            json!({"action":"track","request_id":"ask","project":"a","order_id":root["id"],"text":"Ask","waiting_for":"0","next":"Ask me first"}),
        );
        if !pending {
            api(&mut s, json!({"action":"tick","now_ms":clock-1}));
        }
        drop(s);
        let db = f.db();
        db.execute("UPDATE work_boards SET body=json_remove(body,'$.orders[0].questions[0].internal') WHERE project='a'", []).unwrap();
        db.execute("INSERT INTO secretary_followups SELECT op,uid,order_id,'[]' FROM secretary_matters WHERE goal='Status'", []).unwrap();
        if !pending {
            db.execute("UPDATE secretary_matters SET state='waiting_user',waiting_for='0',next_action='等待答复或解除阻塞' WHERE goal='Status'", []).unwrap();
        }
        previous_writer(&db, version);
        let messages = |kind: &str| {
            db.query_row(
                "SELECT count(*) FROM secretary_messages WHERE kind=?",
                [kind],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        let cursor = || count(&f, "SELECT seq FROM secretary_cursor");
        let last = cursor();
        for i in 0..2 {
            let mut s = f.open();
            if i == 0 {
                assert_eq!(cursor(), last);
                assert_eq!(messages("blocked"), i64::from(!pending));
                assert_eq!(messages("reminder"), 0);
            }
            api(&mut s, json!({"action":"tick","now_ms":clock+i}));
            let matter = |s: &mut Store, id: &Value| {
                api(s, json!({"action":"matters","project":"a","matter_id":id}))["matters"][0]
                    .clone()
            };
            let tracked = matter(&mut s, &follow["matter_id"]);
            assert_eq!(
                tracked["state"],
                if decision {
                    "waiting_user"
                } else {
                    "waiting_member"
                }
            );
            assert_eq!(tracked["waiting_for"], if decision { "0" } else { "1" });
            let user = matter(&mut s, &explicit["matter_id"]);
            assert_eq!(user["state"], "waiting_user");
            assert_eq!(user["next"], "Ask me first");
            assert_eq!(messages("blocked"), 1);
            assert_eq!(messages("reminder"), 1);
            let summary: String = db
                .query_row(
                    "SELECT body->>'summary' FROM secretary_messages WHERE kind='reminder'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(summary.contains("等待答复"), decision, "{summary}");
            assert_eq!(summary.contains("等待成员汇报"), !decision, "{summary}");
        }
    }
}

#[test]
fn v25_resident_upgrade_restores_only_actionable_notices_before_first_poll() {
    let f = Fixture::new();
    let mut s = f.open();
    let ready = write(&mut s, "demo", goal());
    for lock in ["hold", "approval", "draft"] {
        let mut blocked = goal();
        blocked["outcome"] = json!(lock);
        blocked[lock] = json!(true);
        write(&mut s, "demo", blocked);
    }
    let version = user(&mut s, "demo", json!({"action":"list"}))["version"].clone();
    drop(s);
    // An older writer kept the user's creation receipt and board, but
    // created neither a dispatch ledger row nor a durable resident event.
    previous_writer(&f.db(), 55);
    let pending = |s: &mut Store, agent: &str| {
        internal(
            s,
            W::ResidentPending {
                project: "demo".into(),
                agent: agent.into(),
            },
        )["work"]
            .clone()
    };
    let first_notice = || {
        let sql =
            "SELECT seq,order_id FROM order_events WHERE kind='resident_inbox' AND state='pending'";
        f.db()
            .query_row(sql, [], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .unwrap()
    };
    let mut s = f.open();
    assert_eq!(pending(&mut s, "1"), true);
    assert_eq!(pending(&mut s, "2"), false);
    let notice = first_notice();
    assert_eq!(notice.1, ready["id"]);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_inbox'"
        ),
        1
    );
    drop(s);
    let mut s = f.open();
    assert_eq!(first_notice(), notice);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_inbox'"
        ),
        1
    );
    assert_eq!(
        user(&mut s, "demo", json!({"action":"list"}))["version"],
        version
    );
    let start = json!({"op":"project_plan","action":"work","request":{
        "action":"start","id":ready["id"],"version":version,"request_id":"legacy-resident-start"
    }});
    let claim = s.execute("1", &start).unwrap().0;
    assert_eq!(claim, s.execute("1", &start).unwrap().0);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts WHERE ended_ms IS NULL"
        ),
        1
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_inbox' AND state='claimed'"
        ),
        1
    );
    assert!(next(&mut s).is_null());
    drop(s);
    let mut s = f.open();
    assert_eq!(pending(&mut s, "1"), true);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_inbox' AND state='pending'"
        ),
        0
    );
    assert_eq!(count(&f, "SELECT count(*) FROM order_attempts"), 1);
}

#[test]
fn v25_resident_upgrade_does_not_wake_a_stopped_project() {
    let f = Fixture::new();
    let mut s = f.open();
    write(&mut s, "demo", goal());
    write(&mut s, "demo", json!({"action":"automatic","on":false}));
    drop(s);
    f.db()
        .execute_batch("DELETE FROM order_dispatch; DELETE FROM order_events;")
        .unwrap();
    let mut s = f.open();
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_inbox'"
        ),
        0
    );
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_inbox' AND state='pending'"
        ),
        1
    );
}

#[test]
fn v09_resident_inbox_survives_missed_wakeup_and_uses_exactly_one_claim() {
    let f = Fixture::new();
    let mut s = f.open();
    let id = write(&mut s, "demo", goal())["id"].clone();
    let pending = |s: &mut Store| {
        internal(
            s,
            W::ResidentPending {
                project: "demo".into(),
                agent: "1".into(),
            },
        )["work"]
            .clone()
    };
    assert_eq!(pending(&mut s), true);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_inbox' AND state='pending'"
        ),
        1
    );
    write(&mut s, "demo", json!({"action":"automatic","on":false}));
    assert_eq!(pending(&mut s), false);
    drop(s);
    let mut s = f.open();
    assert_eq!(pending(&mut s), false);
    let receipt = write(&mut s, "demo", json!({"action":"automatic","on":true}));
    assert_eq!(pending(&mut s), true);
    let work = |r: Value| json!({"op":"project_plan","action":"work","request":r});
    let start =
        work(json!({"action":"start","id":id,"version":receipt["version"],"request_id":"r1"}));
    f.db().execute_batch("CREATE TRIGGER fail_resident_receipt BEFORE INSERT ON work_log WHEN NEW.actor='1' BEGIN SELECT RAISE(ABORT,'fault'); END").unwrap();
    assert!(s.execute("1", &start).is_err());
    assert_eq!(count(&f, "SELECT count(*) FROM order_attempts"), 0);
    assert_eq!(pending(&mut s), true);
    f.db()
        .execute_batch("DROP TRIGGER fail_resident_receipt")
        .unwrap();
    let claim = s.execute("1", &start).unwrap().0;
    assert!(claim["attempt"].as_str().unwrap().starts_with("resident-"));
    assert_eq!(claim, s.execute("1", &start).unwrap().0);
    assert_eq!(count(&f,"SELECT count(*) FROM order_events e JOIN order_attempts a ON a.run=e.visible_ref WHERE e.state='claimed' AND a.state='running' AND a.ended_ms IS NULL"),1);
    assert!(next(&mut s).is_null());
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    assert_eq!(pending(&mut s), true);
    let submit = |attempt: Value| {
        work(
            json!({"action":"submit","id":id,"version":claim["version"],"request_id":"r2","evidence":"read-only observations","attempt":attempt}),
        )
    };
    assert!(s.execute("1", &submit(json!("stale"))).is_err());
    let req = submit(claim["attempt"].clone());
    let done = s.execute("1", &req).unwrap().0;
    assert_eq!(done, s.execute("1", &req).unwrap().0);
    assert_eq!(pending(&mut s), false);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts WHERE state='completed' AND ended_ms IS NOT NULL"
        ),
        1
    );
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
}

#[test]
fn v10_cancellation_fences_before_and_after_staging_until_resource_cleanup() {
    for staged in [false, true] {
        let (f, mut s) = setup();
        let id = write(&mut s, "a", task("cancel me"))["id"].clone();
        let job = next(&mut s);
        let run = job["run"].as_str().unwrap().to_owned();
        let stage = || W::Stage {
            run: run.clone(),
            result: json!({"action":"wait","note":"too late","actions":[{"action":"create","outcome":"late","scope":"src","acceptance":"test","owner":"2"}]}),
        };
        if staged {
            internal(&mut s, stage());
        }
        write(&mut s, "a", json!({"action":"cancel","id":id}));
        assert_eq!(internal(&mut s, W::Active { run: run.clone() }), false);
        assert_eq!(count(&f,"SELECT count(*) FROM order_attempts WHERE state='cancelled' AND ended_ms IS NOT NULL"),1);
        write(&mut s, "a", task("waiting for host exit"));
        assert!(next(&mut s).is_null());
        if !staged {
            internal(&mut s, stage());
        }
        let closed = internal(&mut s, W::Finish { run: run.clone() });
        assert_eq!(closed["state"], "CANCELLED");
        assert_eq!(closed["error"], "work_cancelled");
        assert!(s.execute_control(ControlCommand::Work(stage())).is_err());
        assert_eq!(
            count(&f, "SELECT count(*) FROM work_runs WHERE ended_ms IS NULL"),
            0
        );
        let b = board(&mut s);
        assert_eq!(b["orders"].as_array().unwrap().len(), 2);
        assert_eq!(b["orders"][0]["state"], "CANCELLED");
        assert_eq!(next(&mut s)["order"]["outcome"], "waiting for host exit");
    }
}

#[test]
fn v10_a_deliberate_pause_is_not_a_pending_user_decision_in_the_schedule() {
    let (_f, mut s) = setup();
    let id = write(&mut s, "a", task("Pause for a release window"))["id"].clone();
    let mut approval = task("Check the final changes");
    approval["approval"] = json!(true);
    let review = write(&mut s, "a", approval)["id"].clone();
    let uid = board(&mut s)["instance"].clone();
    for (op, recovery) in [
        (json!({"action":"hold","id":id}), "release_hold"),
        (json!({"action":"automatic","on":false}), "resume_project"),
        (json!({"action":"automatic","on":true}), "release_hold"),
    ] {
        write(&mut s, "a", op);
        let decisions = super::overview::overview(
            &mut s,
            json!({"view":"decisions","project":"a","instance":uid}),
        );
        let rows = decisions["items"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], review);
        let scan = internal(&mut s, direct(json!({"action":"coordination.owner"})));
        let a = scan["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["project"] == "a")
            .unwrap();
        assert_eq!(a["counts"]["user_action"], rows.len(), "{a}");
        assert_eq!(a["counts"]["normal_wait"], 1);
        let locked = a["examples"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["order"] == id)
            .unwrap();
        assert_eq!(locked["kind"], "normal_wait");
        assert_eq!(locked["actor"], "user");
        assert_eq!(locked["next"], recovery);
        assert!(next(&mut s).is_null());
    }
}

#[test]
fn v10_progress_and_overview_agree_on_the_reason_owner_and_recovery() {
    let (_f, mut s) = setup();
    let id = write(&mut s, "a", task("停下这项"))["id"].clone();
    let uid = board(&mut s)["instance"].clone();
    for (op, reason, recovery) in [
        (json!({"action":"hold","id":id}), "manual", "release_hold"),
        (
            json!({"action":"automatic","on":false}),
            "project_stopped",
            "resume_project",
        ),
        (
            json!({"action":"automatic","on":true}),
            "manual",
            "release_hold",
        ),
    ] {
        write(&mut s, "a", op);
        let v = internal(
            &mut s,
            W::Conversation {
                request: json!({"action":"progress","project":"a","expected_instance":uid}),
                device: None,
            },
        );
        let c = &v["cards"][0];
        let detail = super::overview::overview(
            &mut s,
            json!({"view":"order","project":"a","instance":uid,"order_id":id}),
        );
        for field in ["phase", "next", "actor", "blockers"] {
            assert_eq!(c[field], detail["order"][field], "{field}: {detail}");
        }
        assert_eq!(c["actor"], "user");
        assert_eq!(c["next"], recovery);
        assert!(c["blockers"].as_array().unwrap().contains(&json!(reason)));
        assert!(next(&mut s).is_null());
    }
}

#[test]
fn v12_continuation_needs_new_work_and_survives_restart_across_large_batches() {
    let (f, mut s) = setup();
    let id = write(&mut s, "a", task("partition"))["id"].clone();
    for (start, end) in [(0, 129), (129, 154)] {
        let job = next(&mut s);
        assert_eq!(job["order_id"], id);
        let actions = (start..end)
            .map(|i| {
                json!({"action":"create","owner":"2",
            "outcome":format!("case {i}"),"scope":format!("file-{i}"),"acceptance":"observed"})
            })
            .collect::<Vec<_>>();
        let reply = json!({"action":"wait","continue":true,"note":format!("next batch at {end}"),"actions":actions});
        assert!(reply.to_string().len() < 65_536);
        let result = complete(&mut s, &job, reply);
        assert_eq!(result["state"], "READY", "{result}");
        drop(s);
        s = f.open();
        assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), end + 1);
    }
    let job = next(&mut s);
    assert_eq!(job["order_id"], id);
    let mut page = job["board"].clone();
    let mut seen = std::collections::BTreeSet::new();
    let read = |cursor: Value| W::Interact {
        run: job["run"].as_str().unwrap().to_owned(),
        actor: "1".into(),
        request: json!({"action":"read","after":cursor}),
        observed: Value::Null,
    };
    let old = page["next_after"].clone();
    loop {
        assert_eq!(page["total_orders"], 155);
        for item in page["orders"].as_array().unwrap() {
            assert!(seen.insert(item["id"].as_str().unwrap().to_owned()));
        }
        if page["next_after"].is_null() {
            break;
        }
        page = internal(&mut s, read(page["next_after"].clone()));
    }
    assert_eq!(seen.len(), 155);
    write(&mut s, "a", task("unrelated new work"));
    assert!(s.execute_control(ControlCommand::Work(read(old))).is_err());
    let rejected = complete(
        &mut s,
        &job,
        json!({"action":"wait","continue":true,"note":"no progress"}),
    );
    assert_eq!(rejected["error"], "continuation_requires_new_work");
    assert_ne!(next(&mut s)["order_id"], id);
}

#[test]
fn v10_current_project_permissions_fence_running_and_queued_writes() {
    let (f, mut s) = setup();
    let permission = |paths: Value| {
        f.db()
            .execute(
                "UPDATE secretary_service SET policy=json_set(policy,'$.snapshots.a',json(?))",
                [json!({"digest":"scope","write_paths":paths}).to_string()],
            )
            .unwrap();
    };
    permission(json!(["."]));
    write(&mut s, "a", task("make a constrained edit"));
    let lead = next(&mut s);
    assert_eq!(
        complete(
            &mut s,
            &lead,
            json!({"action":"wait","note":"building","actions":[
                {"action":"create","owner":"2","outcome":"A","scope":"A","acceptance":"evidence","write_paths":["src"]}
            ]})
        )["state"],
        "WAITING"
    );
    permission(json!(["tests"]));
    assert!(next(&mut s).is_null());
    assert_eq!(
        board(&mut s)["orders"][1]["dispatch_blocker"],
        "write_permission_changed"
    );
    permission(json!(["src", "tests"]));
    let job = next(&mut s);
    let run = job["run"].as_str().unwrap().to_owned();
    assert_eq!(internal(&mut s, W::Active { run: run.clone() }), true);
    f.db()
        .execute(
            "UPDATE secretary_service SET policy=json_remove(policy,'$.snapshots.a')",
            [],
        )
        .unwrap();
    assert_eq!(internal(&mut s, W::Active { run: run.clone() }), false);
    let denied = s.execute_control(ControlCommand::Work(W::Interact {
        run,
        actor: "2".into(),
        request: json!({"action":"writable"}),
        observed: Value::Null,
    }));
    assert!(matches!(denied,Err(e) if e.code()=="write_permission_changed"));
    let done = complete(
        &mut s,
        &job,
        json!({"action":"submit","evidence":"late evidence"}),
    );
    assert_eq!(done["state"], "FAILED", "{done}");
    assert!(board(&mut s)["orders"][1]
        .to_string()
        .contains("write_permission_changed"));
}

#[test]
fn v10_missing_host_is_a_blocker_until_the_host_is_installed() {
    let (f, mut s) = setup();
    write(&mut s, "a", task("wait for host"));
    let schedule = |installed| W::Schedule {
        installed,
        deferred: vec![],
        reserved: None,
    };
    assert!(internal(&mut s, schedule(vec!["pi"])).is_null());
    assert_eq!(
        board(&mut s)["orders"][0]["blockers"],
        json!(["host_unavailable"])
    );
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
    assert_eq!(internal(&mut s, schedule(vec!["codex"]))["owner"], "1");
}

#[test]
fn v10_a_goal_without_a_leader_waits_for_an_explicit_appointment() {
    let (f, mut s) = setup();
    s.execute_control(ControlCommand::CreateProject {
        name: "empty".into(),
        location: "/tmp".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    write(&mut s, "empty", json!({"action":"enable"}));
    let id = write(&mut s, "empty", task("wait for a leader"))["id"].clone();
    assert_eq!(
        user(&mut s, "empty", json!({"action":"list"}))["orders"][0]["blockers"],
        json!(["missing_leader"])
    );
    write(
        &mut s,
        "empty",
        json!({"action":"join","agent":"2","harness":"codex"}),
    );
    assert!(next(&mut s).is_null());
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
    write(&mut s, "empty", json!({"action":"leader","agent":"2"}));
    let job = next(&mut s);
    assert_eq!((job["owner"].as_str(), &job["order_id"]), (Some("2"), &id));
}

#[test]
fn v10_cancelling_resident_work_cannot_restore_unrestricted_push() {
    let f = Fixture::new();
    let mut s = f.open();
    let scope = |s: &mut Store| {
        internal(
            s,
            W::ResidentScope {
                project: "demo".into(),
                agent: "1".into(),
            },
        )
    };
    assert!(scope(&mut s).is_null());
    let goal = write(&mut s, "demo", goal());
    let claim=s.execute("1",&json!({"op":"project_plan","action":"work","request":{"action":"start","id":goal["id"],"version":goal["version"],"request_id":"r1"}})).unwrap().0;
    assert_eq!(scope(&mut s)["run"], claim["attempt"]);
    write(
        &mut s,
        "demo",
        json!({"action":"cancel","id":goal["id"],"note":"cancel"}),
    );
    drop(s);
    let mut s = f.open();
    assert_eq!(scope(&mut s)["order"]["write_paths"], json!([]));
}

#[test]
fn v25_history_requires_the_current_local_user_and_retains_both_orders() {
    let (f, mut s) = setup();
    let source = write(&mut s, "a", goal());
    let target = write(&mut s, "a", goal());
    f.db().execute("DELETE FROM order_dispatch", []).unwrap();
    let original = board(&mut s);
    let uid = &original["instance"];
    let mut req = json!({"action":"merge_history","id":source["id"],"into":target["id"],
        "note":"confirmed duplicate in backup", "version":original["version"], "expected_instance":"wrong","request_id":"collapse"});
    assert_eq!(
        call(&mut s, req.clone()).unwrap_err(),
        "stale_project_instance"
    );
    req["expected_instance"] = uid.clone();
    for (key, bad, code) in [
        ("into", source["id"].clone(), "invalid_history_target"),
        ("into", json!("WO-foreign"), "unknown_work_order"),
        ("version", json!(0), "stale_work_version"),
    ] {
        let mut forged = req.clone();
        forged[key] = bad;
        assert_eq!(call(&mut s, forged).unwrap_err(), code);
    }
    assert_eq!(board(&mut s)["version"], original["version"]);
    let receipt = call(&mut s, req.clone()).unwrap();
    assert_eq!(receipt["merged_into"], target["id"]);
    assert_eq!(call(&mut s, req).unwrap(), receipt);
    let after = board(&mut s);
    assert_eq!(after["orders"].as_array().unwrap().len(), 2);
    assert_eq!(after["orders"][1], original["orders"][1]);
    let alias = &after["orders"][0];
    assert_eq!(alias["id"], source["id"]);
    assert_eq!(alias["state"], original["orders"][0]["state"]);
    assert_eq!(alias["outcome"], original["orders"][0]["outcome"]);
    assert_eq!(alias["dispatch_blocker"], "historical_merged");
    assert_eq!(alias["merged_into"], target["id"]);
    let retry = json!({"action":"resume","id":source["id"],"note":"old alias","version":after["version"],
        "expected_instance":uid,"request_id":"resume-old"});
    assert_eq!(call(&mut s, retry).unwrap_err(), "not_pending_history");
    assert!(next(&mut s).is_null());
    write(
        &mut s,
        "a",
        json!({"action":"resume","id":target["id"],"expected_instance":uid,"note":"selected survivor"}),
    );
    let job = next(&mut s);
    assert_eq!(job["order_id"], target["id"]);
    submit(&mut s, &job);
    assert!(next(&mut s).is_null());
    assert_eq!(
        count(
            &f,
            "SELECT COUNT(*) FROM work_log WHERE request_id='collapse'"
        ),
        1
    );
}

#[test]
fn v25_history_requires_checked_receipts_and_never_clears_other_locks() {
    let (f, mut s) = setup();
    let source = write(&mut s, "a", goal());
    let mut dep = goal();
    dep["depends_on"] = json!([source["id"]]);
    let target = write(&mut s, "a", dep);
    let limited = write(&mut s, "a", task("formerly metered"));
    let uid = board(&mut s)["instance"].clone();
    f.db().execute("DELETE FROM order_dispatch", []).unwrap();
    f.db()
        .execute(
            "INSERT INTO goal_grants VALUES(?1,'old',?2,'exhausted',0,'{}',0)",
            params![uid.as_str(), limited["id"].as_str()],
        )
        .unwrap();
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    let version = board(&mut s)["version"].clone();
    let decision = json!({"action":"merge_history","id":source["id"],"into":target["id"],
        "note":"has dependents","version":version,"expected_instance":uid,"request_id":"merge-with-deps"});
    assert_eq!(
        call(&mut s, decision).unwrap_err(),
        "historical_order_in_use"
    );
    let mut resume = json!({"action":"resume","id":limited["id"],"note":"reviewed effects",
        "version":version,"expected_instance":uid,"request_id":"check"});
    assert_eq!(
        call(&mut s, resume.clone()).unwrap_err(),
        "check_prior_receipts_before_resume"
    );
    resume["reconciled"] = json!(true);
    call(&mut s, resume).unwrap();
    assert!(next(&mut s).is_null());
    assert_eq!(board(&mut s)["stopped"], true);
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let job = next(&mut s);
    assert_eq!(job["order_id"], limited["id"]);
    submit(&mut s, &job);
    assert!(next(&mut s).is_null());
}

#[test]
fn v03_direct_request_ids_are_scoped_to_the_project_instance() {
    let (f, mut s) = setup();
    project(&mut s, "b", "2");
    let request = |s: &mut Store, p: &str| {
        let view = user(s, p, json!({"action":"list"}));
        json!({"action":"create","dispatch_protocol":view["dispatch_protocol"],
            "expected_instance":view["instance"],"version":view["version"],
            "request_id":"task-1","outcome":"Check the parser"})
    };
    let a = request(&mut s, "a");
    let b = request(&mut s, "b");
    let first = user(&mut s, "a", a.clone());
    let second = user(&mut s, "b", b.clone());
    assert_eq!(user(&mut s, "a", a.clone()), first);
    assert_eq!(user(&mut s, "b", b), second);
    let mut changed = a.clone();
    changed["outcome"] = json!("Change the parser");
    assert_eq!(call(&mut s, changed).unwrap_err(), "request_id_conflict");
    assert_eq!(
        count(&f, "SELECT count(DISTINCT source) FROM order_dispatch"),
        2
    );

    s.execute_control(ControlCommand::DeleteProject {
        project_name: "a".into(),
        force: true,
    })
    .unwrap();
    project(&mut s, "a", "1");
    assert_eq!(call(&mut s, a).unwrap_err(), "stale_project_instance");
    let fresh = request(&mut s, "a");
    let created = user(&mut s, "a", fresh.clone());
    assert_eq!(user(&mut s, "a", fresh), created);
    assert_eq!(count(&f, "SELECT count(*) FROM dispatch_sources"), 3);
}

#[test]
fn v26_negotiated_dispatch_is_atomic_and_older_queue_requests_never_mean_execute() {
    let (f, mut s) = setup();
    let legacy = write(&mut s, "a", goal());
    assert!(next(&mut s).is_null());
    let view = board(&mut s);
    assert_eq!(view["dispatch_protocol"], "order.dispatch.v1");
    assert_eq!(view["orders"][0]["id"], legacy["id"]);
    assert_eq!(view["orders"][0]["dispatch_intent"], "queued");
    let request = json!({"action":"create","dispatch_protocol":view["dispatch_protocol"],"expected_instance":view["instance"],
        "version":view["version"],"request_id":"operator-1","outcome":"Add a project search filter"});
    for (key, bad, code) in [
        (
            "dispatch_protocol",
            json!("order.dispatch.future"),
            "unsupported_dispatch_protocol_upgrade_client",
        ),
        ("expected_instance", Value::Null, "stale_project_instance"),
        (
            "request_id",
            json!("internal:direct:fake:1"),
            "reserved_request_id",
        ),
        ("request_id", json!("   "), "invalid_dispatch_source"),
        (
            "dispatch",
            json!("queue"),
            "legacy_queue_request_upgrade_client_use_hold_or_draft",
        ),
        (
            "max_calls",
            json!(0),
            "goal_execution_grants_retired_upgrade_client",
        ),
        (
            "minutes",
            json!(60),
            "goal_execution_grants_retired_upgrade_client",
        ),
        ("version", json!(0), "stale_work_version"),
    ] {
        let mut forged = request.clone();
        forged[key] = bad;
        assert_eq!(call(&mut s, forged).unwrap_err(), code);
    }
    f.db()
        .execute_batch(
            "CREATE TRIGGER fail_dispatch BEFORE UPDATE OF source ON order_dispatch
       WHEN NEW.source IS NOT NULL BEGIN SELECT RAISE(ABORT,'fault'); END",
        )
        .unwrap();
    assert!(call(&mut s, request.clone()).is_err());
    assert_eq!(board(&mut s)["version"], view["version"]);
    assert_eq!(count(&f, "SELECT COUNT(*) FROM dispatch_sources"), 0);
    assert_eq!(
        count(
            &f,
            "SELECT COUNT(*) FROM work_log WHERE request_id='operator-1'"
        ),
        0
    );
    f.db().execute_batch("DROP TRIGGER fail_dispatch").unwrap();
    let issued = call(&mut s, request.clone()).unwrap();
    let job = next(&mut s);
    assert_eq!(job["order_id"], issued["id"]);
    assert_eq!(job["order"]["planning"], true);
    assert_eq!(call(&mut s, request.clone()).unwrap(), issued);
    let mut wider = request.clone();
    wider["write_paths"] = json!(["."]);
    assert!(call(&mut s, wider).is_err());
    assert_eq!(count(&f,"SELECT COUNT(*) FROM dispatch_sources s JOIN dispatch_items i ON i.source=s.id
       JOIN order_dispatch d USING(source,slot,uid) JOIN dispatch_actions a USING(source,slot,uid)
       WHERE s.request='internal:direct:'||i.uid||':operator-1' AND s.device='local-admin' AND d.intent='execute' AND a.action='root' AND EXISTS(SELECT 1 FROM dispatch_attempts t WHERE t.action=a.action AND t.attempt=a.attempt AND t.state='completed')"),1);
    // An old unscoped source still replays from its original work log.
    f.db()
        .execute("UPDATE dispatch_sources SET request='operator-1'", [])
        .unwrap();
    assert_eq!(call(&mut s, request).unwrap(), issued);
    assert_eq!(count(&f, "SELECT COUNT(*) FROM dispatch_sources"), 1);
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 2);
}

#[test]
fn v10_direct_cli_constraints_do_not_release_held_work_or_expand_read_only() {
    let (_f, mut s) = setup();
    let view = board(&mut s);
    let mut req = json!({"action":"create","dispatch_protocol":view["dispatch_protocol"],"expected_instance":view["instance"],
        "outcome":"Build search, do not start yet","work_kind":"change"});
    let held = write(&mut s, "a", req.clone());
    assert!(next(&mut s).is_null());
    assert_eq!(board(&mut s)["orders"][0]["dispatch_intent"], "hold");
    req["outcome"] = json!("只读检查启动脚本，不要改代码");
    let inspect = write(&mut s, "a", req);
    let job = next(&mut s);
    assert_eq!(job["order_id"], inspect["id"]);
    assert_eq!(job["order"]["read_only"], true);
    assert_ne!(job["order_id"], held["id"]);
}
