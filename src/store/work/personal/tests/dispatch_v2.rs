//! Protocol fixtures use opaque values. No prompt or host is simulated.
use super::*;
mod assignments;
mod dismiss;
mod managed;
mod office;
mod offline;

// A pre-upgrade accepted turn has no intake ceiling. Exercise the original
// protocol against that persisted shape, including its question resumes.
pub(super) fn legacy_launch(db: &Connection, key: &str) -> Value {
    assert_eq!(db.execute("UPDATE personal_turns SET body=json_remove(body,'$.origin_node','$.assignment_office','$.assignment_capability') WHERE request_id=? AND status='queued' AND body->>'assignment_capability'=?",params![key,assignment::CAPABILITY]).unwrap(),1);
    launch(db, key).unwrap()
}
pub(super) fn setup() -> (Store, Value, Value) {
    setup_v2(false)
}
pub(super) fn setup_v2(intake: bool) -> (Store, Value, Value) {
    let mut s = store();
    team(&mut s, "delta");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    let mut msg = message(&s.db, "p-root");
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let t = if intake {
        launch(&s.db, "p-root").unwrap()
    } else {
        legacy_launch(&s.db, "p-root")
    };
    let spec = json!({"action":"create","project_ref":uid,"outcome":mint_random_hex(16).unwrap(),"work_kind":"read_only"});
    (s, t, spec)
}

// Protocol cases requiring unreviewed issuance use an actual human turn
// addressed to the L2 office, which does not act as the secretary.
fn manager_setup() -> (Store, Value, Value) {
    use secretary_progress::manager_routing::{direct::open_direct, officer};
    let mut s = officer(2);
    let t = open_direct(&mut s, "p-root", "manager", None);
    let spec = json!({"action":"create","project_ref":knowledge::uid(&s.db,"delta").unwrap(),
        "outcome":mint_random_hex(16).unwrap(),"work_kind":"read_only"});
    (s, t, spec)
}

pub(super) fn approve_dispatch(s: &mut Store, proposal: &Value) -> Value {
    assert_eq!(proposal["state"], "needs_review", "{proposal}");
    let q = requests::get(&s.db, field(proposal, "request").unwrap()).unwrap();
    assert_eq!(q["operation_id"], proposal["operation_id"]);
    let mut req = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],
        "decision":"approve","review_id":q["review_id"]});
    if let Some(format) = q["effect"].get("direct_format") {
        req["presented_format"] = format.clone();
    }
    s.secretary(&req).unwrap().value
}

fn reviewed_goal(s: &mut Store, req: &Value) -> Value {
    let card = s.secretary(req).unwrap().value;
    approve_dispatch(s, &card)
}

pub(super) fn tool(t: &Value, args: &Value) -> Value {
    json!({"action":"personal.tool","tool":"chat_goal","request_id":t["request_id"],"attempt":t["starts"],"actor":t["to"]["id"],"args":args})
}
fn count(db: &Connection, table: &str) -> i64 {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}
fn ask(s: &mut Store, t: &Value) -> Value {
    let mut call = tool(t, &json!({"question":"Q","choices":["A","B"]}));
    call["tool"] = json!("chat_question");
    s.secretary(&call).unwrap().value
}
fn resume(s: &mut Store, t: &Value, q: &Value) -> Value {
    let next=s.secretary(&json!({"action":"personal.decide","decision":"answer","id":q["request"],"revision":q["revision"],"choices":[1]})).unwrap().value;
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":"R"})).unwrap();
    launch(&s.db, field(&next, "resume_id").unwrap()).unwrap()
}

