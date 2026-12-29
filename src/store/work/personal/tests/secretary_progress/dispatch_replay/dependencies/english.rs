use super::*;

fn scheduled(s: &mut Store, index: u64, project: &str, due: &str) -> Value {
    let proposal = propose(&s.db, "long", create(index, project));
    assert_eq!(proposal["state"], "waiting", "{proposal}");
    let waiting = stop(&s.db, "long");
    assert_eq!(waiting["manager_consultation"], proposal["request"]);
    let run = json!({"action":"personal.perform","id":proposal["request"],"resume":true,
        "platform":{"installed":["pi","codex"]}});
    send_manager(s, &run);
    let mut reply = json!({"action":"personal.manager_receipt","id":proposal["request"],
        "reply":{"outcome":format!("Report for {project}"),"schedule":due}});
    s.secretary(&reply).unwrap();
    assert_eq!(s.secretary(&reply).unwrap().value["replay"], true);
    reply["reply"]["schedule"] = json!("A different date");
    assert_eq!(
        s.secretary(&reply).unwrap_err().code(),
        "conflicting_manager_receipt"
    );
    let first = s.secretary(&run).unwrap().value;
    assert_eq!(first["result"]["item"], index);
    let replay = s.secretary(&run).unwrap().value;
    assert_eq!(replay["result"]["goal"], first["result"]["goal"]);
    assert!(replay["resume"].is_null());
    let order = field(&first["result"], "goal").unwrap();
    let brief = orders::leader_brief(&s.db, project, order)
        .unwrap()
        .unwrap();
    let manager = requests::get(&s.db, field(&proposal, "request").unwrap()).unwrap();
    assert_eq!(manager["effect"]["context"]["user"], brief["user"]);
    assert_eq!(brief["schedule"], due);
    brief
}

#[test]
fn v02_english_sentences_preserve_independent_deadlines_and_the_original_replies() {
    for reverse in [false, true] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", "Please assign export to project delta by Friday. Please assign import to project omega by Monday. Both teams must add verification notes.");
        let mut tasks = [
            (1, "delta", "Friday", "Monday"),
            (2, "omega", "Monday", "Friday"),
        ];
        if reverse {
            tasks.reverse();
        }
        for (n, (index, project, due, other)) in tasks.into_iter().enumerate() {
            if n > 0 {
                launch(&s.db, "long").unwrap();
            }
            let brief = scheduled(&mut s, index, project, due);
            let user = field(&brief, "user").unwrap();
            assert!(
                user.contains(due) && user.contains("verification notes"),
                "{brief}"
            );
            assert!(!user.contains(other), "{brief}");
        }
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
            ),
            2
        );
        for _ in 0..2 {
            let home = list(&s.db, &json!({})).unwrap();
            let row = &home["items"][0];
            assert_eq!(row["status"], "done");
            assert_eq!(row["earlier_dispatches"].as_array().map(Vec::len), Some(1));
            assert_eq!(
                row["earlier_dispatches"][0]["result"]["project"],
                tasks[0].1
            );
            assert_eq!(row["business"]["result"]["project"], tasks[1].1);
        }
    }
}

#[test]
fn v02_english_after_acceptance_attaches_to_the_later_assignment() {
    for timing in [
        "After acceptance",
        "After I accept it",
        "Once I accept the first",
        "Once I've accepted the first item",
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", &format!("Please assign export to project delta. {timing}, please assign import to project omega."));
        let early = propose(&s.db, "long", create(2, "omega"));
        assert_eq!(early["reason"], "dispatch_dependency_pending", "{early}");
        let first = next(&mut s, "long", create(1, "delta"));
        assert!(first["resume"].is_null());
        let brief = orders::leader_brief(&s.db, "delta", field(&first["result"], "goal").unwrap())
            .unwrap()
            .unwrap();
        assert!(!field(&brief, "user").unwrap().contains(timing));
        submit(&mut s);
        decide(&mut s, &first, "accept").unwrap();
        resume_once(&mut s);
        let order = &current(&s, "omega").orders[0].id;
        let last = orders::leader_brief(&s.db, "omega", order)
            .unwrap()
            .unwrap();
        assert!(field(&last, "user").unwrap().contains(timing));
    }
}

#[test]
fn v05_english_investigation_does_not_remove_an_independent_edit() {
    let mut s = store();
    projects(&mut s);
    ask(&s.db,"long","Please assign a read-only audit to project delta. Please assign an import fix to project omega.");
    let edit = |name: &str, item: u64| {
        json!({"action":"create","project":name,"item":item,
        "work_kind":"change","write_paths":["src"]})
    };
    let denied = propose(&s.db, "long", edit("delta", 1));
    assert_eq!(denied["state"], "blocked_by_turn_intent", "{denied}");
    let second = next(&mut s, "long", edit("omega", 2));
    assert_eq!(second["result"]["item"], 2);
    assert_eq!(current(&s, "omega").orders[0].write_paths, ["src"]);
    launch(&s.db, "long").unwrap();
    let first = next(&mut s, "long", create(1, "delta"));
    assert!(first["resume"].is_null());
    assert!(current(&s, "delta").orders[0].write_paths.is_empty());
}

#[test]
fn v05_english_examples_negation_and_local_steps_never_authorize_another_item() {
    for text in [
        "Please assign export to project delta. Do not assign import to project omega.",
        "Please assign export to project delta. Project omega already has this feature.",
        "Project omega already has this feature. Please assign export to project delta.",
        "Please assign export to project delta. Include the phrase “Please assign import to project omega. Then test.”",
        "Please assign export to project delta, e.g. project omega.",
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", text);
        let p=propose(&s.db,"long",create(1,"delta"));
        assert_eq!(p["state"],"waiting","{text}: {p}");
        assert_eq!(count(&s.db,"SELECT count(*) FROM dispatch_items"),1,"{text}");
        assert_eq!(count(&s.db,"SELECT count(*) FROM dispatch_actions"),0);
    }
}

