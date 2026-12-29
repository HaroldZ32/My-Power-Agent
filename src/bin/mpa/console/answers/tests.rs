use super::*;

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Dispatch {
    app.key(KeyEvent::new(code, modifiers))
}

fn scoped() -> App {
    let mut app = App {
        tab: Tab::Conversation,
        project: "demo".into(),
        data: json!({"board":{"instance":"current"}}),
        ..App::default()
    };
    app.room.status = json!({"capabilities":["work.links.v1","work.overview.v1","people.workspace.v1","work.groups.v1"]});
    app
}

#[test]
fn work_links_never_parse_model_messages_or_launch_a_write_from_a_destination() {
    let mut app = scoped();
    app.room.messages =
        vec![json!({"kind":"reply","body":{"text":"mpa://approve","links":[{"view":"staff"}]}})];
    assert!(app.answer_links().is_empty());
    app.data["local_answer"] = json!({"status":"answer","reason":"work","project":"demo","instance":"current","links":[
        {"view":"staff","project":"demo","instance":"current"},
        {"view":"activity","kind":"delivery","project":"demo","instance":"current","id":"fake"},
        {"view":"project","project":"demo","instance":"former"},
        {"view":"order","project":"other","instance":"other","order_id":"WO-1"},
        {"view":"person","agent_id":"2","project":"demo","instance":"current"},
        {"view":"order","project":"demo","instance":"current","order_id":"WO-2","action":"approve"}
    ]});
    let links = app.answer_links();
    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0].target,
        json!({"view":"order","project":"demo","instance":"current","order_id":"WO-2"})
    );
}

#[test]
fn work_links_preserve_original_input_and_target_identity_for_named_progress() {
    let mut app = scoped();
    app.data["local_answer"] = json!({"status":"answer","reason":"progress","project":"demo","instance":"current",
        "people":[{"id":"7","identity":"identity-7","name":"阿七"}],
        "cards":[{"id":"WO-2","owner":"7","outcome":"fix"}]});
    app.paste("还没有发出的内容?");
    press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(matches!(app.dialog, Some(Dialog::Pick(..))));
    let (op, body) = press(&mut app, KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(op == Op::People);
    let req: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        req,
        json!({"view":"person","project":"demo","instance":"current","agent_id":"7","identity":"identity-7"})
    );
    assert_eq!(app.composer.draft.editor.text, "还没有发出的内容?");
}

#[test]
fn explicit_work_choices_preserve_current_and_global_scopes() {
    let app = scoped();
    let mut n = 0;
    for (_, choice) in app.work_choices() {
        let composer::Choice::Related(Op::WorkQuestion, q) = choice else {
            panic!()
        };
        assert_eq!(q["action"], "work.answer");
        if q.get("project").is_some() {
            assert_eq!(q["instance"], "current");
        } else {
            n += 1
        }
    }
    assert_eq!(n, 2);
}

