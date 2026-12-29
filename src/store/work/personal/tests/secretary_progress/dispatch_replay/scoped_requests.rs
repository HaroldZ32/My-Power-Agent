//! V02/V05. A read or discussion about a second project is never a
//! deliverable, nor can it revoke a separate instruction to the first team.
use super::*;

mod completion_reports;

fn only_delta(text: &str) {
    let mut s = store();
    manager(&mut s, "delta");
    second_team(&mut s, true);
    ask(&s.db, "long", text);
    let goal = |project: &str| json!({"action":"create","project":project,"outcome":"Export"});
    let rejected = propose(&s.db, "long", goal("omega"));
    assert_ne!(rejected["state"], "waiting", "{text}: {rejected}");
    assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 0);
    let done = next(&mut s, "long", goal("delta"));
    assert!(done["result"]["goal"].is_string(), "{text}: {done}");
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 1);
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
    assert_eq!(current(&s, "delta").orders.len(), 1);
    assert!(current(&s, "omega").orders.is_empty());
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "done");
    let order = current(&s, "delta").orders[0].id.clone();
    let brief = orders::leader_brief(&s.db, "delta", &order)
        .unwrap()
        .unwrap();
    assert!(
        !brief["user"].as_str().unwrap().contains("omega"),
        "{brief}"
    );
}

#[test]
fn a_status_question_does_not_authorize_another_project() {
    for text in [
        "请给 delta 修复导出。omega 有哪些未处理工单？",
        "omega 进展如何？请给 delta 修复导出。",
        "请给 delta 修复导出。再看看 omega 的进度。",
        "只查一下 omega 项目状态，请给 delta 修复导出。",
        "Please check omega's status. Please fix export for delta.",
        "请介绍 omega 项目的架构，另外请给 delta 修复导出。",
        "What is the status of project omega? Please fix export for project delta.",
        "Please fix export for project delta. Can you tell me who owns project omega?",
        "Project omega already has this feature. Please fix export for project delta.",
    ] {
        only_delta(text);
    }
}

#[test]
fn asking_about_a_name_is_not_a_second_assignment() {
    for text in [
        "请给 delta 修复。omega 呢？",
        "omega 呢？请给 delta 修复。",
        "请给 delta 修复。omega 的进度呢？",
        "Please fix export for delta. What about omega?",
        "How many tickets are open on omega? Please fix export for delta.",
    ] {
        only_delta(text);
    }
}

#[test]
fn project_exclusions_before_and_after_a_task_stay_local() {
    for text in [
        "不要给 omega 派任务。请给 delta 修复导出。",
        "请给 delta 修复导出。不要给 omega 派任务。",
        "请给 delta 修复导出。omega 先别动。",
        "请给 delta 修复导出。omega 的进度呢？别给 omega 建单。",
        "Don't assign anything to omega. Please fix export for delta.",
        "Please fix export for delta. Don't touch omega.",
    ] {
        only_delta(text);
    }
}

#[test]
fn an_independent_discussion_does_not_veto_the_assignment() {
    for text in [
        "请给 delta 修复导出。omega 只讨论登录方案。",
        "omega 仅讨论方案；请给 delta 修复导出。",
        "请给 delta 修复导出。关于 omega 你有什么建议？",
        "请给 delta 修复导出。关于 omega 只给点建议。",
        "Please fix export for delta. Could you give me advice about omega?",
        "同事说“给 omega 修复导入”。请给 delta 修复导出。",
        "Please fix export for project delta. Only discuss the proposal for project omega.",
        "Should we change project omega? Please fix export for project delta.",
        "Please fix export for project delta. The boss said “Create a task for omega.”",
    ] {
        only_delta(text);
    }
}

#[test]
fn unaddressed_reservations_cannot_be_dropped_with_a_question() {
    for text in [
        "只讨论，给 delta 修复导出。omega 有哪些未处理工单？",
        "请给 delta 修复导出。omega 有哪些未处理工单？算了先别办。",
        "请给 delta 修复导出。omega 呢？别给 delta 建单。",
        "请给 delta 修复导出。omega 先别动。算了先别办。",
        "先不要给 delta 建单。omega 有哪些未处理工单？",
        "请给 delta 修复导出。omega 只讨论登录方案。两项都先别开工。",
        "delta 先讨论方案。请给 delta 修复导出。omega 有哪些未处理工单？",
        "只讨论 delta 和 omega 的登录方案。请给 delta 修复导出。",
        "请介绍 delta 的架构。omega 有哪些未处理工单？",
        "Only discuss the plans. Please fix export for project delta. Any suggestions for omega?",
    ] {
        let mut s = store();
        manager(&mut s, "delta");
        second_team(&mut s, true);
        ask(&s.db, "long", text);
        for name in ["delta", "omega"] {
            let args = json!({"action":"create","project":name,"dispatch":"execute"});
            let p = propose(&s.db, "long", args);
            assert_ne!(p["state"], "waiting", "{text}: {p}");
        }
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 0);
    }
}

