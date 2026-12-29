use super::*;

const ZH: &str = "请分别给 delta 项目下单做导出。另给 delta 项目下单补文档。";
const EN: &str = "Please separately assign export to project delta. Also assign documentation to project delta. ";

#[test]
fn v10_accepting_a_different_item_cannot_wake_the_numbered_assignment() {
    for (text, required) in [
        (format!("{ZH}第一项验收后再给 omega 项目下单做导入。"), 1),
        (
            format!("{EN}After I accept the first, please assign import to project omega."),
            1,
        ),
        (format!("{ZH}第2项验收后，再给 omega 项目下单做导入。"), 2),
        (
            format!("{EN}Once I accept the second item, please assign import to project omega."),
            2,
        ),
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", &text);
        let early = propose(&s.db, "long", create(3, "omega"));
        assert_eq!(
            early["reason"], "dispatch_dependency_pending",
            "{text} {early}"
        );
        let other = next(&mut s, "long", create(3 - required, "delta"));
        assert_eq!(other["result"]["items"], 3);
        launch(&s.db, "long").unwrap();
        let parent = next(&mut s, "long", create(required, "delta"));
        assert!(parent["resume"].is_null());
        submit(&mut s);
        submit(&mut s);
        decide(&mut s, &other, "accept").unwrap();
        recovery::recover_pending(&s.db).unwrap();
        assert_eq!(
            recovery::tick(&s.db, now_ms()).unwrap()["jobs"],
            json!([]),
            "{text}"
        );
        let turn = receipt(&s.db, "long").unwrap();
        assert_eq!(turn["dispatch_wait"][0]["order"], parent["result"]["goal"]);
        assert_eq!(turn["dispatch_wait"][0]["after"], required);
        assert!(current(&s, "omega").orders.is_empty());
        decide(&mut s, &parent, "accept").unwrap();
        recovery::recover_pending(&s.db).unwrap();
        let jobs = recovery::tick(&s.db, now_ms()).unwrap();
        assert_eq!(
            jobs["jobs"][0]["turn"]["continuation"]["dispatch_ready"]["item"],
            3
        );
        launch(&s.db, "long").unwrap();
        let last = next(&mut s, "long", create(3, "omega"));
        assert!(last["resume"].is_null());
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 3);
        assert_eq!(current(&s, "omega").orders.len(), 1);
    }
}

#[test]
fn v02_sequence_within_a_list_entry_cannot_block_an_independent_sibling() {
    for text in [
        "请给 delta 项目分别安排两项独立任务：修复导出然后测试；补文档。",
        "请给 delta 项目分别安排两项独立任务：补文档；修复导出然后测试。",
        "请给 delta 项目分别安排两项独立任务：补文档；说明“第一项验收后”的含义。",
        "请给 delta 项目分别安排两项独立任务：补文档；修复导出，不用等第一项验收后再做。",
        "Please assign two independent tasks to project delta: fix export then test it; update docs.",
        "Please assign two independent tasks to project delta: fix export; update docs after the first draft.",
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", text);
        let second = next(&mut s, "long", create(2, "delta"));
        assert_eq!(second["result"]["items"], 2);
        launch(&s.db, "long").unwrap();
        let first = next(&mut s, "long", create(1, "delta"));
        assert!(first["resume"].is_null());
        let board = current(&s, "delta");
        assert_eq!(board.orders.len(), 2, "{text}");
        assert!(board.orders.iter().all(|order| order.depends_on.is_empty()));
        submit(&mut s);
        submit(&mut s);
    }
}

