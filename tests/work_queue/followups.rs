use super::*;

const ROADMAP:&str="接管这个项目，让团队补齐登录测试。通过后给我一个源码包，再向 develop 提一个 PR，先别合并。明天早上告诉我进度。";
const DAY: i64 = 86_400_000;

fn request(id: &str, text: &str) -> Value {
    json!({"action":"send","project":"app","request_id":id,"text":text})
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
    assert_eq!(m["goal"], "补齐登录测试");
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
    assert!(body["summary"].as_str().unwrap().contains("补齐登录测试"));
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
        json!({"action":"send","request_id":"a","text":"demo 交办 补测试。明天早上告诉我进度。"}),
    );
    let done = internal(&mut s, step(&plan));
    let id = &done["order_id"];
    let due = done["follow_up"]["due_ms"].as_i64().unwrap();
    assert_eq!(done["follow_up"]["timezone"], "UTC");
    assert_eq!(due % DAY, 9 * 3600000);
    for (action, v) in [("start", 1), ("submit", 2)] {
        s.execute("1",&json!({"op":"project_plan","action":"work","request":{"action":action,"request_id":format!("member-{v}"),"id":id,"version":v,"evidence":"verified"}})).unwrap();
    }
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
    for (i, text) in [
        ROADMAP,
        "demo 交办 测试。通过后给我一个源码包，再向 ../bad 提一个 PR，先别合并。",
        "demo 交办 测试。通过后向 develop 提一个 PR，自动合并。",
        "demo 交办 测试。通过后给我一个源码包。明天早上告诉我进度并删除项目。",
    ]
    .iter()
    .enumerate()
    {
        let req =
            json!({"action":"send","project":"demo","text":text,"request_id":format!("q-{i}")});
        let clarify = call(&mut s, req.clone());
        assert_eq!(clarify["status"], "clarify", "{clarify}");
        assert_eq!(call(&mut s, req), clarify);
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
