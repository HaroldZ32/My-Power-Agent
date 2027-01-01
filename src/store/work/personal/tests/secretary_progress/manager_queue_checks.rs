//! Use the regular v2 mailbox entry to reserve a single structured item. No model session
//! or natural-language intent is used to create a source or pick a recipient.
use super::*;
mod assignments;

fn reservation() -> (Store, Value) {
    reserve_for(false)
}

fn prepare(member: bool) -> (Store, Value) {
    let mut s = appointment_store();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    let old = director::appointment(&s.db).unwrap();
    let request = json!({"action":"appoint","agent":"8921","projects":["delta"],"epoch":old["epoch"],"level":2});
    let (agent, policy) = Store::manager_policy(&s.db, &request, &old).unwrap();
    director::replace_appointment(&s.db, agent.as_deref(), &policy).unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.db.execute("UPDATE secretary_service SET policy=json_set(policy,'$.allow',json_array('create'),'$.roots.delta','/unused'),
        bindings=json_set(bindings,'$.instances.delta',?) WHERE slot=1",[&uid]).unwrap();
    let mut req = message(&s.db, "mq-parent");
    req["text"] = json!(mint_random_hex(16).unwrap());
    req["dispatch_protocol"] = json!(2);
    begin_with_read_policy(&s.db, &req, true).unwrap();
    let t = dispatch_v2::legacy_launch(&s.db, "mq-parent");
    let mut args = json!({"action":"create","project_ref":uid,"work_kind":"change","outcome":mint_random_hex(8).unwrap()});
    if member {
        let candidate = &t["project_refs"][0]["candidates"][0];
        assert_eq!(candidate["agent"], "8382");
        args["assignee_ref"] = candidate["assignee_ref"].clone();
    }
    (
        s,
        json!({"action":"personal.tool","request_id":"mq-parent","actor":t["to"]["id"],
        "attempt":t["starts"],"tool":"chat_goal","args":args}),
    )
}

fn reserve_for(member: bool) -> (Store, Value) {
    let (mut s, req) = prepare(member);
    let out = s.secretary(&req).unwrap();
    assert_eq!(out.value["state"], "dispatched_to_manager", "{}", out.value);
    assert!(out.value["goal"].is_null());
    assert!(out
        .events
        .iter()
        .any(|e| e.kind == "personal_manager_queue"));
    finish(&s.db, &json!({"request_id":"mq-parent","answer":"ack"})).unwrap();
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    assert_eq!(pending[0]["operation_id"], out.value["operation_id"]);
    (s, pending[0].clone())
}

fn phase(s: &mut Store, phase: &str, ticket: &Value) -> Result<Value> {
    Ok(
        s.secretary(&json!({"action":"manager.queue","phase":phase,"ticket":ticket}))?
            .value,
    )
}

fn tool(s: &mut Store, ticket: &Value, tool: &str, args: &Value) -> Result<Value> {
    Ok(s.secretary(&json!({"action":"manager.queue","phase":"tool",
        "actor":"8921","ticket":ticket,"tool":tool,"args":args}))?
        .value)
}

fn submit(ticket: &Value) -> Value {
    json!({"operation_id":ticket["operation_id"],"assignee_ref":ticket["assignee_ref"],"recommendation":"as_requested"})
}

#[test]
fn manager_queue_filters_tools_and_replays_only_the_same_receipt() {
    let (mut s, target) = reservation();
    let tools = catalog::personal_chat_tools("delegated_manager", true, true);
    assert_eq!(
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["chat_lookup", "manager_submit"]
    );
    assert!(catalog::personal_chat_tools("delegated_manager", true, false).is_empty());
    let context = phase(&mut s, "inspect", &target).unwrap();
    let ticket = &context["ticket"];
    assert_eq!(ticket["agent"], "8381", "{context}");
    assert!(context["context"]["text"].is_null());
    assert!(!context["context"].to_string().contains("mq-attempt"));
    let args = submit(ticket);
    assert!(tool(&mut s, ticket, "manager_submit", &args).is_err());
    assert!(phase(&mut s, "send", ticket).unwrap()["sent"] == true);
    assert!(phase(&mut s, "send", ticket).is_err());
    let op = &ticket["operation_id"];
    assert!(tool(&mut s, ticket, "chat_goal", &args).is_err());
    for bad in [
        json!({"operation_id":op,"view":"history"}),
        json!({"operation_id":op,"project":"delta","view":"item"}),
        json!({"operation_id":"other","view":"item"}),
    ] {
        assert!(tool(&mut s, ticket, "chat_lookup", &bad).is_err());
    }
    let assignee = tool(
        &mut s,
        ticket,
        "chat_lookup",
        &json!({"operation_id":op,"view":"assignee"}),
    )
    .unwrap();
    assert_eq!(assignee["assignee"]["assignee_ref"], args["assignee_ref"]);
    for key in ["approved", "epoch", "operation_id", "assignee_ref", "scope"] {
        let mut wrong = args.clone();
        wrong[key] = json!("other");
        assert!(tool(&mut s, ticket, "manager_submit", &wrong).is_err());
    }
    for replay in [false, true] {
        assert_eq!(
            tool(&mut s, ticket, "manager_submit", &args).unwrap()["replay"],
            replay
        );
    }
    let mut changed = args.clone();
    changed["recommendation"] = json!("needs_review");
    assert!(tool(&mut s, ticket, "manager_submit", &changed).is_err());
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    assert_eq!(
        phase(&mut s, "pending", &target).unwrap()[0]["received"],
        true
    );
    assert!(phase(&mut s, "send", ticket).is_err());
}

#[test]
fn manager_queue_restarts_only_unsent_attempts() {
    let (mut s, target) = reservation();
    for _ in 0..2 {
        s.secretary(&json!({"action":"recover_turns"})).unwrap();
        assert_eq!(
            phase(&mut s, "pending", &target).unwrap()[0]["received"],
            false
        );
    }
    let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
    phase(&mut s, "send", &ticket).unwrap();
    for _ in 0..2 {
        s.secretary(&json!({"action":"recover_turns","recovery":true}))
            .unwrap();
        assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([]));
        let parent = receipt(&s.db, "mq-parent").unwrap();
        assert_eq!(parent["dispatch_updates"].as_array().unwrap().len(), 1);
        assert_eq!(parent["dispatch_updates"][0]["state"], "reconcile");
        assert!(phase(&mut s, "send", &ticket).is_err());
    }
}