#[test]
fn dispatch_v2_root_survives_flip_reask_and_lost_reply() {
    let (mut s, t, spec) = setup();
    let q = ask(&mut s, &t);
    let root = field(&q, "request").unwrap();
    let page = requests::build_paged_question(
        "Q",
        (0..18).map(|i| i.to_string()).collect(),
        None,
        0,
        false,
    )
    .unwrap();
    s.db.execute(
        "UPDATE chat_requests SET body=json_patch(body,?) WHERE id=?",
        params![page.to_string(), root],
    )
    .unwrap();
    let flip=s.secretary(&json!({"action":"personal.decide","decision":"answer","id":root,"revision":1,"choices":[8]})).unwrap().value;
    let first = resume(&mut s, &t, &json!({"request":flip["next_id"],"revision":1}));
    let next = ask(&mut s, &first);
    assert_eq!(next["root_question_id"], root);
    let last = resume(&mut s, &first, &next);
    assert_eq!(count(&s.db, "dispatch_sources"), 0);
    let req = tool(&last, &spec);
    let a = reviewed_goal(&mut s, &req);
    assert!(a["goal"].is_string(), "{a}");
    let b = s.secretary(&req).unwrap().value;
    assert_eq!(a["goal"], b["goal"]);
    assert_eq!(a["operation_id"], b["operation_id"]);
    assert_eq!(
        s.db.query_row("SELECT question_id FROM dispatch_call_items", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        root
    );
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    let mut bad = req.clone();
    bad["args"]["outcome"] = json!(mint_random_hex(8).unwrap());
    let clash = s.secretary(&bad).unwrap().value;
    assert_eq!(clash["state"], "conflict");
    assert_eq!(clash["operation_id"], a["operation_id"]);
    bad["args"]["item"] = json!(4);
    assert!(s.secretary(&bad).is_err());
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
}

#[test]
fn dispatch_v2_atomic_batch_and_replay() {
    let (mut s, t, mut spec) = manager_setup();
    spec.as_object_mut().unwrap().remove("action");
    let req = tool(&t, &json!({"action":"create","items":[spec,spec]}));
    s.db.execute_batch("CREATE TRIGGER fail_second BEFORE INSERT ON dispatch_items WHEN NEW.slot=1 BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    assert!(s.secretary(&req).is_err());
    for table in [
        "dispatch_sources",
        "dispatch_items",
        "dispatch_call_items",
        "chat_calls",
        "order_dispatch",
    ] {
        assert_eq!(count(&s.db, table), 0);
    }
    s.db.execute_batch("DROP TRIGGER fail_second").unwrap();
    let a = s.secretary(&req).unwrap().value;
    assert!(a["items"][0]["goal"].is_string(), "{a}");
    assert_ne!(a["items"][0]["goal"], a["items"][1]["goal"]);
    let b = s.secretary(&req).unwrap().value;
    for i in 0..2 {
        assert_eq!(b["items"][i]["goal"], a["items"][i]["goal"]);
    }
    assert_eq!(count(&s.db, "order_dispatch"), 2);
}

#[test]
fn dispatch_v2_approval_consumes_only_its_operation() {
    let (mut s, t, mut spec) = setup();
    spec["review"] = json!("before_dispatch");
    let req = tool(&t, &spec);
    let a = s.secretary(&req).unwrap().value;
    assert_eq!(a["state"], "needs_review", "{a}");
    assert_eq!(s.secretary(&req).unwrap().value["request"], a["request"]);
    let q = ask(&mut s, &t);
    let q2 = ask(&mut s, &t);
    assert_ne!(q["request"], q2["request"]);
    let r = requests::get(&s.db, field(&a, "request").unwrap()).unwrap();
    let mut approve = json!({"action":"personal.decide","decision":"approve","revision":r["revision"],"id":r["id"]});
    assert!(s.secretary(&approve).is_err());
    assert_eq!(count(&s.db, "order_dispatch"), 0);
    approve["review_id"] = r["review_id"].clone();
    let goal = s.secretary(&approve).unwrap().value;
    assert!(goal["goal"].is_string(), "{goal}");
    assert_eq!(s.secretary(&approve).unwrap().value["goal"], goal["goal"]);
    assert_eq!(s.secretary(&req).unwrap().value["goal"], goal["goal"]);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    assert_eq!(
        list(&s.db, &json!({})).unwrap()["pending"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn dispatch_v2_two_independent_roots_allocate_distinct_slots() {
    let (mut s, t, spec) = setup();
    let a = ask(&mut s, &t);
    let b = ask(&mut s, &t);
    let decision = |q: &Value| json!({"action":"personal.decide","decision":"answer","id":q["request"],"revision":q["revision"],"choices":[2]});
    let r1 = s.secretary(&decision(&b)).unwrap().value;
    let r2 = s.secretary(&decision(&a)).unwrap().value;
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":"R"})).unwrap();
    recover(&s.db).unwrap();
    let work = requests::items::unsent(&s.db).unwrap();
    assert_eq!(work.as_array().unwrap().len(), 2);
    for (i, (q, r)) in [(&b, r1), (&a, r2)].into_iter().enumerate() {
        let job = launch(&s.db, field(&r, "resume_id").unwrap()).unwrap();
        let reply = reviewed_goal(&mut s, &tool(&job, &spec));
        assert_eq!(
            s.secretary(&tool(&job, &spec)).unwrap().value["item"],
            i + 1
        );
        assert!(reply["goal"].is_string(), "{reply}");
        let slot=s.db.query_row("SELECT i.slot FROM dispatch_items i JOIN dispatch_call_items m ON i.evidence=m.operation_id WHERE m.question_id=?",
            [field(q,"request").unwrap()],|r|r.get::<_,i64>(0)).unwrap();
        assert_eq!(slot, i as i64);
        finish(&s.db,&json!({"action":"personal.finish","request_id":job["request_id"],"attempt":job["starts"],"answer":"R"})).unwrap();
    }
    assert_eq!(count(&s.db, "dispatch_sources"), 1);
    assert_eq!(count(&s.db, "dispatch_call_items"), 2);
    assert_eq!(count(&s.db, "order_dispatch"), 2);
}

#[test]
fn dispatch_v2_pending_selection_retains_limits_and_rejects_rebinding() {
    let (mut s, t, spec) = setup();
    let mut pending = spec.clone();
    pending.as_object_mut().unwrap().remove("project_ref");
    pending["pending"] = t["project_set_ref"].clone();
    pending["delivery"] = json!("local_only");
    pending["no_reply"] = json!(true);
    let a = s.secretary(&tool(&t, &pending)).unwrap().value;
    assert_eq!(a["state"], "needs_input", "{a}");
    assert_eq!(count(&s.db, "dispatch_items"), 0);
    let job = resume(&mut s, &t, &a);
    let mut changed = spec.clone();
    changed["project_ref"] = json!(mint_random_hex(16).unwrap());
    assert!(s.secretary(&tool(&job, &changed)).is_err());
    let reply = reviewed_goal(&mut s, &tool(&job, &spec));
    assert_eq!(reply["operation_id"], a["operation_id"]);
    assert!(reply["goal"].is_string(), "{reply}");
    let replay = s.secretary(&tool(&job, &spec)).unwrap().value;
    assert_eq!(reply["goal"], replay["goal"]);
    assert_eq!(
        s.db.query_row(
            "SELECT constraints_json->>'$.create.delivery' FROM dispatch_items",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "local_only"
    );
    assert!(s
        .db
        .query_row(
            "SELECT constraints_json->>'$.create.no_reply' FROM dispatch_items",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    assert_eq!(count(&s.db, "order_dispatch"), 1);
}

#[test]
fn dispatch_v2_revoked_grant_does_not_survive_review_or_enable_siblings() {
    let (mut s, t, mut spec) = setup();
    spec["review"] = json!("before_dispatch");
    let a = s.secretary(&tool(&t, &spec)).unwrap().value;
    let r = requests::get(&s.db, field(&a, "request").unwrap()).unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(&json!({"action":"access","version":v,"project":"delta","instance":spec["project_ref"],"enabled":false})).unwrap();
    let approve = json!({"action":"personal.decide","decision":"approve","revision":r["revision"],"id":r["id"],"review_id":r["review_id"]});
    assert!(s.secretary(&approve).is_err());
    spec["item"] = json!(2);
    spec["review"] = json!("policy");
    assert_eq!(
        s.secretary(&tool(&t, &spec)).unwrap().value["state"],
        "denied"
    );
    assert_eq!(count(&s.db, "dispatch_items"), 0);
    assert_eq!(count(&s.db, "order_dispatch"), 0);
}

#[test]
fn dispatch_v2_selected_project_preserves_the_original_batch_dependencies() {
    for explicit in [true, false] {
        let (mut s, t, mut spec) = manager_setup();
        let mut parent = spec.clone();
        parent.as_object_mut().unwrap().remove("action");
        let after = json!([{"item":1,"receipt":"submitted"}]);
        let pending = json!({"outcome":spec["outcome"],"work_kind":spec["work_kind"],"pending":t["project_set_ref"],"after":after});
        let request = tool(&t, &json!({"action":"create","items":[parent,pending]}));
        let batch = s.secretary(&request).unwrap().value;
        let q = &batch["items"][1];
        let turn = resume(&mut s, &t, q);
        for changed in [
            json!([]),
            json!([{"item":2,"receipt":"submitted"}]),
            json!([{"item":1,"receipt":"approved"}]),
        ] {
            let mut edit = spec.clone();
            edit["after"] = changed;
            assert!(s.secretary(&tool(&turn, &edit)).is_err());
        }
        if explicit {
            spec["after"] = after.clone();
        }
        let reply = s.secretary(&tool(&turn, &spec)).unwrap().value;
        assert_eq!(reply["state"], "blocked");
        assert_eq!(reply["operation_id"], q["operation_id"]);
        let saved=s.db.query_row("SELECT constraints_json->'$.create.after' FROM dispatch_items WHERE slot=1 AND evidence=?",
            [field(q,"operation_id").unwrap()], |r| stored_json(r.get(0)?)).unwrap();
        assert_eq!(saved, after);
        let replay = s.secretary(&tool(&turn, &spec)).unwrap().value;
        assert_eq!(replay["operation_id"], reply["operation_id"]);
        assert_eq!(count(&s.db, "dispatch_call_items"), 2);
        assert_eq!(count(&s.db, "order_dispatch"), 1);
        database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    }
}

#[test]
fn dispatch_v2_forward_dependency_waits_for_the_reviewed_effect() {
    let (mut s, t, mut spec) = manager_setup();
    spec.as_object_mut().unwrap().remove("action");
    let mut child = spec.clone();
    child["after"] = json!([{"item":2,"receipt":"approved"}]);
    spec["review"] = json!("before_dispatch");
    let req = tool(&t, &json!({"action":"create","items":[child,spec]}));
    let a = s.secretary(&req).unwrap().value;
    assert_eq!(a["items"][0]["state"], "blocked");
    assert_eq!(count(&s.db, "order_dispatch"), 0);
    let q = requests::get(&s.db, field(&a["items"][1], "request").unwrap()).unwrap();
    let ok = json!({"action":"personal.decide","decision":"approve","revision":q["revision"],"id":q["id"],"review_id":q["review_id"]});
    let issued = s.secretary(&ok).unwrap().value;
    assert!(issued["goal"].is_string());
    assert_eq!(count(&s.db, "order_dispatch"), 2);
    s.secretary(&ok).unwrap();
    let b = s.secretary(&req).unwrap().value;
    assert_ne!(b["items"][0]["goal"], b["items"][1]["goal"]);
    assert_eq!(count(&s.db, "order_dispatch"), 2);
    assert_eq!(count(&s.db, "dispatch_actions"), 2);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn dispatch_v2_frozen_review_survives_later_disclosure_but_not_replacement() {
    let (mut s, t, mut spec) = setup();
    let sources = |db: &Connection, ids: Value| {
        db.execute("UPDATE personal_turns SET body=json_set(body,'$.review_required',json('true'),'$.review_sources',json(?)) WHERE request_id='p-root'",[ids.to_string()]).unwrap();
    };
    sources(&s.db, json!([{"call_id":"A"}]));
    spec["review"] = json!("policy");
    let a = s.secretary(&tool(&t, &spec)).unwrap().value;
    let q = requests::get(&s.db, field(&a, "request").unwrap()).unwrap();
    let ok = json!({"action":"personal.decide","decision":"approve","revision":q["revision"],"id":q["id"],"review_id":q["review_id"]});
    sources(&s.db, json!([{"call_id":"B"}]));
    assert!(s.secretary(&ok).is_err());
    assert_eq!(count(&s.db, "order_dispatch"), 0);
    sources(
        &s.db,
        json!([{"call_id":"A"},{"call_id":"B","audience":t["to"]["identity"]}]),
    );
    assert!(s.secretary(&ok).is_err());
    s.db.execute("INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms) VALUES('B',?,'p-root','chat_lookup','','{}','{}',?)",params![field(&t,"session").unwrap(),now_ms()]).unwrap();
    assert!(s.secretary(&ok).unwrap().value["goal"].is_string());
    assert_eq!(count(&s.db, "order_dispatch"), 1);
}

#[test]
fn dispatch_v2_integrated_verification_stays_on_the_named_contributors_order() {
    let (mut s, t, mut spec) = setup();
    spec["work_kind"] = json!("change");
    spec["assignee_ref"] = t["project_refs"][0]["candidates"][0]["assignee_ref"].clone();
    spec["require_independent"] = json!(true);
    let call = tool(&t, &spec);
    let issued = reviewed_goal(&mut s, &call);
    let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let board = Board::load(&s.db, &project).unwrap();
    let order = &board.orders[board.index(field(&issued, "goal").unwrap()).unwrap()];
    assert!(order.require_independent);
    assert_eq!(order.owner, "8381");
    assert_eq!(
        order.dispatch_scope.as_ref().unwrap().assignee.as_deref(),
        Some("8382")
    );
    assert_eq!(s.secretary(&call).unwrap().value["goal"], issued["goal"]);
    assert_eq!(count(&s.db, "order_dispatch"), 1);
}

#[test]
fn dispatch_v2_named_assignee_binds_the_member_not_the_leader() {
    let (mut s, t, mut spec) = setup();
    let seat = &t["project_refs"][0]["candidates"][0];
    assert_eq!(seat["agent"], "8382");
    spec["assignee_ref"] = seat["assignee_ref"].clone();
    let a = reviewed_goal(&mut s, &tool(&t, &spec));
    let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let b = Board::load(&s.db, &p).unwrap();
    let order = &b.orders[b.index(field(&a, "goal").unwrap()).unwrap()];
    assert_eq!(order.owner, "8381");
    assert_eq!(
        execution_scope::check_owner(order, "8381")
            .unwrap_err()
            .code(),
        "dispatch_assignee_required"
    );
    execution_scope::check_owner(order, "8382").unwrap();
    assert_eq!(
        order.dispatch_scope.as_ref().unwrap().assignee.as_deref(),
        Some("8382")
    );
}

#[test]
fn dispatch_v2_progress_search_cannot_probe_hidden_outcomes_or_bind_partial_projects() {
    let (mut s, t, spec) = setup();
    let goal = reviewed_goal(&mut s, &tool(&t, &spec))["goal"].clone();
    let mut read = tool(
        &t,
        &json!({"view":"progress","project":"delt","query":goal}),
    );
    read["tool"] = json!("chat_lookup");
    let absent = s.secretary(&read).unwrap().value;
    assert_eq!(absent["state"], "unavailable");
    read["args"]["project"] = json!("delta");
    read["args"]["query"] = spec["outcome"].clone();
    let hidden = s.secretary(&read).unwrap().value;
    assert_eq!(hidden["total"], 0);
    read["args"]["query"] = goal.clone();
    let visible = s.secretary(&read).unwrap().value;
    assert_eq!(visible["orders"][0]["order_id"], goal);
    assert!(!visible
        .to_string()
        .contains(field(&spec, "outcome").unwrap()));
    assert!(receipt(&s.db, "p-root").unwrap()["review_required"].is_null());
}

#[test]
fn local_directory_is_only_hydrated_for_the_same_human_turn() {
    let mut s = store();
    let mut input = message(&s.db, "source-root");
    input["dispatch_protocol"] = json!(2);
    input["local_sources"] = json!(["/private/source"]);
    input["text"] = json!(mint_random_hex(16).unwrap());
    s.secretary(&input).unwrap();
    let t = launch(&s.db, "source-root").unwrap();
    let q = ask(&mut s, &t);
    let job = resume(&mut s, &t, &q);
    assert_eq!(job["local_sources"], input["local_sources"]);
    assert_eq!(job["prompt"], input["text"]);
    let body: String =
        s.db.query_row(
            "SELECT body FROM personal_turns WHERE request_id=?",
            [job["request_id"].as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!body.contains("/private/source"));
    for k in [
        "continuation",
        "history",
        "turn_evidence",
        "checked_scopes",
        "earlier_answers",
    ] {
        assert!(!job[k].to_string().contains("/private/source"));
    }
}

#[test]
fn dispatch_v2_order_body_disclosed_in_resume_requires_one_bound_review() {
    let (mut s, t, mut spec) = setup();
    let first = reviewed_goal(&mut s, &tool(&t, &spec));
    let question = ask(&mut s, &t);
    let job = resume(&mut s, &t, &question);
    let mut lookup = tool(
        &job,
        &json!({"project":"delta","view":"progress","order_id":first["goal"]}),
    );
    lookup["tool"] = json!("chat_lookup");
    let detail = s.secretary(&lookup).unwrap().value;
    assert_eq!(detail["state"], "verified", "{detail}");
    let original = receipt(&s.db, "p-root").unwrap();
    assert_eq!(original["review_required"], true);
    assert_eq!(original["review_sources"][0]["call_id"], detail["call_id"]);
    spec["outcome"] = json!(mint_random_hex(16).unwrap());
    let a = s.secretary(&tool(&job, &spec)).unwrap().value;
    assert_eq!(a["state"], "needs_review", "{a}");
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    let q = requests::get(&s.db, field(&a, "request").unwrap()).unwrap();
    assert_eq!(q["limits"]["review_sources"], original["review_sources"]);
    assert_eq!(q["root_question_id"], question["request"]);
    let ok = json!({"action":"personal.decide","decision":"approve","revision":q["revision"],"id":q["id"],"review_id":q["review_id"]});
    let result = s.secretary(&ok).unwrap().value;
    assert!(result["goal"].is_string());
    assert_eq!(s.secretary(&ok).unwrap().value["goal"], result["goal"]);
    assert_eq!(count(&s.db, "order_dispatch"), 2);
}

#[test]
fn dispatch_v2_standalone_question_can_need_a_project_then_reask() {
    let (mut s, t, spec) = setup();
    let first = ask(&mut s, &t);
    let job = resume(&mut s, &t, &first);
    let mut pending = spec.clone();
    pending.as_object_mut().unwrap().remove("project_ref");
    pending["pending"] = t["project_set_ref"].clone();
    let pick = s.secretary(&tool(&job, &pending)).unwrap().value;
    assert_eq!(pick["root_question_id"], first["request"]);
    let job = resume(&mut s, &job, &pick);
    let follow = ask(&mut s, &job);
    assert_eq!(follow["root_question_id"], first["request"]);
    let job = resume(&mut s, &job, &follow);
    let effect = reviewed_goal(&mut s, &tool(&job, &spec));
    assert_eq!(effect["operation_id"], pick["operation_id"]);
    assert!(effect["goal"].is_string(), "{effect}");
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn dispatch_v2_timing_and_reservation_are_independent() {
    for (when, reserved) in [("none", true), ("before_work", false), ("after_work", true)] {
        let (mut s, t, mut spec) = setup();
        spec["meeting_when"] = json!(when);
        spec["reserve_decision"] = json!(reserved);
        let r = reviewed_goal(&mut s, &tool(&t, &spec));
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        let b = Board::load(&s.db, &p).unwrap();
        let o = &b.orders[b.index(field(&r, "goal").unwrap()).unwrap()];
        assert_eq!(o.meeting_first, when == "before_work");
        assert_eq!(o.meeting_after, when == "after_work");
        assert_eq!(o.meeting_decision, reserved);
    }
}

#[test]
fn dispatch_v2_existing_goal_replay_preserves_the_exact_pending_review() {
    let (mut s, t, mut spec) = setup();
    spec["dispatch"] = json!("register");
    let r = reviewed_goal(&mut s, &tool(&t, &spec));
    let mut publish = json!({"action":"publish","project_ref":spec["project_ref"],"order_id":r["goal"],"revision":r["version"]});
    let mut stale = publish.clone();
    stale["revision"] = json!(9999);
    assert!(s.secretary(&tool(&t, &stale)).is_err());
    let plan = s.secretary(&tool(&t, &publish)).unwrap().value;
    let replay = s.secretary(&tool(&t, &publish)).unwrap().value;
    assert_eq!(plan["state"], "needs_review");
    assert_eq!(replay["state"], "needs_review");
    assert_eq!(plan["request"], replay["request"]);
    publish["order_id"] = json!(mint_random_hex(16).unwrap());
    assert_eq!(
        s.secretary(&tool(&t, &publish)).unwrap().value["state"],
        "conflict"
    );
    let q = requests::get(&s.db, field(&plan, "request").unwrap()).unwrap();
    let decision = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"review_id":q["review_id"],"decision":"approve"});
    let reply = s.secretary(&decision).unwrap().value;
    assert_eq!(reply["order_state"], "READY");
    assert_eq!(reply["operation_id"], plan["operation_id"]);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn dispatch_v2_approved_dependency_accepts_only_later_authenticated_disclosures() {
    for replace in [false, true] {
        let (mut s, t, mut spec) = setup();
        let first = reviewed_goal(&mut s, &tool(&t, &spec));
        let mut other = spec.clone();
        other["item"] = json!(4);
        let sibling = reviewed_goal(&mut s, &tool(&t, &other));
        let mut detail = tool(
            &t,
            &json!({"project":"delta","view":"progress","order_id":first["goal"]}),
        );
        detail["tool"] = json!("chat_lookup");
        let read = s.secretary(&detail).unwrap().value;
        assert_eq!(read["state"], "verified");
        spec.as_object_mut().unwrap().remove("action");
        spec["item"] = json!(3);
        let mut dependent = spec.clone();
        dependent["item"] = json!(2);
        dependent["after"] = json!([{"item":3,"receipt":"approved"}]);
        let a = s
            .secretary(&tool(
                &t,
                &json!({"action":"create","items":[dependent,spec]}),
            ))
            .unwrap()
            .value;
        let choice = |i: usize| {
            let q = &a["items"][i];
            (q["request"].clone(), q["revision"].clone())
        };
        let approve = |s: &mut Store, i: usize| {
            let (id, revision) = choice(i);
            let card = requests::get(&s.db, id.as_str().unwrap()).unwrap();
            s.secretary(&json!({"action":"personal.decide","decision":"approve","id":id,"revision":revision,"review_id":card["review_id"]})).unwrap().value
        };
        assert_eq!(approve(&mut s, 0)["state"], "blocked");
        detail["args"]["order_id"] = sibling["goal"].clone();
        let later = s.secretary(&detail).unwrap().value;
        assert_ne!(later["call_id"], read["call_id"]);
        assert_eq!(
            receipt(&s.db, "p-root").unwrap()["review_sources"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        if replace {
            s.db.execute("UPDATE dispatch_items SET constraints_json=json_set(constraints_json,'$.review_sources[0].call_id','other') WHERE slot=1",[]).unwrap();
        }
        assert!(approve(&mut s, 1)["goal"].is_string());
        assert_eq!(count(&s.db, "order_dispatch"), if replace { 3 } else { 4 });
        assert_eq!(
            receipt(&s.db, "p-root").unwrap()["review_sources"][1]["call_id"],
            later["call_id"]
        );
        approve(&mut s, 1);
        assert_eq!(count(&s.db, "order_dispatch"), if replace { 3 } else { 4 });
    }
}

fn disclose_order_body(s: &mut Store, t: &Value, id: &Value) {
    let mut lookup = tool(
        t,
        &json!({"project":"delta","view":"progress","order_id":id}),
    );
    lookup["tool"] = json!("chat_lookup");
    assert_eq!(s.secretary(&lookup).unwrap().value["state"], "verified");
    assert_eq!(receipt(&s.db, "p-root").unwrap()["review_required"], true);
}

#[test]
fn dispatch_v2_schedule_existing_members_without_review_or_repeated_writes() {
    let (mut s, t, spec) = manager_setup();
    let root = s.secretary(&tool(&t, &spec)).unwrap().value;
    let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let board = |s: &Store| Board::load(&s.db, &project).unwrap();
    let before = board(&s);
    let candidate = &t["project_refs"][0]["candidates"][0]["assignee_ref"];
    let invoke = |s: &mut Store, mut args: Value| {
        args["project_ref"] = spec["project_ref"].clone();
        let mut req = tool(&t, &args);
        req["tool"] = json!("chat_order");
        s.secretary(&req).map(|x| x.value)
    };
    let create = json!({"action":"create","parent":root["goal"],"parent_version":root["version"],
        "assignee_ref":candidate,"outcome":mint_random_hex(8).unwrap(),"scope":"S","acceptance":"A","work_kind":"read_only"});
    let child = invoke(&mut s, create.clone()).unwrap();
    assert_eq!(child["state"], "done");
    let id = field(&child, "order_id").unwrap();
    let version = |s: &Store| {
        let b = board(s);
        b.orders[b.index(id).unwrap()].version
    };
    let rev = version(&s);
    let reassign =
        json!({"action":"reassign","order_id":id,"revision":rev,"assignee_ref":candidate});
    assert_eq!(invoke(&mut s, reassign).unwrap()["state"], "done");
    let mv = json!({"action":"move","order_id":id,"revision":version(&s),"board_version":board(&s).version,"position":1});
    assert_eq!(invoke(&mut s, mv.clone()).unwrap()["state"], "done");
    let priority = json!({"action":"priority","board_version":board(&s).version,"priority":67});
    assert_eq!(invoke(&mut s, priority).unwrap()["state"], "done");
    let retry = invoke(&mut s, create.clone()).unwrap();
    assert_eq!(retry["replay"], true);
    assert_eq!(retry["order_id"], id);
    assert_eq!(retry["operation_id"], child["operation_id"]);
    let mut changed = create;
    changed["scope"] = json!("S2");
    assert_eq!(invoke(&mut s, changed).unwrap()["state"], "conflict");
    let mut stale = mv;
    stale["item"] = json!(2);
    assert!(invoke(&mut s, stale).is_err());
    let after = board(&s);
    assert_eq!(after.priority, 67);
    assert_eq!(after.orders.len(), 2);
    assert_eq!(after.orders[0].id, id);
    assert_eq!(after.orders[0].owner, "8382");
    assert_eq!(after.version, before.version + 4);
    assert_eq!(after.appointments, before.appointments);
    assert_eq!(count(&s.db, "chat_requests"), 0);
    assert_eq!(count(&s.db, "dispatch_call_items"), 5);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn dispatch_v2_clean_schedule_can_reserve_a_human_decision() {
    let (mut s, t, spec) = setup();
    let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let board = |s: &Store| Board::load(&s.db, &project).unwrap();
    let before = board(&s);
    let mut req = tool(
        &t,
        &json!({"action":"priority","project_ref":spec["project_ref"],
        "board_version":before.version,"priority":76,"review":"before_dispatch"}),
    );
    req["tool"] = json!("chat_order");
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review");
    assert_eq!(s.secretary(&req).unwrap().value["request"], card["request"]);
    req["args"]["review"] = json!("policy");
    assert_eq!(s.secretary(&req).unwrap().value["state"], "conflict");
    assert_eq!(board(&s).version, before.version);
    let deny = json!({"action":"personal.decide","decision":"deny","id":card["request"],"revision":card["revision"]});
    assert_eq!(s.secretary(&deny).unwrap().value["state"], "denied");
    assert_eq!(board(&s).version, before.version);
}

#[test]
fn dispatch_v2_order_actions_bind_the_live_board_and_keep_call_kinds_separate() {
    let (mut s, t, spec) = setup();
    let r = reviewed_goal(&mut s, &tool(&t, &spec));
    let board = |s: &Store| {
        Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap()
    };
    disclose_order_body(&mut s, &t, &r["goal"]);
    let observed = board(&s);
    let invoke = |s: &mut Store, mut a: Value| {
        a["project_ref"] = spec["project_ref"].clone();
        let mut c = tool(&t, &a);
        c["tool"] = json!("chat_order");
        s.secretary(&c).map(|o| o.value)
    };
    let approve = |s: &mut Store, q: &Value| {
        let r = requests::get(&s.db, field(q, "request").unwrap()).unwrap();
        s.secretary(&json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],"decision":"approve","review_id":r["review_id"]})).map(|o|o.value)
    };
    let candidate = &t["project_refs"][0]["candidates"][0]["assignee_ref"];
    let mut create = json!({"action":"create","parent":r["goal"],"parent_version":r["version"],"assignee_ref":candidate,
        "outcome":mint_random_hex(8).unwrap(),"scope":"S","acceptance":"A","work_kind":"read_only"});
    let mut bad = create.clone();
    bad["assignee_ref"] = json!("8382");
    assert!(invoke(&mut s, bad).is_err());
    let priority = invoke(
        &mut s,
        json!({"action":"priority","board_version":observed.version,"priority":76}),
    )
    .unwrap();
    let child = invoke(&mut s, create.clone()).unwrap();
    assert_eq!(child["state"], "needs_review");
    assert_eq!(
        invoke(&mut s, create.clone()).unwrap()["request"],
        child["request"]
    );
    create["scope"] = json!("S2");
    assert_eq!(invoke(&mut s, create).unwrap()["state"], "conflict");
    assert_ne!(child["operation_id"], priority["operation_id"]);
    assert_eq!(board(&s).orders.len(), 1);
    let id = approve(&mut s, &child).unwrap()["order_id"].clone();
    assert!(id.is_string());
    assert!(approve(&mut s, &priority).is_err());
    let b = board(&s);
    let o = &b.orders[b.index(id.as_str().unwrap()).unwrap()];
    assert_eq!(o.owner, "8382");
    assert!(o.read_only);
    assert_eq!(json!(o.parent), r["goal"]);
    let mut mv = json!({"action":"move","order_id":id,"revision":o.version,"board_version":b.version,"position":1});
    let move_card = invoke(&mut s, mv.clone()).unwrap();
    approve(&mut s, &move_card).unwrap();
    assert_eq!(board(&s).orders[0].id, id);
    mv["item"] = json!(2);
    assert!(invoke(&mut s, mv).is_err());
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn dispatch_v2_resume_hides_an_instance_revoked_while_queued() {
    let (mut s, t, spec) = setup();
    let q = ask(&mut s, &t);
    let next=s.secretary(&json!({"action":"personal.decide","decision":"answer","id":q["request"],"revision":q["revision"],"choices":[1]})).unwrap().value;
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":"R"})).unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(&json!({"action":"access","version":v,"project":"delta","instance":spec["project_ref"],"enabled":false})).unwrap();
    recover(&s.db).unwrap();
    let jobs = requests::items::unsent(&s.db).unwrap();
    assert_eq!(jobs.as_array().unwrap().len(), 1);
    assert_eq!(jobs[0]["request_id"], next["resume_id"]);
    let resumed = launch(&s.db, field(&jobs[0], "request_id").unwrap()).unwrap();
    assert_eq!(resumed["project_refs"], json!([]));
    assert_eq!(
        receipt(&s.db, "p-root").unwrap()["project_refs"],
        t["project_refs"]
    );
    let result = s.secretary(&tool(&resumed, &spec)).unwrap().value;
    assert_eq!(result["state"], "denied");
    assert_eq!(count(&s.db, "order_dispatch"), 0);
}

// Counts are acceptance thresholds, never product limits. Exercise the
// actual admission and review transactions, without simulating a host.
#[test]
fn dispatch_v2_one_appointment_accepts_65_items_and_nine_independent_reviews() {
    let (s, t, spec) = manager_setup();
    dispatch_capacity(s, t, spec);
}

// Run only on the disposable copy made by the upgrade lab. Keep the actual
// historical policy and declined cards. Exercise the same manager term.
#[test]
#[ignore = "requires a migrated snapshot from tests/e2e/matter_upgrade.py"]
fn dispatch_v2_exhausted_legacy_appointment() {
    let dir = std::env::var_os("MPA_V07_SNAPSHOT").unwrap();
    let mut s = Store::open(
        &Path::new(&dir).join("copy.sqlite3"),
        32,
        Default::default(),
    )
    .unwrap();
    let old = director::appointment(&s.db).unwrap();
    assert_eq!(old["agent"], "8691");
    let history = |db: &Connection| {
        db.query_row(
            "SELECT policy FROM director_manager WHERE slot=1",
            [],
            |r| stored_json(r.get(0)?),
        )
        .unwrap()
    };
    let policy = history(&s.db);
    assert_eq!(policy["advice_calls"], 1);
    assert_eq!(policy["advice_used"], 1);
    assert!(old["policy"].get("advice_calls").is_none());
    assert!(old["policy"].get("advice_used").is_none());
    const BUDGET: &str = "SELECT turns FROM chat_budgets ORDER BY seq DESC LIMIT 1";
    assert_eq!(
        s.db.query_row(BUDGET, [], |r| r.get::<_, i64>(0)).unwrap(),
        0
    );
    let uid = knowledge::uid(&s.db, "a").unwrap();
    let spec = json!({"action":"create","project_ref":uid,
        "outcome":mint_random_hex(16).unwrap(),"work_kind":"read_only"});
    profile::bind(&s.db,
        &json!({"action":"personal.bind","scope":"default","request_id":mint_random_hex(16).unwrap(),
            "version":0,"binding":{"profile_id":"director","revision":1}})).unwrap();
    let t = secretary_progress::manager_routing::direct::open_direct(
        &mut s,
        &mint_random_hex(16).unwrap(),
        "manager",
        None,
    );
    assert_eq!(t["to"]["id"], old["agent"]);
    let s = dispatch_capacity(s, t, spec);
    assert_eq!(director::appointment(&s.db).unwrap(), old);
    assert_eq!(history(&s.db), policy);
    assert_eq!(
        s.db.query_row(BUDGET, [], |r| r.get::<_, i64>(0)).unwrap(),
        0
    );
    assert_eq!(count(&s.db, "work_runs"), 0);
}

fn dispatch_capacity(mut s: Store, t: Value, spec: Value) -> Store {
    let issued = |db: &Connection| {
        db.prepare("SELECT uid,order_id FROM order_dispatch")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()
            .unwrap()
    };
    let mut expected = issued(&s.db);
    let uid = field(&spec, "project_ref").unwrap();
    let mut decisions = Vec::new();
    let mut goals = std::collections::BTreeSet::new();
    let mut item = 0;
    for call in 0..25 {
        let mut batch = Vec::new();
        for _ in 0..if call < 20 { 3 } else { 1 } {
            item += 1;
            let mut entry = spec.clone();
            entry.as_object_mut().unwrap().remove("action");
            entry["item"] = json!(item);
            entry["outcome"] = json!(mint_random_hex(16).unwrap());
            if item <= 9 {
                entry["review"] = json!("before_dispatch");
            }
            batch.push(entry);
        }
        let request = tool(&t, &json!({"action":"create","items":batch}));
        let r = s.secretary(&request).unwrap().value;
        for outcome in r["items"].as_array().unwrap() {
            if let Some(id) = outcome["request"].as_str() {
                let q = requests::get(&s.db, id).unwrap();
                decisions.push(json!({"action":"personal.decide","id":id,"revision":q["revision"],"review_id":q["review_id"],"decision":"approve"}));
            } else {
                assert!(goals.insert(field(outcome, "goal").unwrap().to_owned()));
            }
        }
    }
    assert_eq!(
        s.db.query_row(
            "SELECT COUNT(DISTINCT call_id) FROM dispatch_call_items",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        25
    );
    assert_eq!(count(&s.db, "dispatch_sources"), 1);
    assert_eq!(goals.len(), 56);
    assert_eq!(decisions.len(), 9);
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    for decision in decisions.iter().rev() {
        let receipt = s.secretary(decision).unwrap().value;
        assert!(goals.insert(field(&receipt, "goal").unwrap().to_owned()));
        assert_eq!(
            s.secretary(decision).unwrap().value["goal"],
            receipt["goal"]
        );
    }
    assert_eq!(goals.len(), 65);
    assert_eq!(count(&s.db, "dispatch_call_items"), 65);
    for goal in &goals {
        assert!(expected.insert((uid.to_owned(), goal.clone())));
    }
    assert_eq!(issued(&s.db), expected);
    for turn in 0..21 {
        let id = mint_random_hex(16).unwrap();
        let mut msg = message(&s.db, &id);
        msg["text"] = json!(mint_random_hex(16).unwrap());
        msg["dispatch_protocol"] = json!(2);
        msg["to"] = t["to"].clone();
        msg["fingerprint"] = t["model"]["fingerprint"].clone();
        s.secretary(&msg).unwrap();
        let next = launch(&s.db, &id).unwrap();
        assert_eq!(next["session"], t["session"]);
        assert_eq!(next["to"], t["to"]);
        if turn == 20 {
            let mut pending = spec.clone();
            pending["review"] = json!("before_dispatch");
            let request = tool(&next, &pending);
            let plan = s.secretary(&request).unwrap().value;
            let deny = json!({"action":"personal.decide","id":plan["request"],"revision":plan["revision"],"decision":"deny"});
            assert_eq!(s.secretary(&deny).unwrap().value["state"], "denied");
            let frozen = s.secretary(&request).unwrap().value;
            assert_eq!(frozen["operation_id"], plan["operation_id"]);
            assert_eq!(frozen["state"], "denied");
            assert_eq!(issued(&s.db), expected);
        }
        finish(&s.db,&json!({"action":"personal.finish","request_id":id,"attempt":next["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    }
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    s
}

#[test]
fn dispatch_v2_review_after_reask_uses_the_first_question_and_only_one_action() {
    for order in [true, false] {
        let (mut s, t, mut spec) = setup();
        spec["dispatch"] = json!("register");
        let created = reviewed_goal(&mut s, &tool(&t, &spec));
        let question = ask(&mut s, &t);
        let first = resume(&mut s, &t, &question);
        let repeated = ask(&mut s, &first);
        let turn = resume(&mut s, &first, &repeated);
        let root = &question["request"];
        let mut action = if order {
            disclose_order_body(&mut s, &turn, &created["goal"]);
            let version = Board::load(
                &s.db,
                &Store::query_project(&s.db, "delta").unwrap().unwrap(),
            )
            .unwrap()
            .version;
            let mut req = tool(
                &turn,
                &json!({"action":"priority","board_version":version,"project_ref":spec["project_ref"],"priority":67}),
            );
            req["tool"] = json!("chat_order");
            req
        } else {
            tool(
                &turn,
                &json!({"action":"publish","project_ref":spec["project_ref"],"order_id":created["goal"],"revision":created["version"]}),
            )
        };
        let review = s.secretary(&action).unwrap().value;
        assert_eq!(review["state"], "needs_review");
        assert_eq!(&review["root_question_id"], root);
        let replay = s.secretary(&action).unwrap().value;
        assert_eq!(review["request"], replay["request"]);
        assert_eq!(review["operation_id"], replay["operation_id"]);
        assert_eq!(
            s.db.query_row(
                "SELECT question_id FROM dispatch_call_items WHERE operation_id=?",
                [field(&review, "operation_id").unwrap()],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            *root
        );
        assert!(s.secretary(&tool(&turn, &spec)).is_err());
        action["args"]["item"] = json!(1);
        assert!(s.secretary(&action).is_err());
        let q = requests::get(&s.db, field(&review, "request").unwrap()).unwrap();
        let decision = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"review_id":q["review_id"],"decision":"approve"});
        let result = s.secretary(&decision).unwrap().value;
        assert_eq!(result["state"], "done");
        assert_eq!(result["operation_id"], review["operation_id"]);
        assert_eq!(s.secretary(&decision).unwrap().value["replay"], true);
        assert_eq!(count(&s.db, "dispatch_call_items"), 2);
        assert_eq!(count(&s.db, "order_dispatch"), 1);
        database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    }
}

#[test]
fn dispatch_v2_order_read_only_child_cannot_receive_a_later_scope_grant() {
    let (mut s, t, spec) = setup();
    let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let load = |s: &Store| Board::load(&s.db, &project).unwrap();
    let root=s.work_request("delta","0",&json!({"action":"create","request_id":mint_random_hex(8).unwrap(),
        "version":load(&s).version,"outcome":mint_random_hex(8).unwrap(),"scope":"s","acceptance":"a",
        "work_kind":"change","write_paths":["src"]})).unwrap().value;
    disclose_order_body(&mut s, &t, &root["id"]);
    let parent = &load(&s).orders[0];
    assert!(!parent.read_only);
    assert_eq!(parent.write_paths, ["src"]);
    let mut create = json!({"action":"create","project_ref":spec["project_ref"],"parent":root["id"],
        "parent_version":parent.version,"assignee_ref":t["project_refs"][0]["candidates"][0]["assignee_ref"],
        "outcome":mint_random_hex(8).unwrap(),"scope":"s1","acceptance":"a","work_kind":"read_only"});
    let propose = |s: &mut Store, spec: &Value| {
        let mut request = tool(&t, spec);
        request["tool"] = json!("chat_order");
        s.secretary(&request).map(|out| out.value)
    };
    let mut bad = create.clone();
    bad["write_scope"] = json!({"mode":"restricted","allow":["src"]});
    assert!(propose(&mut s, &bad).is_err());
    let approve = |s: &mut Store, spec: &Value| {
        let q = propose(s, spec).unwrap();
        assert_eq!(q["state"], "needs_review");
        let card = requests::get(&s.db, field(&q, "request").unwrap()).unwrap();
        s.secretary(
            &json!({"action":"personal.decide","decision":"approve","id":card["id"],
            "revision":card["revision"],"review_id":card["review_id"]}),
        )
        .unwrap()
        .value
    };
    let child = approve(&mut s, &create);
    let id = field(&child, "order_id").unwrap();
    create["item"] = json!(2);
    create["scope"] = json!("s2");
    create["work_kind"] = json!("change");
    create["write_scope"] = json!({"mode":"restricted","allow":["src/a"]});
    let other = approve(&mut s, &create);
    let writable = field(&other, "order_id").unwrap();
    let mut b = load(&s);
    let i = b.index(id).unwrap();
    let j = b.index(writable).unwrap();
    assert!(b.orders[i].read_only && b.orders[i].write_paths.is_empty());
    assert!(!b.orders[j].read_only);
    let ask = |b: &mut Board, order: &str| {
        let run = mint_random_hex(16).unwrap();
        s.db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms) VALUES(?,'delta','8382',?,1,2)",
            [run.as_str(), order],
        )
        .unwrap();
        s.db.execute(
            "INSERT INTO run_environments(run,claim) VALUES(?,'{}')",
            [&run],
        )
        .unwrap();
        scope::request(
            &s.db,
            &project,
            b,
            "8382",
            order,
            &run,
            &json!({"action":"scope.request","reason":"r","write_paths":["src/b"]}),
        )
    };
    b.orders[i].state = "RUNNING".into();
    assert_eq!(ask(&mut b, id).unwrap_err().code(), "read_only_assignment");
    assert!(b.orders[i].scope_request.is_null());
    b.orders[j].state = "RUNNING".into();
    ask(&mut b, writable).unwrap();
    let decision = json!({"id":writable,"scope_id":b.orders[j].scope_request["scope_id"],"approve":true,"note":"n"});
    // Simulate an old outstanding scope decision on an explicitly read-only assignment.
    let mut stale = b.clone();
    stale.orders[j].read_only = true;
    stale.orders[j].write_paths.clear();
    stale.orders[j].scope_request["previous"] = json!([]);
    assert!(!scope::current(&s.db, &project, &stale, &stale.orders[j]).unwrap());
    for actor in ["8381", "0"] {
        assert_eq!(
            scope::decide(&s.db, &project, &mut stale, actor, &decision)
                .unwrap_err()
                .code(),
            "read_only_assignment"
        );
        assert!(stale.orders[j].write_paths.is_empty());
        assert_eq!(stale.orders[j].scope_request["status"], "pending");
    }
    scope::decide(&s.db, &project, &mut b, "8381", &decision).unwrap();
    assert_eq!(b.orders[j].write_paths, ["src/a", "src/b"]);
    assert!(b.orders[i].write_paths.is_empty());
}

#[test]
fn dispatch_v2_missing_scope_keeps_one_item_through_repeated_clarification() {
    let (mut s, t, mut spec) = setup();
    spec["work_kind"] = json!("change");
    let mut missing = spec.clone();
    missing["write_scope"] = json!({"mode":"restricted","allow":[],"exclude":null});
    let q = s.secretary(&tool(&t, &missing)).unwrap().value;
    assert_eq!(q["state"], "needs_input", "{q}");
    assert_eq!(q["reason"], "missing_write_scope");
    let replay = s.secretary(&tool(&t, &missing)).unwrap().value;
    assert_eq!(replay["request"], q["request"]);
    assert_eq!(count(&s.db, "chat_requests"), 1);
    let answer = |s: &mut Store, t: &Value, q: &Value| {
        let decision = s
            .secretary(&json!({"action":"personal.decide","decision":"answer",
            "id":q["request"],"revision":q["revision"],"text":mint_random_hex(8).unwrap()}))
            .unwrap()
            .value;
        finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":"R"})).unwrap();
        launch(&s.db, field(&decision, "resume_id").unwrap()).unwrap()
    };
    let first = answer(&mut s, &t, &q);
    let again = s.secretary(&tool(&first, &spec)).unwrap().value;
    assert_eq!(again["state"], "needs_input", "{again}");
    assert_ne!(again["request"], q["request"]);
    assert_eq!(again["root_question_id"], q["request"]);
    assert_eq!(count(&s.db, "dispatch_items"), 0);
    let next = answer(&mut s, &first, &again);
    spec["write_scope"] = json!({"mode":"restricted","allow":["src"]});
    let receipt = reviewed_goal(&mut s, &tool(&next, &spec));
    assert!(receipt["goal"].is_string(), "{receipt}");
    assert_eq!(receipt["operation_id"], q["operation_id"]);
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    assert_eq!(count(&s.db, "dispatch_items"), 1);
    let root: String =
        s.db.query_row("SELECT question_id FROM dispatch_call_items", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(q["request"], root);
}

#[test]
fn dispatch_v2_empty_intersection_is_still_denied() {
    let (mut s, t, mut spec) = setup();
    spec["work_kind"] = json!("change");
    spec["write_scope"] = json!({"mode":"restricted","allow":["src"],"exclude":["src"]});
    let result = s.secretary(&tool(&t, &spec)).unwrap().value;
    assert_eq!(result["state"], "denied", "{result}");
    assert_eq!(result["reason"], "empty_write_scope");
    assert_eq!(count(&s.db, "dispatch_items"), 0);
    assert_eq!(count(&s.db, "chat_requests"), 0);
}

#[test]
fn final_handoff_commits_before_host_exit_and_survives_restart() {
    let (mut s, t, mut spec) = manager_setup();
    spec.as_object_mut().unwrap().remove("action");
    let mut req = tool(&t, &json!({"action":"create","items":[spec,spec]}));
    req["finish_handoff"] = json!(true);
    let batch = s.secretary(&req).unwrap().value;
    assert_eq!(batch["handoff_finished"], true);
    let before = receipt(&s.db, "p-root").unwrap();
    assert_eq!(before["status"], "done");
    for item in batch["items"].as_array().unwrap() {
        assert!(before["answer"]
            .as_str()
            .unwrap()
            .contains(item["goal"].as_str().unwrap()));
    }
    assert!(s.secretary(&req).is_err());
    let late = finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":"p-root","attempt":1,
        "reason":"service_interrupted","recovery":true}),
    )
    .unwrap();
    assert_eq!(late["answer"], before["answer"]);
    recover(&s.db).unwrap();
    assert_eq!(receipt(&s.db, "p-root").unwrap()["status"], "done");
    assert_eq!(count(&s.db, "order_dispatch"), 2);
    assert_eq!(count(&s.db, "chat_calls"), 1);
}

#[test]
fn final_handoff_keeps_partial_reviews_and_independent_work_open() {
    let (mut s, t, mut spec) = setup();
    let a = reviewed_goal(&mut s, &tool(&t, &spec));
    assert!(a["goal"].is_string());
    assert_eq!(receipt(&s.db, "p-root").unwrap()["status"], "generating");
    spec["review"] = json!("before_dispatch");
    spec["item"] = json!(2);
    let mut req = tool(&t, &spec);
    req["finish_handoff"] = json!(true);
    let review = s.secretary(&req).unwrap().value;
    assert_eq!(review["state"], "needs_review");
    assert!(review["handoff_finished"].is_null());
    assert_eq!(receipt(&s.db, "p-root").unwrap()["status"], "generating");
    assert_eq!(count(&s.db, "order_dispatch"), 1);
}

#[test]
fn dispatch_v2_readonly_write_grant_does_not_consume_the_item_on_validation_failure() {
    let (mut s, t, spec) = setup();
    let mut invalid = spec.clone();
    invalid["write_scope"] = json!({"mode":"restricted","allow":["src"]});
    let req = tool(&t, &invalid);
    assert_eq!(
        s.secretary(&req).unwrap_err().code(),
        "read_only_goal_has_writes"
    );
    for name in [
        "chat_calls",
        "chat_requests",
        "dispatch_call_items",
        "dispatch_items",
        "order_dispatch",
    ] {
        assert_eq!(count(&s.db, name), 0, "{name}");
    }
    let corrected = tool(&t, &spec);
    let pending = s.secretary(&corrected).unwrap().value;
    assert_eq!(pending["state"], "needs_review");
    let clash = s.secretary(&req).unwrap().value;
    assert_eq!(clash["reason"], "dispatch_item_changed");
    assert_eq!(clash["operation_id"], pending["operation_id"]);
    let done = approve_dispatch(&mut s, &pending);
    assert!(done["goal"].is_string(), "{done}");
    let replay = s.secretary(&corrected).unwrap().value;
    assert_eq!(replay["goal"], done["goal"]);
    assert_eq!(replay["replay"], true);
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    assert_eq!(count(&s.db, "chat_requests"), 1);
}

#[test]
fn dispatch_v2_readonly_write_grant_in_batch_cannot_leave_a_dangling_dependency() {
    let (mut s, t, mut spec) = manager_setup();
    spec.as_object_mut().unwrap().remove("action");
    let mut parent = spec.clone();
    parent["item"] = json!(2);
    let mut child = spec.clone();
    child["item"] = json!(1);
    child["after"] = json!([{"item":2,"receipt":"submitted"}]);
    let corrected = tool(&t, &json!({"action":"create","items":[child,parent]}));
    let mut invalid = corrected.clone();
    invalid["args"]["items"][1]["write_scope"] = json!({"mode":"restricted","allow":["src"]});
    assert_eq!(
        s.secretary(&invalid).unwrap_err().code(),
        "read_only_goal_has_writes"
    );
    for name in [
        "chat_calls",
        "chat_requests",
        "dispatch_call_items",
        "dispatch_items",
        "order_dispatch",
    ] {
        assert_eq!(count(&s.db, name), 0, "{name}");
    }
    let ok = s.secretary(&corrected).unwrap().value;
    assert!(ok["items"][1]["goal"].is_string(), "{ok}");
    assert_eq!(count(&s.db, "dispatch_call_items"), 2);
    assert_eq!(count(&s.db, "order_dispatch"), 1);
}
