//! Exercise the worker independently of the issuing transport. Only the
//! immutable dispatch row is supplied by the fixture.
use super::*;
use agent_channel::store::action::{decode_create, Entry};

fn bind(f: &Fixture, project: &str, id: &Value, named: bool) {
    let db = f.db();
    let uid: String = db
        .query_row(
            "SELECT uid FROM project_instances WHERE project=?",
            [project],
            |r| r.get(0),
        )
        .unwrap();
    let mut req = json!({"action":"create","outcome":"o1","work_kind":"change","delivery":"local_only",
        "write_scope":{"mode":"restricted","allow":["src"],"exclude":["src/future"]}});
    let seat = if named {
        req["assignee_ref"] = json!("p2");
        db.query_row("SELECT identity,hired_ms FROM person_profiles p JOIN project_members m ON m.agent_id=p.agent WHERE p.agent='2'",
            [],|row|Ok(json!({"identity":row.get::<_,String>(0)?,"agent":"2","appointment":row.get::<_,i64>(1)?}))).unwrap()
    } else {
        Value::Null
    };
    let spec = decode_create(&req, Entry::Bound(&uid), true)
        .unwrap()
        .remove(0);
    let raw = json!({"project":project,"dispatch_protocol":2,"inbound":["src"],"create":spec,"resolved_assignee":seat});
    assert_eq!(
        db.execute(
            "UPDATE order_dispatch SET constraints_json=? WHERE uid=? AND order_id=?",
            params![raw.to_string(), uid, id.as_str().unwrap()]
        )
        .unwrap(),
        1
    );
}

fn work(s: &mut Store, owner: &str, mut req: Value) -> Result<Value, String> {
    req["version"] = user(s, "demo", json!({"action":"list"}))["version"].clone();
    req["request_id"] = json!(mint_random_hex(10).unwrap());
    s.execute(
        owner,
        &json!({"op":"project_plan","action":"work","request":req}),
    )
    .map(|out| out.0)
    .map_err(|err| err.code().to_owned())
}

fn issue(s: &mut Store, project: &str) -> Value {
    write(
        s,
        project,
        json!({"action":"create","work_kind":"change","planning":true,
        "write_paths":["src"],"dispatch_intent":"execute","outcome":"o1"}),
    )["id"]
        .clone()
}

#[test]
fn v09_initial_change_without_technical_paths_uses_the_live_ceiling() {
    let f = Fixture::new();
    let mut s = f.open();
    let id = write(
        &mut s,
        "demo",
        json!({"action":"create","work_kind":"change","planning":true,
        "dispatch_intent":"execute","outcome":"o1"}),
    )["id"]
        .clone();
    bind(&f, "demo", &id, false);
    let claim = work(&mut s, "1", json!({"action":"start","id":id})).unwrap();
    let plan = |path| {
        json!({"action":"plan","id":id,"attempt":claim["attempt"],
        "plan":{"scope":"s","acceptance":"a","verification":"v","write_paths":[path]}})
    };
    assert_eq!(
        work(&mut s, "1", plan("src/future")).unwrap_err(),
        "empty_write_scope"
    );
    assert_eq!(
        work(&mut s, "1", plan(".")).unwrap()["write_paths"],
        json!(["src"])
    );
}

fn planned(s: &mut Store, f: &Fixture) -> (Value, Value, Value) {
    let id = issue(s, "demo");
    bind(f, "demo", &id, true);
    let claim = work(s, "1", json!({"action":"start","id":id})).unwrap();
    assert_eq!(claim["write_paths"], json!([]));
    let attempt = &claim["attempt"];
    let plan = |paths: Value| {
        json!({"action":"plan","id":id,"attempt":attempt,
        "plan":{"scope":"s","acceptance":"a","verification":"v","write_paths":paths}})
    };
    assert_eq!(
        work(s, "1", plan(json!(["src/future"]))).unwrap_err(),
        "empty_write_scope"
    );
    let result = work(s, "1", plan(json!(["."]))).unwrap();
    assert_eq!(result["write_paths"], json!(["src"]));
    let mut child = json!({"action":"create","parent":id,"attempt":attempt,"owner":"2","scope":"s2","outcome":"o2",
        "acceptance":"a2","write_paths":["src"]});
    assert_eq!(
        work(s, "1", child.clone()).unwrap_err(),
        "stale_parent_version"
    );
    child["parent_version"] = result["order_version"].clone();
    for (property, value, reason) in [
        ("owner", json!("3"), "dispatch_assignee_required"),
        (
            "write_paths",
            json!(["src/future/x"]),
            "outside_dispatch_write_scope",
        ),
        ("attempt", json!("prior"), "stale_order_attempt"),
    ] {
        let mut invalid = child.clone();
        invalid[property] = value;
        assert_eq!(work(s, "1", invalid).unwrap_err(), reason);
    }
    let child = work(s, "1", child).unwrap()["id"].clone();
    assert_eq!(
        work(s, "1", json!({"action":"reassign","id":child,"owner":"3"})).unwrap_err(),
        "dispatch_assignee_required"
    );
    work(
        s,
        "1",
        json!({"action":"wait","id":id,"attempt":attempt,"note":"n1"}),
    )
    .unwrap();
    let claim = work(s, "2", json!({"action":"start","id":child})).unwrap();
    assert_eq!(claim["dispatch_scope"]["local_only"], true);
    assert_eq!(claim["dispatch_scope"]["exclude"], json!(["src/future"]));
    (id, child, claim["attempt"].clone())
}