#[test]
fn manager_queue_rechecks_term_review_and_pauses_before_sending() {
    for change in ["term", "review", "paused", "revoke"] {
        let (mut s, target) = reservation();
        let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
        let sql=match change{
            "term"=>"UPDATE director_manager SET epoch=epoch+1",
            "review"=>"UPDATE personal_turns SET body=json_set(body,'$.review_required',json('true'))",
            "paused"=>"INSERT INTO project_pauses(uid,actor,reason,created_ms) SELECT uid,'0','explicit_stop',1 FROM dispatch_items",
            _=>"DELETE FROM chat_sessions",
        };
        s.db.execute(sql, []).unwrap();
        assert!(phase(&mut s, "send", &ticket).is_err());
        let blocked = phase(&mut s, "inspect", &target).unwrap();
        if change == "paused" {
            assert_eq!(blocked["update"]["state"], "blocked");
            assert_eq!(phase(&mut s, "inspect", &target).unwrap()["changed"], false);
            s.db.execute("DELETE FROM project_pauses", []).unwrap();
            assert_eq!(phase(&mut s, "send", &ticket).unwrap()["sent"], true);
        } else {
            assert_eq!(
                blocked["update"]["state"],
                if change == "review" {
                    "needs_review"
                } else {
                    "denied"
                }
            );
            assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([]));
        }
    }
}

#[test]
fn manager_queue_never_applies_a_recorded_reply_after_revocation() {
    let (mut s, target) = reservation();
    let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
    phase(&mut s, "send", &ticket).unwrap();
    tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    let end = phase(&mut s, "finish", &ticket).unwrap();
    assert_eq!(end["update"]["state"], "denied");
    assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([]));
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM order_dispatch", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn assignment_inventory_verifies_manager_receipts_for_chat_and_workbench() {
    for mode in ["chat", "workbench", "old_board_version"] {
        let (s, op) = if mode == "chat" {
            let (mut s, target) = reservation();
            let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
            phase(&mut s, "send", &ticket).unwrap();
            tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
            phase(&mut s, "finish", &ticket).unwrap();
            (s, ticket["operation_id"].clone())
        } else {
            let (mut s, digest, input, _, card) = api_review(true, mode == "old_board_version");
            let vote = api_approval(&input, &card);
            let result = s.conversation(vote, Some(digest.as_str())).unwrap().value;
            assert_eq!(result["status"], "done");
            (s, card["operation_id"].clone())
        };
        let audit = || {
            let inventory = crate::storage::StorageGuard::test_inventory_copy(&s.db);
            inventory["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["operation"] == op)
                .unwrap()["disposition"]
                .clone()
        };
        assert_eq!(audit()["reason"], "issued_root", "{mode}");
        let str_op = op.as_str().unwrap();
        let receipt: String =
            s.db.query_row(
                "SELECT receipt FROM dispatch_attempts
            WHERE operation=? AND action='manager' AND state='completed'",
                [str_op],
                |r| r.get(0),
            )
            .unwrap();
        for field in [
            "$.submission.operation_id",
            "$.ticket.operation_id",
            "$.ticket.attempt",
            "$.ticket.appointment",
            "$.ticket.epoch",
            "$.ticket.manager",
            "$.submission.assignee_ref",
        ] {
            assert_eq!(
                s.db.execute(
                    "UPDATE dispatch_attempts SET receipt=json_remove(?1,?2)
                WHERE operation=?3 AND action='manager'",
                    params![receipt, field, str_op]
                )
                .unwrap(),
                1
            );
            assert_eq!(
                audit()["reason"],
                "manager_receipt_mismatch",
                "{mode} {field}"
            );
        }
        s.db.execute("UPDATE dispatch_attempts SET receipt=json_set(?1,'$.submission.assignee_ref',?2,'$.ticket.assignee_ref',?2)
            WHERE operation=?3 AND action='manager'",params![receipt,mint_random_hex(32).unwrap(),str_op]).unwrap();
        assert_eq!(audit()["reason"], "manager_receipt_mismatch", "{mode}");
    }
}

#[test]
fn manager_queue_recovery_applies_saved_advice_once() {
    let (mut s, target) = reservation();
    let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
    phase(&mut s, "send", &ticket).unwrap();
    tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    let stored = phase(&mut s, "finish", &ticket).unwrap();
    assert!(stored["update"]["goal"].is_string(), "{stored}");
    assert_eq!(phase(&mut s, "finish", &ticket).unwrap()["replay"], true);
    assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([]));
    assert_eq!(
        receipt(&s.db, "mq-parent").unwrap()["dispatch_updates"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM order_dispatch", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

fn review_card(s: &Store) -> Value {
    let id: String =
        s.db.query_row(
            "SELECT id FROM chat_requests WHERE state='item_pending'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    requests::get(&s.db, &id).unwrap()
}

fn orders(s: &Store) -> i64 {
    s.db.query_row("SELECT count(*) FROM order_dispatch", [], |r| r.get(0))
        .unwrap()
}

fn new_read(s: &Store) {
    s.db.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.review_required',json('true'),
        '$.review_sources',json_array(json_object('call_id','read'))) WHERE request_id='mq-parent'",
        [],
    )
    .unwrap();
}

fn later_read(s: &Store) {
    s.db.execute("INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
          SELECT 'newer',body->>'session',request_id,'chat_lookup','','{}','{}',? FROM personal_turns WHERE request_id='mq-parent'",
          [now_ms()]).unwrap();
    s.db.execute(
        "UPDATE personal_turns SET body=json_insert(json_set(body,'$.review_required',json('true'),
        '$.review_sources',json(coalesce(body->'review_sources','[]'))),'$.review_sources[#]',
        json_object('call_id','newer','audience',identity)) WHERE request_id='mq-parent'",
        [],
    )
    .unwrap();
}

