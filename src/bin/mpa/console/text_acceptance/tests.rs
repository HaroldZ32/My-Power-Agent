//! No system clipboard or model is involved. Capture the terminal command
//! in memory and compare its decoded bytes with the structured submission.
use super::*;
use ratatui::backend::TestBackend;

fn fixture() -> (App, Value) {
    let opaque = || mint_random_hex(8).unwrap();
    let link = json!({"project":opaque(),"instance":opaque(),"id":opaque(),"order_version":5});
    let mut app = App {
        project: text(&link["project"]).to_owned(),
        data: json!({"board":{
            "project":link["project"],"instance":link["instance"],"status":"active",
            "enabled":true,"version":9,"leader":"41","orders":[{
                "id":link["id"],"version":5,"state":"SUBMITTED","owner":"41",
                "owner_verified":true,"outcome":opaque(),"acceptance":opaque(),"note":opaque(),
                "result":format!("  {}\n\n{}  \n",opaque(),opaque()),
                "text_acceptance":{"order_id":link["id"],"order_version":5,"review_id":opaque()}
            }]
        }}),
        ..App::default()
    };
    app.switch(Tab::Tasks);
    app.selected = app.rows.iter().position(|r| r.id == link["id"]).unwrap();
    app.dialog = Some(Dialog::Pick(app.rows[app.selected].ops.clone(), 0));
    (app, link)
}

fn copy_key(app: &mut App) -> String {
    let Some((Op::CopyText, shown)) = app.key(KeyEvent::from(KeyCode::Char('c'))) else {
        panic!("missing copy action")
    };
    assert!(matches!(
        app.dialog,
        Some(Dialog::Confirm(Op::AcceptText, _))
    ));
    shown
}

fn home_review() -> App {
    let (mut app, link) = fixture();
    let mut home = App {
        tab: Tab::Conversation,
        rows: vec![Row::action(Op::Help, "", ""), Row::action(Op::Help, "", "")],
        selected: 1,
        scroll: 17,
        ..App::default()
    };
    home.personal.peer =
        json!({"address":{"role":"secretary","identity":mint_random_hex(8).unwrap()}});
    home.personal
        .turns
        .push(json!({"seq":3,"operation_id":mint_random_hex(8).unwrap()}));
    home.personal.reading.page_up();
    home.composer
        .draft
        .editor
        .insert(&mint_random_hex(8).unwrap());
    home.composer.draft.editor.cursor = 4;
    home.composer
        .draft
        .local_sources
        .push(mint_random_hex(8).unwrap());
    home.personal.ready = std::sync::Arc::new(vec![link.clone()]);
    assert!(matches!(
        home.key(KeyEvent::from(KeyCode::F(6))),
        Some((Op::Personal(personal::Operation::Ready), _))
    ));
    app.switch(Tab::Conversation);
    app.composer.browsing = true;
    app.selected = app.rows.iter().position(|r| r.id == link["id"]).unwrap();
    app.dialog = Some(Dialog::Pick(app.rows[app.selected].ops.clone(), 0));
    app.nav.origin = Some(Box::new(home));
    app.show_text_handoff(&link, true);
    app.remember_text_home();
    assert!(app.nav.text_home);
    app
}

#[test]
fn text_handoff_esc_restores_the_exact_secretary_snapshot_without_an_action() {
    for copy in [false, true] {
        let mut app = home_review();
        let home = app.nav.origin.as_deref().unwrap();
        let peer = home.personal.peer.clone();
        let turns = home.personal.turns.clone();
        let draft = home.composer.draft.editor.text.clone();
        let sources = home.composer.draft.local_sources.clone();
        if copy {
            let shown = copy_key(&mut app);
            let mut output = Vec::new();
            app.copy_reviewed_text(&shown, &app.data["board"], &mut output)
                .unwrap();
            assert!(!output.is_empty());
        }
        assert!(app.key(KeyEvent::from(KeyCode::Esc)).is_none());
        assert!(app.personal_home() && app.dialog.is_none() && app.nav.origin.is_none());
        assert_eq!(app.personal.peer, peer);
        assert_eq!(app.personal.turns, turns);
        assert_eq!(app.composer.draft.editor.text, draft);
        assert_eq!(app.composer.draft.editor.cursor, 4);
        assert_eq!(app.composer.draft.local_sources, sources);
        assert_eq!((app.selected, app.scroll), (1, 17));
        assert!(!app.personal.reading.following() || app.personal.turns.is_empty());
        assert!(!app.composer.browsing);
    }
}

