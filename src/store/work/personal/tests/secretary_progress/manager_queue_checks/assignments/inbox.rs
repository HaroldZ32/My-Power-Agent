//! Protocol failure injection. No conversational data or host calls.
use super::*;
use crate::orchestrator::environment::{AttemptFault, AttemptUpdate};
use crate::store::work::liveness;

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn setup() -> (Store, Value, Value) {
    let (mut s, t) = lab(true, false);
    let rec = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
    let root = phase(&mut s, "finish", &job).unwrap()["update"]["goal"].clone();
    let work = s.next_work(None).unwrap().value;
    assert_eq!(work["order_id"], root);
    (s, rec, work)
}

fn stage(s: &mut Store, work: &Value, result: Value) {
    s.work_control(WorkCommand::Stage {
        run: field(work, "run").unwrap().into(),
        result,
    })
    .unwrap();
}

fn page(s: &mut Store) -> Value {
    s.secretary(&json!({"action":"personal.notices"}))
        .unwrap()
        .value["items"]
        .clone()
}

fn ack(s: &mut Store, id: &Value, stage: &str) -> Result<Value> {
    Ok(
        s.secretary(&json!({"action":"personal.notice_ack","notice_id":id,"stage":stage}))?
            .value,
    )
}

fn consume_report(s: &mut Store) {
    let tx = s.db.transaction().unwrap();
    reports::consume(&tx, true).unwrap();
    tx.commit().unwrap();
}

#[test]
fn assignment_origin_inbox_unknown_child_survives_restart_and_an_interrupted_confirmation() {
    let (mut s, rec, work) = setup();
    stage(
        &mut s,
        &work,
        json!({"action":"wait","note":opaque(),
        "plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]},
        "actions":[{"action":"create","scope":opaque(),"outcome":opaque(),"acceptance":opaque(),"owner":"8382","work_kind":"read_only"}]}),
    );
    s.finish_work(field(&work, "run").unwrap(), false).unwrap();
    let job = s.next_work(None).unwrap().value;
    let run = field(&job, "run").unwrap();
    liveness::observe(&s.db, run, AttemptUpdate::Sending(None)).unwrap();
    liveness::observe(&s.db, run, AttemptUpdate::Fault(AttemptFault::Silent)).unwrap();
    stage(&mut s, &job, json!({"error":opaque()}));
    let result = s.finish_work(run, false).unwrap().value;
    assert_eq!(result["state"], "WAITING");
    consume_report(&mut s);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM order_events WHERE kind='root_reconcile' AND state='withheld'"
        ),
        1
    );
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM assignment_outbox WHERE kind='notify' AND state='pending'"
        ),
        1
    );
    assert_eq!(page(&mut s), json!([]));
    s.db.execute_batch(
        "CREATE TEMP TRIGGER cut BEFORE UPDATE OF state ON assignment_outbox
        WHEN NEW.kind='notify' AND NEW.state='done' BEGIN SELECT RAISE(ABORT,'cut'); END;",
    )
    .unwrap();
    assert!(s
        .execute_control(ControlCommand::AdvanceAssignment)
        .is_err());
    s.db.execute_batch("DROP TRIGGER cut").unwrap();
    assert_eq!(page(&mut s), json!([]));
    reports::origin::recover(&s.db).unwrap();
    advance(&mut s);
    let items = page(&mut s);
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    let n = &items[0];
    let id = &n["notice_id"];
    assert_eq!(n["kind"], "root_reconcile");
    assert_eq!(n["order_id"], work["order_id"]);
    assert!(n["published_ms"].is_number());
    assert!(n["read_ms"].is_null() && n["displayed_ms"].is_null());
    assert!(!n.to_string().contains(run));
    assert!(!n.to_string().contains(field(&job, "order_id").unwrap()));
    let detail = matters::detail(&mut s, &rec).unwrap();
    assert_eq!(detail["notices"]["items"], items);
    assert_eq!(detail["lane"], "decision");
    assert_eq!(detail["actions"], json!(["history", "inspect_run"]));
    assert_eq!(detail["target"]["order_id"], work["order_id"]);
    assert!(!detail.to_string().contains(run));
    assert!(!detail
        .to_string()
        .contains(field(&job, "order_id").unwrap()));
    assert_eq!(page(&mut s), items);
    assert!(!view(&mut s, &rec)
        .to_string()
        .contains(id.as_str().unwrap()));
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM personal_turns WHERE body->>'source'='order_result'"
        ),
        0
    );
    assert!(ack(&mut s, id, "read").is_err());
    let shown = ack(&mut s, id, "displayed").unwrap();
    assert_eq!(shown, ack(&mut s, id, "displayed").unwrap());
    assert!(shown["displayed_ms"].is_number() && shown["read_ms"].is_null());
    reports::origin::recover(&s.db).unwrap();
    advance(&mut s);
    assert_eq!(page(&mut s), json!([shown]));
    let read = ack(&mut s, id, "read").unwrap();
    assert!(read["read_ms"].is_number());
    assert_eq!(read, ack(&mut s, id, "read").unwrap());
    assert_eq!(
        s.secretary(&json!({"action":"personal.notices","unread":true}))
            .unwrap()
            .value["items"],
        json!([])
    );
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.work_request(
        "delta",
        "0",
        &json!({"action":"run.reconcile","version":result["version"],"request_id":opaque(),
        "expected_instance":uid,"id":job["order_id"],"run":run,"no_effect":true,"note":opaque()}),
    )
    .unwrap();
    assert!(ack(&mut s, id, "read").is_err());
    assert_eq!(page(&mut s), json!([]));
    let detail = matters::detail(&mut s, &rec).unwrap();
    assert_eq!(detail["notices"]["items"], json!([]));
    assert!(!detail["actions"]
        .as_array()
        .unwrap()
        .contains(&json!("inspect_run")));
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM assignment_outbox WHERE receipt->>'resolved_ms' IS NOT NULL"
        ),
        1
    );
    verify(&s);
}