#[test]
fn manager_queue_reviews_are_bound_to_the_existing_attempt() {
    for when in ["before_send", "after_reply", "manager_requested"] {
        let (mut s, target) = reservation();
        if when == "before_send" {
            new_read(&s);
            phase(&mut s, "inspect", &target).unwrap();
            phase(&mut s, "inspect", &target).unwrap();
        } else {
            let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
            phase(&mut s, "send", &ticket).unwrap();
            let mut advice = submit(&ticket);
            if when == "manager_requested" {
                advice["recommendation"] = json!("needs_review");
            }
            tool(&mut s, &ticket, "manager_submit", &advice).unwrap();
            if when == "after_reply" {
                new_read(&s);
            }
            let finished = phase(&mut s, "finish", &ticket).unwrap();
            assert_eq!(
                finished["update"]["state"], "needs_review",
                "{when} {finished}"
            );
        }
        let card = review_card(&s);
        assert_eq!(card["manager_attempt"], target["attempt"]);
        assert_eq!(orders(&s), 0);
        assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([]));
        let approve = json!({"action":"personal.decide","id":card["id"],"revision":card["revision"],"decision":"approve","review_id":card["review_id"]});
        if when == "after_reply" {
            later_read(&s);
        }
        let outcome = s.secretary(&approve).unwrap();
        assert_eq!(s.secretary(&approve).unwrap().value["replay"], true);
        if when == "before_send" {
            later_read(&s);
            assert!(outcome
                .events
                .iter()
                .any(|e| e.kind == "personal_manager_queue"));
            assert_eq!(
                phase(&mut s, "pending", &target).unwrap()[0]["attempt"],
                target["attempt"]
            );
            let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
            phase(&mut s, "send", &ticket).unwrap();
            tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
            phase(&mut s, "finish", &ticket).unwrap();
        }
        assert_eq!(orders(&s), 1, "{when}");
        assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([]));
    }
}

#[test]
fn manager_queue_withdrawal_of_pending_review_cancels_reservation() {
    for (sent, deny) in [(false, true), (false, false), (true, true), (true, false)] {
        let (mut s, target) = reservation();
        if sent {
            let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
            phase(&mut s, "send", &ticket).unwrap();
            let mut advice = submit(&ticket);
            advice["recommendation"] = json!("needs_review");
            tool(&mut s, &ticket, "manager_submit", &advice).unwrap();
            phase(&mut s, "finish", &ticket).unwrap();
        } else {
            new_read(&s);
            phase(&mut s, "inspect", &target).unwrap();
        }
        let card = review_card(&s);
        if deny {
            s.secretary(&json!({"action":"personal.decide","decision":"deny","id":card["id"],"revision":card["revision"]})).unwrap();
        } else {
            s.db.execute("UPDATE chat_requests SET expires_ms=0", [])
                .unwrap();
            let tx = s.db.transaction().unwrap();
            requests::expire(&tx).unwrap();
            tx.commit().unwrap();
        }
        let state: String =
            s.db.query_row(
                "SELECT state FROM dispatch_attempts WHERE action='manager'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, if sent { "completed" } else { "cancelled" });
        let turn = receipt(&s.db, "mq-parent").unwrap();
        assert_eq!(turn["dispatch_updates"][1]["state"], "denied");
        assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([]));
        assert_eq!(orders(&s), 0);
    }
}