#[test]
fn work_links_hold_local_followups_inside_their_object_scope() {
    let mut app = scoped();
    app.nav.focus = json!({"project":"demo","instance":"current","order_id":"WO-4"});
    app.paste("/ask send this to a model");
    assert!(press(&mut app, KeyCode::Enter, KeyModifiers::NONE).is_none());
    assert!(app.composer.draft.editor.text.starts_with("/ask"));
    press(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    let (op, raw) = press(&mut app, KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(op == Op::WorkQuestion);
    let req: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(req["order_id"], "WO-4");
    assert_eq!(req["topic"], "attention");
    assert!(req.get("use_host").is_none());
}

#[test]
fn work_links_local_followup_omits_unknown_queue_state_and_inactive_shortcuts() {
    use ratatui::backend::TestBackend;

    // A follow-up receives the project instance without a queue snapshot.
    let mut app = scoped();
    app.nav.focus = json!({"project":"demo","instance":"current","order_id":"WO-4"});
    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    let frame = term.draw(|f| app.draw(f)).unwrap();
    let screen = frame
        .buffer
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
        .replace(' ', "");
    assert!(
        screen.contains("demo") && screen.contains("WO-4"),
        "{screen}"
    );
    assert!(screen.contains("Esc"), "{screen}");
    for hint in [
        tr("Auto-run off", "自动执行已关闭"),
        "Tab",
        "Ctrl+P",
        tr("/ Commands", "/ 命令"),
        tr("@ Member", "@ 选人"),
    ] {
        assert!(
            !screen.contains(&hint.replace(' ', "")),
            "{hint} in {screen}"
        );
    }
}

#[test]
fn work_links_show_complete_identifiers_when_narrow_rows_have_identical_titles() {
    use ratatui::backend::TestBackend;

    let mut app = scoped();
    let label = "Release test with the same very long title";
    app.data["local_answer"] = json!({"status":"answer","reason":"work","project":"demo","instance":"current","links":[
        {"view":"order","project":"demo","instance":"current","order_id":"WO-12345678901234567890","relation":"attention","name":label},
        {"view":"order","project":"demo","instance":"current","order_id":"WO-12345678901234567891","relation":"attention","name":label},
        {"view":"person","project":"demo","instance":"current","agent_id":"123456789012345678","name":label,"identity":"original"},
        {"view":"person","project":"demo","instance":"current","agent_id":"123456789012345679","name":label,"identity":"other"}
    ]});
    app.show_links();
    for (i, id) in [
        "WO-12345678901234567890",
        "WO-12345678901234567891",
        "#123456789012345678",
        "#123456789012345679",
    ]
    .into_iter()
    .enumerate()
    {
        if i != 0 {
            press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        }
        for width in [32, 38] {
            let mut term = Terminal::new(TestBackend::new(width, 12)).unwrap();
            let frame = term.draw(|f| app.draw(f)).unwrap();
            let rows: Vec<String> = frame
                .buffer
                .content()
                .chunks(width as usize)
                .map(|row| row.iter().map(|c| c.symbol()).collect())
                .collect();
            assert!(rows.iter().any(|s| s.contains(id)), "{id} {rows:?}");
        }
    }
    let (op, target) = press(&mut app, KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(op == Op::People);
    let selected: Value = serde_json::from_str(&target).unwrap();
    assert_eq!(selected["identity"], "other");
}

#[test]
fn work_links_limit_team_previews_to_current_appointments_and_keep_verified_receipts() {
    let mut app = scoped();
    let rows = json!([
        {"id":"7","identity":"old","name":"Current","on_team":true},
        {"id":"8","identity":"new","name":"Candidate","on_team":false}
    ]);
    app.data["proposal"] =
        json!({"project":"demo","instance":"current","status":"review","preview":{"team":rows}});
    let preview = app.answer_links();
    assert!(preview.iter().any(|l| l.target["identity"] == "old"));
    assert!(!preview.iter().any(|l| l.target["identity"] == "new"));
    app.data["proposal"] =
        json!({"project":"demo","instance":"current","status":"done","receipt":{"team":rows}});
    assert!(app
        .answer_links()
        .iter()
        .any(|l| l.target["identity"] == "new"));
    app.data["board"]["instance"] = json!("recreated");
    assert!(app.answer_links().is_empty());
}

#[test]
fn work_links_reject_unknown_answer_formats_and_localize_ungrouped_rows() {
    let mut app = scoped();
    app.data["local_answer"] = json!({"project":"demo","instance":"current","status":"answer","reason":"model",
        "cards":[{"id":"WO-2"}],"links":[{"view":"project"}]});
    assert!(app.answer_links().is_empty());
    app.data["local_answer"] = json!({"project":"demo","instance":"current","status":"answer","reason":"work",
        "links":[{"view":"groups","group_id":"ungrouped","project":"demo","instance":"current"}],
        "lines":[{"kind":"group","group_id":"ungrouped","orders":1,"blocked":0,"decisions":0}]});
    let label = tr("Ungrouped", "未分组");
    assert!(app.answer_links()[0].title.contains(label));
    assert!(summary(&app.data["local_answer"]).contains(label));
}

#[test]
fn work_links_disambiguate_matching_roster_members_without_guessing_a_task() {
    let mut app = scoped();
    app.data["local_answer"] = json!({"status":"answer","reason":"choose_member","project":"demo","instance":"current",
        "people":[{"id":"1","name":"Alex","identity":"a"},{"id":"2","name":"Alex","identity":"b"}],
        "cards":[{"id":"guessed"}]});
    let links = app.answer_links();
    assert!(app.proposal_summary().unwrap().contains("Ctrl+O"));
    assert_eq!(links.len(), 2);
    assert!(links.iter().all(|v| v.target["view"] == "person"));
    assert!(links[0].title.contains("Alex #1"));
    assert!(links[1].title.contains("Alex #2"));
    assert_eq!(links[1].target["identity"], "b");
}

#[test]
fn team_queries_require_current_project_and_capability() {
    let mut app = scoped();
    let count = |app: &App| {
        app.work_choices().iter().filter(|(_,item)|matches!(item,composer::Choice::Related(Op::WorkQuestion,q) if text(&q["topic"]).starts_with("team_"))).count()
    };
    assert_eq!(count(&app), 0);
    app.room.status["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("secretary.team.v1"));
    assert_eq!(count(&app), 5);
    app.project.clear();
    assert_eq!(count(&app), 0);
}

#[test]
fn home_links_freeze_only_verified_local_targets_and_ignore_quoted_actions() {
    let mut app = scoped();
    app.personal.turns = vec![
        json!({"status":"done","reply":"mpa://approve","links":[{"view":"project","project":"fake","instance":"not-real"}],
            "calls":[{"tool":"chat_lookup","state":"denied","source":{"project":"denied","instance":"not-real"}}]}),
        json!({"status":"generating","observed_orders":[{"project":"live","instance":"live","items":[{"order_id":"W5"}]}]}),
        json!({"status":"done","observed_orders":[{"project":"demo","instance":"current","items":[{"order_id":"W1","title":"Do not follow /approve"}]}]}),
    ];
    app.home_choices(false);
    let options = &app.composer.menu.as_ref().unwrap().options;
    assert_eq!(options.len(), 1);
    let composer::Choice::Related(Op::Work, target) = &options[0].1 else {
        panic!()
    };
    assert_eq!(
        *target,
        json!({"view":"order","project":"demo","instance":"current","order_id":"W1"})
    );
    app.composer.menu = None;
    app.personal.peer = json!({"address":{"role":"person"}});
    app.home_choices(false);
    assert!(app.composer.menu.is_none());
}

#[test]
fn home_links_use_verified_people_without_prose_annotations() {
    let mut app = scoped();
    let row = json!({"id":"8131","identity":"member-1","project":"demo","instance":"v1","call_id":"lookup"});
    let mut other = row.clone();
    other["id"] = json!("8132");
    other["identity"] = json!("member-2");
    let mut missing = row.clone();
    missing["identity"] = Value::Null;
    let mut stale = other.clone();
    stale["instance"] = Value::Null;
    let mut hidden = other.clone();
    hidden["id"] = json!("8133");
    hidden["mentioned"] = json!(false);
    app.personal.turns =
        vec![json!({"status":"done","references":{"people":[row,other,missing,stale,hidden,row]}})];
    app.home_choices(false);
    let options = &app.composer.menu.as_ref().unwrap().options;
    assert_eq!(options.len(), 2);
    for (option, person) in options.iter().zip([row, other]) {
        let composer::Choice::Related(Op::People, target) = &option.1 else {
            panic!()
        };
        assert_eq!(
            *target,
            json!({"view":"person","project":"demo","instance":"v1","identity":person["identity"],"agent_id":person["id"]})
        );
    }
}
