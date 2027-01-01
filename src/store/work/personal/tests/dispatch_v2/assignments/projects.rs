//! Project instances are published by the real store command. The tests
//! never infer an identity from a project name or a prose response.
use super::planning::{drain, no_work};
use super::*;

fn open(s: &mut Store) -> Value {
    let key = mint_random_hex(12).unwrap();
    let mut req = message(&s.db, &key);
    req["dispatch_protocol"] = json!(2);
    req["text"] = json!(mint_random_hex(9).unwrap());
    s.secretary(&req).unwrap();
    launch(&s.db, &key).unwrap()
}

fn close(s: &Store, t: &Value) {
    finish(&s.db,&json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(10).unwrap()})).unwrap();
}

fn setup_project(s: &mut Store, t: &Value, name: &str, num: i64, kind: &str) -> (Value, Value) {
    let mut reg = invoke(
        t,
        "assignment_create",
        &json!({"item":num,"new_project":name,"goal":mint_random_hex(14).unwrap(),
        "constraints":{"restrictions":mint_random_hex(14).unwrap()},"intent":kind}),
    );
    if kind == "execute" {
        reg["args"]["constraints"]["work_kind"] = json!("read_only");
        reg["args"]["constraints"]["review"] = json!("before_dispatch");
    }
    let row = s.secretary(&reg).unwrap().value;
    let mut ask = invoke(
        t,
        "chat_project",
        &json!({"action":"create","project":name,"item":num,
        "assignment_ref":row["assignment_ref"],"expected_revision":1}),
    );
    ask["platform"] = json!({"inspection":{"request":{"operation":"project_create_check","project":name},"workspace_clear":true}});
    (row, ask)
}
fn present(s: &mut Store, ask: &Value) -> Value {
    let proposed = s.secretary(ask).unwrap().value;
    assert_eq!(proposed["state"], "needs_review", "{proposed}");
    let q = requests::get(&s.db, field(&proposed, "request").unwrap()).unwrap();
    assert_eq!(q["assignment_ref"], ask["args"]["assignment_ref"]);
    assert_eq!(q["operation_id"], proposed["operation_id"]);
    q
}
fn approve_project(s: &mut Store, q: &Value) -> Value {
    let approval = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":"approve","review_id":q["review_id"],"presented_format":crate::secretary::ASSIGNMENT_PROJECT_FORMAT,"enable_board":false});
    assert_eq!(s.secretary(&approval).unwrap().value["state"], "executing");
    approval
}
fn commit(s: &mut Store, q: &Value) -> Result<ControlOutcome> {
    let name = field(&q["effect"], "project")?.to_owned();
    s.execute_control(ControlCommand::CreateProjectChecked {
        location: format!("/unused/{name}"),
        hub_git_path: format!("/unused/{name}/origin"),
        name,
        workspace_mode: "managed_empty".into(),
        pending_staffing: None,
        chat_request_id: field(q, "id")?.into(),
    })
}
fn detail(s: &mut Store, row: &Value) -> Value {
    query(s, &json!({"assignment_ref":row["assignment_ref"]})).unwrap()["assignment"].clone()
}

#[test]
fn assignment_creation_uses_a_native_receipt_after_turn_end_and_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("mailbox.sqlite3");
    let mut s = Store::open(&db, 32, Default::default()).unwrap();
    s.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
    let t = open(&mut s);
    let (row, ask) = setup_project(&mut s, &t, "delta", 1, "create");
    let q = present(&mut s, &ask);
    assert_eq!(s.secretary(&ask).unwrap().value["request"], q["id"]);
    close(&s, &t);
    drain(&mut s);
    let d = detail(&mut s, &row);
    assert!(d["project_ref"].is_null());
    assert_eq!(d["blocked"], "pending_approval", "{d}");
    let matters = s
        .secretary(&json!({"action":"personal.matters"}))
        .unwrap()
        .value;
    assert_eq!(
        matters["items"][0]["pending"][0]["id"], q["id"],
        "{matters}"
    );
    assert_eq!(matters["items"][0]["lane"], "decision");
    let approve = approve_project(&mut s, &q);
    let run =
        json!({"action":"personal.perform","id":q["id"],"platform":ask["platform"],"resume":true});
    let job = s.secretary(&run).unwrap().value;
    assert_eq!(job["project_job"]["project"], "delta", "{job}");
    let mut forged = run.clone();
    forged["project_done"] = json!({"request_id":q["id"],"action":"create","result":{"project":"delta","instance":mint_random_hex(16).unwrap()}});
    assert_eq!(
        s.secretary(&forged).unwrap_err().code(),
        "creation_receipt_required"
    );
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    commit(&mut s, &q).unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    assert!(detail(&mut s, &row)["project_ref"].is_null());
    let done = s.secretary(&run).unwrap().value;
    assert_eq!(done["state"], "done", "{done}");
    assert!(done["resume"].is_null());
    drop(s);
    let mut s = Store::open(&db, 32, Default::default()).unwrap();
    drain(&mut s);
    let d = detail(&mut s, &row);
    assert_eq!(d["project_ref"], uid, "{d}");
    assert_eq!(d["state"], "complete");
    assert_eq!(d["creation"]["operation_id"], q["operation_id"]);
    assert_eq!(d["operation_id"], row["operation_id"]);
    assert_eq!(s.secretary(&approve).unwrap().value["replay"], true);
    assert_eq!(
        s.secretary(&run).unwrap().value["receipt_ref"],
        done["receipt_ref"]
    );
    assert_eq!(count(&s.db, "chat_plan_steps"), 1);
    assert_eq!(count(&s.db, "personal_turns"), 1);
    no_work(&s);
}