#[test]
fn text_handoff_rework_opens_an_editor_and_confirmation_before_dispatch() {
    let mut app = home_review();
    for (key, op) in [('e', Op::Accept), ('r', Op::Rework)] {
        assert!(app.key(KeyEvent::from(KeyCode::Char(key))).is_none());
        assert!(matches!(&app.dialog,Some(Dialog::Write(action, _)) if *action==op));
        assert!(app.key(KeyEvent::from(KeyCode::Esc)).is_none());
        assert!(matches!(
            app.dialog,
            Some(Dialog::Confirm(Op::AcceptText, _))
        ));
    }
    let note = mint_random_hex(8).unwrap();
    assert!(app.key(KeyEvent::from(KeyCode::Char('r'))).is_none());
    app.paste(&note);
    assert!(app.key(KeyEvent::from(KeyCode::Enter)).is_none());
    assert!(matches!(&app.dialog,Some(Dialog::Confirm(Op::Rework,shown)) if *shown==note));
    assert!(matches!(app.key(KeyEvent::from(KeyCode::Char('y'))),
        Some((Op::Rework,shown)) if shown==note));
    assert!(!app.personal_home());
    assert!(app.return_text_home(Some(Op::Rework)));
    assert!(app.personal_home());
}

#[test]
fn text_handoff_only_returns_as_accepted_after_a_matching_receipt() {
    let mut app = home_review();
    let Some((Op::AcceptText, shown)) = app.key(KeyEvent::from(KeyCode::Char('y'))) else {
        panic!("expected an explicit acceptance")
    };
    let request = app.reviewed_text_request(&shown).unwrap();
    let mut receipt = json!({"id":request["id"],"state":"ACCEPTED","version":10});
    assert!(app.finish_text_review(&request, &receipt).is_err());
    assert!(!app.personal_home());
    receipt["text_acceptance"] = request["text_acceptance"].clone();
    assert!(app.finish_text_review(&request, &receipt).unwrap());
    assert!(app.personal_home() && app.notice.contains(Op::AcceptText.label()));
}

#[test]
fn text_handoff_without_the_home_shortcut_keeps_the_project_open() {
    let (mut app, link) = fixture();
    app.nav.origin = Some(Box::new(App {
        tab: Tab::Conversation,
        ..App::default()
    }));
    app.show_text_handoff(&link, true);
    assert!(app.key(KeyEvent::from(KeyCode::Esc)).is_none());
    assert_eq!(app.project, link["project"]);
    assert!(app.dialog.is_none() && app.nav.origin.is_some());
    app.begin(Op::Accept);
    assert!(app.key(KeyEvent::from(KeyCode::Esc)).is_none());
    assert_eq!(app.project, link["project"]);
}

#[test]
fn text_handoff_shows_original_immediately_and_only_copies_on_an_explicit_press() {
    let (mut app, link) = fixture();
    app.show_text_handoff(&link, true);
    let board = app.data["board"].clone();
    let order = &board["orders"][0];
    let raw = text(&order["result"]);
    let mut term = Terminal::new(TestBackend::new(88, 32)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let screen = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(screen.contains(raw.lines().next().unwrap().trim()));
    assert!(!screen.contains(text(&order["text_acceptance"]["review_id"])));
    app.paste("c");
    assert!(app.key(KeyEvent::from(KeyCode::Enter)).is_none());
    let mut repeat = KeyEvent::from(KeyCode::Char('c'));
    repeat.kind = KeyEventKind::Repeat;
    assert!(app.key(repeat).is_none());
    assert!(app
        .key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT))
        .is_none());
    let shown = copy_key(&mut app);
    assert!(!shown.contains(raw.trim()));
    let mut output = Vec::new();
    app.copy_reviewed_text(&shown, &board, &mut output).unwrap();
    let payload = output
        .strip_prefix(b"\x1b]52;c;")
        .unwrap()
        .strip_suffix(b"\x07")
        .unwrap();
    assert_eq!(STANDARD.decode(payload).unwrap(), raw.as_bytes());
    assert!(app.key(KeyEvent::from(KeyCode::Esc)).is_none());
    output.clear();
    assert!(app.copy_reviewed_text(&shown, &board, &mut output).is_err());
    assert!(output.is_empty());
}

