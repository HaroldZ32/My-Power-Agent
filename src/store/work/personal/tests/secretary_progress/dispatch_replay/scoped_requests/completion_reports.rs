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