#[test]
fn v10_invalid_or_ambiguous_references_ask_without_a_manager_call() {
    for text in [
        format!("{ZH}第三项验收后再给 omega 项目下单做导入。"),
        format!("{ZH}第0项验收后再给 omega 项目下单做导入。"),
        format!("{ZH}第99项验收后再给 omega 项目下单做导入。"),
        format!("{ZH}第一项和第二项验收后再给 omega 项目下单做导入。"),
        format!("{EN}After I accept the fourth, please assign import to project omega."),
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", &text);
        let p = propose(&s.db, "long", create(3, "omega"));
        assert_eq!(p["state"], "waiting", "{text} {p}");
        let q = requests::get(&s.db, field(&p, "request").unwrap()).unwrap();
        assert_eq!(q["kind"], "question", "{text}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        assert!(current(&s, "omega").orders.is_empty());
        assert_eq!(q["allow_text"], false);
        let resumed = resume(&s.db, &p, json!({"decision":"answer","choices":[1]}));
        assert_eq!(
            resumed["continuation"]["selected_option"]["dependency_for"],
            3
        );
        let early = propose(&s.db, "long", create(3, "omega"));
        assert_eq!(early["reason"], "dispatch_dependency_pending", "{early}");
        let first = next(&mut s, "long", create(1, "delta"));
        launch(&s.db, "long").unwrap();
        let other = next(&mut s, "long", create(2, "delta"));
        assert!(other["resume"].is_null());
        let turn = receipt(&s.db, "long").unwrap();
        assert_eq!(turn["dispatch_wait"][0]["order"], first["result"]["goal"]);
        submit(&mut s);
        decide(&mut s, &first, "accept").unwrap();
        recovery::recover_pending(&s.db).unwrap();
        let jobs = recovery::tick(&s.db, now_ms()).unwrap();
        assert_eq!(
            jobs["jobs"][0]["turn"]["continuation"]["dispatch_ready"]["item"],
            3
        );
        launch(&s.db, "long").unwrap();
        let last = next(&mut s, "long", create(3, "omega"));
        assert!(last["resume"].is_null());
        let brief = orders::leader_brief(&s.db, "omega", field(&last["result"], "goal").unwrap())
            .unwrap()
            .unwrap();
        assert!(field(&brief, "user")
            .unwrap()
            .contains("selected item 1 as the prerequisite"));
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 3);
    }
}

#[test]
fn v10_list_entry_links_and_explicit_shared_sequence_survive_dispatch() {
    for (text, middle_link, parent) in [
        (
            "请给 delta 项目分别安排三项独立任务：修复导出；补文档；第一项验收后开发导入。",
            false,
            0,
        ),
        (
            "请给 delta 项目分别按顺序安排三项任务：修复导出；补文档；开发导入。",
            true,
            1,
        ),
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", text);
        assert_eq!(
            propose(&s.db, "long", create(3, "delta"))["reason"],
            "dispatch_dependency_pending",
            "{text}"
        );
        for item in 1..=3 {
            if item > 1 {
                launch(&s.db, "long").unwrap();
            }
            let root = next(&mut s, "long", create(item, "delta"));
            assert_eq!(root["result"]["items"], 3);
        }
        let b = current(&s, "delta");
        assert_eq!(b.orders[1].depends_on.is_empty(), !middle_link);
        assert_eq!(b.orders[2].depends_on, [b.orders[parent].id.clone()]);
    }
}

#[test]
fn v10_clarifying_after_both_previous_dispatches_arms_one_durable_wake() {
    let mut s = store();
    projects(&mut s);
    ask(
        &s.db,
        "long",
        &format!("{ZH}第9项验收后再给 omega 项目下单做导入。"),
    );
    let first = next(&mut s, "long", create(1, "delta"));
    launch(&s.db, "long").unwrap();
    let second = next(&mut s, "long", create(2, "delta"));
    launch(&s.db, "long").unwrap();
    let p = propose(&s.db, "long", create(3, "omega"));
    let waiting = stop(&s.db, "long");
    assert_eq!(waiting["status"], "waiting");
    let correction = json!({"action":"personal.decide","id":p["request"],"revision":p["revision"],"decision":"answer","choices":[2]});
    s.db.execute_batch(
        "CREATE TEMP TRIGGER lose_selection BEFORE INSERT ON order_events
          WHEN NEW.kind='dispatch_dependency' BEGIN SELECT RAISE(ABORT,'power loss'); END;",
    )
    .unwrap();
    assert!(s.secretary(&correction).is_err());
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "waiting");
    assert_eq!(
        requests::get(&s.db, field(&p, "request").unwrap()).unwrap()["state"],
        "pending"
    );
    s.db.execute_batch("DROP TRIGGER lose_selection").unwrap();
    let answer = s.secretary(&correction).unwrap().value;
    assert!(answer["resume"].is_null());
    assert_eq!(s.secretary(&correction).unwrap().value["replay"], true);
    let parked = receipt(&s.db, "long").unwrap();
    assert_eq!(
        parked["dispatch_wait"][0]["order"],
        second["result"]["goal"]
    );
    assert_eq!(parked["business"], waiting["business"]);
    assert_eq!(parked["status"], "done");
    submit(&mut s);
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    decide(&mut s, &second, "accept").unwrap();
    recovery::recover_pending(&s.db).unwrap();
    recovery::recover_pending(&s.db).unwrap();
    let jobs = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(
        jobs["jobs"][0]["turn"]["continuation"]["dispatch_ready"]["item"],
        3
    );
    assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    launch(&s.db, "long").unwrap();
    let last = next(&mut s, "long", create(3, "omega"));
    assert!(last["resume"].is_null());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 3);
}
