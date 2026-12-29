use super::*;

fn assignment(text: &str, assigned: bool) -> (Store, Value) {
    let mut s = store();
    if assigned {
        manager(&mut s, "delta");
    } else {
        team(&mut s, "delta");
    }
    // Even when the model omits the work kind and timing, preserve both
    // constraints from the authenticated human request.
    let done = delegate(
        &mut s,
        text,
        json!({"action":"create","project":"delta","outcome":"Investigate login failures"}),
    );
    assert_eq!(done["state"], "done", "{text} {assigned} {done}");
    (s, done)
}

#[test]
fn roadmap_file_prohibition_survives_an_omitted_work_kind() {
    for text in [
        "请帮我先查清楚 delta 登录失败的原因，别写文件。",
        "请调查 delta 登录失败的原因，不要写入任何文件。",
        "delta 项目登录失败，请先查清楚，别写文件。",
        "请调查 delta 登录失败的原因，不写文件。",
        "Please investigate login failures in delta. Don't write to a file.",
        "Please investigate login failures in delta. Do not write any files.",
    ] {
        for assigned in [false, true] {
            let (s, done) = assignment(text, assigned);
            let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
            let board = Board::load(&s.db, &p).unwrap();
            assert_eq!(board.orders.len(), 1);
            assert!(board.orders[0].read_only, "{text} {assigned} {done}");
            assert_eq!(board.dispatch.intent(&board.orders[0]), "execute");
            for extra in [
                json!({"work_kind":"change"}),
                json!({"write_paths":["src"]}),
            ] {
                let mut args = json!({"action":"create","project":"delta","outcome":"Login"});
                args.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                assert_eq!(
                    intent::check_turn_allows_tool_proposal(
                        &json!({"prompt":text}),
                        "chat_goal",
                        &args,
                        Some("delta")
                    ),
                    Some(intent::TurnDisposition::ExplicitHold)
                );
            }
        }
    }
}

#[test]
fn roadmap_recording_only_is_never_permission_to_start() {
    for text in [
        "请给 delta 先记下来一个登录修复需求。",
        "请给 delta 安排修复登录失败，先记下来。",
        "给 delta 项目只记录这个登录问题。",
        "请给 delta 修复登录问题，先登记一下。",
        "请给 delta 修复登录问题，先记下来就行。",
        "Please assign the login fix to delta. Just record the task for now.",
    ] {
        for assigned in [false, true] {
            let (mut s, done) = assignment(text, assigned);
            let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
            let board = Board::load(&s.db, &p).unwrap();
            assert_eq!(board.orders.len(), 1);
            assert_eq!(
                board.dispatch.intent(&board.orders[0]),
                "hold",
                "{text} {assigned} {done}"
            );
            assert!(s.next_work(None).unwrap().value.is_null());
            let forced = json!({"action":"create","project":"delta","dispatch":"execute"});
            assert_eq!(
                intent::check_turn_allows_tool_proposal(
                    &json!({"prompt":text}),
                    "chat_goal",
                    &forced,
                    Some("delta")
                ),
                Some(intent::TurnDisposition::ExplicitHold)
            );
        }
    }
}

#[test]
fn roadmap_constraints_are_not_inferred_from_quoted_copy_or_a_feature_description() {
    for text in [
        "请把 delta 的提示文字改为“别写文件，先记下来”。",
        "请改进 delta 的审计日志，只记录出错请求。",
        "请修复 delta 不写文件的问题。",
        "请把 delta 的日志改成先记录时间再输出结果。",
        "请更新 delta 审计日志，只记录登录问题。",
        "Please change delta so the logger will only record failed requests.",
        "请给 delta 修复登录，不要只记录。",
    ] {
        let turn = json!({"prompt":text});
        assert!(!intent::goal_read_only(&turn, &json!({})), "{text}");
        assert!(!intent::turn_holds_execution(&turn), "{text}");
    }
}
