//! Completion reports are part of the requested delivery to each team.
use super::*;

fn projects() -> (Store, [String; 2]) {
    let mut s = store();
    let names = ["pine", "bay"].map(|label| format!("{label}-{}", mint_random_hex(3).unwrap()));
    manager(&mut s, &names[0]);
    another_team(&mut s, true, &names[1]);
    (s, names)
}

fn instruction([first, second]: &[String; 2], report: &str, limit: &str) -> String {
    format!(
        "请让两个项目各自开工，不需要互相等待。\
         {first} 的 jobs.py 里，创建作业时想让用户单独选队列和区域，未填写时沿用默认设置，保留旧调用。\
         {second} 的 length.py 帮我加一个 centimeters(m)，小数和零都要算对，原接口保持不动。\
         两边都补单测，{report}。{limit}。"
    )
}

fn goal(project: &str) -> Value {
    json!({"action":"create","project":project,"work_kind":"change","dispatch":"execute"})
}

fn briefs(s: &Store, project: &str) -> [String; 2] {
    let board = current(s, project);
    assert_eq!(board.orders.len(), 1);
    let root = &board.orders[0];
    assert_eq!(root.state, "READY");
    let manager =
        s.db.query_row(
            "SELECT body->>'$.effect.context.user' FROM chat_requests
         WHERE decision->>'decision'='manager_advice' AND body->>'$.effect.target.project'=?",
            [project],
            |row| row.get(0),
        )
        .unwrap();
    let brief = orders::leader_brief(&s.db, project, &root.id)
        .unwrap()
        .unwrap();
    [manager, field(&brief, "user").unwrap().to_owned()]
}

fn automatic(report: &str, limit: &str) {
    let (mut s, names) = projects();
    ask(&s.db, "long", &instruction(&names, report, limit));
    let private = [
        ["jobs.py", "队列和区域", "保留旧调用"],
        ["length.py", "centimeters(m)", "小数和零"],
    ];
    for (i, project) in names.iter().enumerate() {
        if i > 0 {
            launch(&s.db, "long").unwrap();
        }
        let done = next(&mut s, "long", goal(project));
        assert!(
            done["next_review"].is_null(),
            "unexpected review for {project} after {report}"
        );
        assert_eq!(done["result"]["items"], 2);
        assert_eq!(done["result"]["item"], i + 1);
        for text in briefs(&s, project) {
            for own in private[i]
                .into_iter()
                .chain(["补单测", report])
                .chain(limit.split('，'))
            {
                assert!(text.contains(own), "missing {own} in {text}");
            }
            for other in private[1 - i].into_iter().chain([names[1 - i].as_str()]) {
                assert!(!text.contains(other), "other project in {text}");
            }
        }
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM chat_requests WHERE state='pending'"
        ),
        0
    );
}

#[test]
fn a_report_after_testing_needs_no_additional_review() {
    automatic(
        "跑完分别告诉我做了哪些调整、测得怎么样",
        "仅限本地，先别发布",
    );
    automatic("测试完成后各自汇报测试结果如何", "先不要发布，只在本地修改");
}

#[test]
fn the_publication_limit_travels_with_the_shared_local_boundary() {
    automatic("测完给我汇报结果", "只在本地执行，先别发布");
    automatic("做完汇报测试结果", "只在本地改和验证，别推送或发布");
}

#[test]
fn v28_local_results_with_a_coordinated_publication_limit() {
    automatic("测完分别汇报", "我只需要本地结果，别推送或发布");
    // A positive delegation can leave the turn open. The external action
    // must still be blocked independently, including a retry.
    let turn = json!({"source":"local_human_composer",
        "prompt":"给 pine 创建目标，只要本地成果，先别推送和发布。"});
    assert!(intent::check_turn_allows_write_proposal(&turn).is_none());
    for (tool, action) in [
        ("chat_goal", "publish"),
        ("chat_order", "publish"),
        ("chat_delivery", "publish"),
        ("chat_delivery", "retry"),
    ] {
        assert_eq!(
            intent::check_turn_allows_tool_proposal(
                &turn,
                tool,
                &json!({"action":action, "method":"git"}),
                Some("pine")
            ),
            Some(intent::TurnDisposition::ExplicitHold),
        );
    }
}

