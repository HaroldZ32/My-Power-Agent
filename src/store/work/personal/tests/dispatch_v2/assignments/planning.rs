//! Protocol tests use opaque goals and persisted host lifecycle evidence.
use super::*;
mod proposals;
mod questions;
mod restore;

pub(super) fn online(s: &mut Store, enabled: bool) {
    let version = secretary::Service::load(&s.db).unwrap().version();
    let profile = enabled.then(|| json!({"harness":"pi","model":"fixture/lead"}));
    s.secretary(&json!({"action":"profile","role":"manager","profile":profile,"version":version}))
        .unwrap();
}

pub(super) fn configured(path: &Path, enabled: bool, organization: bool) -> Store {
    let mut s = Store::open(path, 32, Default::default()).unwrap();
    s.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "8921".into(),
        name: "Desk".into(),
        token_hash: sha256_hex("8921"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    if enabled {
        online(&mut s, true);
    }
    let old = director::appointment(&s.db).unwrap();
    let request = if organization {
        json!({"action":"appoint","agent":"8921","scope":"organization","epoch":old["epoch"],"level":2})
    } else {
        json!({"action":"appoint","agent":"8921","projects":["delta"],"epoch":old["epoch"],"level":2})
    };
    let (agent, policy) = Store::manager_policy(&s.db, &request, &old).unwrap();
    director::replace_appointment(&s.db, agent.as_deref(), &policy).unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.db.execute("UPDATE secretary_service SET policy=json_set(policy,'$.allow',json_array('create'),'$.roots.delta','/unused'),
        bindings=json_set(bindings,'$.instances.delta',?) WHERE slot=1",[&uid]).unwrap();
    s
}
fn empty(path: &Path, enabled: bool) -> (Store, Value, Value) {
    let mut s = configured(path, enabled, false);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let key = mint_random_hex(10).unwrap();
    let mut req = message(&s.db, &key);
    req["text"] = json!(mint_random_hex(16).unwrap());
    req["dispatch_protocol"] = json!(2);
    s.secretary(&req).unwrap();
    let turn = launch(&s.db, &key).unwrap();
    let receipt = s
        .secretary(&create(&turn, &json!({"project_ref":uid}), 1))
        .unwrap()
        .value;
    (s, turn, receipt["assignment_ref"].clone())
}

pub(super) fn drain(s: &mut Store) {
    for _ in 0..20 {
        let reply = s
            .execute_control(ControlCommand::AdvanceAssignment)
            .unwrap()
            .value;
        if reply["due_ms"].as_i64().is_none_or(|n| n > now_ms()) {
            return;
        }
    }
    panic!("unbounded assignment wake")
}

fn call(s: &mut Store, phase: &str, job: &Value) -> Result<Value> {
    let t = &job["ticket"];
    s.secretary(&json!({"action":"assignment.runtime","phase":phase,"ticket":t,"version":job["version"],"slot":t,
        "process":{"pid":9287,"start":17,"boot":"fixture"},"actor":t["manager"],
        "args":{"assignment_ref":t["assignment_ref"],"revision":t["revision"],"decision":"accept"}})).map(|o|o.value)
}
pub(super) fn claim(s: &mut Store) -> Value {
    drain(s);
    let job = call(s, "claim", &Value::Null).unwrap();
    assert!(job["ticket"].is_object(), "{job}");
    job
}
fn detail(s: &mut Store, id: &Value) -> Value {
    query(s, &json!({"assignment_ref":id})).unwrap()["assignment"].clone()
}
fn starts(s: &mut Store, job: &Value) {
    for phase in ["permit", "host_running", "send", "renew"] {
        assert_eq!(call(s, phase, job).unwrap(), true, "{phase}");
    }
}
pub(super) fn no_work(s: &Store) {
    for table in [
        "dispatch_items",
        "dispatch_actions",
        "order_dispatch",
        "work_runs",
    ] {
        assert_eq!(count(&s.db, table), 0, "{table}");
    }
}

#[test]
fn assignment_planning_needs_a_named_authenticated_receipt_and_survives_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mailbox");
    let (mut s, _, id) = empty(&path, true);
    let job = claim(&mut s);
    assert_eq!(detail(&mut s, &id)["state"], "awaiting_manager");
    assert!(call(&mut s, "submit", &job).is_err());
    starts(&mut s, &job);
    assert!(call(&mut s, "send", &job).is_err());
    for key in [
        "node",
        "session",
        "manager",
        "manager_epoch",
        "generation",
        "lease_epoch",
        "assignment_ref",
        "revision",
        "attempt",
        "host_ref",
    ] {
        let mut wrong = job.clone();
        wrong["ticket"][key] = json!(mint_random_hex(16).unwrap());
        for phase in ["submit", "renew", "host_exit"] {
            assert!(call(&mut s, phase, &wrong).is_err(), "{key}/{phase}");
        }
    }
    let accepted = call(&mut s, "submit", &job).unwrap();
    assert_eq!(accepted["manager"], "8921");
    assert_eq!(accepted["gap"], "missing_leader");
    assert!(call(&mut s, "submit", &job).is_err());
    call(&mut s, "host_exit", &job).unwrap();
    drop(s);
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    drain(&mut s);
    assert_eq!(detail(&mut s, &id)["handoff"], accepted);
    let chat = list(&s.db, &json!({})).unwrap();
    assert_eq!(
        chat["items"][0]["assignment_handoffs"][0]["manager"],
        "8921"
    );
    assert_eq!(detail(&mut s, &id)["state"], "accepted_by_manager");
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    no_work(&s);
}

fn revise(s: &mut Store, t: &Value, id: &Value, revision: i64, paused: bool) -> Value {
    let t = next(s, t, false);
    let req = invoke(
        &t,
        "assignment_revise",
        &json!({"item":1,"assignment_ref":id,"expected_revision":revision,
        "changes":{"paused":paused,"goal":mint_random_hex(12).unwrap()}}),
    );
    assert_eq!(s.secretary(&req).unwrap().value["revision"], revision + 1);
    t
}

#[test]
fn assignment_planning_coalesces_edits_after_verified_exit_and_withdrawal_is_final() {
    let (mut s, t, id) = empty(Path::new(":memory:"), true);
    let old = claim(&mut s);
    starts(&mut s, &old);
    let t = revise(&mut s, &t, &id, 1, false);
    assert!(call(&mut s, "submit", &old).is_err());
    let t = revise(&mut s, &t, &id, 2, false);
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM assignment_outbox WHERE kind='stop' AND state='pending'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    drain(&mut s);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    call(&mut s, "host_exit", &old).unwrap();
    let new = claim(&mut s);
    assert_eq!(new["ticket"]["revision"], 3);
    assert_ne!(old["ticket"]["host_ref"], new["ticket"]["host_ref"]);
    starts(&mut s, &new);
    assert!(call(&mut s, "host_exit", &old).is_err());
    let t = next(&mut s, &t, false);
    let cancel = invoke(
        &t,
        "assignment_withdraw",
        &json!({"item":1,"assignment_ref":id,"expected_revision":3}),
    );
    s.secretary(&cancel).unwrap();
    assert!(call(&mut s, "submit", &new).is_err());
    call(&mut s, "host_exit", &new).unwrap();
    drain(&mut s);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    assert_eq!(detail(&mut s, &id)["state"], "withdrawn");
    no_work(&s);
}

#[test]
fn assignment_planning_recovers_before_permit_but_reconciles_unknown_process() {
    let tmp = tempfile::tempdir().unwrap();
    for permitted in [false, true] {
        let path = tmp.path().join(permitted.to_string());
        let (mut s, _, id) = empty(&path, true);
        let old = claim(&mut s);
        if permitted {
            call(&mut s, "permit", &old).unwrap();
        }
        drop(s);
        let mut s = Store::open(&path, 32, Default::default()).unwrap();
        call(&mut s, "recover", &Value::Null).unwrap();
        assert!(call(&mut s, "renew", &old).is_err());
        drain(&mut s);
        if permitted {
            assert_eq!(detail(&mut s, &id)["host"], "reconcile");
            assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
            assert_eq!(call(&mut s, "host_running", &old).unwrap(), false);
            assert!(call(&mut s, "send", &old).is_err());
            call(&mut s, "host_exit", &old).unwrap();
        } else {
            assert!(call(&mut s, "permit", &old).is_err());
        }
        let latest = claim(&mut s);
        assert_ne!(old["ticket"]["attempt"], latest["ticket"]["attempt"]);
        assert!(old["ticket"]["lease_epoch"].as_i64() < latest["ticket"]["lease_epoch"].as_i64());
        no_work(&s);
    }
}

#[test]
fn assignment_planning_acknowledges_only_the_displayed_revision_during_an_outage() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, t, id) = empty(&path, false);
    let current = |s: &Store| list(&s.db, &json!({})).unwrap()["assignment_alerts"][0].clone();
    let ack = |v: &Value, stage: &str| {
        json!({"action":"personal.notice_ack","stage":stage,
        "notice_id":v["notice_id"],"assignment_ref":v["assignment_ref"],
        "revision":v["revision"],"operation_id":v["operation_id"]})
    };
    drain(&mut s);
    let initial = current(&s);
    assert_eq!(initial["kind"], "manager_offline");
    assert!(initial["created_ms"].is_i64());
    assert!(s.secretary(&ack(&initial, "read")).is_err());
    let request = ack(&initial, "displayed");
    let audience: String =
        s.db.query_row(
            "SELECT audience FROM assignments WHERE id=?",
            [initial["assignment_ref"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(assignment::inbox::request(&s.db, &audience, &request).is_err());
    {
        let tx = s.db.unchecked_transaction().unwrap();
        assert!(assignment::inbox::request(&tx, "foreign", &request).is_err());
    }
    for key in ["operation_id", "revision", "assignment_ref", "notice_id"] {
        let mut incomplete = request.clone();
        incomplete.as_object_mut().unwrap().remove(key);
        assert!(s.secretary(&incomplete).is_err());
        let mut stale = request.clone();
        stale[key] = json!(mint_random_hex(8).unwrap());
        assert!(s.secretary(&stale).is_err());
    }
    assert!(current(&s)["displayed_ms"].is_null());
    let displayed = s.secretary(&request).unwrap().value;
    assert!(displayed["displayed_ms"].is_i64() && displayed["read_ms"].is_null());
    assert_eq!(displayed.get("read_ms"), Some(&Value::Null));
    assert_eq!(s.secretary(&request).unwrap().value, displayed);
    drop(s);
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    drain(&mut s);
    assert_eq!(current(&s)["displayed_ms"], displayed["displayed_ms"]);
    let seen = s.secretary(&ack(&initial, "read")).unwrap().value;
    assert!(seen["read_ms"].is_i64());
    assert_eq!(
        s.secretary(&ack(&initial, "read")).unwrap().value["read_ms"],
        seen["read_ms"]
    );
    revise(&mut s, &t, &id, 1, false);
    drain(&mut s);
    let fresh = current(&s);
    assert_eq!(fresh["notice_id"], initial["notice_id"]);
    assert!(fresh["displayed_ms"].is_null() && fresh["read_ms"].is_null());
    assert!(s.secretary(&request).is_err());
    assert!(s.secretary(&ack(&fresh, "read")).is_err());
    s.secretary(&ack(&fresh, "displayed")).unwrap();
    online(&mut s, true);
    drain(&mut s);
    online(&mut s, false);
    drain(&mut s);
    let next = current(&s);
    assert_ne!(next["notice_id"], fresh["notice_id"]);
    assert!(s.secretary(&ack(&fresh, "read")).is_err());
    assert!(next["displayed_ms"].is_null() && next["read_ms"].is_null());
}

#[test]
fn assignment_planning_offline_is_one_private_inbox_notice_per_outage() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, t, id) = empty(&path, false);
    let alerts = |s: &Store| list(&s.db, &json!({})).unwrap()["assignment_alerts"].clone();
    drain(&mut s);
    let first = alerts(&s);
    assert_eq!(first[0]["assignment_ref"], id);
    assert!(first[0]["notice_id"].is_string());
    assert_eq!(assignment::alerts(&s.db, "foreign").unwrap(), json!([]));
    revise(&mut s, &t, &id, 1, false);
    drain(&mut s);
    drop(s);
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    drain(&mut s);
    let saved = alerts(&s);
    assert_eq!(saved[0]["notice_id"], first[0]["notice_id"]);
    assert_eq!(saved[0]["revision"], 2);
    assert_eq!(saved.as_array().unwrap().len(), 1);
    online(&mut s, true);
    drain(&mut s);
    assert_eq!(alerts(&s), json!([]));
    assert_eq!(detail(&mut s, &id)["state"], "awaiting_manager");
    online(&mut s, false);
    drain(&mut s);
    let latest = alerts(&s);
    assert_eq!(latest.as_array().unwrap().len(), 1);
    assert_ne!(latest[0]["notice_id"], first[0]["notice_id"]);
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM assignment_outbox WHERE kind='notify' AND receipt->>'inbox'=1",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    no_work(&s);
}