#[test]
fn assignment_origin_inbox_recovers_legacy_status_and_rechecks_authority() {
    let (mut s, _, work) = setup();
    let secret = opaque();
    stage(
        &mut s,
        &work,
        json!({"action":"wait","note":secret,"options":[]}),
    );
    let result = s
        .finish_work(field(&work, "run").unwrap(), false)
        .unwrap()
        .value;
    assert_eq!(result["state"], "WAITING");
    consume_report(&mut s);
    assert_eq!(
        s.db.execute("DELETE FROM assignment_outbox WHERE kind='notify'", [])
            .unwrap(),
        1
    );
    for recovery in [true, false] {
        s.secretary(&json!({"action":"recover_turns","recovery":recovery}))
            .unwrap();
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM assignment_outbox WHERE kind='notify'"
            ),
            1
        );
        if recovery {
            s.db.execute("DELETE FROM assignment_outbox WHERE kind='notify'", [])
                .unwrap();
        }
    }
    advance(&mut s);
    let items = page(&mut s);
    assert_eq!(items[0]["kind"], "root_question", "{items}");
    assert!(!items.to_string().contains(&secret));
    assert_eq!(items.as_array().unwrap().len(), 1);
    let id = &items[0]["notice_id"];
    assert!(s
        .secretary(&json!({"action":"personal.notices","to":opaque()}))
        .is_err());
    assert!(s
        .secretary(&json!({"action":"personal.notices","device":opaque()}))
        .is_err());
    assert!(s
        .secretary(&json!({"action":"personal.notices","audience":opaque()}))
        .is_err());
    ack(&mut s, id, "displayed").unwrap();
    for tamper in [
       "UPDATE assignments SET withdrawn_ms=42",
       "UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.operation_id','stale') WHERE action='root'",
       "DELETE FROM chat_sessions",
       "UPDATE project_instances SET uid='other' WHERE project='delta'",
    ]{
        let tx=s.db.transaction().unwrap();
        assert!(tx.execute(tamper,[]).unwrap()>0);
        assert_eq!(handle(&tx,&json!({"action":"personal.notices"})).unwrap()["items"],json!([]),"{tamper}");
        assert!(handle(&tx,&json!({"action":"personal.notice_ack","notice_id":id,"stage":"read"})).is_err());
        tx.rollback().unwrap();
    }
    assert!(ack(&mut s, id, "read").unwrap()["read_ms"].is_number());
    // The stale row must be filtered in SQL, before decoding the archived
    // record. An unreadable source is a canary for per-row projection.
    s.db.execute("UPDATE assignment_revisions SET sources='[{}]'", [])
        .unwrap();
    assert!(s.secretary(&json!({"action":"personal.notices"})).is_err());
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert_eq!(page(&mut s), json!([]));
}

#[test]
fn assignment_origin_inbox_never_recovers_a_notice_outside_its_session_or_live_project() {
    for end_project in [true, false] {
        let (mut s, _, work) = setup();
        stage(
            &mut s,
            &work,
            json!({"action":"submit","evidence":opaque(),
            "plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]}}),
        );
        let run = field(&work, "run").unwrap();
        assert_eq!(
            s.finish_work(run, false).unwrap().value["state"],
            "SUBMITTED"
        );
        advance(&mut s);
        let id = page(&mut s)[0]["notice_id"].clone();
        ack(&mut s, &id, "displayed").unwrap();
        if end_project {
            assert_eq!(
                s.db.execute(
                    "UPDATE projects SET status='aborted' WHERE name=?",
                    [field(&work, "project").unwrap()]
                )
                .unwrap(),
                1
            );
        } else {
            s.db.execute("UPDATE chat_sessions SET session=?", [opaque()])
                .unwrap();
        }
        s.secretary(&json!({"action":"recover_turns","recovery":true}))
            .unwrap();
        assert_eq!(page(&mut s), json!([]));
        assert!(ack(&mut s, &id, "read").is_err());
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM assignment_outbox WHERE receipt->>'read_ms' IS NOT NULL"
            ),
            0
        );
    }
}