#[test]
fn manager_queue_advice_is_bound_to_exact_selected_member() {
    let (mut s, target) = reserve_for(true);
    let snapshot = phase(&mut s, "inspect", &target).unwrap();
    let ticket = &snapshot["ticket"];
    assert_eq!(ticket["agent"], "8382", "{snapshot}");
    assert_eq!(snapshot["context"]["assignee"]["role"], "member");
    phase(&mut s, "send", ticket).unwrap();
    let mut forged = submit(ticket);
    forged["assignee_ref"] = json!("8381");
    assert!(tool(&mut s, ticket, "manager_submit", &forged).is_err());
    tool(&mut s, ticket, "manager_submit", &submit(ticket)).unwrap();
    phase(&mut s, "finish", ticket).unwrap();
    assert_eq!(orders(&s), 1);
    let agent: String =
        s.db.query_row(
            "SELECT constraints_json->>'$.resolved_assignee.agent' FROM dispatch_items",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(agent, "8382");
}

#[tokio::test]
async fn manager_queue_reservation_returns_before_the_manager_lock_is_released() {
    use crate::control_plane::{ControlPlaneHandle, EventBus, WorkerJob, WorkerOp, WorkerReply};
    use crate::memory::service::MemoryService;
    use crate::orchestrator::{ManagedPaths, OrchestratorState};
    use crate::store::WorkCommand;
    use futures_util::FutureExt;
    use tokio::sync::{mpsc, watch};

    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    crate::memory::config::ensure_private_dir(&state).unwrap();
    let paths = ManagedPaths::resolve(&state, Some(&root.path().join("data")));
    let memory =
        MemoryService::open(&state, Some(root.path().join("memory")), Default::default()).unwrap();
    let (tx, mut rx) = mpsc::channel::<WorkerJob>(8);
    let cp = ControlPlaneHandle::new(
        state,
        tx,
        Default::default(),
        Default::default(),
        EventBus::new(32),
        memory,
        std::sync::Arc::new(OrchestratorState::new(paths)),
    );
    let (mut s, req) = prepare(false);
    let process = |store: &mut Store, job: WorkerJob, phase: &str| {
        let WorkerOp::Control(ControlCommand::Work(WorkCommand::Secretary { request })) = job.kind
        else {
            panic!("unexpected worker command")
        };
        if phase == "reserve" {
            assert_eq!(request["action"], "personal.tool");
        } else {
            assert_eq!(request["phase"], phase);
        }
        let outcome = store.secretary(&request).unwrap();
        for event in outcome.events {
            cp.event_bus().dispatch_store_event(event);
        }
        assert!(job
            .response
            .send(WorkerReply::Control(Ok(outcome.value)))
            .is_ok());
    };
    let manager = cp.manager_lock.lock().await;
    let _secretary = cp.secretary_lock.lock().await;
    let (_stop, rx_stop) = watch::channel(false);
    let consumer = cp.watch_manager_queue(rx_stop);
    tokio::pin!(consumer);
    // Force the initial empty scan to finish before the post-commit event.
    assert!(consumer.as_mut().now_or_never().is_none());
    process(&mut s, rx.try_recv().unwrap(), "pending");
    assert!(consumer.as_mut().now_or_never().is_none());
    assert!(rx.try_recv().is_err());

    let reservation = cp.secretary_store(req);
    tokio::pin!(reservation);
    assert!(reservation.as_mut().now_or_never().is_none());
    process(&mut s, rx.try_recv().unwrap(), "reserve");
    let result = reservation.as_mut().now_or_never().unwrap().unwrap();
    assert_eq!(result["state"], "dispatched_to_manager");
    assert!(result["goal"].is_null());
    assert!(consumer.as_mut().now_or_never().is_none());
    process(&mut s, rx.try_recv().unwrap(), "pending");
    assert!(consumer.as_mut().now_or_never().is_none());
    assert!(rx.try_recv().is_err());
    finish(&s.db, &json!({"request_id":"mq-parent","answer":"ack"})).unwrap();
    drop(manager);
    assert!(consumer.as_mut().now_or_never().is_none());
    let WorkerOp::Control(ControlCommand::Work(WorkCommand::Secretary { request })) =
        rx.try_recv().unwrap().kind
    else {
        panic!("unexpected worker command")
    };
    assert_eq!(request["phase"], "inspect");
    assert_eq!(request["ticket"]["operation_id"], result["operation_id"]);
    assert_eq!(orders(&s), 0);
    // End at the host boundary. Exercise the durable send and callback
    // protocol with the same operation, without a mock model.
    let ticket = phase(&mut s, "inspect", &request["ticket"]).unwrap()["ticket"].clone();
    phase(&mut s, "send", &ticket).unwrap();
    tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
    phase(&mut s, "finish", &ticket).unwrap();
    phase(&mut s, "finish", &ticket).unwrap();
    assert_eq!(orders(&s), 1);
}

#[test]
fn manager_queue_replay_tracks_review_and_final_goal_on_the_original_call() {
    let (mut s, req) = prepare(false);
    let first = s.secretary(&req).unwrap().value;
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    let ticket = phase(&mut s, "inspect", &pending[0]).unwrap()["ticket"].clone();
    phase(&mut s, "send", &ticket).unwrap();
    let mut advice = submit(&ticket);
    advice["recommendation"] = json!("needs_review");
    tool(&mut s, &ticket, "manager_submit", &advice).unwrap();
    phase(&mut s, "finish", &ticket).unwrap();
    let waiting = s.secretary(&req).unwrap().value;
    assert_eq!(waiting["state"], "needs_review");
    assert_eq!(waiting["operation_id"], first["operation_id"]);
    let card = review_card(&s);
    assert_eq!(waiting["request"], card["id"]);
    let approve = json!({"action":"personal.decide","id":card["id"],"revision":card["revision"],"decision":"approve","review_id":card["review_id"]});
    let goal = s.secretary(&approve).unwrap().value["goal"].clone();
    assert!(goal.is_string());
    assert_eq!(s.secretary(&req).unwrap().value["goal"], goal);
    assert_eq!(
        phase(&mut s, "finish", &ticket).unwrap()["update"]["goal"],
        goal
    );
    assert_eq!(orders(&s), 1);
}

#[test]
fn manager_queue_initial_approval_replays_the_reservation_before_any_host_runs() {
    let (mut s, mut req) = prepare(false);
    req["args"]["review"] = json!("before_dispatch");
    let first = s.secretary(&req).unwrap().value;
    assert_eq!(first["state"], "needs_review");
    let card = review_card(&s);
    let approve = json!({"action":"personal.decide","id":card["id"],"revision":card["revision"],"decision":"approve","review_id":card["review_id"]});
    s.secretary(&approve).unwrap();
    let retry = s.secretary(&req).unwrap().value;
    assert_eq!(retry["state"], "dispatched_to_manager");
    assert_eq!(retry["operation_id"], first["operation_id"]);
    assert_eq!(
        phase(&mut s, "pending", &Value::Null)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(orders(&s), 0);
}

#[test]
fn manager_queue_offline_reservation_reuses_the_attempt_and_question_after_recovery() {
    let (mut s, mut req) = prepare(false);
    let mut question = req.clone();
    question["tool"] = json!("chat_question");
    question["args"] = json!({"question":"Q","choices":["A","B"]});
    let root = s.secretary(&question).unwrap().value;
    let answer = s
        .secretary(&json!({"action":"personal.decide","id":root["request"],
        "revision":root["revision"],"decision":"answer","choices":[1]}))
        .unwrap()
        .value;
    finish(
        &s.db,
        &json!({"request_id":"mq-parent","attempt":req["attempt"],"answer":"R"}),
    )
    .unwrap();
    let child = launch(&s.db, field(&answer, "resume_id").unwrap()).unwrap();
    req["request_id"] = child["request_id"].clone();
    req["attempt"] = child["starts"].clone();
    let reservation = s.secretary(&req).unwrap().value;
    let target = phase(&mut s, "pending", &Value::Null).unwrap()[0].clone();
    let ticket = phase(&mut s, "inspect", &target).unwrap()["ticket"].clone();
    assert_eq!(ticket["operation_id"], reservation["operation_id"]);
    for changed in [true, false] {
        let offline = phase(&mut s, "finish", &ticket).unwrap();
        assert_eq!(offline["changed"], changed);
        assert_eq!(offline["update"]["reason"], "manager_offline");
        assert_eq!(s.secretary(&req).unwrap().value["state"], "blocked");
        assert_eq!(orders(&s), 0);
    }
    finish(
        &s.db,
        &json!({"request_id":child["request_id"],"attempt":child["starts"],"answer":"R"}),
    )
    .unwrap();
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    assert_eq!(phase(&mut s, "pending", &target).unwrap(), json!([target]));
    phase(&mut s, "send", &ticket).unwrap();
    let mut advice = submit(&ticket);
    advice["recommendation"] = json!("needs_review");
    tool(&mut s, &ticket, "manager_submit", &advice).unwrap();
    phase(&mut s, "finish", &ticket).unwrap();
    let q = review_card(&s);
    assert_eq!(q["manager_attempt"], target["attempt"]);
    assert_eq!(q["root_question_id"], root["request"]);
    assert_eq!(q["turn"], "mq-parent");
    assert_eq!(q["call_turn"], child["request_id"]);
    let approval = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],
        "review_id":q["review_id"],"decision":"approve"});
    assert!(s.secretary(&approval).unwrap().value["goal"].is_string());
    assert_eq!(orders(&s), 1);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn manager_queue_managed_submission_wakes_dependent_reservation_after_chat_finishes() {
    let (mut s, mut req) = prepare(false);
    let mut delegated = req["args"].clone();
    delegated.as_object_mut().unwrap().remove("action");
    delegated["after"] = json!([{"item":1,"receipt":"submitted"}]);
    let direct = json!({"route":"leader","override_manager":true,"override_source":req["request_id"],"work_kind":"read_only","project_ref":delegated["project_ref"],
        "outcome":mint_random_hex(8).unwrap()});
    req["args"] = json!({"action":"create","items":[direct,delegated]});
    let first = s.secretary(&req).unwrap().value;
    assert_eq!(first["items"][0]["state"], "needs_review");
    assert_eq!(orders(&s), 0);
    let issued = dispatch_v2::approve_dispatch(&mut s, &first["items"][0]);
    assert!(issued["goal"].is_string());
    let dependent = &first["items"][1];
    assert_eq!(dependent["state"], "blocked", "{first}");
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
    finish(&s.db, &json!({"request_id":"mq-parent","answer":"ack"})).unwrap();
    let job = s.work_control(WorkCommand::Next).unwrap().value;
    let run = field(&job, "run").unwrap().to_owned();
    s.work_control(WorkCommand::Stage {
        run: run.clone(),
        result: json!({"action":"submit","evidence":mint_random_hex(8).unwrap(),
        "plan":{"scope":"S","acceptance":"A","verification":"V","write_paths":[]}}),
    })
    .unwrap();
    let out = s.work_control(WorkCommand::Finish { run }).unwrap();
    assert_eq!(out.value["state"], "SUBMITTED", "{}", out.value);
    assert!(out
        .events
        .iter()
        .any(|e| e.kind == "personal_manager_queue"));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    assert_eq!(pending[0]["operation_id"], dependent["operation_id"]);
    let ticket = phase(&mut s, "inspect", &pending[0]).unwrap()["ticket"].clone();
    assert_eq!(ticket["operation_id"], dependent["operation_id"]);
    assert_eq!(orders(&s), 1);
    s.work_control(WorkCommand::Recover).unwrap();
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), pending);
}

