//! Exercise the authenticated store boundary with opaque project material.
use super::*;

fn count(f: &Fixture, sql: &str) -> i64 {
    f.db().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn agenda() -> Value {
    json!({"topic":"t1","question":"q1","options":["o1","o2"],"impact":"i1","participants":["2"]})
}

fn work(s: &mut Store, mut request: Value) -> Value {
    let board = user(s, "demo", json!({"action":"list"}));
    request["expected_instance"] = board["instance"].clone();
    request["version"] = board["version"].clone();
    request["request_id"] = json!(mint_random_hex(8).unwrap());
    json!({"op":"project_plan","action":"work","request":request})
}

fn issued(s: &mut Store, when: &str, reserve: bool) -> (Value, Value) {
    let mut r = goal();
    r["meeting_when"] = json!(when);
    r["reserve_decision"] = json!(reserve);
    let id = write(s, "demo", r)["id"].clone();
    let start = work(s, json!({"action":"start","id":id}));
    let claim = s.execute("1", &start).unwrap().0;
    (id, claim["attempt"].clone())
}

fn open_request(s: &mut Store, id: &Value, attempt: &Value) -> Value {
    let mut r = agenda();
    r["action"] = json!("meeting.open");
    r["id"] = id.clone();
    r["attempt"] = attempt.clone();
    work(s, r)
}

fn pending(s: &mut Store, actor: &str) -> Value {
    internal(
        s,
        W::ResidentPending {
            project: "demo".into(),
            agent: actor.into(),
        },
    )
}

fn fetch(s: &mut Store, actor: &str) -> Value {
    let notices = pending(s, actor);
    assert_eq!(
        notices["meetings"].as_array().unwrap().len(),
        1,
        "{notices}"
    );
    let r = json!({"op":"requirement_meeting_get","notice_id":notices["meetings"][0]});
    let brief = s.execute(actor, &r).unwrap().0;
    assert_eq!(s.execute(actor, &r).unwrap().0, brief);
    assert_eq!(brief["agent"], actor);
    brief
}

fn submit(v: &Value, reply: Value) -> Value {
    json!({"op":"requirement_meeting_submit","notice_id":v["notice_id"],
        "meeting_id":v["meeting_id"],"round":v["round"],"stage":v["stage"],
        "material":v["material"],"request_id":mint_random_hex(8).unwrap(),"reply":reply})
}

fn conclude(v: &Value) -> Value {
    let mut reply = json!({"action":"conclude","conclusion":"c","basis":"b","conditions":"a",
        "sources":[v["opinions"][0]["seq"]]});
    let source = &v["question"]["decision"]["source"];
    if !source.is_null() {
        reply["sources"]
            .as_array_mut()
            .unwrap()
            .push(source.clone());
        reply["decision_source"] = source.clone();
    }
    submit(v, reply)
}

fn opinions(s: &mut Store) {
    for actor in ["2", "1"] {
        let v = fetch(s, actor);
        assert_eq!(v["stage"], "opinion");
        assert!(v.get("opinions").is_none());
        let r = submit(&v, json!({"action":"opinion","basis":"b","position":actor}));
        let first = s.execute(actor, &r).unwrap().0;
        assert_eq!(s.execute(actor, &r).unwrap().0, first);
    }
}

fn ready(s: &mut Store, actor: &str) {
    let v = fetch(s, actor);
    assert_eq!(v["stage"], "ready");
    s.execute(actor, &submit(&v, json!({"action":"ready"})))
        .unwrap();
}

#[test]
fn v13_frozen_resident_round_survives_restart_and_waits_for_the_user() {
    let f = Fixture::new();
    let mut s = f.open();
    let (id, attempt) = issued(&mut s, "before_work", true);
    assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 0);
    let bad = work(
        &mut s,
        json!({"action":"submit","id":id,"attempt":attempt,"evidence":"e1"}),
    );
    assert!(s.execute("1", &bad).is_err());
    let child = work(
        &mut s,
        json!({"action":"create","parent":id,"owner":"2","outcome":"r","scope":"s","acceptance":"a"}),
    );
    assert!(s.execute("1", &child).is_err());
    let stale = open_request(&mut s, &id, &json!("stale"));
    assert!(s.execute("1", &stale).is_err());
    let open = open_request(&mut s, &id, &attempt);
    assert!(s.execute("2", &open).is_err());
    f.db().execute_batch("CREATE TRIGGER inbox_fault BEFORE INSERT ON order_events WHEN NEW.kind='resident_meeting' BEGIN SELECT RAISE(ABORT,'fault'); END").unwrap();
    assert!(s.execute("1", &open).is_err());
    assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 0);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts WHERE ended_ms IS NULL"
        ),
        1
    );
    f.db().execute_batch("DROP TRIGGER inbox_fault").unwrap();
    let (first, _, events) = s.execute_with_events("1", &open).unwrap();
    assert_eq!(events.iter().filter(|e| e.kind == "work_inbox").count(), 2);
    assert_eq!(s.execute("1", &open).unwrap().0, first);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts WHERE ended_ms IS NULL"
        ),
        0
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='resident_meeting'"
        ),
        2
    );
    assert!(internal(&mut s, W::Next).is_null());
    let first = fetch(&mut s, "1");
    assert!(s
        .execute(
            "3",
            &json!({"op":"requirement_meeting_get","notice_id":first["notice_id"]})
        )
        .is_err());
    assert_eq!(pending(&mut s, "3")["meetings"], json!([]));
    let late = submit(
        &first,
        json!({"action":"opinion","basis":"b","position":"1"}),
    );
    assert!(s.execute("1", &late).is_err());
    let r = submit(&first, json!({"action":"ready"}));
    let one = s.execute("1", &r).unwrap().0;
    assert_eq!(one["phase"], "PREPARING");
    assert_eq!(pending(&mut s, "1")["meetings"], json!([]));
    let mut conflict = r.clone();
    conflict["reply"]["action"] = json!("opinion");
    assert_eq!(
        s.execute("1", &conflict).unwrap_err().code(),
        "request_id_conflict"
    );
    assert!(s.execute("2", &r).is_err());
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    assert_eq!(s.execute("1", &r).unwrap().0, one);
    ready(&mut s, "2");
    assert!(s.execute("1", &late).is_err());
    opinions(&mut s);
    let review = fetch(&mut s, "1");
    assert_eq!(review["draft"]["sources"].as_array().unwrap().len(), 2);
    assert!(review["opinions"][0]["body"]["run"].is_null());
    assert!(review["opinions"][0]["body"]["request_id"].is_string());
    assert_eq!(
        s.execute("1", &conclude(&review)).unwrap().0["phase"],
        "WAITING_USER"
    );
    assert_eq!(pending(&mut s, "1")["meetings"], json!([]));
    assert_eq!(pending(&mut s, "1")["work"], false);
    user(
        &mut s,
        "demo",
        command(&review, json!({"action":"meeting.decide","choice":"B"})),
    );
    let current = fetch(&mut s, "1");
    assert!(current["material"].as_i64() > review["material"].as_i64());
    assert!(s.execute("1", &conclude(&review)).is_err());
    let closing = conclude(&current);
    let (closed, _, events) = s.execute_with_events("1", &closing).unwrap();
    assert_eq!(closed["phase"], "CLOSED");
    assert!(events
        .iter()
        .any(|e| e.kind == "work_inbox" && e.agent_id.as_deref() == Some("1")));
    assert_eq!(s.execute("1", &closing).unwrap().0, closed);
    assert_eq!(pending(&mut s, "1")["work"], true);
    assert_eq!(count(&f, "SELECT count(*) FROM meeting_minutes"), 2);
    assert_eq!(count(&f, "SELECT count(*) FROM meeting_runs"), 0);
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
}

