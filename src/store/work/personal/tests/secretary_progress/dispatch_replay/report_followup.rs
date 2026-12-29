use super::*;

const REPAIR: &str = "按刚才的报告修一下，连错五次锁十分钟，补个测试。";
const QUESTIONS: &[&str] = &[
    "Based on the last report, please give me a quick overview.",
    "Based on the last report, please list the remaining risks.",
    "Using the accepted report, please estimate the remaining effort.",
    "Based on that report, please outline the next steps.",
    "Using the accepted report, please provide a short digest.",
    "Based on the last report, please tell us what went wrong.",
    "按刚才的报告概括一下。",
    "按刚才的报告估算一下。",
    "根据这份排查报告，请归纳一下。",
    "根据这份报告梳理一下，再说说影响。",
    "请按照刚验收的调查报告大致测算一下。",
    "按刚才的报告简单整理一下。",
];

fn submitted(managed: bool) -> Store {
    let mut s = store();
    if managed {
        manager(&mut s, "delta");
    } else {
        team(&mut s, "delta");
    }
    second_team(&mut s, managed);
    dependencies::write(
        &mut s,
        "delta",
        json!({"action":"create","dispatch_intent":"execute","scope":"login",
               "outcome":"Review login","acceptance":"Report","work_kind":"read_only"}),
    )
    .unwrap();
    dependencies::submit(&mut s);
    s
}

fn perform(p: &Value) -> Value {
    json!({"action":"personal.perform","id":p["request"],"resume":true,
           "platform":{"installed":["pi","codex"]}})
}

fn answer(s: &Store, key: &str) {
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":key,"answer":"Reviewed."}),
    )
    .unwrap();
}

fn reviewed(managed: bool) -> Store {
    let mut s = submitted(managed);
    ask(&s.db, "accepted", "验收 delta 的排查报告。");
    let p = propose(
        &s.db,
        "accepted",
        json!({"action":"accept","project":"delta","note":"Report reviewed"}),
    );
    assert_eq!(p["state"], "waiting", "{p}");
    stop(&s.db, "accepted");
    assert_eq!(
        late(&mut s, field(&p, "request").unwrap())["state"],
        "executing"
    );
    let done = s.secretary(&perform(&p)).unwrap().value;
    assert_eq!(done["result"]["state"], "ACCEPTED", "{done}");
    launch(&s.db, "accepted").unwrap();
    answer(&s, "accepted");
    s
}

fn check(s: &Store, project: &str) {
    let receipt = call(
        &s.db,
        "chat_lookup",
        json!({"view":"reports","project":project}),
    );
    assert_eq!(receipt["state"], "verified", "{receipt}");
}

fn change(project: &str) -> Value {
    json!({"action":"create","project":project,"work_kind":"change",
           "write_paths":["src"],"scope":"Login","outcome":"Implement lockout",
           "acceptance":"Lock after five attempts","verification":"Test lockout"})
}

#[test]
fn requests_for_report_information_never_create_an_order_or_a_review() {
    let mut unexpected = vec![];
    for managed in [false, true] {
        for prompt in QUESTIONS {
            let s = reviewed(managed);
            ask(&s.db, "long", prompt);
            check(&s, "delta");
            let pending = count(&s.db, "SELECT count(*) FROM chat_requests");
            let p = propose(&s.db, "long", change("delta"));
            if p["state"] == "waiting" {
                let t = stop(&s.db, "long");
                unexpected.push((prompt, managed, t["manager_consultation"].is_string()));
                continue;
            }
            assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), pending);
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
            assert_eq!(current(&s, "delta").orders.len(), 1);
            assert!(
                !intent::report_instruction(&receipt(&s.db, "long").unwrap()),
                "{prompt}"
            );
        }
    }
    assert!(
        unexpected.is_empty(),
        "unexpected (request, managed, auto-dispatch): {unexpected:?}"
    );
}