fn api_review(member: bool, legacy: bool) -> (Store, String, Value, Value, Value) {
    let mut s = appointment_store();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.secretary(&json!({"action":"profile","role":"manager","version":1,
            "profile":{"harness":"pi","model":"fixture/lead"}}))
        .unwrap();
    let grant = s
        .secretary(&json!({"action":"access","project":"delta","instance":uid,
            "enabled":true,"version":2}))
        .unwrap()
        .value;
    let old = director::appointment(&s.db).unwrap();
    let appointment = json!({"action":"appoint","agent":"8921","projects":["delta"],
            "epoch":old["epoch"],"level":2});
    let (agent, policy) = Store::manager_policy(&s.db, &appointment, &old).unwrap();
    director::replace_appointment(&s.db, agent.as_deref(), &policy).unwrap();
    change_order(&mut s, json!({"action":"automatic","on":true}));
    let pair = s
        .conversation(
            json!({"action":"pair","project":"delta",
            "label":mint_random_hex(8).unwrap(),"permissions":["read","create","confirm"]}),
            None,
        )
        .unwrap()
        .value;
    let digest = sha256_hex(field(&pair, "token").unwrap());
    let device = Some(digest.as_str());
    let mut input = json!({"action":"work.submit","requires":"conversation.actions.v2",
            "project":"delta","expected_instance":uid,"expected_policy_version":grant["version"],
            "request_id":mint_random_hex(12).unwrap(),"operation":{"kind":"create",
            "work_kind":"read_only","outcome":mint_random_hex(12).unwrap()}});
    if member {
        let mut query = input.clone();
        query["request_id"] = json!(mint_random_hex(12).unwrap());
        query["operation"] = json!({"kind":"query"});
        let directory = s.conversation(query, device).unwrap().value;
        input["operation"]["assignee_ref"] = directory["candidates"][0]["assignee_ref"].clone();
        assert!(input["operation"]["assignee_ref"].is_string());
    }
    let registration = s.conversation(input.clone(), device).unwrap().value;
    assert_eq!(registration["status"], "dispatched_to_manager");
    let job = phase(&mut s, "pending", &Value::Null).unwrap()[0].clone();
    let mut ticket = phase(&mut s, "inspect", &job).unwrap()["ticket"].clone();
    phase(&mut s, "send", &ticket).unwrap();
    if legacy {
        // Model the previous on-disk encoding through the same authenticated
        // manager reply entry, before the upgrade recomputes this reference.
        let version = Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap()
        .version;
        ticket["board_version"] = json!(version);
        ticket["assignee_ref"] = json!(sha256_hex(
            &json!([
                ticket["operation_id"],
                uid,
                ticket["agent"],
                ticket["identity"],
                ticket["appointment"],
                version
            ])
            .to_string()
        ));
    }
    let mut advice = submit(&ticket);
    advice["recommendation"] = json!("needs_review");
    tool(&mut s, &ticket, "manager_submit", &advice).unwrap();
    phase(&mut s, "finish", &job).unwrap();
    let mut preview = input.clone();
    preview["action"] = json!("work.preview");
    let card = s.conversation(preview.clone(), device).unwrap().value;
    assert_eq!(card["operation_id"], registration["operation_id"]);
    (s, digest, input, preview, card)
}