fn revise(s: &mut Store, t: &Value, row: &Value, changes: Value) -> Value {
    s.secretary(&invoke(
        t,
        "assignment_revise",
        &json!({"item":1,"assignment_ref":row["assignment_ref"],
         "expected_revision":row["revision"],"changes":changes}),
    ))
    .unwrap()
    .value
}

#[test]
fn assignment_creation_reconciles_late_links_and_only_the_same_target() {
    for changed in [false, true] {
        let (mut s, t, _) = setup();
        let (row, ask) = setup_project(&mut s, &t, "river", 1, "create");
        let q = present(&mut s, &ask);
        close(&s, &t);
        approve_project(&mut s, &q);
        // Exercise the receipt-first ordering. Deliver the real native
        // success before restoring the association from the sealed call.
        s.db.execute(
            "UPDATE assignments SET creation_revision=NULL,creation_operation=NULL WHERE id=?",
            [row["assignment_ref"].as_str()],
        )
        .unwrap();
        commit(&mut s, &q).unwrap();
        drain(&mut s);
        assert!(detail(&mut s, &row)["project_ref"].is_null());
        let t = open(&mut s);
        let changes = if changed {
            json!({"new_project":"river2"})
        } else {
            json!({"goal":mint_random_hex(12).unwrap()})
        };
        let revised = revise(&mut s, &t, &row, changes);
        assert_eq!(revised["revision"], 2);
        close(&s, &t);
        drain(&mut s);
        let tx = s.db.transaction().unwrap();
        assignment::creation::attach(&tx, field(&q, "id").unwrap()).unwrap();
        assignment::creation::attach(&tx, field(&q, "id").unwrap()).unwrap();
        tx.commit().unwrap();
        drain(&mut s);
        let d = detail(&mut s, &row);
        assert_eq!(d["creation"]["revision"], 1, "{d}");
        assert_eq!(
            d["creation"]["project_ref"],
            knowledge::uid(&s.db, "river").unwrap()
        );
        assert_eq!(d["creation"]["target_changed"], changed);
        let page = list(&s.db, &json!({})).unwrap();
        let display = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|v| v.get("assignment_projects"))
            .unwrap();
        assert_eq!(display[0]["changed"], changed);
        assert_eq!(display[0]["project"], "river");
        assert_eq!(
            display[0]["requested"],
            if changed { "river2" } else { "river" }
        );
        if changed {
            assert_eq!(d["blocked"], "project_changed");
            assert!(d["project_ref"].is_null());
            assert!(Store::query_project(&s.db, "river2").unwrap().is_none());
        } else {
            assert_eq!(d["project_ref"], d["creation"]["project_ref"]);
            assert_eq!(d["state"], "complete");
        }
        no_work(&s);
    }
}

