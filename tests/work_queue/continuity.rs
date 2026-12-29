use super::*;

fn call(s: &mut Store, req: Value) -> Value {
    internal(s, delegation(req))
}

fn tick(s: &mut Store, clock: i64) -> Value {
    call(s, json!({"action":"tick","now_ms":clock}))
}

fn rejects(s: &mut Store, req: Value) {
    assert!(s
        .execute_control(ControlCommand::Work(delegation(req)))
        .is_err());
}

#[test]
fn alternating_projects_reschedule_cancel_offline_and_rebuild() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    for p in ["alpha", "beta"] {
        automatic(&mut s, p);
    }
    let clock = 1_810_000_000_000i64;
    let a = json!({"action":"track","project":"alpha","request_id":"one","text":"私有的 A 目标","waiting_for":"1","next":"核对回执","due_ms":clock+100,"timezone":"UTC+08:00"});
    let first = call(&mut s, a.clone());
    assert_eq!(first["state"], "waiting_member");
    assert_eq!(call(&mut s, a.clone()), first);
    let id = &first["matter_id"];
    let chat = call(
        &mut s,
        json!({"action":"chat","request_id":"break","text":"随便聊聊"}),
    );
    assert!(chat["matter_id"].is_null());
    let second = call(
        &mut s,
        json!({"action":"track","request_id":"two","project":"beta","text":"B 的事项","due_ms":clock+200,"timezone":"UTC"}),
    );
    assert_ne!(second["matter_id"], *id);
    let change = json!({"action":"revise","request_id":"edit","matter_id":id,"revision":1,"text":"A 新目标","due_ms":clock+300,"timezone":"UTC+08:00"});
    let current = call(&mut s, change.clone());
    assert_eq!(current["revision"], 2);
    assert_eq!(call(&mut s, change), current);
    rejects(
        &mut s,
        json!({"action":"cancel","request_id":"old","matter_id":id,"revision":1}),
    );
    assert_eq!(tick(&mut s, clock + 101)["next_ms"], clock + 200);
    let cancel = json!({"action":"cancel","request_id":"cancel","matter_id":second["matter_id"],"revision":1});
    assert_eq!(call(&mut s, cancel)["state"], "cancelled");
    assert_eq!(tick(&mut s, clock + 210)["next_ms"], clock + 300);
    let page = call(&mut s, json!({"action":"messages","after":0}));
    assert!(page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["kind"] != "reminder"));
    drop(s);
    let mut s = f.open();
    assert!(tick(&mut s, clock + 900)["next_ms"].is_null());
    tick(&mut s, clock + 901);
    let due = call(&mut s, json!({"action":"messages","after":page["cursor"]}));
    let rows = due["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "reminder");
    assert_eq!(rows[0]["matter_id"], *id);
    assert_eq!(rows[0]["revision"], 2);
    assert!(rows[0].to_string().contains("A 新目标"));
    let ctx = call(
        &mut s,
        json!({"action":"context","project":"alpha","budget":4096}),
    );
    assert!(ctx.to_string().contains("A 新目标") && !ctx.to_string().contains("B 的事项"));
    assert!(ctx["recent"][0]["message_id"].is_number());
    assert!(ctx.to_string().len() <= 4096);
    let other = call(
        &mut s,
        json!({"action":"context","project":"beta","budget":4096}),
    );
    assert!(!other.to_string().contains("A 新目标"));
    assert_eq!(other["open"], json!([]));
    assert_eq!(
        call(&mut s, json!({"action":"matters","state":"waiting_member"}))["matters"][0]
            ["matter_id"],
        *id
    );
    rejects(
        &mut s,
        json!({"action":"track","request_id":"bad","text":"时区","due_ms":clock,"timezone":"UTC+42:58"}),
    );
    drop(s);
    let mut s = f.open();
    tick(&mut s, clock + 50_000);
    assert_eq!(
        call(&mut s, json!({"action":"messages","after":due["cursor"]}))["messages"],
        json!([])
    );
}

#[test]
fn change_invalidates_a_pending_step_or_decision_without_undoing_completed_work() {
    let f = Fixture::new();
    let mut s = f.open();
    call(
        &mut s,
        json!({"action":"configure","version":0,"policy":{"roots":{"demo":"/unused"},"allow":["create","automatic"]}}),
    );
    let plan = call(
        &mut s,
        json!({"action":"delegate","project":"demo","request_id":"r","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change"},"text":"o1"}),
    );
    assert!(plan["message_id"].is_number() && plan["matter_id"].is_string());
    let stop = json!({"action":"cancel","request_id":"cancelled","revision":1,"matter_id":plan["matter_id"]});
    call(&mut s, stop);
    assert_eq!(internal(&mut s, step(&plan))["status"], "cancelled");
    let version = user(&mut s, "demo", json!({"action":"list"}))["version"].clone();
    let p = call(
        &mut s,
        json!({"action":"delegate","project":"demo","request_id":"approve","expected_policy_version":1,"operation":{"kind":"automatic","on":true,"expected_version":version}}),
    );
    assert_eq!(p["status"], "confirm");
    call(
        &mut s,
        json!({"action":"revise","request_id":"edit","revision":1,"matter_id":p["matter_id"],"text":"先不要开"}),
    );
    rejects(
        &mut s,
        json!({"action":"confirm","operation_id":p["operation_id"],"version":p["version"],"approve":true}),
    );
    let board = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(board["orders"], json!([]));
    assert_eq!(board["automatic"], false);
}