fn api_approval(input: &Value, card: &Value) -> Value {
    let mut submit = input.clone();
    for key in ["review_id", "revision", "operation_id"] {
        submit[key] = card[key].clone();
    }
    submit["approve"] = json!(true);
    submit
}

#[test]
fn assignment_inventory_tracks_the_original_workbench_manager_decision() {
    for approve in [true, false] {
        let (mut s, digest, input, _, card) = api_review(false, false);
        let op = card["operation_id"].as_str().unwrap();
        let inspect = |s: &Store| {
            let report = crate::storage::StorageGuard::test_inventory_copy(&s.db);
            assert_eq!(report["reviews"], json!([]));
            report["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["operation"] == op)
                .unwrap()["disposition"]
                .clone()
        };
        assert_eq!(
            inspect(&s),
            json!({"status":"continue_or_withdraw","owner":"review","reason":"open_decision"})
        );
        assert_eq!(orders(&s), 0);
        let body: String =
            s.db.query_row(
                "SELECT body FROM secretary_requests WHERE op=?",
                [op],
                |r| r.get(0),
            )
            .unwrap();
        for path in [
            "$.receipt.review_id",
            "$.receipt.revision",
            "$.receipt.requires_confirm",
            "$.receipt.instance",
            "$.receipt.request_id",
            "$.operation_id",
        ] {
            assert_eq!(
                s.db.execute(
                    "UPDATE secretary_requests SET body=json_remove(?1,?2) WHERE op=?3",
                    params![body, path, op]
                )
                .unwrap(),
                1
            );
            assert_eq!(inspect(&s)["status"], "reconcile", "{path}");
        }
        s.db.execute(
            "UPDATE secretary_requests SET body=? WHERE op=?",
            params![body, op],
        )
        .unwrap();
        let mut vote = api_approval(&input, &card);
        vote["approve"] = json!(approve);
        let receipt = s.conversation(vote, Some(&digest)).unwrap().value;
        assert_eq!(receipt["approved"], approve);
        assert_eq!(
            inspect(&s)["reason"],
            if approve { "issued_root" } else { "declined" }
        );
        assert_eq!(orders(&s), if approve { 1 } else { 0 });
        s.db.execute(
            "UPDATE secretary_requests SET body=json_remove(body,'$.receipt.approved') WHERE op=?",
            [op],
        )
        .unwrap();
        assert_eq!(inspect(&s)["status"], "reconcile");
    }
}

#[test]
fn project_api_manager_expired_review_renews_only_the_original_decision() {
    use crate::store::test_clock;
    test_clock::at(now_ms(), || {
        let (mut s, digest, input, preview, card) = api_review(false, false);
        let device = Some(digest.as_str());
        let vote = |c: &Value| api_approval(&input, c);
        test_clock::advance(std::time::Duration::from_secs(600));
        assert!(s.conversation(vote(&card), device).is_err());
        let mut other = preview.clone();
        other["operation"]["outcome"] = json!(mint_random_hex(12).unwrap());
        assert!(s.conversation(other, device).is_err());
        assert_eq!(
            s.conversation(input.clone(), device).unwrap().value["review_id"],
            card["review_id"]
        );
        let renewed = s.conversation(preview.clone(), device).unwrap().value;
        assert_ne!(renewed["review_id"], card["review_id"]);
        assert_eq!(renewed["operation_id"], card["operation_id"]);
        assert_eq!(renewed["card"], card["card"]);
        assert!(renewed["expires_ms"].as_i64().unwrap() > now_ms());
        assert_eq!(renewed, s.conversation(preview, device).unwrap().value);
        assert!(s.conversation(vote(&card), device).is_err());
        assert_eq!(orders(&s), 0);
        let done = s.conversation(vote(&renewed), device).unwrap().value;
        assert_eq!(done["status"], "done");
        assert_eq!(done, s.conversation(vote(&renewed), device).unwrap().value);
        assert_eq!(orders(&s), 1);
        assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
        let attempts: i64 =
            s.db.query_row(
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(attempts, 1);
    });
}

#[test]
fn project_api_manager_review_survives_unrelated_orders() {
    for (member, legacy) in [(false, false), (true, false), (false, true)] {
        let (mut s, digest, input, preview, card) = api_review(member, legacy);
        let device = Some(digest.as_str());
        let unrelated = || json!({"action":"create","outcome":mint_random_hex(8).unwrap(),"scope":"s","acceptance":"a"});
        change_order(&mut s, unrelated());
        assert_eq!(card, s.conversation(preview, device).unwrap().value);
        change_order(&mut s, unrelated());
        let vote = api_approval(&input, &card);
        let result = s.conversation(vote.clone(), device).unwrap().value;
        assert_eq!(result["status"], "done");
        assert_eq!(result["operation_id"], card["operation_id"]);
        assert_eq!(result, s.conversation(vote, device).unwrap().value);
        assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
        let board = Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(board.orders.len(), 3);
        assert_eq!(board.orders[2].id, result["order_id"]);
    }
}

#[test]
fn project_api_manager_review_rejects_changed_grants_and_reappointments() {
    for change in ["member", "leader", "manager", "pause", "policy"] {
        let (mut s, digest, input, preview, card) = api_review(change == "member", false);
        match change {
            "member" => {
                change_order(&mut s, json!({"action":"leave","agent":"8382"}));
                change_order(
                    &mut s,
                    json!({"action":"join","agent":"8382","harness":"codex"}),
                );
            }
            "leader" => change_order(&mut s, json!({"action":"leader","agent":"8382"})),
            "manager" => {
                let old = director::appointment(&s.db).unwrap();
                director::replace_appointment(&s.db, Some("8921"), &old["policy"]).unwrap();
            }
            "pause" => change_order(&mut s, json!({"action":"automatic","on":false})),
            _ => {
                s.secretary(&json!({"action":"access","project":"delta","enabled":false,
                    "version":input["expected_policy_version"],"instance":input["expected_instance"]})).unwrap();
            }
        }
        let device = Some(digest.as_str());
        assert!(s.conversation(preview, device).is_err(), "{change}");
        assert!(
            s.conversation(api_approval(&input, &card), device).is_err(),
            "{change}"
        );
        assert_eq!(orders(&s), 0);
    }
}

fn ungranted(level: Option<i64>) -> (Store, Value) {
    let mut s = appointment_store();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    if let Some(level) = level {
        s.director(&json!({"action":"appoint","agent":"8921","scope":"organization","epoch":0,"level":level}),None,None).unwrap();
    }
    let mut msg = message(&s.db, "mq-parent");
    msg["dispatch_protocol"] = json!(2);
    msg["text"] = json!(mint_random_hex(16).unwrap());
    begin_with_read_policy(&s.db, &msg, true).unwrap();
    let t = dispatch_v2::legacy_launch(&s.db, "mq-parent");
    assert_eq!(t["project_refs"], json!([]));
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    assert_eq!(t["goal_refs"][0]["project_ref"], uid);
    let req = json!({"action":"personal.tool","request_id":"mq-parent","actor":t["to"]["id"],
        "attempt":t["starts"],"tool":"chat_goal","args":{"action":"create","project_ref":uid,
            "outcome":mint_random_hex(12).unwrap(),"work_kind":"change"}});
    (s, req)
}

#[test]
fn manager_queue_organization_handoff_needs_no_secretary_grant() {
    for review in [false, true] {
        let (mut s, req) = ungranted(Some(2));
        if review {
            new_read(&s);
        }
        let result = s.secretary(&req).unwrap().value;
        let dispatch = if review {
            assert_eq!(result["state"], "needs_review");
            let q = review_card(&s);
            assert_eq!(q["effect"]["dispatcher"], "8921");
            assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
            dispatch_v2::approve_dispatch(&mut s, &result)
        } else {
            result
        };
        assert_eq!(dispatch["state"], "dispatched_to_manager", "{dispatch}");
        assert_eq!(orders(&s), 0);
        let pending = phase(&mut s, "pending", &Value::Null).unwrap();
        let context = phase(&mut s, "inspect", &pending[0]).unwrap();
        let ticket = &context["ticket"];
        assert_eq!(ticket["manager"], "8921", "{context}");
        phase(&mut s, "send", ticket).unwrap();
        let mut advice = submit(ticket);
        if review {
            advice["recommendation"] = json!("needs_review");
        }
        tool(&mut s, ticket, "manager_submit", &advice).unwrap();
        let done = phase(&mut s, "finish", ticket).unwrap();
        assert!(done["update"]["goal"].is_string(), "{done}");
        assert_eq!(orders(&s), 1);
        assert_eq!(
            s.secretary(&req).unwrap().value["goal"],
            done["update"]["goal"]
        );
        assert_eq!(
            s.db.query_row("SELECT count(*) FROM chat_requests", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            i64::from(review)
        );
        assert_eq!(
            s.db.query_row("SELECT count(*) FROM direct_envelopes", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let uid = field(&req["args"], "project_ref").unwrap();
        assert_eq!(
            secretary::dispatch_access(&s.db, "delta", uid).unwrap(),
            None
        );
        assert!(!secretary::report_access(&s.db, "delta", uid).unwrap());
    }
}

#[test]
fn secretary_direct_always_requires_one_review_and_never_grants_project_access() {
    for manager in [false, true] {
        for grant in [false, true] {
            for decision in ["approve", "deny", "change"] {
                let (mut s, mut req) = if grant && manager {
                    prepare(false)
                } else if grant {
                    let (s, t, spec) = dispatch_v2::setup();
                    (s, dispatch_v2::tool(&t, &spec))
                } else {
                    ungranted(manager.then_some(2))
                };
                if manager {
                    req["args"]["route"] = json!("leader");
                    req["args"]["override_manager"] = json!(true);
                    req["args"]["override_source"] = req["request_id"].clone();
                }
                let result = s.secretary(&req).unwrap().value;
                assert_eq!(result["state"], "needs_review", "{result}");
                assert_eq!(
                    s.secretary(&req).unwrap().value["request"],
                    result["request"]
                );
                let card = review_card(&s);
                assert_eq!(card["effect"]["secretary_direct"], true);
                if decision == "deny" {
                    assert_eq!(
                        super::super::action_matrix::check_pending(&mut s.db, &card),
                        "review"
                    );
                }

                assert_eq!(card["effect"]["leader"], "8381");
                assert!(card["effect"]["dispatcher"].is_null());
                assert_eq!(orders(&s), 0);
                assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
                let mut approval = json!({"action":"personal.decide","id":card["id"],"decision":"approve","revision":card["revision"],"review_id":card["review_id"]});
                if manager {
                    assert_eq!(card["effect"]["bypassed_manager"], "8921");
                    assert_eq!(
                        card["effect"]["manager_epoch"],
                        director::appointment(&s.db).unwrap()["epoch"]
                    );
                    assert_eq!(
                        s.secretary(&approval).unwrap_err().code(),
                        "upgrade_client_to_review_plan"
                    );
                    assert_eq!(orders(&s), 0);
                    if decision != "deny" {
                        approval["presented_format"] = card["effect"]["direct_format"].clone();
                    }
                }
                match decision {
                    "approve" => {
                        let goal = s.secretary(&approval).unwrap().value["goal"].clone();
                        assert!(goal.is_string());
                        assert_eq!(s.secretary(&approval).unwrap().value["goal"], goal);
                    }
                    "deny" => {
                        approval["decision"] = json!("deny");
                        approval.as_object_mut().unwrap().remove("review_id");
                        s.secretary(&approval).unwrap();
                        assert_eq!(s.secretary(&req).unwrap().value["state"], "denied");
                    }
                    _ => {
                        s.db.execute(
                            "UPDATE work_boards SET body=json_set(body,'$.leader','8382')",
                            [],
                        )
                        .unwrap();
                        assert!(s.secretary(&approval).is_err());
                    }
                }
                assert_eq!(orders(&s), i64::from(decision == "approve"));
                assert_eq!(
                    secretary::dispatch_access(
                        &s.db,
                        "delta",
                        field(&req["args"], "project_ref").unwrap()
                    )
                    .unwrap()
                    .is_some(),
                    grant
                );
            }
        }
    }
}

#[test]
fn unauthorized_office_cannot_silently_redirect_a_goal_or_authorize_order_controls() {
    let (mut s, mut req) = ungranted(Some(1));
    let denied = s.secretary(&req).unwrap().value;
    assert_eq!(denied["reason"], "manager_not_authorized_for_project");
    req["tool"] = json!("chat_order");
    req["args"] = json!({"action":"priority","priority":77,"board_version":manager_routing::board(&s.db).version,
        "project_ref":knowledge::uid(&s.db,"delta").unwrap()});
    assert!(s.secretary(&req).is_err());
    assert_eq!(orders(&s), 0);
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
}

#[test]
fn secretary_direct_rejects_route_flag_unbound_source_and_external_material_before_card() {
    for mode in [
        "route",
        "flag",
        "wrong",
        "untrusted",
        "attachment",
        "office",
    ] {
        let (mut s, mut req) = if mode == "office" {
            ungranted(Some(1))
        } else {
            prepare(false)
        };
        req["args"]["route"] = json!("leader");
        if mode != "route" {
            req["args"]["override_manager"] = json!(true);
        }
        if !matches!(mode, "route" | "flag") {
            req["args"]["override_source"] = if mode == "wrong" {
                json!(mint_random_hex(16).unwrap())
            } else {
                req["request_id"].clone()
            };
        }
        if mode == "untrusted" {
            new_read(&s);
        }
        if mode == "attachment" {
            s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.local_sources',json_array('/unused')) WHERE request_id=?",[field(&req,"request_id").unwrap()]).unwrap();
        }
        let result = s.secretary(&req).unwrap().value;
        assert_eq!(result["state"], "denied", "{mode} {result}");
        assert_eq!(
            result["reason"],
            if mode == "office" {
                "manager_not_authorized_for_project"
            } else {
                "manager_override_requires_human_source"
            }
        );
        assert_eq!(orders(&s), 0);
        for table in ["chat_requests", "dispatch_actions", "dispatch_items"] {
            assert_eq!(
                s.db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }
}

#[test]
fn secretary_direct_rechecks_the_approved_effect_before_resuming_dependencies() {
    for mode in ["expired_format", "unchanged", "read_before", "read_after"] {
        let (mut s, mut req) = prepare(false);
        let uid = req["args"]["project_ref"].clone();
        let item = |n: i64| {
            json!({"item":n,"project_ref":uid,"outcome":mint_random_hex(10).unwrap(),"work_kind":"read_only",
           "route":"leader","override_manager":true,"override_source":req["request_id"]})
        };
        let mut second = item(2);
        second["after"] = json!([{"item":1,"receipt":"approved"}]);
        req["args"] = json!({"action":"create","items":[item(1),second]});
        let first = s.secretary(&req).unwrap().value;
        if mode == "read_before" {
            later_read(&s);
        }
        let delayed = dispatch_v2::approve_dispatch(&mut s, &first["items"][1]);
        assert_eq!(delayed["state"], "blocked");
        if mode == "read_after" {
            later_read(&s);
        }
        if mode == "expired_format" {
            s.db.execute("UPDATE chat_requests SET decision=json_remove(decision,'$.presented_format') WHERE state='done'",[]).unwrap();
        }
        dispatch_v2::approve_dispatch(&mut s, &first["items"][0]);
        s.work_control(WorkCommand::Recover).unwrap();
        assert_eq!(
            orders(&s),
            if mode == "expired_format" { 1 } else { 2 },
            "{mode}"
        );
    }
}

#[test]
fn secretary_direct_stale_disclosure_is_not_a_later_sibling_read() {
    let (mut s, mut req) = prepare(false);
    req["args"]["route"] = json!("leader");
    req["args"]["override_manager"] = json!(true);
    req["args"]["override_source"] = req["request_id"].clone();
    let card = s.secretary(&req).unwrap().value;
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    assert_eq!(card["state"], "needs_review");
    later_read(&s);
    s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.review_sources[0].call_id',?) WHERE request_id='mq-parent'",[field(&q,"call_id").unwrap()]).unwrap();
    let approval = json!({"action":"personal.decide","decision":"approve","id":q["id"],"revision":q["revision"],
        "review_id":q["review_id"],"presented_format":q["effect"]["direct_format"]});
    assert_eq!(s.secretary(&approval).unwrap_err().code(), "stale_review");
    assert_eq!(orders(&s), 0);
}