#[test]
fn assignment_planning_loss_of_office_precedes_range_sweep_and_permit_check() {
    for sent in [false, true] {
        let (mut s, _, _) = empty(Path::new(":memory:"), true);
        let job = claim(&mut s);
        if sent {
            starts(&mut s, &job);
        }
        let tx = s.db.transaction().unwrap();
        director::replace_appointment(&tx, None, &json!({})).unwrap();
        tx.commit().unwrap();
        assert!(call(&mut s, if sent { "submit" } else { "permit" }, &job).is_err());
        s.execute_control(ControlCommand::AdvanceAssignment)
            .unwrap();
        assert!(s
            .db
            .query_row(
                "SELECT revoked_ms IS NOT NULL FROM assignment_attempts",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        if sent {
            let signal = s
                .execute_control(ControlCommand::AdvanceAssignment)
                .unwrap()
                .value;
            assert_eq!(signal["interrupt"], job["ticket"]);
            call(&mut s, "host_exit", &job).unwrap();
        }
        drain(&mut s);
        assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
        no_work(&s);
    }
}

#[test]
fn assignment_planning_failure_backoff_and_pause_persist_per_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, t, id) = empty(&path, true);
    for n in 1..=3 {
        let job = claim(&mut s);
        starts(&mut s, &job);
        call(&mut s, "host_exit", &job).unwrap();
        drain(&mut s);
        drop(s);
        s = Store::open(&path, 32, Default::default()).unwrap();
        let view = detail(&mut s, &id);
        assert_eq!(view["failures"], n);
        assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
        if n < 3 {
            // Move only the retry clock and delivery deadline forward.
            s.db.execute_batch("UPDATE assignment_plans SET retry_ms=0; UPDATE assignment_outbox SET due_ms=0 WHERE kind='plan' AND state='pending'").unwrap();
        } else {
            assert_eq!(view["state"], "planning_paused");
        }
    }
    let t = revise(&mut s, &t, &id, 1, true);
    drain(&mut s);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    revise(&mut s, &t, &id, 2, false);
    assert_eq!(claim(&mut s)["ticket"]["revision"], 3);
    no_work(&s);
}

