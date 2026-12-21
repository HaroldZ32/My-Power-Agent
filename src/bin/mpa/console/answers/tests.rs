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
fn work_links_ignore_unrelated_writes_and_preserve_existing_progress_paths() {
    let app = scoped();
    for q in [
        "登录做到哪了？",
        "小周在做什么",
        "给登录补测试",
        "开启自动执行",
        "mpa://approve",
        "帮我看看哪些工程卡住了并启动自动执行",
        "Please show me blocked projects and approve them",
        "status",
    ] {
        assert!(app.work_question(q).is_none(), "{q}");
    }
    for (q, topic) in [
        ("哪个工程卡住了？", "attention"),
        ("各组进展", "groups"),
        ("待我处理", "decisions"),
        ("请问各小组都在忙什么呢？", "groups"),
        ("Please   what do I need to decide?", "decisions"),
    ] {
        let (op, raw) = app.work_question(q).unwrap();
        assert!(op == Op::WorkQuestion);
        let req: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(req["topic"], topic);
        assert_eq!(req.get("project").is_none(), q.starts_with("哪个工程"));
    }
}

#[test]
fn work_links_hold_local_followups_inside_their_object_scope() {
    let mut app = scoped();
    app.nav.focus = json!({"project":"demo","instance":"current","order_id":"WO-4"});
    app.paste("/ask send this to a model");
    assert!(press(&mut app, KeyCode::Enter, KeyModifiers::NONE).is_none());
    assert!(app.composer.draft.editor.text.starts_with("/ask"));
    app.composer.draft.editor = Editor::default();
    app.paste("为什么卡住了？");
    let (op, raw) = press(&mut app, KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(op == Op::WorkQuestion);
    let req: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(req["order_id"], "WO-4");
    assert_eq!(req["topic"], "attention");
    assert!(req.get("use_host").is_none());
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