#[test]
fn just_reviewed_report_plus_an_instruction_dispatches_once() {
    for managed in [false, true] {
        for prompt in [
            REPAIR,
            "根据这份排查报告调整一下，补充回归验证。",
            "Based on the last report, please resolve the defect and add a regression test.",
            "按刚才的报告改一下，补上估算逻辑的回归测试。",
            "Based on that report, please patch the risk overview page.",
        ] {
            let mut s = reviewed(managed);
            ask(&s.db, "long", prompt);
            check(&s, "delta");
            let p = propose(&s.db, "long", change("delta"));
            assert_eq!(p["state"], "waiting", "{p}");
            let t = stop(&s.db, "long");
            assert_eq!(t["manager_consultation"], p["request"], "{t}");
            let run = perform(&p);
            if managed {
                send_manager(&mut s, &run);
                s.secretary(&advice_receipt(&run)).unwrap();
            }
            let done = s.secretary(&run).unwrap().value;
            assert!(done["result"]["goal"].is_string(), "{done}");
            let again = s.secretary(&run).unwrap().value;
            assert_eq!(again["result"]["goal"], done["result"]["goal"]);
            assert_eq!(current(&s, "delta").orders.len(), 2);
            assert!(current(&s, "omega").orders.is_empty());
            assert_eq!(
                count(
                    &s.db,
                    "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'"
                ),
                1
            );
        }
    }
}