#[test]
fn v14_resident_material_round_and_replacement_are_versioned() {
    let f = Fixture::new();
    let mut s = f.open();
    let (id, attempt) = issued(&mut s, "before_work", false);
    let open = open_request(&mut s, &id, &attempt);
    s.execute("1", &open).unwrap();
    let stale = fetch(&mut s, "2");
    write(&mut s, "demo", json!({"action":"automatic","on":false}));
    assert!(s
        .execute("2", &submit(&stale, json!({"action":"ready"})))
        .is_err());
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    assert_eq!(fetch(&mut s, "2")["notice_id"], stale["notice_id"]);
    ready(&mut s, "1");
    ready(&mut s, "2");
    opinions(&mut s);
    let review = fetch(&mut s, "1");
    let r = submit(
        &review,
        json!({"action":"round","agent":"2","sources":[review["opinions"][0]["seq"]],"question":"q2","impact":"i2"}),
    );
    assert_eq!(s.execute("1", &r).unwrap().0["phase"], "PREPARING");
    let new = fetch(&mut s, "2");
    assert_eq!(new["round"], 2);
    assert_ne!(new["notice_id"], stale["notice_id"]);
    assert!(s
        .execute("2", &submit(&stale, json!({"action":"ready"})))
        .is_err());
    f.db()
        .execute(
            "UPDATE project_members SET hired_ms=hired_ms+1 WHERE agent_id='2'",
            [],
        )
        .unwrap();
    assert!(s
        .execute("2", &submit(&new, json!({"action":"ready"})))
        .is_err());
    assert_eq!(pending(&mut s, "2")["meetings"], json!([]));
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
}