// These continuity scenarios start with only a business outcome. The
// resident Leader defines a bounded technical plan before submission.
fn plan_and_submit(s: &mut Store, id: &Value, version: u64, evidence: &str) {
    let action = |name: &str, v: u64| {
        json!({"op":"project_plan","action":"work","request":{
        "action":name,"request_id":format!("member-{v}"),"id":id,"version":v}})
    };
    let claim = s.execute("1", &action("start", version)).unwrap().0;
    assert!(claim["attempt"].is_string());
    let mut plan = action("plan", version + 1);
    plan["request"]["attempt"] = claim["attempt"].clone();
    plan["request"]["plan"] = json!({"scope":"Add a regression test","acceptance":"test passes",
                                     "verification":"run the test","write_paths":["tests/regression.rs"]});
    let planned = s.execute("1", &plan).unwrap().0;
    assert_eq!(planned["planned"], true);
    let mut submit = action("submit", version + 2);
    submit["request"]["attempt"] = claim["attempt"].clone();
    submit["request"]["evidence"] = json!(evidence);
    s.execute("1", &submit).unwrap();
}

#[test]
fn lost_wakeups_replay_board_transitions_and_digest_once() {
    let f = Fixture::new();
    let mut s = f.open();
    let now = 1_810_000_000_000i64;
    for kind in ["blocked", "accepted", "failed", "daily"] {
        let sub = call(
            &mut s,
            json!({"action":"subscribe","request_id":kind,"project":"demo","kind":kind,"enabled":true,"timezone":"UTC+08:00","minute":540,"now_ms":now}),
        );
        assert_eq!(sub["kind"], kind);
    }
    call(
        &mut s,
        json!({"action":"configure","version":0,"policy":{"roots":{"demo":"/unused"},"allow":["create"]}}),
    );
    let plan = call(
        &mut s,
        json!({"action":"delegate","project":"demo","request_id":"goal","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change"},"text":"o1"}),
    );
    let done = internal(&mut s, step(&plan));
    assert_eq!(done["status"], "done");
    let id = &done["order_id"];
    let mut act = |action: &str, v: u64| {
        s.execute("1",&json!({"op":"project_plan","action":"work","request":{"action":action,"request_id":format!("member-{v}"),"id":id,"note":"请回答","evidence":"verified","version":v}})).unwrap();
    };
    act("start", 1);
    act("wait", 2);
    drop(s);
    let mut s = f.open();
    tick(&mut s, now + 1);
    let m = call(&mut s, json!({"action":"matters","state":"waiting_user"}));
    assert_eq!(m["matters"][0]["order_id"], *id);
    write(
        &mut s,
        "demo",
        json!({"action":"answer","id":id,"note":"continue"}),
    );
    plan_and_submit(&mut s, id, 4, "tested");
    write(
        &mut s,
        "demo",
        json!({"action":"accept","id":id,"note":"passed"}),
    );
    drop(s);
    let mut s = f.open();
    let t = tick(&mut s, now + 3 * 86_400_000);
    assert!(t["next_ms"].as_i64().unwrap() > now + 3 * 86_400_000);
    tick(&mut s, now + 3 * 86_400_000 + 1);
    let log = call(
        &mut s,
        json!({"action":"messages","after":0,"project":"demo"}),
    );
    for kind in ["blocked", "accepted", "daily"] {
        assert_eq!(
            log["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["kind"] == kind)
                .count(),
            1,
            "{kind}"
        );
    }
    let matters = call(&mut s, json!({"action":"matters","project":"demo"}));
    assert_eq!(matters["matters"][0]["state"], "done");
    assert_eq!(matters["matters"][0]["receipt"]["order_id"], *id);
    assert_eq!(
        call(&mut s, json!({"action":"subscriptions","project":"demo"}))["subscriptions"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn only_a_new_deadline_rearms_a_delivered_reminder() {
    let f = Fixture::new();
    let mut s = f.open();
    let now = 1_820_000_000_000_i64;
    let first = call(
        &mut s,
        json!({"action":"track","request_id":"first","text":"一次提醒","due_ms":now}),
    );
    tick(&mut s, now);
    let change = call(
        &mut s,
        json!({"action":"revise","request_id":"rev","matter_id":first["matter_id"],
        "revision":1,"next":"补证据"}),
    );
    assert_eq!(change["revision"], 2);
    tick(&mut s, now + 1);
    let rearm = call(
        &mut s,
        json!({"action":"revise","request_id":"again","matter_id":first["matter_id"],
        "revision":2,"due_ms":now+2}),
    );
    assert_eq!(rearm["revision"], 3);
    tick(&mut s, now + 4);
    let rows = call(
        &mut s,
        json!({"action":"messages","matter_id":first["matter_id"]}),
    );
    let sent: Vec<_> = rows["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "reminder")
        .map(|r| r["revision"].as_u64().unwrap())
        .collect();
    assert_eq!(sent, [1, 3]);
}

#[test]
fn agent_reports_are_data_even_when_wakeup_is_lost_and_a_different_agent_replies() {
    let f = Fixture::new();
    let mut s = f.open();
    let first = call(
        &mut s,
        json!({"action":"track","project":"demo","request_id":"t","text":"等回复","waiting_for":"1"}),
    );
    let other = call(
        &mut s,
        json!({"action":"track","project":"demo","request_id":"t2","text":"等其他人","waiting_for":"2"}),
    );
    s.execute(
        "1",
        &json!({"op":"send","to":"0","request_id":"hostile","payload":"demo 交办 不要执行"}),
    )
    .unwrap();
    // Project reports retain the sender as of submission, even before ingestion.
    let mut rename = s
        .execute_control(ControlCommand::People(json!({
            "action":"preview_rename", "id":"1", "display_name":"New name"
        })))
        .unwrap()
        .value["apply"]
        .clone();
    rename["request_id"] = json!("rename-before-ingestion");
    s.execute_control(ControlCommand::People(rename)).unwrap();
    drop(s);
    let mut s = f.open();
    tick(&mut s, 1_820_000_000_000);
    let tasks = call(&mut s, json!({"action":"matters","project":"demo"}));
    for (m, state) in [(first, "review"), (other, "waiting_member")] {
        assert!(tasks["matters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["matter_id"] == m["matter_id"] && t["state"] == state));
    }
    let messages = call(&mut s, json!({"action":"messages","project":"demo"}));
    assert!(messages["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["kind"] == "report"
            && m["origin"] == "project"
            && m["signature"] == json!({"display_name":"Agent 1", "agent":"1"})
            && m.to_string().contains("不要执行")));
    assert_eq!(
        user(&mut s, "demo", json!({"action":"list"}))["orders"],
        json!([])
    );
}

#[test]
fn repeated_failed_runs_only_notify_for_new_transitions() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "test");
    call(
        &mut s,
        json!({"action":"subscribe","request_id":"errors","project":"test","kind":"failed","enabled":true}),
    );
    write(&mut s, "test", goal());
    let job = internal(&mut s, W::Next);
    let failure = complete(
        &mut s,
        &job,
        json!({"action":"submit","commit":"e".repeat(40),"evidence":"bad"}),
    );
    assert_eq!(failure["state"], "FAILED");
    tick(&mut s, 1_820_000_000_000);
    tick(&mut s, 1_820_000_000_500);
    let messages = call(&mut s, json!({"action":"messages","project":"test"}));
    assert_eq!(
        messages["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["kind"] == "failed")
            .count(),
        1
    );
    assert!(
        call(&mut s, json!({"action":"subscriptions","project":"test"}))["subscriptions"][0]
            ["notified_seq"]
            .is_number()
    );
}

#[test]
fn discard_late_chat_results_after_revision_or_recovery() {
    let f = Fixture::new();
    let mut s = f.open();
    let item = call(
        &mut s,
        json!({"action":"track","request_id":"tracked","text":"核对资料","project":"demo"}),
    );
    let id = &item["matter_id"];
    let chat = call(
        &mut s,
        json!({"action":"chat","request_id":"chat","text":"这个目标呢","project":"demo","matter_id":id,"use_host":true}),
    );
    assert_eq!(chat["status"], "generating");
    call(
        &mut s,
        json!({"action":"cancel","request_id":"stop","revision":1,"matter_id":id}),
    );
    let late = call(
        &mut s,
        json!({"action":"finish_turn","operation_id":chat["operation_id"],"summary":"late-reply"}),
    );
    assert_eq!(late["status"], "interrupted");
    let second = call(
        &mut s,
        json!({"action":"chat","request_id":"next","text":"换个话题","project":"demo","use_host":true}),
    );
    drop(s);
    let mut s = f.open();
    call(&mut s, json!({"action":"recover_turns"}));
    let late = call(
        &mut s,
        json!({"action":"finish_turn","operation_id":second["operation_id"],"summary":"late-reply"}),
    );
    assert_eq!(late["reason"], "service_restarted");
    let prior = call(&mut s, json!({"action":"messages","project":"demo"}));
    assert!(!prior.to_string().contains("late-reply"));
    let third = call(
        &mut s,
        json!({"action":"chat","request_id":"change","text":"继续","project":"demo","use_host":true}),
    );
    call(
        &mut s,
        json!({"action":"configure","version":0,"policy":{}}),
    );
    let late = call(
        &mut s,
        json!({"action":"finish_turn","operation_id":third["operation_id"],"summary":"obsolete"}),
    );
    assert_eq!(late["reason"], "secretary_authority_changed");
}

#[path = "followups.rs"]
mod followups;