#[test]
fn assignment_origin_inbox_publication_is_atomic_and_an_old_click_never_reads_rework() {
    let (mut s, _, work) = setup();
    let secret = opaque();
    let run = field(&work, "run").unwrap();
    stage(
        &mut s,
        &work,
        json!({"action":"submit","evidence":secret,
        "plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]}}),
    );
    s.db.execute_batch(
        "CREATE TEMP TRIGGER cut BEFORE INSERT ON assignment_outbox
        WHEN NEW.kind='notify' BEGIN SELECT RAISE(ABORT,'cut'); END;",
    )
    .unwrap();
    assert!(s.finish_work(run, false).is_err());
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM order_events WHERE kind='root_submitted'"
        ),
        0
    );
    s.db.execute_batch("DROP TRIGGER cut").unwrap();
    let submitted = s.finish_work(run, false).unwrap().value;
    assert_eq!(submitted["state"], "SUBMITTED", "{submitted}");
    advance(&mut s);
    let first = page(&mut s);
    assert_eq!(first[0]["kind"], "root_submitted");
    assert!(!first.to_string().contains(&secret));
    let old = &first[0]["notice_id"];
    let home = list(&s.db, &json!({})).unwrap();
    assert_eq!(home["assignment_notices"]["items"], first);
    assert!(list(&s.db, &json!({"before":1}))
        .unwrap()
        .get("assignment_notices")
        .is_none());
    ack(&mut s, old, "displayed").unwrap();
    s.work_request(
        "delta",
        "0",
        &json!({"action":"rework","request_id":opaque(),
        "version":submitted["version"],"id":work["order_id"],"note":opaque()}),
    )
    .unwrap();
    assert_eq!(page(&mut s), json!([]));
    let second = s.next_work(None).unwrap().value;
    stage(
        &mut s,
        &second,
        json!({"action":"submit","evidence":secret}),
    );
    let result = s
        .finish_work(field(&second, "run").unwrap(), false)
        .unwrap()
        .value;
    assert_eq!(result["state"], "SUBMITTED");
    advance(&mut s);
    let items = page(&mut s);
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_ne!(&items[0]["notice_id"], old);
    assert!(ack(&mut s, old, "read").is_err());
    assert_eq!(items, page(&mut s));
    assert!(items[0]["read_ms"].is_null());
    s.work_request(
        "delta",
        "0",
        &json!({"action":"accept","request_id":opaque(),
        "version":result["version"],"id":work["order_id"],"note":opaque()}),
    )
    .unwrap();
    reports::origin::recover(&s.db).unwrap();
    advance(&mut s);
    assert_eq!(page(&mut s), json!([]));
    verify(&s);
}

#[test]
fn assignment_origin_inbox_skips_invalid_occurrences_before_paging() {
    let (mut s, mut t) = lab(true, false);
    for _ in 0..11 {
        create(&mut s, &t, 1, false);
        assert!(advance(&mut s));
        let job = ticket(&mut s);
        tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
        let root = phase(&mut s, "finish", &job).unwrap()["update"]["goal"].clone();
        let work = s.next_work(None).unwrap().value;
        assert_eq!(work["order_id"], root);
        stage(
            &mut s,
            &work,
            json!({"action":"wait","note":opaque(),"options":[]}),
        );
        let result = s
            .finish_work(field(&work, "run").unwrap(), false)
            .unwrap()
            .value;
        assert_eq!(result["state"], "WAITING", "{result}");
        advance(&mut s);
        t = next(&mut s, &t);
    }
    let all: Vec<String> =
        s.db.prepare(
            "SELECT dedup FROM assignment_outbox
        WHERE kind='notify' AND target->>'$.notify.event'='origin_order' ORDER BY dedup",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(all.len(), 11);
    // One row fails the live receipt proof and another has been retired.
    s.db.execute("UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.operation_id',?)
        WHERE action='root' AND operation=(SELECT a.operation_id FROM assignments a JOIN assignment_outbox o
        ON a.id=o.assignment_id WHERE o.dedup=?)",params![opaque(),all[0]]).unwrap();
    s.db.execute(
        "UPDATE assignment_outbox SET receipt=json_set(receipt,'$.resolved_ms',?)
        WHERE dedup=?",
        params![now_ms(), all[8]],
    )
    .unwrap();
    let first = s
        .secretary(&json!({"action":"personal.notices","unread":true}))
        .unwrap()
        .value;
    assert_eq!(first["items"].as_array().unwrap().len(), 8);
    assert_eq!(first["cursor"], all[9]);
    let key = &first["items"][0]["notice_id"];
    ack(&mut s, key, "displayed").unwrap();
    ack(&mut s, key, "read").unwrap();
    let last = s
        .secretary(&json!({"action":"personal.notices","after":first["cursor"],"unread":true}))
        .unwrap()
        .value;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["notice_id"], all[10]);
    assert!(last["cursor"].is_null());
    let refresh = s
        .secretary(&json!({"action":"personal.notices","unread":true}))
        .unwrap()
        .value;
    assert_eq!(refresh["items"].as_array().unwrap().len(), 8);
    assert!(refresh["cursor"].is_null());
    assert_eq!(refresh["items"][7]["notice_id"], all[10]);
}