#[test]
fn v03_revoked_manager_cannot_commit_a_late_second_assignment_or_reuse_its_reply() {
    let mut s = store();
    projects(&mut s);
    ask(&s.db, "long", "Please assign export to project delta. After acceptance, please assign import to project omega.");
    let first = next(&mut s, "long", create(1, "delta"));
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    let jobs = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(jobs["jobs"][0]["turn"]["request_id"], "long");
    launch(&s.db, "long").unwrap();
    let proposal = propose(&s.db, "long", create(2, "omega"));
    assert_eq!(
        stop(&s.db, "long")["manager_consultation"],
        proposal["request"]
    );
    let run = json!({"action":"personal.perform","id":proposal["request"],"resume":true,
        "platform":{"installed":["pi","codex"]}});
    send_manager(&mut s, &run);
    let response = advice_receipt(&run);
    s.secretary(&response).unwrap();
    director::replace_appointment(&s.db, None, &json!({})).unwrap();
    for _ in 0..2 {
        assert_eq!(s.secretary(&response).unwrap().value["replay"], true);
        assert!(s.secretary(&run).is_err());
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
        ),
        2
    );
    assert!(current(&s, "omega").orders.is_empty());
}

#[test]
fn v13_shared_decisions_reach_both_roots_but_local_or_quoted_ones_do_not_spread() {
    for (text,expected) in [
        ("Please assign export to project delta. Please assign import to project omega. Both teams must meet first, I will decide.", [true,true]),
        ("请给 delta 项目下单做导出。另给 omega 项目下单做导入。两项都先开会，由我决定。", [true,true]),
        ("Please assign export to project delta. Please assign import to project omega. Meet first, I will decide.", [false,true]),
        ("请给 delta 项目下单做导出，先开会，由我决定。另给 omega 项目下单做导入。", [true,false]),
        ("Please assign export to project delta. Please assign import to project omega. Both teams must document the phrase “Meet first, I will decide.”", [false,false]),
    ] {
        let mut s=store();
        projects(&mut s);
        ask(&s.db,"long",text);
        for (slot,project) in ["delta","omega"].into_iter().enumerate() {
            if slot>0 {launch(&s.db,"long").unwrap();}
            let result=next(&mut s,"long",create(slot as u64+1,project));
            assert_eq!(result["result"]["item"],slot+1,"{text}");
            let b=current(&s,project);
            assert_eq!(b.orders[0].meeting_first,expected[slot],"{text} {project}");
            assert_eq!(b.orders[0].meeting_decision,expected[slot],"{text} {project}");
        }
    }
}

#[test]
fn v05_reports_and_plural_objects_with_a_single_project_without_a_manager() {
    let mut unexpected = vec![];
    for (text, direct) in [
        ("Tests failed in project alpha.", false),
        ("Tests failed in alpha.", false),
        ("Unit tests failed in project alpha.", false),
        ("Regression tests are failing in alpha.", false),
        ("Tests are failing in project alpha.", false),
        ("Export works in project alpha.", false),
        ("Do not add tests for project alpha.", false),
        ("They said 'Add tests for alpha.'", false),
        ("Add tests for alpha.", true),
        ("Add tests for project alpha.", true),
        ("Update docs in the alpha project.", true),
        ("Repair export for project alpha.", true),
        ("修复 alpha 工程的登录问题。", true),
    ] {
        let mut s = store();
        team(&mut s, "alpha");
        ask(&s.db, "long", text);
        let p = propose(
            &s.db,
            "long",
            json!({"action":"create","project":"alpha",
            "work_kind":"change","write_paths":["src"],"outcome":"Login checks",
            "acceptance":"No regressions","scope":"login","verification":"Unit tests"}),
        );
        let dispatched =
            p["state"] == "waiting" && stop(&s.db, "long")["manager_consultation"].is_string();
        if dispatched != direct {
            unexpected.push((text, dispatched));
            continue;
        }
        if dispatched {
            let run = json!({"action":"personal.perform","id":p["request"],"resume":true});
            let done = s.secretary(&run).unwrap().value;
            assert!(done["result"]["goal"].is_string(), "{text}");
            assert_eq!(s.secretary(&run).unwrap().value["result"], done["result"]);
        }
        assert_eq!(
            current(&s, "alpha").orders.len(),
            usize::from(direct),
            "{text}"
        );
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
            ),
            0
        );
    }
    assert!(
        unexpected.is_empty(),
        "Unexpected dispatch choices {unexpected:?}"
    );
}

#[test]
fn v05_short_imperatives_match_each_resolved_project_with_or_without_the_article() {
    for text in [
        "Fix the login bug in delta. Stabilize the flaky tests for omega.",
        "Fix the login bug in the delta project. Stabilize the flaky tests for the omega project.",
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", text);
        for (item, project) in [(2, "omega"), (1, "delta")] {
            if item == 1 {
                launch(&s.db, "long").unwrap();
            }
            let done = next(
                &mut s,
                "long",
                json!({"action":"create","item":item,"project":project,
                "work_kind":"change","write_paths":["src"]}),
            );
            assert_eq!(done["result"]["item"], item, "{text}");
            assert_eq!(done["result"]["items"], 2, "{text}");
            assert_eq!(current(&s, project).orders.len(), 1);
        }
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'"
            ),
            0
        );
    }
}