#[test]
fn assignment_creation_does_not_adopt_a_namesake_or_cross_two_live_briefs() {
    let (mut s, t, _) = setup();
    let (one, mut a) = setup_project(&mut s, &t, "garden", 1, "staff");
    let (two, b) = setup_project(&mut s, &t, "garden2", 2, "staff");
    let mut missing = a.clone();
    missing["args"]
        .as_object_mut()
        .unwrap()
        .remove("assignment_ref");
    assert!(s.secretary(&missing).is_err());
    a["args"]["assignment_ref"] = two["assignment_ref"].clone();
    assert!(s.secretary(&a).is_err());
    a["args"]["assignment_ref"] = one["assignment_ref"].clone();
    let qa = present(&mut s, &a);
    let qb = present(&mut s, &b);
    close(&s, &t);
    for q in [&qb, &qa] {
        approve_project(&mut s, q);
        commit(&mut s, q).unwrap();
    }
    let uid = knowledge::uid(&s.db, "garden").unwrap();
    let replacement = mint_random_hex(16).unwrap();
    s.db.execute(
        "UPDATE project_instances SET uid=? WHERE project='garden'",
        [&replacement],
    )
    .unwrap();
    drain(&mut s);
    let first = detail(&mut s, &one);
    let second = detail(&mut s, &two);
    assert_eq!(first["creation"]["project_ref"], uid);
    assert_eq!(first["blocked"], "project_changed");
    assert!(first["project_ref"].is_null());
    assert_eq!(
        second["project_ref"],
        knowledge::uid(&s.db, "garden2").unwrap()
    );
    assert_ne!(
        first["constraints"]["restrictions"],
        second["constraints"]["restrictions"]
    );
    assert_eq!(first["goal"], qa["effect"]["assignment_goal"]);
    assert_eq!(second["goal"], qb["effect"]["assignment_goal"]);
    no_work(&s);
}

#[test]
fn assignment_creation_cancelled_or_revised_cannot_approve_or_commit_stale_work() {
    for approved in [false, true] {
        let (mut s, t, _) = setup();
        let (row, ask) = setup_project(&mut s, &t, "testing", 1, "execute");
        let q = present(&mut s, &ask);
        if approved {
            approve_project(&mut s, &q);
        }
        let t = next(&mut s, &t, false);
        revise(&mut s, &t, &row, json!({"paused":true}));
        if !approved {
            assert!(s.secretary(&choice(&q, true)).is_err());
        }
        assert!(commit(&mut s, &q).is_err());
        drain(&mut s);
        assert!(detail(&mut s, &row)["project_ref"].is_null());
        assert!(Store::query_project(&s.db, "testing").unwrap().is_none());
        assert_eq!(count(&s.db, "chat_plan_steps"), 0);
        no_work(&s);
    }
}

fn choice(q: &Value, enable: bool) -> Value {
    json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":"approve",
        "review_id":q["review_id"],"presented_format":crate::secretary::ASSIGNMENT_PROJECT_FORMAT,"enable_board":enable})
}

#[test]
fn assignment_creation_board_consent_is_explicit_and_survives_staffing_replay() {
    for enable in [false, true] {
        let (mut s, t, _) = setup();
        let (row, ask) = setup_project(&mut s, &t, "cloud", 1, "staff");
        let q = present(&mut s, &ask);
        close(&s, &t);
        assert_eq!(
            super::super::super::action_matrix::check_pending(&mut s.db, &q),
            "review"
        );
        let approval = choice(&q, enable);
        for key in ["enable_board", "presented_format", "review_id"] {
            let mut incomplete = approval.clone();
            incomplete.as_object_mut().unwrap().remove(key);
            assert!(s.secretary(&incomplete).is_err(), "{key}");
        }
        let mut edit = approval.clone();
        edit["decision"] = json!("edit");
        edit["text"] = json!(mint_random_hex(6).unwrap());
        assert!(s.secretary(&edit).is_err());
        assert_eq!(s.secretary(&approval).unwrap().value["state"], "executing");
        assert!(s.secretary(&choice(&q, !enable)).is_err());
        commit(&mut s, &q).unwrap();
        let uid = knowledge::uid(&s.db, "cloud").unwrap();
        let p = Store::query_project(&s.db, "cloud").unwrap().unwrap();
        for _ in 0..2 {
            let b = Board::load(&s.db, &p).unwrap();
            assert!(!b.automatic && b.orders.is_empty() && b.seats.is_empty());
            assert_eq!(b.enabled, enable);
            if !enable {
                for step in ["preview", "apply", "apply"] {
                    let req = json!({"action":"staffing","input":{"action":"staffing","project":"cloud",
                        "expected_instance":uid,"step":step,"plan":{"kind":"team","leader":"8381",
                        "add":[{"agent":"8381","harness":"pi"}]},"request_id":"replayed","review_id":"stale"},
                        "installed":["pi"]});
                    assert_eq!(
                        s.secretary(&req).unwrap_err().code(),
                        "assignment_board_approval_required"
                    );
                }
            }
            drain(&mut s);
        }
        let d = detail(&mut s, &row);
        assert_eq!(d["creation"]["board_enabled_at_creation"], enable);
        assert_eq!(d["project_ref"], uid);
        assert_eq!(d["blocked"] == "board_approval_required", !enable, "{d}");
        if !enable {
            s.work_request(
                "cloud",
                "0",
                &json!({"action":"enable","version":0,"request_id":"manual-enable"}),
            )
            .unwrap();
            assert_ne!(detail(&mut s, &row)["blocked"], "board_approval_required");
            assert_eq!(
                detail(&mut s, &row)["creation"]["board_enabled_at_creation"],
                false
            );
        }
        no_work(&s);
    }
}