#[test]
fn v16_revision_rounds_resident_checks_frozen_notices_and_amended_question() {
    use revision_rounds::{amendment, request_round, with_revision_rounds};
    with_revision_rounds(|| {
        let f = Fixture::new();
        let mut s = f.open();
        let (id, attempt) = issued(&mut s, "before_work", false);
        let open = open_request(&mut s, &id, &attempt);
        s.execute("1", &open).unwrap();
        ready(&mut s, "1");
        ready(&mut s, "2");
        opinions(&mut s);
        let old = fetch(&mut s, "1");
        assert_eq!(old["allowed_actions"], json!(["conclude", "ask"]));
        user(&mut s, "demo", command(&old, amendment()));
        let current = fetch(&mut s, "1");
        let amended = &current["round_requires"]["amendment_source"];
        assert!(amended.is_number());
        assert_ne!(current["notice_id"], old["notice_id"]);
        assert_eq!(
            current["allowed_actions"],
            json!(["conclude", "round", "ask"])
        );
        let reply = request_round(&current, amended);
        assert!(s.execute("1", &submit(&old, reply.clone())).is_err());
        let r = submit(&current, reply);
        assert!(s.execute("2", &r).is_err());
        let mut missing = r.clone();
        missing["reply"]["sources"] = json!([amended]);
        assert_eq!(
            s.execute("1", &missing).unwrap_err().code(),
            "meeting_opinion_not_cited"
        );
        let receipt = s.execute("1", &r).unwrap().0;
        assert_eq!(receipt["phase"], "PREPARING");
        drop(s);

        let mut s = f.open();
        internal(&mut s, W::Recover);
        assert_eq!(s.execute("1", &r).unwrap().0, receipt);
        assert_eq!(pending(&mut s, "3")["meetings"], json!([]));
        ready(&mut s, "2");
        ready(&mut s, "1");
        opinions(&mut s);
        let review = fetch(&mut s, "1");
        assert_eq!(review["round"], 2);
        assert_eq!(review["allowed_actions"], json!(["conclude", "ask"]));
        assert_eq!(
            s.execute("1", &conclude(&review)).unwrap().0["phase"],
            "WAITING_USER"
        );
        user(
            &mut s,
            "demo",
            command(&review, json!({"action":"meeting.decide","choice":"B"})),
        );
        let closing = fetch(&mut s, "1");
        assert_eq!(
            s.execute("1", &conclude(&closing)).unwrap().0["phase"],
            "CLOSED"
        );
        assert_eq!(pending(&mut s, "1")["work"], true);
        assert_eq!(count(&f, "SELECT count(*) FROM meeting_runs"), 0);
    });
}

#[test]
fn v15_after_work_locks_acceptance_only_after_submission() {
    let f = Fixture::new();
    let mut s = f.open();
    let (id, attempt) = issued(&mut s, "after_work", false);
    assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 0);
    let mut r = work(
        &mut s,
        json!({"action":"submit","id":id,"attempt":attempt,"evidence":"e"}),
    );
    assert_eq!(
        s.execute("1", &r).unwrap_err().code(),
        "meeting_agenda_required"
    );
    r["request"]["meeting"] = agenda();
    s.execute("1", &r).unwrap();
    let b = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(b["orders"][0]["state"], "SUBMITTED");
    let accept =
        json!({"action":"accept","id":id,"version":b["version"],"request_id":"accept","note":"n"});
    assert!(s
        .execute_control(ControlCommand::Work(W::User {
            project: "demo".into(),
            request: accept
        }))
        .is_err());
    ready(&mut s, "1");
    ready(&mut s, "2");
    opinions(&mut s);
    let review = fetch(&mut s, "1");
    s.execute("1", &conclude(&review)).unwrap();
    write(
        &mut s,
        "demo",
        json!({"action":"accept","id":id,"note":"n"}),
    );
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
}

