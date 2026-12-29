use super::*;

const PROJECT: &str = "Kestrel-b11e";
const OTHER: &str = "Orchid-d2c0";
const PAUSE: &str = "先暂停 Kestrel-b11e 那个天转小时的活，我还要核对小数的处理方式。Orchid-d2c0 继续，不要动它的进度。";

fn other_order(s: &mut Store) -> Value {
    s.execute_control(ControlCommand::CreateProject {
        name: OTHER.into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let enabled = s
        .work_request(
            OTHER,
            "0",
            &json!({"action":"enable","version":0,"request_id":"enable"}),
        )
        .unwrap()
        .value;
    s.work_request(
        OTHER,
        "0",
        &json!({"action":"create","version":enabled["version"],"request_id":"other",
        "outcome":"天转小时","scope":"app","acceptance":"verified","dispatch_intent":"execute"}),
    )
    .unwrap()
    .value["id"]
        .clone()
}

fn board(s: &mut Store) -> Value {
    s.work_request(PROJECT, "0", &json!({"action":"list"}))
        .unwrap()
        .value
}

fn request(s: &mut Store, actor: &str, mut action: Value) -> Result<Value> {
    action["version"] = board(s)["version"].clone();
    action["expected_instance"] = json!(knowledge::uid(&s.db, PROJECT)?);
    action["request_id"] = json!(mint_random_hex(16)?);
    Ok(s.work_request(PROJECT, actor, &action)?.value)
}

fn root(s: &mut Store, title: &str) -> Value {
    request(
        s,
        "0",
        json!({"action":"create","scope":"reader","outcome":title,
        "acceptance":"verified","dispatch_intent":"execute"}),
    )
    .unwrap()["id"]
        .clone()
}

fn order(s: &mut Store, id: &Value) -> Value {
    board(s)["orders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == *id)
        .unwrap()
        .clone()
}

fn next_run(s: &mut Store, id: &Value) -> String {
    let job = s.next_work(None).unwrap().value;
    assert_eq!(job["order_id"], *id);
    field(&job, "run").unwrap().to_owned()
}

fn stage(s: &mut Store, run: &str, result: Value) {
    s.work_control(WorkCommand::Stage {
        run: run.to_owned(),
        result,
    })
    .unwrap();
}

fn hold(s: &mut Store, id: &Value, on: bool) -> Value {
    let op = if on { "hold" } else { "release" };
    request(s, "0", json!({"action":op, "id":id})).unwrap()
}

fn delegation() -> Value {
    json!({"action":"wait","note":"wait for member","actions":[
        {"action":"create","scope":"audit","outcome":"check rounding","acceptance":"test report","owner":"8382"}]})
}

#[test]
fn v10_pause_one_live_root_allows_its_staged_result_and_another_root_to_finish() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hold.sqlite3");
    let open = || Store::open(&path, 16, Default::default()).unwrap();
    let mut s = open();
    team(&mut s, PROJECT);
    let first = root(&mut s, "天转小时");
    let other = root(&mut s, "补充说明");
    let run = next_run(&mut s, &first);
    stage(&mut s, &run, delegation());
    let before = order(&mut s, &first);
    assert!(request(&mut s, "8381", json!({"action":"hold","id":first})).is_err());
    let issued = hold(&mut s, &first, true);
    let paused = order(&mut s, &first);
    assert_eq!(paused["state"], "RUNNING");
    assert_eq!(paused["run"], run);
    assert_eq!(paused["version"], before["version"]);
    assert_eq!(issued["in_flight"], 1);
    assert_eq!(issued["hold"], true);
    assert_eq!(
        s.finish_work(&run, false).unwrap().value["state"],
        "WAITING"
    );
    let child = board(&mut s)["orders"][2]["id"].clone();
    assert_eq!(order(&mut s, &child)["blockers"], json!(["parent_locked"]));
    let other_run = next_run(&mut s, &other);
    stage(
        &mut s,
        &other_run,
        json!({"action":"submit","evidence":"written"}),
    );
    assert_eq!(
        s.finish_work(&other_run, false).unwrap().value["state"],
        "SUBMITTED"
    );
    assert!(s.next_work(None).unwrap().value.is_null());
    drop(s);
    let mut s = open();
    assert_eq!(order(&mut s, &first)["hold"], true);
    assert!(s.next_work(None).unwrap().value.is_null());
    request(&mut s, "0", json!({"action":"automatic","on":false})).unwrap();
    hold(&mut s, &first, false);
    assert_eq!(board(&mut s)["stopped"], true);
    assert!(s.next_work(None).unwrap().value.is_null());
    request(&mut s, "0", json!({"action":"automatic","on":true})).unwrap();
    let child_run = next_run(&mut s, &child);
    let issued = hold(&mut s, &first, true);
    assert_eq!(issued["in_flight"], 1);
    stage(
        &mut s,
        &child_run,
        json!({"action":"submit","evidence":"checked"}),
    );
    assert_eq!(
        s.finish_work(&child_run, false).unwrap().value["state"],
        "SUBMITTED"
    );
    assert_eq!(order(&mut s, &first)["state"], "LOCKED");
    assert!(s.next_work(None).unwrap().value.is_null());
    hold(&mut s, &first, false);
    assert_ne!(next_run(&mut s, &first), run);
}

fn proposal(s: &mut Store, text: &str, action: &str, name: &str, id: &Value) -> Value {
    let mut msg = message(&s.db, action);
    msg["text"] = json!(text);
    begin(&s.db, &msg).unwrap();
    launch(&s.db, action).unwrap();
    propose_order(s, action, name, id)
}

fn propose_order(s: &Store, action: &str, name: &str, id: &Value) -> Value {
    let args = if action == "automatic" {
        json!({"action":action,"project":name,"automatic":false})
    } else {
        json!({"action":action,"project":name,"order":id})
    };
    requests::tool(
        &s.db,
        &json!({"request_id":action,"actor":secretary_id(&s.db).unwrap(),"tool":"chat_order","args":args}),
    )
    .unwrap()
}

fn approve_review(s: &mut Store, p: &Value, q: &Value) {
    finish(
        &s.db,
        &json!({"request_id":q["effect"]["action"],"reason":"service_interrupted"}),
    )
    .unwrap();
    s.secretary(
        &json!({"action":"personal.decide","decision":"approve","id":p["request"],
        "revision":p["revision"],"review_id":q["review_id"]}),
    )
    .unwrap();
    let out = s
        .secretary(
            &json!({"action":"personal.perform","id":p["request"],"resume":false,"platform":{}}),
        )
        .unwrap()
        .value;
    assert_eq!(out["state"], "done", "{out}");
}

#[test]
fn v10_home_can_review_a_specific_running_order_despite_an_unrelated_no_change_clause() {
    let mut s = store();
    team(&mut s, PROJECT);
    other_order(&mut s);
    let id = root(&mut s, "天转小时");
    let untouched = root(&mut s, "另一个独立任务");
    let run = next_run(&mut s, &id);
    let p = proposal(&mut s, PAUSE, "hold", PROJECT, &id);
    assert_eq!(p["state"], "waiting", "{p}");
    let q = requests::get(&s.db, field(&p, "request").unwrap()).unwrap();
    assert_eq!(q["kind"], "plan");
    assert_eq!(q["effect"]["input"]["id"], id);
    assert_eq!(q["effect"]["impact"]["in_flight"], 1);
    assert_eq!(order(&mut s, &id)["hold"], false);
    approve_review(&mut s, &p, &q);
    assert_eq!(order(&mut s, &id)["hold"], true);
    assert_eq!(order(&mut s, &id)["run"], run);
    assert_eq!(order(&mut s, &untouched)["hold"], false);
    assert_eq!(board(&mut s)["stopped"], false);
    request(&mut s, "0", json!({"action":"automatic","on":false})).unwrap();
    let p = proposal(
        &mut s,
        "请恢复 Kestrel-b11e 的天转小时工单。",
        "release",
        PROJECT,
        &id,
    );
    assert_eq!(p["state"], "waiting", "{p}");
    let q = requests::get(&s.db, field(&p, "request").unwrap()).unwrap();
    assert_eq!(q["effect"]["impact"]["in_flight"], 1);
    assert_eq!(q["effect"]["impact"]["project_stopped"], true);
    assert!(!requests::plans::may_start_work(&q["effect"]));
    approve_review(&mut s, &p, &q);
    assert_eq!(order(&mut s, &id)["hold"], false);
    assert_eq!(order(&mut s, &id)["run"], run);
    assert_eq!(board(&mut s)["stopped"], true);
}

#[test]
fn v10_home_cannot_switch_to_another_order_or_pause_the_whole_project() {
    for action in ["hold", "automatic", "release"] {
        let mut s = store();
        team(&mut s, PROJECT);
        other_order(&mut s);
        let id = root(&mut s, "天转小时");
        let wrong = root(&mut s, "补文档");
        let run = next_run(&mut s, &id);
        let result = proposal(&mut s, PAUSE, action, PROJECT, &wrong);
        assert_ne!(result["state"], "waiting", "{result}");
        assert_eq!(order(&mut s, &id)["run"], run);
        assert_eq!(order(&mut s, &wrong)["hold"], false);
        assert_eq!(board(&mut s)["stopped"], false);
    }
}

#[test]
fn v10_negated_retracted_and_cross_project_pauses_do_not_open_a_review() {
    for (text, action, project) in [
        (PAUSE, "hold", OTHER),
        (
            "先暂停 Kestrel-b11e 那个天转小时的活。",
            "automatic",
            PROJECT,
        ),
        ("请不要暂停 Kestrel-b11e 天转小时。", "hold", PROJECT),
        ("Do not pause Kestrel-b11e task.", "hold", PROJECT),
        (
            "先暂停 Kestrel-b11e 那个天转小时的活，算了，先别办。",
            "hold",
            PROJECT,
        ),
        (
            "先停一下 Kestrel-b11e 那个天转小时的活。另一个项目继续，不要动它的进度。",
            "hold",
            PROJECT,
        ),
    ] {
        let mut s = store();
        team(&mut s, PROJECT);
        let id = root(&mut s, "天转小时");
        let other = other_order(&mut s);
        let run = next_run(&mut s, &id);
        let selected = if project == OTHER { &other } else { &id };
        let p = proposal(&mut s, text, action, project, selected);
        assert_ne!(p["state"], "waiting", "{text} {p}");
        assert_eq!(order(&mut s, &id)["run"], run);
        assert_eq!(order(&mut s, &id)["hold"], false);
        let b = s
            .work_request(OTHER, "0", &json!({"action":"list"}))
            .unwrap()
            .value;
        assert_eq!(b["orders"][0]["hold"], false);
        assert_eq!(b["stopped"], false);
    }
}

#[test]
fn v10_a_model_cannot_choose_between_two_matching_titles_or_replace_the_users_choice() {
    for switch in [false, true] {
        let mut s = store();
        team(&mut s, PROJECT);
        other_order(&mut s);
        let first = root(&mut s, "天转小时的代码");
        let second = root(&mut s, "天转小时的测试");
        let p = proposal(&mut s, PAUSE, "hold", PROJECT, &first);
        let q = requests::get(&s.db, field(&p, "request").unwrap()).unwrap();
        assert_eq!(q["kind"], "question", "{p}");
        assert_eq!(q["choices"].as_array().unwrap().len(), 2);
        finish(
            &s.db,
            &json!({"request_id":"hold","reason":"service_interrupted"}),
        )
        .unwrap();
        requests::decide(
            &s.db,
            &json!({"decision":"answer","choices":[2],"id":q["id"],"revision":p["revision"]}),
        )
        .unwrap();
        launch(&s.db, "hold").unwrap();
        let selected = if switch { &first } else { &second };
        let result = propose_order(&s, "hold", PROJECT, selected);
        if switch {
            assert_ne!(result["state"], "waiting", "{result}");
        } else {
            assert_eq!(result["state"], "waiting", "{result}");
            let plan = requests::get(&s.db, field(&result, "request").unwrap()).unwrap();
            assert_eq!(plan["kind"], "plan");
            assert_eq!(plan["effect"]["input"]["id"], second);
        }
        assert_eq!(order(&mut s, &first)["hold"], false);
        assert_eq!(order(&mut s, &second)["hold"], false);
    }
}

#[test]
fn v10_a_waiting_order_keeps_its_question_and_unrelated_locks() {
    let mut s = store();
    team(&mut s, PROJECT);
    let id = root(&mut s, "rounding");
    let run = next_run(&mut s, &id);
    stage(&mut s, &run, json!({"action":"wait","note":"Round up?"}));
    assert_eq!(
        s.finish_work(&run, false).unwrap().value["state"],
        "WAITING"
    );
    let waiting = order(&mut s, &id);
    assert!(waiting["question_id"].is_string());
    hold(&mut s, &id, true);
    let held = order(&mut s, &id);
    for key in [
        "question_id",
        "note",
        "state",
        "version",
        "meeting_waits",
        "owner",
    ] {
        assert_eq!(held[key], waiting[key], "{key}");
    }
    request(
        &mut s,
        "0",
        json!({"action":"answer","id":id,"question_id":held["question_id"],"note":"round down"}),
    )
    .unwrap();
    assert!(s.next_work(None).unwrap().value.is_null());
    hold(&mut s, &id, false);
    assert_ne!(next_run(&mut s, &id), run);
}

#[test]
fn v10_a_running_leader_can_still_ask_an_explicit_question_during_a_hold() {
    let mut s = store();
    team(&mut s, PROJECT);
    let id = root(&mut s, "rounding");
    let run = next_run(&mut s, &id);
    hold(&mut s, &id, true);
    stage(
        &mut s,
        &run,
        json!({"action":"wait","note":"Round up?","options":[]}),
    );
    assert_eq!(
        s.finish_work(&run, false).unwrap().value["state"],
        "WAITING"
    );
    let question = order(&mut s, &id)["question_id"].clone();
    assert!(question.is_string());
    hold(&mut s, &id, false);
    let p = Store::query_project(&s.db, PROJECT).unwrap().unwrap();
    let b = Board::load(&s.db, &p).unwrap();
    assert!(b.orders[0].reportable_question().is_some());
    assert_eq!(order(&mut s, &id)["question_id"], question);
}

#[test]
fn v10_root_hold_keeps_approval_drafts_and_cancelled_orders_protected() {
    let mut s = store();
    team(&mut s, PROJECT);
    let approval = request(
        &mut s,
        "0",
        json!({"action":"create","scope":"app","outcome":"proof",
        "acceptance":"checked","approval":true,"dispatch_intent":"hold"}),
    )
    .unwrap()["id"]
        .clone();
    assert!(request(&mut s, "0", json!({"action":"hold","id":approval})).is_err());
    assert!(request(&mut s, "8381", json!({"action":"release","id":approval})).is_err());
    hold(&mut s, &approval, false);
    assert_eq!(order(&mut s, &approval)["approval"], true);
    assert!(request(&mut s, "0", json!({"action":"release","id":approval})).is_err());
    assert!(s.next_work(None).unwrap().value.is_null());
    let draft = request(
        &mut s,
        "0",
        json!({"action":"create","scope":"app","outcome":"draft",
        "acceptance":"checked","dispatch_intent":"draft"}),
    )
    .unwrap()["id"]
        .clone();
    let cancelled = root(&mut s, "cancel me");
    let run = next_run(&mut s, &cancelled);
    hold(&mut s, &cancelled, true);
    stage(&mut s, &run, delegation());
    request(&mut s, "0", json!({"action":"cancel","id":cancelled})).unwrap();
    let closed = s.finish_work(&run, false).unwrap().value;
    assert_eq!(closed["state"], "CANCELLED");
    assert_eq!(closed["error"], "work_cancelled");
    for op in ["hold", "release"] {
        for id in [&draft, &cancelled] {
            assert!(request(&mut s, "0", json!({"action":op,"id":id})).is_err());
        }
    }
    assert_eq!(order(&mut s, &draft)["state"], "DRAFT");
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 3);
    assert!(s.next_work(None).unwrap().value.is_null());
}