#[test]
fn assignment_creation_failure_rolls_back_project_board_and_receipt() {
    let (mut s, t, _) = setup();
    let (row, ask) = setup_project(&mut s, &t, "garden", 1, "execute");
    let q = present(&mut s, &ask);
    close(&s, &t);
    s.secretary(&choice(&q, true)).unwrap();
    s.db.execute_batch(
        "CREATE TEMP TRIGGER reject_evidence BEFORE UPDATE OF body ON chat_plan_steps
        WHEN NEW.body->>'assignment_ref' IS NOT NULL BEGIN SELECT RAISE(ABORT,'injected'); END;",
    )
    .unwrap();
    assert!(commit(&mut s, &q).is_err());
    assert!(Store::query_project(&s.db, "garden").unwrap().is_none());
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    assert!(!s
        .db
        .prepare("SELECT 1 FROM work_boards WHERE project='garden'")
        .unwrap()
        .exists([])
        .unwrap());
    drain(&mut s);
    let d = detail(&mut s, &row);
    assert_eq!(d["blocked"], "reconcile", "{d}");
    assert!(d["project_ref"].is_null());
    s.db.execute_batch("DROP TRIGGER reject_evidence;").unwrap();
    commit(&mut s, &q).unwrap();
    drain(&mut s);
    assert_eq!(
        detail(&mut s, &row)["project_ref"],
        knowledge::uid(&s.db, "garden").unwrap()
    );
    no_work(&s);
}

#[test]
fn assignment_creation_clarification_only_opens_the_answered_project() {
    let (mut s, t, _) = setup();
    let question = ask(&mut s, &t);
    let answer = resume(&mut s, &t, &question);
    let (row, mut req) = setup_project(&mut s, &answer, "meadow", 1, "create");
    assert_eq!(row["next"]["assignment_ref"], row["assignment_ref"]);
    req["args"].as_object_mut().unwrap().remove("item");
    let mut wrong = req.clone();
    wrong["args"]["project"] = json!("nearby");
    assert_eq!(
        s.secretary(&wrong).unwrap_err().code(),
        "resume_already_consumed"
    );
    let q = present(&mut s, &req);
    assert_eq!(q["turn"], t["request_id"]);
    assert_eq!(q["call_turn"], answer["request_id"]);
    assert!(s
        .secretary(&invoke(
            &answer,
            "chat_question",
            &json!({"question":"Q","choices":["A","B"]})
        ))
        .is_err());
    close(&s, &answer);
    approve_project(&mut s, &q);
    commit(&mut s, &q).unwrap();
    drain(&mut s);
    assert_eq!(
        detail(&mut s, &row)["project_ref"],
        knowledge::uid(&s.db, "meadow").unwrap()
    );
    no_work(&s);
}