#[test]
fn a_shared_instruction_survives_an_intervening_project_question() {
    let mut s = store();
    manager(&mut s, "delta");
    second_team(&mut s, true);
    another_team(&mut s, true, "sigma");
    let text = "请给 delta 修复导出。给 sigma 修复导入。omega 有哪些未处理工单？两边都先别开工。";
    ask(&s.db, "long", text);
    for (slot, name) in ["delta", "sigma"].into_iter().enumerate() {
        if slot > 0 {
            launch(&s.db, "long").unwrap();
        }
        let done = next(&mut s, "long", json!({"action":"create","project":name}));
        assert_eq!(done["result"]["execution"], "hold", "{done}");
        assert_eq!(done["result"]["item"], slot + 1);
        assert_eq!(done["result"]["items"], 2);
        let order = current(&s, name).orders[0].id.clone();
        let brief = orders::leader_brief(&s.db, name, &order).unwrap().unwrap();
        let user = field(&brief, "user").unwrap();
        assert!(
            user.contains("先别开工") && !user.contains("omega"),
            "{brief}"
        );
    }
    assert!(current(&s, "omega").orders.is_empty());
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 2);
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
}

#[test]
fn a_local_question_cannot_change_the_other_teams_read_only_review() {
    let mut s = store();
    manager(&mut s, "delta");
    second_team(&mut s, false);
    let text = "请调查 delta 导出失败的原因，别改文件。omega 只讨论登录方案。";
    ask(&s.db, "long", text);
    let mut args = json!({"action":"create","project":"delta","work_kind":"change"});
    let denied = propose(&s.db, "long", args.clone());
    assert_eq!(denied["state"], "blocked_by_turn_intent", "{denied}");
    args["work_kind"] = json!("read_only");
    let done = next(&mut s, "long", args);
    assert!(done["result"]["goal"].is_string(), "{done}");
    assert!(current(&s, "delta").orders[0].write_paths.is_empty());
    assert!(current(&s, "omega").orders.is_empty());
    let turn = receipt(&s.db, "long").unwrap();
    assert_eq!(turn["text"], text);
    assert_eq!(turn["prompt"], text);
}

#[test]
fn a_direct_leader_gets_only_the_work_in_a_mixed_turn() {
    let mut s = store();
    team(&mut s, "delta");
    second_team(&mut s, false);
    let text = "omega 只讨论登录方案。请给 delta 修复导出？";
    let done = delegate(
        &mut s,
        text,
        json!({"action":"create","project":"delta","outcome":"Export"}),
    );
    assert!(done["result"]["goal"].is_string(), "{done}");
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
        ),
        0
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 1);
    assert_eq!(current(&s, "delta").orders.len(), 1);
    assert!(current(&s, "omega").orders.is_empty());
}

#[test]
fn question_marks_alone_do_not_cancel_polite_assignments() {
    let mut s = store();
    manager(&mut s, "delta");
    second_team(&mut s, true);
    let text = "麻烦帮我给 delta 修复导出？Could you please fix import for omega?";
    ask(&s.db, "long", text);
    for (slot, name) in ["delta", "omega"].into_iter().enumerate() {
        if slot > 0 {
            launch(&s.db, "long").unwrap();
        }
        let done = next(&mut s, "long", json!({"action":"create","project":name}));
        assert_eq!(done["result"]["item"], slot + 1);
        assert_eq!(done["result"]["items"], 2);
    }
}

#[test]
fn a_negated_request_cannot_borrow_the_other_projects_authority() {
    for text in [
        "请给 delta 创建导出目标。omega 项目请不要修复登录问题。",
        "omega 项目请不要修复登录问题。请给 delta 创建导出目标。",
        "请给 delta 修复导出。请别为 omega 新增登录入口。",
        "请给 delta 修复导出。omega 的登录暂时不用修复。",
        "Please fix export for delta. Please don't fix sign-in for omega.",
        "Please do not implement sign-in for omega. Please fix export for delta.",
        "Please don’t refactor omega. Please fix tests that don't pass in delta.",
        "请给 delta 修复导出。omega 请别重排登录页面。",
        "请给 delta 修复导出。请勿在 omega 工程启用登录组件。",
        "请给 delta 增加请勿打扰选项。omega 请别新增选项。",
        "请给 delta 申请别名。omega 项目请勿申请别名。",
        "For omega please do not implement login. Please fix export for delta.",
    ] {
        only_delta(text);
    }
}

#[test]
fn a_negated_request_never_starts_a_manager_consultation() {
    for text in [
        "delta 项目请不要修复登录问题。",
        "请勿给 delta 实现登录。",
        "Please do not implement sign-in for delta.",
        "Please don't fix login for delta.",
        "Please do not implement sign-in.",
        "Please don’t fix login.",
        "请别重排登录页面。",
        "请不要修复登录问题。",
    ] {
        let mut s = store();
        manager(&mut s, "delta");
        ask(&s.db, "long", text);
        let args =
            json!({"action":"create","project":"delta","dispatch":"execute","outcome":"Sign in"});
        let reply = propose(&s.db, "long", args);
        assert_ne!(reply["state"], "waiting", "{text}: {reply}");
        assert_eq!(
            count(&s.db, "SELECT count(*) FROM chat_requests"),
            0,
            "{text}"
        );
        assert_eq!(
            count(&s.db, "SELECT count(*) FROM dispatch_items"),
            0,
            "{text}"
        );
        assert!(current(&s, "delta").orders.is_empty());
    }
}