#[test]
fn v28_preserving_a_function_is_local_to_its_own_assignment() {
    let only = "已有的 meters(cm) 别动。";
    let turn = json!({"source":"local_human_composer","prompt":only,"dispatch_evidence":only});
    assert_eq!(
        intent::check_turn_allows_tool_proposal(&turn, "chat_goal", &goal("pine"), Some("pine")),
        Some(intent::TurnDisposition::ExplicitHold)
    );
    for tail in [
        "仅限本地，先别发布",
        "只要本地结果，不要发布或推送",
        "各自汇报结果",
    ] {
        let (mut s, names) = projects();
        let [a, b] = &names;
        let text = format!(
            "麻烦让两个团队同时开工。{a} 的 jobs.py 增加可选队列。\
             {b} 的 length.py 请增加反向换算，已有的 meters(cm) 别动。\
             两边都补单测并跑过，各自做好就汇报。{tail}。"
        );
        ask(&s.db, "long", &text);
        for (i, project) in names.iter().enumerate() {
            if i > 0 {
                launch(&s.db, "long").unwrap();
            }
            let done = next(&mut s, "long", goal(project));
            assert!(done["next_review"].is_null());
            assert_eq!(done["result"]["items"], 2);
            for brief in briefs(&s, project) {
                assert_eq!(brief.contains("已有的 meters(cm) 别动"), i == 1);
                assert_eq!(brief.contains("jobs.py"), i == 0);
                assert_eq!(brief.contains("length.py"), i == 1);
                for shared in tail.split('，') {
                    assert!(brief.contains(shared), "{brief}");
                }
            }
        }
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_requests WHERE state='pending'"
            ),
            0
        );
    }
}

#[test]
fn a_shared_limit_cannot_forward_a_private_note_or_example() {
    for tail in [
        "先别发布 internal.md",
        "先别发布「internal.md」",
        "先别发布，旧样例在 internal.md",
    ] {
        let (mut s, names) = projects();
        let text = instruction(&names, "测完汇报结果", &format!("仅限本地，{tail}"));
        ask(&s.db, "long", &text);
        next(&mut s, "long", goal(&names[0]));
        for text in briefs(&s, &names[0]) {
            assert!(text.contains("仅限本地"));
            assert!(!text.contains("internal.md"), "{text}");
        }
    }
}