#[test]
fn v14_retry_after_held_review_requires_a_new_notice() {
    let f = Fixture::new();
    let mut s = f.open();
    let (id, attempt) = issued(&mut s, "before_work", false);
    let open = open_request(&mut s, &id, &attempt);
    s.execute("1", &open).unwrap();
    ready(&mut s, "1");
    ready(&mut s, "2");
    opinions(&mut s);
    let prior = fetch(&mut s, "1");
    let mut reply = conclude(&prior);
    reply["reply"]["unresolved"] = json!("u1");
    let receipt = s.execute("1", &reply).unwrap().0;
    assert_eq!(pending(&mut s, "1")["meetings"], json!([]));
    let detail = user(
        &mut s,
        "demo",
        command(&prior, json!({"action":"meeting.get"})),
    );
    assert_eq!(detail["stopped"], "owner_review_needed");
    user(
        &mut s,
        "demo",
        command(&detail, json!({"action":"meeting.retry"})),
    );
    let next = fetch(&mut s, "1");
    assert_ne!(prior["notice_id"], next["notice_id"]);
    assert_eq!(s.execute("1", &reply).unwrap().0, receipt);
    assert!(s.execute("1", &conclude(&prior)).is_err());
    assert_eq!(
        s.execute("1", &conclude(&next)).unwrap().0["phase"],
        "CLOSED"
    );
}