fn no_dispatch(s: &Store, project: &str) {
    let p = propose(&s.db, "long", change(project));
    if p["state"] == "waiting" {
        let t = stop(&s.db, "long");
        assert!(t["manager_consultation"].is_null(), "{t}");
        assert_eq!(
            requests::get(&s.db, field(&p, "request").unwrap()).unwrap()["state"],
            "pending"
        );
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
    assert_eq!(current(s, "delta").orders.len(), 1);
    assert!(current(s, "omega").orders.is_empty());
}

#[test]
fn report_reference_requires_both_the_review_and_a_new_read_of_that_report() {
    for managed in [false, true] {
        for case in [
            "submitted",
            "missing",
            "other-project",
            "other-read",
            "intervening",
        ] {
            let s = if case == "submitted" {
                submitted(managed)
            } else {
                reviewed(managed)
            };
            if case == "intervening" {
                ask(&s.db, "aside", "谢谢。");
                answer(&s, "aside");
            }
            ask(&s.db, "long", REPAIR);
            if case != "missing" {
                check(
                    &s,
                    if case == "other-read" {
                        "omega"
                    } else {
                        "delta"
                    },
                );
            }
            no_dispatch(
                &s,
                if case == "other-project" {
                    "omega"
                } else {
                    "delta"
                },
            );
        }
    }
}

#[test]
fn one_private_read_of_a_submission_does_not_authorize_manager_dispatch() {
    let s = submitted(true);
    let mut msg = message(&s.db, "long");
    msg["text"] = json!(REPAIR);
    reviewed_begin(&s.db, &msg).unwrap();
    launch(&s.db, "long").unwrap();
    let read = call(
        &s.db,
        "chat_lookup",
        json!({"view":"reports","project":"delta"}),
    );
    assert_eq!(read["state"], "waiting");
    let resumed = resume(&s.db, &read, json!({"decision":"once"}));
    assert_eq!(resumed["continuation"]["state"], "verified");
    no_dispatch(&s, "delta");
}

#[test]
fn a_report_reference_cannot_replace_an_instruction() {
    for prompt in [
        "按刚才的报告。",
        "按刚才的报告修一下吗？",
        "按刚才的报告分析一下，我只想听听思路。",
        "按刚才的报告说一下进度。",
        "按刚才的报告修一下，先别派工。",
        "按刚才的报告修一下，等我确认。",
        "请按刚才的报告别修。",
        "按刚才的报告解释一下。",
        "按刚才的报告咨询一下。",
        "按刚才的报告，我修一下。",
        "按刚才的报告修一下，别改代码。",
        "他说“按刚才的报告修一下”。",
        "请按刚才的报告，只讨论可行性。",
        "Based on the last report, please do not change it.",
    ] {
        let turn = json!({"source":"local_human_composer","prompt":prompt});
        assert!(!intent::report_instruction(&turn), "{prompt}");
    }
    for turn in [
        json!({"source":"local_human_composer","prompt":REPAIR,"dispatch_evidence":REPAIR}),
        json!({"source":"personal_message","prompt":REPAIR}),
        json!({"source":"local_human_composer","prompt":REPAIR,"continuation":{"text":"yes"}}),
    ] {
        assert!(!intent::report_instruction(&turn));
    }
}

#[test]
fn fresh_read_cannot_authorize_another_project_or_a_discussion() {
    for managed in [false, true] {
        let s = reviewed(managed);
        ask(&s.db, "long", "请按刚才的报告修一下，补个 omega 回归测试。");
        check(&s, "delta");
        no_dispatch(&s, "omega");
        for text in [
            "按刚才的报告修一下，另给 omega 一个任务。",
            "按刚才的报告帮我解释一下。",
            "他让我“按刚才的报告修一下”。",
        ] {
            let s = reviewed(managed);
            ask(&s.db, "long", text);
            check(&s, "delta");
            no_dispatch(&s, "delta");
        }
    }
}

#[test]
fn a_mismatched_report_or_another_session_cannot_authorize_writes() {
    for path in [
        "$.source.instance",
        "$.items[0].run",
        "$.items[0].version",
        "$.items[0].order_id",
        "$.input_version",
        "$.data_version",
        "session",
    ] {
        let mut s = reviewed(false);
        if path == "session" {
            let page = list(&s.db, &json!({})).unwrap();
            s.secretary(
                &json!({"action":"personal.revoke","to":page["peer"]["address"],
                                 "session":page["session"]}),
            )
            .unwrap();
        }
        ask(&s.db, "long", REPAIR);
        check(&s, "delta");
        if path != "session" {
            assert_eq!(
                s.db.execute(
                    "UPDATE chat_calls SET result=json_set(result,?,'different')
                 WHERE turn='long' AND tool='chat_lookup'",
                    [path]
                )
                .unwrap(),
                1
            );
        }
        no_dispatch(&s, "delta");
    }
}

#[test]
fn recheck_the_report_before_sending_and_before_creating_the_root() {
    for phase in ["leader", "manager", "return"] {
        let mut s = reviewed(phase != "leader");
        ask(&s.db, "long", REPAIR);
        check(&s, "delta");
        let p = propose(&s.db, "long", change("delta"));
        let t = stop(&s.db, "long");
        assert_eq!(t["manager_consultation"], p["request"], "{t}");
        let mut run = perform(&p);
        if phase == "manager" {
            let job = s.secretary(&run).unwrap().value;
            run["phase"] = json!("manager_check");
            run["manager_attempt"] = job["manager_job"]["attempt"].clone();
        } else if phase == "return" {
            send_manager(&mut s, &run);
            s.secretary(&advice_receipt(&run)).unwrap();
        }
        dependencies::write(
            &mut s,
            "delta",
            json!({"action":"create","scope":"Other","outcome":"Other",
                   "acceptance":"Other","dispatch_intent":"hold"}),
        )
        .unwrap();
        match phase {
            "manager" => {
                assert_eq!(
                    s.secretary(&run).unwrap_err().code(),
                    "manager_context_changed"
                );
                assert_eq!(
                    count(
                        &s.db,
                        "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
                    ),
                    0
                );
            }
            "return" => {
                let done = s.secretary(&run).unwrap().value;
                assert!(done["next_review"].is_string(), "{done}");
            }
            _ => assert_eq!(
                s.secretary(&run).unwrap_err().code(),
                "dispatch_context_changed"
            ),
        }
        assert_eq!(current(&s, "delta").orders.len(), 2);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM dispatch_actions WHERE action='root'"
            ),
            0
        );
    }
}