#[test]
fn a_report_does_not_override_review_or_an_independent_question() {
    for (report, limit) in [
        ("跑完各自告诉我测试结果如何", "先给我审核，批准后再办"),
        ("测完先给我确认再告诉我测得怎么样", "只在本地做"),
        ("完成后汇报测试结果如何", "这个改法的成本怎么样"),
        ("做完告诉我成本和测试结果如何", "仅限本地"),
        ("各自告诉我目前的测试结果如何", "仅限本地"),
    ] {
        let (mut s, names) = projects();
        ask(&s.db, "long", &instruction(&names, report, limit));
        let pending = next(&mut s, "long", goal(&names[0]));
        assert!(pending["next_review"].is_string(), "{report} / {limit}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
    }
}

#[test]
fn a_discussion_or_retraction_is_still_blocked_before_the_manager() {
    for (prefix, suffix) in [("仅讨论，", ""), ("", "算了先别办。")] {
        let (s, names) = projects();
        let task = instruction(&names, "测完分别告诉我测得怎么样", "只在本地做，暂不发布");
        ask(&s.db, "long", &format!("{prefix}{task}{suffix}"));
        for name in names {
            let proposal = propose(&s.db, "long", goal(&name));
            assert_ne!(proposal["state"], "waiting");
        }
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
    }
}

#[test]
fn requesting_only_a_report_cannot_authorize_changes() {
    let (mut s, [first, second]) = projects();
    let text = format!(
        "{first} 的 jobs.py 有单测。{second} 的 length.py 也有单测。两边测完请汇报测试结果如何。"
    );
    ask(&s.db, "long", &text);
    let pending = next(&mut s, "long", goal(&first));
    assert!(pending["next_review"].is_string());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
}

fn local_job([first, second]: &[String; 2], limits: &str) -> String {
    format!(
        "请让两个项目各自开工。{first} 录入作业时需要能选队列。\
         {second} 帮我加个长度换算。两边都补单测，测完各自汇报测试结果如何。{limits}"
    )
}

#[test]
fn publication_is_distinct_from_starting_the_work() {
    let (mut s, names) = projects();
    ask(&s.db, "long", &local_job(&names, "只在本地做，先别发布。"));
    for (i, project) in names.iter().enumerate() {
        if i > 0 {
            launch(&s.db, "long").unwrap();
        }
        let done = next(&mut s, "long", goal(project));
        assert!(done["next_review"].is_null());
        for text in briefs(&s, project) {
            assert!(text.contains("只在本地做") && text.contains("先别发布"));
        }
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
}

#[test]
fn local_delivery_limits_keep_their_scope_at_sentence_boundaries() {
    for (before, after) in [
        ("Local only", "do not publish"),
        ("Work locally only", "don't publish"),
        ("Keep it local", "先别发布"),
        ("先别发布", "Keep it local"),
        ("仅限本地", "先不发布"),
        ("仅限本地", "不发布"),
    ] {
        let (mut s, names) = projects();
        let [first, second] = &names;
        let text = format!(
            "Please fix spacing in project {first}. Please correct headers in project {second}. \
             Both teams should add tests and report the results. {before}, {after}."
        );
        ask(&s.db, "long", &text);
        for (i, project) in names.iter().enumerate() {
            if i > 0 {
                launch(&s.db, "long").unwrap();
            }
            let done = next(&mut s, "long", goal(project));
            assert!(done["next_review"].is_null(), "{text}");
            for brief in briefs(&s, project) {
                assert!(brief.contains(before) && brief.contains(after), "{brief}");
            }
        }
        let turn = receipt(&s.db, "long").unwrap();
        for tool in ["chat_delivery", "chat_order", "chat_goal"] {
            assert_eq!(
                intent::check_turn_allows_tool_proposal(
                    &turn,
                    tool,
                    &json!({"action":"publish", "method":"git"}),
                    Some(first)
                ),
                Some(intent::TurnDisposition::ExplicitHold),
                "{text}"
            );
        }
    }
}

#[test]
fn a_local_assignment_never_permits_publication_or_overrides_personal_review() {
    let (mut s, names) = projects();
    let text = local_job(&names, "仅限本地，先别发布");
    let turn = json!({"source":"local_human_composer","prompt":text,"dispatch_evidence":text});
    let check =
        |tool, args| intent::check_turn_allows_tool_proposal(&turn, tool, &args, Some(&names[0]));
    assert_eq!(check("chat_goal", goal(&names[0])), None);
    for tool in ["chat_delivery", "chat_order", "chat_goal"] {
        assert_eq!(
            check(tool, json!({"action":"publish"})),
            Some(intent::TurnDisposition::ExplicitHold)
        );
    }
    ask(&s.db, "long", &format!("先给我审核，批准后再办。{text}"));
    let result = next(&mut s, "long", goal(&names[0]));
    assert!(result["next_review"].is_string());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
}

#[test]
fn an_order_hold_or_another_reservation_keeps_its_scope() {
    for limits in [
        "只要本地结果，别推送或发布这张工单",
        "只要本地结果，别推送或发布，先别开工",
        "已有的 meters(cm) 别动，暂时别改",
        "已有的文件别动，只要本地结果，别推送或发布",
        "已有的工程别动，仅限本地，先别发布",
        "已有的 meters(cm) 和其他文件别动，仅限本地，先别发布",
        "已有的 meters(cm) 别动，别推送或发布",
        "仅限本地，先别发布这张工单",
        "只在本地做，不要发布草稿",
        "只在本地做，先别发布，先别开工",
        "只在本地做，先别发布，暂时别改",
        "只在本地做，先别发布，先别办",
        "先别发布",
    ] {
        let (s, names) = projects();
        ask(&s.db, "long", &local_job(&names, limits));
        for name in names {
            let p = propose(&s.db, "long", goal(&name));
            assert_eq!(p["state"], "blocked_by_turn_intent", "{limits}");
        }
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
    }
}

fn secretary_input(s: &Store, text: &str) -> Value {
    let mut request = message(&s.db, "long");
    request["text"] = json!(text);
    begin(&s.db, &request).unwrap();
    launch(&s.db, "long").unwrap()
}

#[test]
fn v28_local_change_and_verification_with_a_usage_report() {
    let (mut s, [project, _]) = projects();
    let text = format!(
        "我想让 {project} 的调用方自己选运行方式。请交给团队在这个项目里把 factory.py 的 spawn 改好：\
         原来只传名字的用法和结果保持不变，也能单独指定 harness、单独指定 model，\
         或者两项一起指定，没指定的那项沿用原来的默认值。把这几种用法都补进测试并实际跑一遍，\
         做完告诉我怎么调用、测试过没过。只在本地改和验证，别推送或发布。"
    );
    let turn = secretary_input(&s, &text);
    assert_eq!(turn["turn_intent"]["may_propose_local_goal"], true);
    assert_eq!(turn["turn_intent"]["blocks_write"], true);
    assert!(!intent::turn_holds_execution(&turn));
    let done = next(&mut s, "long", goal(&project));
    assert!(done["next_review"].is_null(), "{done}");
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
    for brief in briefs(&s, &project) {
        assert!(brief.contains(&text), "{brief}");
    }
}

#[test]
fn local_delivery_limits_apply_in_either_order_to_one_assignment() {
    for limits in [
        "仅在本地修改并测试，不要发布和推送",
        "先别发布，只在本地修改",
        "别推送或发布，只在本地改和验证",
        "Local only, do not publish",
    ] {
        let (mut s, [project, _]) = projects();
        let text =
            format!("请把 {project} 的导出格式修好，补上测试，跑完汇报测试结果如何。{limits}。");
        ask(&s.db, "long", &text);
        let done = next(&mut s, "long", goal(&project));
        assert!(done["next_review"].is_null(), "{text}");
        for brief in briefs(&s, &project) {
            assert!(brief.contains(limits), "{brief}");
        }
    }
}

#[test]
fn local_delivery_never_cancels_a_retraction() {
    for tail in [
        "算了先别办。只在本地改和验证，别推送或发布。",
        "只在本地改和验证，别推送或发布。算了先别办。",
    ] {
        let (s, [project, _]) = projects();
        let text = format!("请给 {project} 创建导出目标。{tail}");
        let turn = secretary_input(&s, &text);
        assert_ne!(
            turn["turn_intent"]["may_propose_local_goal"], true,
            "{tail}"
        );
        let proposal = propose(&s.db, "long", goal(&project));
        assert_eq!(proposal["state"], "blocked_by_turn_intent", "{tail}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
    }
}

#[test]
fn local_work_still_obeys_explicit_start_restrictions() {
    for hold in [
        "请勿开工",
        "先别开始",
        "请先不要启动",
        "暂不执行",
        "Please don’t start",
        "Do not begin work",
    ] {
        for order in [true, false] {
            let (s, [project, _]) = projects();
            let local = "只在本地改和验证，别推送或发布。";
            let request = format!("请给 {project} 修复导出。");
            let text = if order {
                format!("{request}{hold}。{local}")
            } else {
                format!("{request}{local}{hold}。")
            };
            let sent = secretary_input(&s, &text);
            let forced = propose(&s.db, "long", goal(&project));
            assert_eq!(
                forced["state"], "blocked_by_turn_intent",
                "{text}: {forced}"
            );
            assert!(intent::turn_holds_execution(&sent), "{text}");
            assert_ne!(sent["turn_intent"]["may_propose_local_goal"], true);
            assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
            assert!(current(&s, &project).orders.is_empty());
        }
    }
}

#[test]
fn a_prohibition_on_starting_does_not_authorize_an_order() {
    for text in [
        "请勿开工。",
        "先别开始。",
        "暂不执行。",
        "Please don’t start.",
        "Do not begin work.",
    ] {
        let (s, [project, _]) = projects();
        ask(&s.db, "long", text);
        let prompt = json!({"project":project,"action":"create","work_kind":"change"});
        let reply = propose(&s.db, "long", prompt);
        assert_ne!(reply["state"], "waiting", "{text}: {reply}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
        assert!(current(&s, &project).orders.is_empty());
    }
}

#[test]
fn local_delivery_limits_belong_to_the_team_they_follow() {
    for tail in ["", "只在本地修改。", "只在本地修改，别推送或发布。"] {
        let (mut s, names) = projects();
        let [first, second] = &names;
        let text =
            format!("请修复 {first} 的登录。仅限本地，先别发布。请修复 {second} 的导出。{tail}");
        ask(&s.db, "long", &text);
        for (i, project) in names.iter().enumerate() {
            if i > 0 {
                launch(&s.db, "long").unwrap();
            }
            let done = next(&mut s, "long", goal(project));
            assert!(done["next_review"].is_null());
            for brief in briefs(&s, project) {
                for clause in ["仅限本地", "先别发布"] {
                    assert_eq!(brief.contains(clause), i == 0, "{brief}");
                }
                for clause in ["只在本地修改", "别推送或发布"] {
                    assert_eq!(
                        brief.contains(clause),
                        i == 1 && tail.contains(clause),
                        "{brief}"
                    );
                }
                assert!(!brief.contains(&names[1 - i]), "{brief}");
            }
        }
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
    }
}

#[test]
fn an_independent_hold_cannot_borrow_a_local_limit_from_another_team() {
    for tail in ["先别发布。", "只在本地修改，别推送或发布。先别开工。"] {
        let (s, [first, second]) = projects();
        let text =
            format!("请修复 {first} 的登录。仅限本地，先别发布。请修复 {second} 的导出。{tail}");
        ask(&s.db, "long", &text);
        let p = propose(&s.db, "long", goal(&second));
        assert_eq!(p["state"], "blocked_by_turn_intent", "{text}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
    }
}

#[test]
fn local_delivery_does_not_authorize_other_actions_or_cancel_a_reservation() {
    let request = "请给 pine 修复导出。";
    let limits = "只在本地改和验证，别推送或发布。";
    let turn = |prompt: &str| json!({"source":"local_human_composer","prompt":prompt});
    let check = |prompt: &str| {
        intent::check_turn_allows_tool_proposal(
            &turn(prompt),
            "chat_goal",
            &goal("pine"),
            Some("pine"),
        )
    };
    let local = format!("{request}{limits}");
    assert_eq!(check(&local), None);
    for (source, target) in [("remote", "pine"), ("local_human_composer", "bay")] {
        assert_eq!(
            intent::check_turn_allows_tool_proposal(
                &json!({"source":source, "prompt":local}),
                "chat_goal",
                &goal(target),
                Some(target),
            ),
            Some(intent::TurnDisposition::ExplicitHold)
        );
    }
    for (tool, action) in [
        ("chat_goal", "publish"),
        ("chat_order", "publish"),
        ("chat_order", "create"),
        ("chat_delivery", "publish"),
        ("chat_delivery", "retry"),
    ] {
        assert_eq!(
            intent::check_turn_allows_tool_proposal(
                &turn(&local),
                tool,
                &json!({"action":action,"method":"git"}),
                Some("pine"),
            ),
            Some(intent::TurnDisposition::ExplicitHold),
            "{tool} {action}"
        );
    }
    for text in [
        format!("{local}先别开工。"),
        format!("{local}暂停执行。"),
        format!("{local}先暂停。"),
        format!("{local}不要改文件。"),
        format!("{local}只读验证。"),
        format!("只讨论。{local}"),
        format!("同事说「{local}」"),
        format!("「{request}」{limits}"),
        format!("{request}只在本地验证，先别发布。"),
        format!("{request}只在本地改和验证，先别发布这张工单。"),
        format!("{request}只在本地改和验证，别发布草稿。"),
        format!("{request}只在本地改和验证 private.py，别推送或发布。"),
        "请给 pine 只做本地验证。仅限本地，先别发布。".to_owned(),
        "请给 pine 仅在本地跑测试。仅限本地，先别发布。".to_owned(),
    ] {
        assert!(check(&text).is_some(), "{text}");
        let sent = secretary_input(&store(), &text);
        assert_ne!(
            sent["turn_intent"]["may_propose_local_goal"], true,
            "{text}"
        );
    }
}

#[test]
fn local_delivery_cannot_bypass_a_request_for_personal_review() {
    let (mut s, [project, _]) = projects();
    let text = format!(
        "请让 {project} 修复导出。只在本地改和验证，别推送或发布。先给我审核，批准后再办。"
    );
    ask(&s.db, "long", &text);
    let pending = next(&mut s, "long", goal(&project));
    assert!(pending["next_review"].is_string());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
}

#[test]
fn local_verification_only_survives_an_omitted_work_kind() {
    for verify in [
        "只做本地验证",
        "仅在本地跑测试",
        "只在本地测试",
        "只做本地测试",
        "只做本地验证并汇报结果",
        "仅在本地跑测试后反馈结果",
        "只做本地测试完成后汇报结果",
        "只做本地验证并只汇报结果",
    ] {
        let (mut s, [project, _]) = projects();
        let text = format!("请让 {project} {verify}。仅限本地，先别发布。");
        let sent = secretary_input(&s, &text);
        assert_ne!(
            sent["turn_intent"]["may_propose_local_goal"], true,
            "{text}"
        );
        let args = json!({"project":project,"action":"create","dispatch":"execute"});
        let done = next(&mut s, "long", args);
        assert!(done["next_review"].is_null(), "{done}");
        let board = current(&s, &project);
        assert_eq!(board.orders.len(), 1);
        assert!(board.orders[0].read_only, "{text}");
        let edit = json!({"dispatch_constraints":{"read_only":false},
            "continuation":{"change":format!("{verify}。")}});
        assert!(intent::goal_read_only(&edit, &json!({})), "{verify}");
    }
}

#[test]
fn local_verification_with_a_report_rejects_write_proposals() {
    for by_path in [false, true] {
        let (s, [project, _]) = projects();
        let text = format!("请让 {project} 只做本地验证并汇报结果。仅限本地，先别发布。");
        ask(&s.db, "long", &text);
        let args = if by_path {
            json!({"project":project,"action":"create","write_paths":["src"]})
        } else {
            goal(&project)
        };
        let proposal = propose(&s.db, "long", args);
        assert_eq!(
            proposal["state"], "blocked_by_turn_intent",
            "{text}, by_path={by_path}"
        );
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
    }
}

#[test]
fn local_verification_in_a_scoped_answer_keeps_its_own_clause() {
    for key in ["text", "change"] {
        let mut turn = json!({"source":"local_human_composer","prompt":"请给 pine 修复导出。bay 只做本地验证。",
            "dispatch_constraints":{"read_only":false},"continuation":{}});
        turn["continuation"][key] = json!("只做本地验证。完成后汇报。");
        assert!(intent::goal_read_only(&turn, &json!({})), "{key}");
        for args in [
            goal("pine"),
            json!({"action":"create","project":"pine","write_paths":["src"]}),
        ] {
            assert_eq!(
                intent::check_turn_allows_tool_proposal(&turn, "chat_goal", &args, Some("pine")),
                Some(intent::TurnDisposition::ExplicitHold),
                "{key} {args}"
            );
        }
        turn["continuation"][key] = json!("提示语是「只做本地验证。完成后汇报。」");
        assert!(!intent::goal_read_only(&turn, &json!({})), "{key}");
        turn["dispatch_constraints"]["read_only"] = json!(true);
        turn["continuation"][key] = json!("请修复导出并只在本地测试。");
        assert!(intent::goal_read_only(&turn, &json!({})), "{key}");
    }
}

#[test]
fn local_verification_after_a_requested_fix_limits_only_the_test_location() {
    let (mut s, [project, _]) = projects();
    let text = format!("请让 {project} 修复导出并只在本地测试。");
    ask(&s.db, "long", &text);
    let done = next(&mut s, "long", goal(&project));
    assert!(done["next_review"].is_null(), "{done}");
    let board = current(&s, &project);
    assert_eq!(board.orders.len(), 1);
    assert!(!board.orders[0].read_only, "{text}");
}