#[test]
fn assignment_creation_complete_without_root_needs_no_manager_wake() {
    let (mut s, first, _) = setup();
    close(&s, &first);
    s.execute_control(ControlCommand::SpawnAgent {
        id: "8921".into(),
        name: "Desk".into(),
        token_hash: sha256_hex("8921"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    planning::online(&mut s, true);
    let old = director::appointment(&s.db).unwrap();
    let appoint = json!({"action":"appoint","agent":"8921","scope":"organization","epoch":old["epoch"],"level":2});
    let (agent, mut policy) = Store::manager_policy(&s.db, &appoint, &old).unwrap();
    policy["expires_ms"] = json!(now_ms() + 60_000);
    director::replace_appointment(&s.db, agent.as_deref(), &policy).unwrap();
    let t = open(&mut s);
    let (row, ask) = setup_project(&mut s, &t, "brook", 1, "create");
    let q = present(&mut s, &ask);
    close(&s, &t);
    let clocks = |store: &Store| {
        store
            .db
            .query_row(
                "SELECT count(*) FROM assignment_outbox
        WHERE state='pending' AND target->>'$.notify.event'='manager_expiry'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    drain(&mut s);
    assert_eq!(clocks(&s), 1);
    approve_project(&mut s, &q);
    commit(&mut s, &q).unwrap();
    drain(&mut s);
    assert_eq!(detail(&mut s, &row)["state"], "complete");
    assert_eq!(clocks(&s), 0);
    planning::online(&mut s, false);
    drain(&mut s);
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    drain(&mut s);
    assert_eq!(clocks(&s), 0);
    assert_eq!(
        list(&s.db, &json!({})).unwrap()["assignment_alerts"],
        json!([])
    );
    no_work(&s);
}

#[test]
fn assignment_creation_only_hands_a_verified_enabled_project_to_the_original_office() {
    for scope in ["organization", "limited", "replaced", "manual"] {
        let (mut s, t, _) = setup();
        close(&s, &t);
        s.execute_control(ControlCommand::SpawnAgent {
            id: "8921".into(),
            name: "Desk".into(),
            token_hash: sha256_hex("8921"),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        planning::online(&mut s, true);
        let old = director::appointment(&s.db).unwrap();
        let mut appoint = json!({"action":"appoint","agent":"8921","scope":"organization","epoch":old["epoch"],"level":2});
        if scope == "limited" {
            appoint.as_object_mut().unwrap().remove("scope");
            appoint["projects"] = json!(["delta"]);
        }
        let (agent, policy) = Store::manager_policy(&s.db, &appoint, &old).unwrap();
        director::replace_appointment(&s.db, agent.as_deref(), &policy).unwrap();
        let t = open(&mut s);
        let (row, ask) = setup_project(&mut s, &t, "orchard", 1, "staff");
        let q = present(&mut s, &ask);
        assert_eq!(q["effect"]["manager"].is_string(), scope != "limited");
        close(&s, &t);
        s.secretary(&choice(&q, scope != "manual")).unwrap();
        if scope == "replaced" {
            director::replace_appointment(&s.db, None, &json!({})).unwrap();
        }
        commit(&mut s, &q).unwrap();
        drain(&mut s);
        let uid = knowledge::uid(&s.db, "orchard").unwrap();
        let d = detail(&mut s, &row);
        assert_eq!(d["project_ref"], uid, "{d}");
        assert!(!secretary::report_access(&s.db, "orchard", &uid).unwrap());
        if scope == "manual" {
            assert_eq!(d["blocked"], "board_approval_required");
            assert_eq!(count(&s.db, "assignment_plans"), 0);
            let page = list(&s.db, &json!({})).unwrap();
            assert_eq!(
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["request_id"] == t["request_id"])
                    .unwrap()["assignment_projects"][0]["gap"],
                "board_approval_required"
            );
            s.work_request(
                "orchard",
                "0",
                &json!({"action":"enable","version":0,"request_id":"enable-explicitly"}),
            )
            .unwrap();
        }
        if matches!(scope, "organization" | "manual") {
            let job = planning::claim(&mut s);
            assert_eq!(job["ticket"]["assignment_ref"], row["assignment_ref"]);
            assert_eq!(job["ticket"]["manager"], "8921");
            assert_eq!(job["ticket"]["manager_epoch"], q["effect"]["manager_epoch"]);
        } else {
            assert_eq!(count(&s.db, "assignment_plans"), 0, "{d}");
        }
        no_work(&s);
    }
}

#[test]
fn assignment_creation_decline_is_terminal_and_no_replay_enables_a_board() {
    let (mut s, t, _) = setup();
    let (row, ask) = setup_project(&mut s, &t, "stopped", 1, "staff");
    let q = present(&mut s, &ask);
    close(&s, &t);
    let deny =
        json!({"action":"personal.decide","decision":"deny","id":q["id"],"revision":q["revision"]});
    assert_eq!(s.secretary(&deny).unwrap().value["state"], "denied");
    assert_eq!(s.secretary(&deny).unwrap().value["replay"], true);
    assert!(s.secretary(&choice(&q, true)).is_err());
    assert!(commit(&mut s, &q).is_err());
    drain(&mut s);
    let d = detail(&mut s, &row);
    assert_eq!(d["blocked"], "creation_stopped", "{d}");
    assert!(d["project_ref"].is_null());
    assert!(Store::query_project(&s.db, "stopped").unwrap().is_none());
    assert_eq!(count(&s.db, "assignment_plans"), 0);
    no_work(&s);
}

pub(super) fn new_execution(path: &Path) -> Store {
    let mut s = planning::configured(path, true, true);
    let t = open(&mut s);
    let (_, ask) = setup_project(&mut s, &t, "cloud", 1, "execute");
    let q = present(&mut s, &ask);
    close(&s, &t);
    assert_eq!(
        s.secretary(&choice(&q, true)).unwrap().value["state"],
        "executing"
    );
    commit(&mut s, &q).unwrap();
    drain(&mut s);
    no_work(&s);
    s
}