#[test]
fn assignment_planning_expired_cleanup_cannot_discard_a_committed_receipt() {
    let (mut s, _, id) = empty(Path::new(":memory:"), true);
    let job = claim(&mut s);
    starts(&mut s, &job);
    let accepted = call(&mut s, "submit", &job).unwrap();
    s.db.execute(
        "UPDATE assignment_hosts SET next_check_ms=0 WHERE phase='running'",
        [],
    )
    .unwrap();
    drain(&mut s);
    assert_eq!(detail(&mut s, &id)["handoff"], accepted);
    call(&mut s, "host_exit", &job).unwrap();
    drain(&mut s);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    assert_eq!(count(&s.db, "assignment_attempts"), 1);
    assert!(s
        .db
        .query_row(
            "SELECT revoked_ms IS NULL FROM assignment_attempts",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
}

#[test]
fn assignment_planning_repeated_scope_restarts_the_active_scan() {
    let (mut s, _, _) = empty(Path::new(":memory:"), true);
    let job = claim(&mut s);
    starts(&mut s, &job);
    for round in 1..=3 {
        if round == 3 {
            s.db.execute(
                "UPDATE assignment_outbox SET state='pending',target=json_set(target,'$.after','z')
                WHERE target->>'active'=1",
                [],
            )
            .unwrap();
        }
        assignment::invalidate(&s.db, assignment::Scope::Access(991)).unwrap();
        let version =
            s.db.query_row(
                "SELECT version FROM assignment_outbox WHERE target->>'active'=1
          AND target->>'after' IS NULL AND state='pending' AND due_ms=0",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(version, round);
        drain(&mut s);
        assert_eq!(call(&mut s, "renew", &job).unwrap(), true);
    }
}

#[test]
fn assignment_planning_dismissal_wins_before_claim_and_releases_queue_head() {
    let (mut s, _, _) = empty(Path::new(":memory:"), true);
    drain(&mut s);
    assert!(call(&mut s, "pending", &Value::Null).unwrap()["due_ms"].is_number());
    director::replace_appointment(&s.db, None, &json!({})).unwrap();
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    assert!(call(&mut s, "pending", &Value::Null).unwrap()["due_ms"].is_null());
    assert_eq!(count(&s.db, "assignment_hosts"), 0);
    no_work(&s);
}

// Keep both scheduling locks and a live planning host occupied. Poll each
// future exactly once at the worker boundary. A wait on either lock would
// leave the channel empty. No wall clock, fake host reply or model is used.
#[tokio::test]
async fn assignment_planning_busy_manager_cannot_block_intake_revision_or_stop() {
    use crate::control_plane::{ControlPlaneHandle, EventBus, WorkerJob, WorkerOp, WorkerReply};
    use crate::memory::service::MemoryService;
    use crate::orchestrator::{ManagedPaths, OrchestratorState};
    use crate::store::WorkCommand;
    use futures_util::FutureExt;
    use tokio::sync::mpsc;
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    crate::memory::config::ensure_private_dir(&state).unwrap();
    let paths = ManagedPaths::resolve(&state, Some(&tmp.path().join("data")));
    let memory =
        MemoryService::open(&state, Some(tmp.path().join("memory")), Default::default()).unwrap();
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
    let (mut s, t, id) = empty(Path::new(":memory:"), true);
    let old = claim(&mut s);
    starts(&mut s, &old);
    let _manager = cp.manager_lock.lock().await;
    let _secretary = cp.secretary_lock.lock().await;
    let mut transact = |store: &mut Store, request: Value| {
        let future = cp.secretary_store(request);
        tokio::pin!(future);
        assert!(future.as_mut().now_or_never().is_none());
        let job = rx.try_recv().unwrap();
        let WorkerOp::Control(ControlCommand::Work(WorkCommand::Secretary { request })) = job.kind
        else {
            panic!("unexpected worker command")
        };
        let out = store.secretary(&request).unwrap();
        assert!(job
            .response
            .send(WorkerReply::Control(Ok(out.value)))
            .is_ok());
        future.as_mut().now_or_never().unwrap().unwrap()
    };
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(12).unwrap()})).unwrap();
    let key = mint_random_hex(12).unwrap();
    let mut req = message(&s.db, &key);
    req["dispatch_protocol"] = json!(2);
    req["text"] = json!(mint_random_hex(10).unwrap());
    assert_eq!(transact(&mut s, req)["status"], "queued");
    let turn = launch(&s.db, &key).unwrap();
    let spec = json!({"project_ref":knowledge::uid(&s.db,"delta").unwrap()});
    let extra = transact(&mut s, create(&turn, &spec, 1));
    assert_eq!(extra["state"], "registered");
    drain(&mut s);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    assert!(list(&s.db, &json!({})).unwrap()["assignment_alerts"]
        .as_array()
        .is_none_or(Vec::is_empty));
    let edit = invoke(
        &turn,
        "assignment_revise",
        &json!({"item":2,"assignment_ref":id,"expected_revision":1,
       "changes":{"goal":mint_random_hex(12).unwrap()}}),
    );
    assert_eq!(transact(&mut s, edit)["revision"], 2);
    assert!(call(&mut s, "submit", &old).is_err());
    let event = s
        .execute_control(ControlCommand::AdvanceAssignment)
        .unwrap()
        .value;
    assert_eq!(event["interrupt"]["host_ref"], old["ticket"]["host_ref"]);
    assert_eq!(event["interrupt"]["attempt"], old["ticket"]["attempt"]);
    cp.assignment_signal(&event).now_or_never().unwrap();
    assert!(rx.try_recv().is_err());
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    assert_eq!(count(&s.db, "assignment_hosts"), 1);
    no_work(&s);
}