fn current(s: &mut Store) -> Value {
    internal(
        s,
        W::ResidentScope {
            project: "demo".into(),
            agent: "2".into(),
        },
    )
}

#[test]
fn v09_only_the_checked_local_branch_receipt_satisfies_the_current_attempt() {
    let f = Fixture::new();
    let mut s = f.open();
    let (_root, id, attempt) = planned(&mut s, &f);
    let job = current(&mut s);
    assert_eq!(job["order"]["write_paths"], json!(["src"]));
    assert_eq!(
        job["order"]["dispatch_scope"]["exclude"],
        json!(["src/future"])
    );
    let commit = "b".repeat(40);
    let req = json!({"action":"submit","id":id,"attempt":attempt,"commit":commit,"evidence":"e1"});
    assert_eq!(
        work(&mut s, "2", req.clone()).unwrap_err(),
        "unverified_resident_commit"
    );
    let publication = |published, base| W::ResidentPublication {
        project: "demo".into(),
        job: Box::new(job.clone()),
        commit: commit.clone(),
        base,
        published,
    };
    internal(&mut s, publication(false, "a".repeat(40)));
    assert_eq!(
        work(&mut s, "2", req.clone()).unwrap_err(),
        "unverified_resident_commit"
    );
    drop(s);
    let mut s = f.open();
    assert_eq!(current(&mut s), job);
    internal(&mut s, publication(false, commit.clone()));
    internal(&mut s, publication(true, commit.clone()));
    let mut fake = req.clone();
    fake["commit"] = json!("c".repeat(40));
    assert_eq!(
        work(&mut s, "2", fake).unwrap_err(),
        "unverified_resident_commit"
    );
    work(&mut s, "2", req).unwrap();
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
    assert!(s
        .execute_control(ControlCommand::Work(publication(true, commit.clone())))
        .is_err());
}

#[test]
fn v10_same_numeric_id_with_a_new_appointment_cannot_take_over_a_claim() {
    let f = Fixture::new();
    let mut s = f.open();
    let (_, id, attempt) = planned(&mut s, &f);
    f.db()
        .execute(
            "UPDATE project_members SET hired_ms=hired_ms+1 WHERE agent_id='2'",
            [],
        )
        .unwrap();
    assert!(s
        .execute_control(ControlCommand::Work(W::ResidentScope {
            agent: "2".into(),
            project: "demo".into()
        }))
        .is_err());
    assert_eq!(
        work(
            &mut s,
            "2",
            json!({"action":"wait","id":id,"attempt":attempt,"note":"n"})
        )
        .unwrap_err(),
        "stale_order_attempt"
    );
}

#[test]
fn v10_managed_batches_keep_exclusions_and_stop_on_an_empty_project_grant() {
    let (f, mut s) = setup();
    let id = issue(&mut s, "a");
    bind(&f, "a", &id, false);
    let leader = next(&mut s);
    assert_eq!(leader["order"]["dispatch_scope"]["local_only"], true);
    let reply = json!({"action":"wait","note":"n","plan":{"scope":"s","acceptance":"a","verification":"v","write_paths":["src"]},
        "actions":[{"action":"create","owner":"2","scope":"s1","outcome":"o1","acceptance":"a1","write_paths":["src"]}]});
    assert_eq!(complete(&mut s, &leader, reply)["state"], "WAITING");
    let snapshot = board(&mut s);
    assert_eq!(
        snapshot["orders"][1]["dispatch_scope"]["exclude"],
        json!(["src/future"])
    );
    f.db()
        .execute(
            "UPDATE secretary_service SET policy=json_set(policy,'$.snapshots.a',json(?))",
            [json!({"write_paths":[],"digest":"g0"}).to_string()],
        )
        .unwrap();
    assert!(next(&mut s).is_null());
}