#[test]
fn v15_managed_submission_opens_requested_post_work_review() {
    let (_f, mut s, spec) = setup(2);
    let mut revision = goal();
    revision["action"] = json!("revise");
    revision["id"] = spec["goal"].clone();
    revision["meeting_when"] = json!("after_work");
    write(&mut s, "a", revision);
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order"]["meeting_after"], true);
    let result = complete(
        &mut s,
        &run,
        json!({"action":"submit","meeting":agenda(),"evidence":"e1"}),
    );
    let initial = board(&mut s);
    assert_eq!(initial["orders"][0]["state"], "SUBMITTED", "{result}");
    assert_eq!(
        initial["orders"][0]["meeting_waits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "CLOSED"
    );
    write(
        &mut s,
        "a",
        json!({"action":"accept","id":spec["goal"],"note":"n1"}),
    );
}

#[test]
fn v14_leader_replacement_wakes_every_reopened_seat_including_idle_members() {
    replace_leader("before_work");
}

#[test]
fn v15_leader_replacement_reopens_submitted_review_and_moves_the_hold() {
    replace_leader("after_work");
}

fn replace_leader(when: &str) {
    let f = Fixture::new();
    let mut s = f.open();
    let (id, attempt) = issued(&mut s, when, false);
    let open = if when == "after_work" {
        work(
            &mut s,
            json!({"action":"submit","id":id,"attempt":attempt,
                            "evidence":"e","meeting":agenda()}),
        )
    } else {
        open_request(&mut s, &id, &attempt)
    };
    s.execute("1", &open).unwrap();
    let initial = fetch(&mut s, "2");
    ready(&mut s, "2");
    assert_eq!(pending(&mut s, "2")["meetings"], json!([]));
    let changed = s
        .execute_control(ControlCommand::SetProjectLeader {
            project_name: "demo".into(),
            agent_id: "3".into(),
        })
        .unwrap();
    assert_eq!(changed.events[0].kind, "leader_changed");
    let wakes = changed
        .events
        .iter()
        .filter(|e| e.kind == "work_inbox")
        .map(|e| e.agent_id.as_deref().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(wakes, ["1", "2", "3"]);
    let reopened = fetch(&mut s, "2");
    assert_ne!(initial["meeting_id"], reopened["meeting_id"]);
    assert_eq!(reopened["decision_owner"], "3");
    assert_eq!(reopened["stage"], "ready");
    let board = user(&mut s, "demo", json!({"action":"list"}));
    let order = &board["orders"][0];
    assert_eq!(order["meeting_waits"], json!([reopened["meeting_id"]]));
    if when == "after_work" {
        assert_eq!(order["state"], "SUBMITTED");
    }
    assert!(s
        .execute("2", &submit(&initial, json!({"action":"ready"})))
        .is_err());
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
}

#[test]
fn v22_meeting_only_seat_requests_restore_until_its_stage_is_acknowledged() {
    let f = Fixture::new();
    let mut s = f.open();
    let (id, attempt) = issued(&mut s, "before_work", false);
    let open = open_request(&mut s, &id, &attempt);
    s.execute("1", &open).unwrap();
    drop(s);
    let mut s = f.open();
    let member = pending(&mut s, "2");
    assert_eq!(member["work"], false);
    assert_eq!(member["plan"], false);
    assert_eq!(member["meetings"].as_array().unwrap().len(), 1);
    assert_eq!(member["restore"], true);
    ready(&mut s, "2");
    assert_eq!(pending(&mut s, "2")["restore"], false);
    assert_eq!(pending(&mut s, "1")["restore"], true);
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
}

fn conversation(s: &mut Store, device: Option<&str>, mut request: Value) -> Result<Value, String> {
    request["project"] = json!("demo");
    s.execute_control(ControlCommand::Work(W::Conversation {
        request,
        device: device.map(str::to_owned),
    }))
    .map(|out| out.value)
    .map_err(|e| e.code().to_owned())
}

#[test]
fn v13_resident_conversation_discovers_and_decides_only_with_current_authority() {
    let f = Fixture::new();
    let mut s = f.open();
    let pair = |s: &mut Store, permissions: Value| {
        let paired = conversation(
            s,
            None,
            json!({"action":"pair","label":mint_random_hex(8).unwrap(),"permissions":permissions}),
        )
        .unwrap();
        sha256_hex(paired["token"].as_str().unwrap())
    };
    let no_access = pair(&mut s, json!(["read"]));
    let reader = pair(&mut s, json!(["read", "meeting_read"]));
    let decider = pair(&mut s, json!(["read", "meeting_read", "meeting_decide"]));
    let caps = |s: &mut Store, d| conversation(s, d, json!({"action":"capabilities"})).unwrap();
    let has = |c: &Value, name: &str| {
        c["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == name)
    };
    let local = caps(&mut s, None);
    assert!(has(&local, "meetings.v1"));
    assert!(!has(&caps(&mut s, Some(&no_access)), "meetings.v1"));
    let (id, attempt) = issued(&mut s, "before_work", true);
    let open = open_request(&mut s, &id, &attempt);
    s.execute("1", &open).unwrap();
    ready(&mut s, "1");
    ready(&mut s, "2");
    opinions(&mut s);
    let review = fetch(&mut s, "1");
    assert_eq!(
        s.execute("1", &conclude(&review)).unwrap().0["phase"],
        "WAITING_USER"
    );
    drop(s);
    let mut s = f.open();
    let caps = caps(&mut s, Some(&reader));
    for name in [
        "meetings.v1",
        "meetings.events.v1",
        "meetings.search.v1",
        "meetings.receipts.v1",
    ] {
        assert!(has(&caps, name));
    }
    let list = json!({"action":"meeting.list","expected_instance":caps["instance"]});
    assert_eq!(
        conversation(&mut s, Some(&no_access), list.clone()).unwrap_err(),
        "conversation_action_denied"
    );
    let page = conversation(&mut s, Some(&reader), list).unwrap();
    assert_eq!(page["items"][0]["meeting_id"], review["meeting_id"]);
    let get = json!({"action":"meeting.get","meeting_id":page["items"][0]["meeting_id"],"expected_instance":caps["instance"]});
    let card = conversation(&mut s, Some(&decider), get.clone()).unwrap();
    assert_eq!(card["phase"], "WAITING_USER");
    assert!(card["question"]["invitation"].is_number());
    let decision = command(&card, json!({"action":"meeting.decide","choice":"B"}));
    assert_eq!(
        conversation(&mut s, Some(&reader), decision.clone()).unwrap_err(),
        "conversation_action_denied"
    );
    let mut stale = decision.clone();
    stale["expected_instance"] = json!(mint_random_hex(8).unwrap());
    assert_eq!(
        conversation(&mut s, Some(&decider), stale).unwrap_err(),
        "stale_project_instance"
    );
    assert_eq!(pending(&mut s, "1")["meetings"], json!([]));
    let first = conversation(&mut s, Some(&decider), decision.clone()).unwrap();
    assert_eq!(first["selection"], card["question"]["options"][1]);
    assert_eq!(
        conversation(&mut s, Some(&decider), decision).unwrap(),
        first
    );
    assert_eq!(
        conversation(&mut s, None, get).unwrap()["question"]["decision"],
        first
    );
    let current = fetch(&mut s, "1");
    assert_eq!(current["question"]["decision"]["source"], first["source"]);
    assert_eq!(
        s.execute("1", &conclude(&current)).unwrap().0["phase"],
        "CLOSED"
    );
    assert_eq!(pending(&mut s, "1")["work"], true);
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 0);
}
