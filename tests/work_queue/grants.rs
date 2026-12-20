//! A local authorization permits a bounded number of claims for ONE goal.
//! None of these tests toggles the whole queue as an execution shortcut.
use super::*;

fn setup() -> (Fixture, Store, Value, Value) {
    let f = Fixture::new();
    f.db()
        .execute_batch("DELETE FROM project_members; UPDATE projects SET leader_id=NULL;")
        .unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    let other = write(
        &mut s,
        "a",
        json!({"action":"create","outcome":"First in queue","scope":"B","acceptance":"test"}),
    );
    let target = write(
        &mut s,
        "a",
        json!({"action":"create","outcome":"Chosen","scope":"A","acceptance":"test","draft":true,"write_paths":["src"]}),
    );
    (f, s, target["id"].clone(), other["id"].clone())
}

fn board(s: &mut Store) -> Value {
    user(s, "a", json!({"action":"list"}))
}
fn call(s: &mut Store, r: Value) -> Result<Value, String> {
    s.execute_control(ControlCommand::Work(W::User {
        project: "a".into(),
        request: r,
    }))
    .map(|o| o.value)
    .map_err(|e| e.to_string())
}
pub(super) fn preview(
    s: &mut Store,
    id: &Value,
    limit: usize,
    children: &str,
    meetings: bool,
) -> Value {
    let b = board(s);
    let until = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 3_600_000;
    json!({"action":"grant.preview","expected_instance":b["instance"],"goal":id,"deadline_ms":until,
        "max_calls":limit,"children":children,"meetings":meetings})
}
pub(super) fn confirm(s: &mut Store, mut r: Value) -> Value {
    let plan = user(s, "a", r.clone());
    assert!(plan["review_id"].is_string(), "{plan}");
    r["action"] = json!(if plan["step"] == "pause" {
        "grant.pause"
    } else {
        "grant.apply"
    });
    r["request_id"] = json!(mint_random_hex(10).unwrap());
    r["review_id"] = plan["review_id"].clone();
    r
}
pub(super) fn allow(
    s: &mut Store,
    id: &Value,
    limit: usize,
    children: &str,
    meetings: bool,
) -> Value {
    let query = preview(s, id, limit, children, meetings);
    let r = confirm(s, query);
    user(s, "a", r)
}
pub(super) fn latest(s: &mut Store) -> Value {
    let uid = board(s)["instance"].clone();
    user(
        s,
        "a",
        json!({"action":"grant.list","expected_instance":uid}),
    )["grants"][0]
        .clone()
}
fn order(s: &mut Store, id: &Value) -> Value {
    board(s)["orders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| &o["id"] == id)
        .unwrap()
        .clone()
}

#[test]
fn reviews_publish_a_single_draft_and_dont_borrow_authority_on_retry_or_rework() {
    let (f, mut s, a, b) = setup();
    let query = preview(&mut s, &a, 5, "scope", false);
    let before = board(&mut s);
    let plan = user(&mut s, "a", query.clone());
    assert_eq!(plan["scope"]["write_paths"], json!(["src"]));
    assert_eq!(plan["publish"], true);
    assert_eq!(board(&mut s), before);
    assert!(internal(&mut s, W::Next).is_null());
    let stale = confirm(&mut s, query.clone());
    write(&mut s, "a", json!({"action":"hold","id":b}));
    assert!(call(&mut s, stale).is_err());
    write(&mut s, "a", json!({"action":"release","id":b}));
    let r = confirm(&mut s, query);
    for (key, invalid) in [
        ("goal", b.clone()),
        ("max_calls", json!(7)),
        ("meetings", json!(true)),
        ("children", json!("none")),
        ("expected_instance", json!("other")),
    ] {
        let mut t = r.clone();
        t[key] = invalid;
        assert!(call(&mut s, t).is_err());
    }
    let receipt = user(&mut s, "a", r.clone());
    assert_eq!(receipt["state"], "active");
    assert_eq!(receipt["grantor"], "0");
    assert!(!receipt["grant_id"].as_str().unwrap().is_empty());
    assert_eq!(order(&mut s, &a)["state"], "READY");
    assert_eq!(board(&mut s)["automatic"], false);
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order_id"], a);
    assert_eq!(run["grant_id"], receipt["grant_id"]);
    assert_eq!(user(&mut s, "a", r.clone()), receipt);
    let mut other = r.clone();
    other["max_calls"] = json!(3);
    assert!(call(&mut s, other).is_err());
    complete(
        &mut s,
        &run,
        json!({"action":"submit","evidence":"verified"}),
    );
    assert_eq!(latest(&mut s)["state"], "submitted");
    write(
        &mut s,
        "a",
        json!({"action":"rework","id":a,"note":"go again"}),
    );
    drop(s);
    let mut s = f.open();
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(order(&mut s, &b)["state"], "READY");
    assert_eq!(latest(&mut s)["remaining"], 4);
    assert_eq!(user(&mut s, "a", r), receipt);
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(board(&mut s)["automatic"], false);
}

fn split(s: &mut Store, job: &Value) {
    let result = complete(
        s,
        job,
        json!({"action":"wait","note":"review","actions":[
        {"action":"create","owner":"2","outcome":"test","scope":"part","acceptance":"proof","write_paths":["src/part"]}]}),
    );
    assert_eq!(result["state"], "WAITING", "{result}");
}
#[test]
fn charges_and_claims_commit_together_and_restart_never_restores_a_budget() {
    let (f, mut s, a, _) = setup();
    let grant = allow(&mut s, &a, 2, "scope", false);
    f.db().execute_batch("CREATE TRIGGER no_claim BEFORE INSERT ON work_runs BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
    assert!(s.execute_control(ControlCommand::Work(W::Next)).is_err());
    assert_eq!(latest(&mut s)["remaining"], 2);
    f.db().execute_batch("DROP TRIGGER no_claim").unwrap();
    let run = internal(&mut s, W::Next);
    assert_eq!(run["owner"], "1");
    assert!(internal(&mut s, W::Next).is_null());
    split(&mut s, &run);
    drop(s);
    let mut s = f.open();
    let member = internal(&mut s, W::Next);
    assert_eq!(member["owner"], "2");
    assert_eq!(member["grant_id"], grant["grant_id"]);
    let spent = latest(&mut s);
    assert_eq!(spent["state"], "exhausted");
    assert_eq!(spent["remaining"], 0);
    assert_eq!(spent["claims"].as_array().unwrap().len(), 2);
    assert_eq!(spent["in_flight"], json!([member["run"]]));
    assert!(internal(&mut s, W::Next).is_null());
    complete(
        &mut s,
        &member,
        json!({"action":"submit","evidence":"proof"}),
    );
    drop(s);
    let mut s = f.open();
    assert!(internal(&mut s, W::Next).is_null());
    let renewed = allow(&mut s, &a, 3, "current", false);
    assert_ne!(renewed["grant_id"], grant["grant_id"]);
    let review = internal(&mut s, W::Next);
    assert_eq!(review["order_id"], a);
    complete(
        &mut s,
        &review,
        json!({"action":"submit","actions":[{"action":"accept","id":member["order_id"],"note":"reviewed"}],"evidence":"proof"}),
    );
    assert_eq!(latest(&mut s)["state"], "submitted");
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn excluded_children_wait_until_a_new_review_and_revocation_still_allows_finish() {
    let (_f, mut s, a, _) = setup();
    let g = allow(&mut s, &a, 4, "current", false);
    let run = internal(&mut s, W::Next);
    split(&mut s, &run);
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(latest(&mut s)["remaining"], 3);
    let stop = json!({"action":"grant.stop","grant_id":g["grant_id"],"request_id":"stop","expected_instance":g["instance"]});
    let receipt = user(&mut s, "a", stop.clone());
    assert_eq!(receipt["state"], "revoked");
    let g = allow(&mut s, &a, 3, "current", false);
    let member = internal(&mut s, W::Next);
    assert_eq!(member["owner"], "2");
    assert_eq!(user(&mut s, "a", stop), receipt);
    assert_eq!(latest(&mut s)["state"], "active");
    user(
        &mut s,
        "a",
        json!({"action":"grant.stop","grant_id":g["grant_id"],"request_id":"stop2","expected_instance":g["instance"]}),
    );
    assert_eq!(latest(&mut s)["in_flight"], json!([member["run"]]));
    let finished = complete(
        &mut s,
        &member,
        json!({"action":"submit","evidence":"proof"}),
    );
    assert_eq!(finished["state"], "SUBMITTED");
    assert_eq!(latest(&mut s)["in_flight"], json!([]));
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn changing_queue_mode_requires_separate_reviews_and_cannot_overwrite_an_open_grant() {
    let (_f, mut s, a, b) = setup();
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let query = preview(&mut s, &a, 3, "scope", false);
    let plan = user(&mut s, "a", query.clone());
    assert_eq!(plan["step"], "pause");
    assert!(plan["other_goals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["id"] == b));
    let request = confirm(&mut s, query.clone());
    let mut forged = request.clone();
    forged["action"] = json!("grant.apply");
    assert!(call(&mut s, forged).is_err());
    assert_eq!(user(&mut s, "a", request)["automatic"], false);
    assert!(internal(&mut s, W::Next).is_null());
    let request = confirm(&mut s, query);
    let grant = user(&mut s, "a", request);
    let b = board(&mut s);
    assert!(call(
        &mut s,
        json!({"action":"automatic","version":b["version"],"on":true,"request_id":"all"})
    )
    .is_err());
    assert_eq!(latest(&mut s)["grant_id"], grant["grant_id"]);
    assert_eq!(board(&mut s)["automatic"], false);
}

#[test]
fn enabling_the_queue_waits_for_an_inflight_run_even_before_expiry_is_reconciled() {
    let (f, mut s, a, other) = setup();
    let g = allow(&mut s, &a, 3, "scope", false);
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order_id"], a);
    let b = board(&mut s);
    f.db()
        .execute(
            "UPDATE goal_grants SET expires_ms=1,body=json_set(body,'$.deadline_ms',1) WHERE id=?",
            [g["grant_id"].as_str().unwrap()],
        )
        .unwrap();
    let result = call(
        &mut s,
        json!({"action":"automatic","version":b["version"],"on":true,"request_id":"switch-at-expiry"}),
    );
    assert!(
        matches!(result, Err(ref message) if message.contains("wait_for_goal_runs_to_finish")),
        "{result:?}"
    );
    assert_eq!(board(&mut s)["automatic"], false);
    assert_eq!(latest(&mut s)["state"], "expired");
    assert!(internal(&mut s, W::Next).is_null());
    complete(
        &mut s,
        &run,
        json!({"action":"submit","evidence":"finished after deadline"}),
    );
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    assert_eq!(internal(&mut s, W::Next)["order_id"], other);
}

#[test]
fn enabling_the_queue_waits_for_a_granted_composition_to_finish_after_revocation() {
    let (f, mut s, a, _) = setup();
    let g = allow(&mut s, &a, 3, "scope", false);
    // Freeze the ledger between a local composition claim and its completion.
    let db = f.db();
    let uid = g["instance"].as_str().unwrap();
    db.execute(
        "INSERT INTO snapshot_operations VALUES('out',?,'build','{}','{}','writing',1)",
        [uid],
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshots VALUES('out',?,'v1','root','[]','test','{}',1)",
        [uid],
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshot_compositions VALUES('job',?,'{}','building',0,'out','{}',1)",
        [uid],
    )
    .unwrap();
    let claim = json!({"id":"job","kind":"composition","target":a,"started_ms":1});
    db.execute(
        "UPDATE goal_grants SET body=json_insert(body,'$.claims[#]',json(?)) WHERE id=?",
        [&claim.to_string(), g["grant_id"].as_str().unwrap()],
    )
    .unwrap();
    let receipt = user(
        &mut s,
        "a",
        json!({"action":"grant.stop","grant_id":g["grant_id"],"request_id":"stop","expected_instance":uid}),
    );
    assert_eq!(receipt["in_flight"], json!(["job"]));
    let b = board(&mut s);
    let result = call(
        &mut s,
        json!({"action":"automatic","version":b["version"],"on":true,"request_id":"enable"}),
    );
    assert!(
        matches!(result, Err(ref message) if message.contains("wait_for_goal_runs_to_finish")),
        "{result:?}"
    );
    assert_eq!(board(&mut s)["automatic"], false);
    db.execute(
        "UPDATE snapshot_compositions SET state='ready' WHERE id='job'",
        [],
    )
    .unwrap();
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    assert_eq!(board(&mut s)["automatic"], true);
}

#[test]
fn pauses_approval_and_expiry_never_spend_an_attempt_or_restore_authority() {
    let (f, mut s, a, _) = setup();
    let mut query = preview(&mut s, &a, 3, "scope", false);
    query["deadline_ms"] = json!(0);
    assert!(call(&mut s, query).is_err());
    let g = allow(&mut s, &a, 3, "scope", false);
    write(&mut s, "a", json!({"action":"hold","id":a}));
    for _ in 0..3 {
        assert!(internal(&mut s, W::Next).is_null());
    }
    assert_eq!(latest(&mut s)["remaining"], 3);
    f.db()
        .execute(
            "UPDATE goal_grants SET expires_ms=1,body=json_set(body,'$.deadline_ms',1) WHERE id=?",
            [g["grant_id"].as_str().unwrap()],
        )
        .unwrap();
    write(&mut s, "a", json!({"action":"release","id":a}));
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(latest(&mut s)["state"], "expired");
    allow(&mut s, &a, 4, "none", false);
    write(
        &mut s,
        "a",
        json!({"action":"revise","id":a,"outcome":"new requirements","acceptance":"verified"}),
    );
    assert_eq!(latest(&mut s)["state"], "revised");
    assert!(internal(&mut s, W::Next).is_null());
    allow(&mut s, &a, 4, "none", false);
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, json!({"error":"test_failure"}));
    assert_eq!(latest(&mut s)["state"], "failed");
    write(&mut s, "a", json!({"action":"retry","id":a}));
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn parallel_children_obey_both_the_reviewer_budget_and_parent_approval() {
    let (_f, mut s, a, _) = setup();
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"3","harness":"codex"}),
    );
    allow(&mut s, &a, 2, "scope", false);
    let leader = internal(&mut s, W::Next);
    let planned = complete(
        &mut s,
        &leader,
        json!({"action":"wait","note":"waiting","actions":[
        {"action":"create","owner":"2","outcome":"test one","scope":"one","acceptance":"proof","approval":true},
        {"action":"create","owner":"3","outcome":"test two","scope":"two","acceptance":"proof"}]}),
    );
    assert_eq!(planned["state"], "WAITING");
    let next = internal(&mut s, W::Next);
    assert_eq!(next["owner"], "3");
    let child = board(&mut s)["orders"][2]["id"].clone();
    write(&mut s, "a", json!({"action":"approve","id":child}));
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(latest(&mut s)["remaining"], 0);
    let mut req = preview(&mut s, &a, 5, "scope", false);
    let view = user(&mut s, "a", req.clone());
    assert_eq!(view["step"], "closing");
    assert!(view["review_id"].is_null());
    req["action"] = json!("grant.apply");
    req["request_id"] = json!("malformed");
    req["review_id"] = json!("not-authority");
    assert!(call(&mut s, req).is_err());
    complete(&mut s, &next, json!({"action":"submit","evidence":"test"}));
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(order(&mut s, &child)["state"], "READY");
}

#[test]
fn unmet_cross_goal_dependencies_held_projects_and_unrelated_orders_never_consume_calls() {
    let (_f, mut s, _a, b) = setup();
    let a=write(&mut s,"a",json!({"action":"create","outcome":"needs input","scope":"A","acceptance":"proof","depends_on":[b]}))["id"].clone();
    let g = allow(&mut s, &a, 3, "scope", false);
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(latest(&mut s)["remaining"], 3);
    user(
        &mut s,
        "a",
        json!({"action":"grant.stop","grant_id":g["grant_id"],"request_id":"different","expected_instance":g["instance"]}),
    );
    allow(&mut s, &b, 3, "scope", true);
    let status = |value: &str| ControlCommand::SetProjectStatus {
        project_name: "a".into(),
        status: value.into(),
    };
    s.execute_control(status("paused")).unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(latest(&mut s)["remaining"], 3);
    s.execute_control(status("active")).unwrap();
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order_id"], b);
    complete(&mut s, &run, json!({"action":"submit","evidence":"source"}));
    write(&mut s, "a", json!({"action":"accept","id":b,"note":"ok"}));
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(order(&mut s, &a)["state"], "READY");
}

#[test]
fn a_preexisting_pair_or_mcp_work_request_cannot_mint_a_grant() {
    let (_f, mut s, a, _) = setup();
    let query = preview(&mut s, &a, 4, "scope", true);
    let grant = confirm(&mut s, query);
    let command = json!({"op":"project_plan","action":"work","project":"a","request":grant});
    assert!(s.execute("1", &command).is_err());
    let pair = internal(
        &mut s,
        W::Conversation {
            request: json!({"action":"pair","project":"a",
        "label":"create and confirm","permissions":["read","create","confirm"]}),
            device: None,
        },
    );
    let device = Some(sha256_hex(pair["token"].as_str().unwrap()));
    let info = internal(
        &mut s,
        W::Conversation {
            request: json!({"action":"capabilities","project":"a"}),
            device: device.clone(),
        },
    );
    assert_eq!(info["device"], true);
    let mut request = grant.clone();
    request["project"] = json!("a");
    let r = s.execute_control(ControlCommand::Work(W::Conversation { request, device }));
    assert!(r.is_err());
    let uid = board(&mut s)["instance"].clone();
    let list = user(
        &mut s,
        "a",
        json!({"action":"grant.list","expected_instance":uid}),
    );
    assert_eq!(list["grants"], json!([]));
    assert!(internal(&mut s, W::Next).is_null());
}
