use super::*;

const ROADMAP: &str = "o1";
const DAY: i64 = 86_400_000;

fn request(id: &str, text: &str) -> Value {
    json!({"action":"delegate","project":"app","request_id":id,"expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true,"follow_up":{"archive":true,"pull_request_base":"develop","next_morning":true}},"text":text})
}

fn issued(f: &Fixture) -> (Store, Value) {
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    snapshot_project(f, &mut s, "app");
    call(
        &mut s,
        json!({"action":"configure","version":0,"policy":{"roots":{"app":"/tmp"},"allow":["create"],"timezone":"UTC+08:00"}}),
    );
    let plan = call(&mut s, request("intake", ROADMAP));
    let done = internal(&mut s, step(&plan));
    assert_eq!(done["status"], "done", "{done}");
    (s, done)
}

fn reminders(s: &mut Store) -> Vec<Value> {
    call(s, json!({"action":"messages","after":0}))["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["kind"] == "reminder")
        .cloned()
        .collect()
}

fn matter(s: &mut Store, receipt: &Value) -> Value {
    call(
        s,
        json!({"action":"matters","matter_id":receipt["matter_id"]}),
    )["matters"][0]
        .clone()
}

#[test]
fn secretary_followup_records_separate_targets_and_an_exact_local_morning() {
    let f = Fixture::new();
    let (mut s, done) = issued(&f);
    let next = &done["follow_up"];
    let deliveries = json!([{"method":"archive"},{"method":"github","base_ref":"refs/heads/develop","pull_request":true,"merge":false}]);
    assert_eq!(next["deliveries"], deliveries);
    assert_eq!(next["timezone"], "UTC+08:00");
    let log = call(
        &mut s,
        json!({"action":"messages","after":0,"project":"app"}),
    );
    let input = &log["messages"][0];
    assert_eq!(input["body"]["text"], ROADMAP);
    let created = input["created_ms"].as_i64().unwrap();
    let due = ((created + 8 * 3600000) / DAY + 1) * DAY + 3600000;
    assert_eq!(next["due_ms"], due);
    assert!(done["summary"]
        .as_str()
        .unwrap()
        .contains("09:00 UTC+08:00"));
    let m = matter(&mut s, &done);
    assert_eq!(m["source_message_id"], input["message_id"]);
    assert_eq!(m["due_ms"], due);
    assert_eq!(m["goal"], ROADMAP);
    assert_eq!(m["order_id"], done["order_id"]);
    assert_eq!(m["receipt"], done);
    let b = user(&mut s, "app", json!({"action":"list"}));
    let goal = &b["orders"][0];
    assert_eq!(b["orders"].as_array().unwrap().len(), 1);
    assert_eq!(goal["outcome"], m["goal"]);
    assert!(!goal["acceptance"].as_str().unwrap().contains("PR"));
    assert_eq!(goal["delivery_requests"], deliveries);
    assert!(b["deliveries"].as_array().unwrap().is_empty());
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order"]["delivery_requests"], deliveries);
    assert_eq!(run["order"]["id"], done["order_id"]);
    assert!(run["deliveries"].as_array().unwrap().is_empty());
    drop(s);
    let mut s = f.open();
    assert_eq!(call(&mut s, request("intake", ROADMAP)), done);
    tick(&mut s, due - 1);
    assert!(reminders(&mut s).is_empty());
    tick(&mut s, due + DAY);
    tick(&mut s, due + 2 * DAY);
    let sent = reminders(&mut s);
    assert_eq!(sent.len(), 1);
    let body = &sent[0]["body"];
    assert_eq!(body["progress"]["order_id"], done["order_id"]);
    assert_eq!(body["progress"]["project_revision"], 1);
    assert_eq!(body["progress"]["state"], "RUNNING");
    assert!(body["summary"].as_str().unwrap().contains(ROADMAP));
    assert!(body["progress"].get("deliveries").is_none());
    assert_eq!(body["due_ms"], due);
    assert_eq!(body["source_message_id"], done["message_id"]);
}

#[test]
fn secretary_followup_respects_revisions_cancellation_and_silent_replay() {
    for cancel in [false, true] {
        let f = Fixture::new();
        let (mut s, done) = issued(&f);
        let due = done["follow_up"]["due_ms"].as_i64().unwrap();
        let later = due + DAY;
        let r = if cancel {
            json!({"action":"cancel","request_id":"cancel","revision":1,"matter_id":done["matter_id"]})
        } else {
            json!({"action":"revise","request_id":"reschedule","revision":1,"matter_id":done["matter_id"],"due_ms":later})
        };
        let change = call(&mut s, r.clone());
        assert_eq!(change["revision"], 2);
        drop(s);
        let mut s = f.open();
        assert_eq!(call(&mut s, r), change);
        assert_eq!(call(&mut s, request("intake", ROADMAP)), done);
        tick(&mut s, due);
        assert!(reminders(&mut s).is_empty());
        tick(&mut s, later);
        tick(&mut s, later + 1);
        let sent = reminders(&mut s);
        if cancel {
            assert!(sent.is_empty());
        } else {
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["revision"], 2);
            assert_eq!(sent[0]["body"]["due_ms"], later);
        }
        let b = user(&mut s, "app", json!({"action":"list"}));
        assert_eq!(b["orders"].as_array().unwrap().len(), 1);
        assert_eq!(b["deliveries"], json!([]));
    }
}

#[test]
fn secretary_followup_reports_an_already_accepted_goal_once_after_restart() {
    let f = Fixture::new();
    let mut s = f.open();
    call(
        &mut s,
        json!({"action":"configure","version":0,"policy":{"roots":{"demo":"/unused"},"allow":["create"]}}),
    );
    let plan = call(
        &mut s,
        json!({"action":"delegate","project":"demo","request_id":"a","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","follow_up":{"next_morning":true}},"text":"o1"}),
    );
    let done = internal(&mut s, step(&plan));
    let id = &done["order_id"];
    let due = done["follow_up"]["due_ms"].as_i64().unwrap();
    assert_eq!(done["follow_up"]["timezone"], "UTC");
    assert_eq!(due % DAY, 9 * 3600000);
    plan_and_submit(&mut s, id, 1, "verified");
    write(
        &mut s,
        "demo",
        json!({"action":"accept","id":id,"note":"passed"}),
    );
    drop(s);
    let mut s = f.open();
    assert_eq!(tick(&mut s, due - 1)["next_ms"], due);
    assert_eq!(matter(&mut s, &done)["state"], "review");
    tick(&mut s, due);
    assert_eq!(matter(&mut s, &done)["state"], "done");
    drop(s);
    let mut s = f.open();
    tick(&mut s, due + 3 * DAY);
    let rows = reminders(&mut s);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["body"]["progress"]["state"], "ACCEPTED");
    assert!(rows[0]["body"]["summary"]
        .as_str()
        .unwrap()
        .contains("已验收"));
}

#[test]
fn secretary_followup_rejects_invalid_times_ambiguous_actions_and_non_snapshot_delivery() {
    let f = Fixture::new();
    let mut s = f.open();
    rejects(
        &mut s,
        json!({"action":"configure","version":0,"policy":{"timezone":"UTC+14:01"}}),
    );
    call(
        &mut s,
        json!({"action":"configure","version":0,"policy":{"roots":{"demo":"/unused"},"allow":["create"]}}),
    );
    for (i, follow) in [
        json!({"archive":true}),
        json!({"pull_request_base":"../bad"}),
        json!({"pull_request_base":"develop","merge":true}),
        json!({"archive":true,"delete":true}),
    ]
    .into_iter()
    .enumerate()
    {
        let req = json!({"action":"delegate","project":"demo","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","follow_up":follow},"text":ROADMAP,"request_id":format!("q-{i}")});
        rejects(&mut s, req.clone());
        rejects(&mut s, req);
    }
    assert_eq!(
        call(&mut s, json!({"action":"matters"}))["matters"],
        json!([])
    );
    assert_eq!(
        user(&mut s, "demo", json!({"action":"list"}))["orders"],
        json!([])
    );
}