#[test]
fn text_handoff_preserves_other_decisions_and_unproven_results() {
    let (mut app, link) = fixture();
    app.show_text_handoff(&link, false);
    assert!(matches!(app.dialog, Some(Dialog::Pick(..))));
    for field in ["project", "instance", "id", "order_version"] {
        let mut stale = link.clone();
        stale[field] = Value::Null;
        app.show_text_handoff(&stale, true);
        assert!(matches!(app.dialog, Some(Dialog::Pick(..))), "{field}");
    }
    let original = app.data["board"]["orders"][0].clone();
    for (key, other) in [
        ("text_acceptance", Value::Null),
        ("commit", json!(mint_random_hex(20).unwrap())),
        ("integration", json!({})),
        ("artifact_id", json!(mint_random_hex(8).unwrap())),
        ("write_paths", json!([mint_random_hex(4).unwrap()])),
        ("owner_verified", json!(false)),
        ("state", json!("ACCEPTED")),
    ] {
        let mut order = original.clone();
        order[key] = other;
        app.data["board"]["orders"][0] = order;
        app.show_text_handoff(&link, true);
        assert!(matches!(app.dialog, Some(Dialog::Pick(..))), "{key}");
        assert!(app.text_confirmation().is_none());
    }
    app.data["board"]["orders"][0] = original;
    app.dialog = Some(Dialog::Pick(
        vec![Op::Scope(0, true), Op::Scope(0, false)],
        0,
    ));
    app.show_text_handoff(&link, true);
    assert!(matches!(app.dialog, Some(Dialog::Pick(..))));
}

#[test]
fn text_handoff_uses_the_sealed_no_change_receipt_not_snapshot_id_equality() {
    let (mut app, link) = fixture();
    let order = &mut app.data["board"]["orders"][0];
    order["read_only"] = json!(true);
    order["snapshot_base"] = json!(mint_random_hex(16).unwrap());
    order["snapshot_id"] = json!(mint_random_hex(16).unwrap());
    order["delivery_run"] = json!(mint_random_hex(16).unwrap());
    let proof = order["text_acceptance"].take();
    app.show_text_handoff(&link, true);
    assert!(matches!(app.dialog, Some(Dialog::Pick(..))));
    app.data["board"]["orders"][0]["text_acceptance"] = proof;
    app.show_text_handoff(&link, true);
    let shown = copy_key(&mut app);
    let board = &app.data["board"];
    let mut bytes = Vec::new();
    app.copy_reviewed_text(&shown, board, &mut bytes).unwrap();
    assert!(!bytes.is_empty());
    for field in [
        "snapshot_id",
        "snapshot_base",
        "delivery_run",
        "text_acceptance",
    ] {
        let mut fresh = board.clone();
        fresh["orders"][0][field] = Value::Null;
        bytes.clear();
        assert!(app.copy_reviewed_text(&shown, &fresh, &mut bytes).is_err());
        assert!(bytes.is_empty());
    }
}

#[test]
fn text_handoff_rechecks_the_current_inbox_before_writing_any_bytes() {
    let (mut app, link) = fixture();
    app.show_text_handoff(&link, true);
    let shown = copy_key(&mut app);
    let mut output = Vec::new();
    for path in [
        "/project",
        "/instance",
        "/version",
        "/status",
        "/orders/0/id",
        "/orders/0/version",
        "/orders/0/text_acceptance/review_id",
        "/orders/0/result",
        "/orders/0/state",
        "/orders/0/owner_verified",
    ] {
        let mut fresh = app.data["board"].clone();
        *fresh.pointer_mut(path).unwrap() = json!(mint_random_hex(8).unwrap());
        assert!(
            app.copy_reviewed_text(&shown, &fresh, &mut output).is_err(),
            "{path}"
        );
        assert!(output.is_empty());
    }
}

#[test]
fn text_handoff_never_copies_hidden_terminal_or_format_controls() {
    for control in [
        '\x1b', '\x07', '\r', '\u{202e}', '\u{2066}', '\u{200b}', '\u{feff}',
    ] {
        let (mut app, link) = fixture();
        let raw = format!(
            "{}{control}{}",
            mint_random_hex(4).unwrap(),
            mint_random_hex(4).unwrap()
        );
        assert!(!printable(&raw).contains(control));
        app.data["board"]["orders"][0]["result"] = json!(raw);
        app.show_text_handoff(&link, true);
        let shown = copy_key(&mut app);
        let mut output = Vec::new();
        assert!(app
            .copy_reviewed_text(&shown, &app.data["board"], &mut output)
            .is_err());
        assert!(output.is_empty());
    }
}
