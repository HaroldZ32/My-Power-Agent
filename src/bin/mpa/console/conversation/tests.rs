use super::*;
use ratatui::backend::TestBackend;
use KeyCode::{Char, Enter, Esc, Tab as Switch};

fn room() -> App {
    let mut app = App {
        tab: Tab::Conversation,
        project: "demo".into(),
        data: json!({"board":{"version":9,"instance":"u-1","enabled":true,"leader":"41"}}),
        ..App::default()
    };
    app.room.status = json!({"version":4,"capabilities":["secretary.settings.v1"],"policy":{"secretary":{"harness":"pi","model":"test/one"}}});
    app.room.messages = vec![
        json!({"message_id":41,"operation_id":"action","kind":"confirmation",
            "matter_id":"tracked","revision":5,"project":"demo","instance":"u-1",
            "body":{"version":3,"status":"confirm","summary":"Requires explicit confirmation"}}),
        json!({"message_id":42,"kind":"reply","body":{"text":"First response"},
            "project":"demo","instance":"u-1","operation_id":"other"}),
    ];
    app.room.matters = vec![
        json!({"project":"demo","instance":"u-1","matter_id":"tracked","revision":5,"goal":"demo","state":"waiting_user"}),
    ];
    app.reset();
    app
}

fn key(app: &mut App, code: KeyCode) -> Option<(Op, String)> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn choices_use_original_message_and_version_and_never_replace_approval_with_text() {
    let mut app = room();
    app.selected = 1;
    assert!(key(&mut app, Enter).is_none());
    assert!(key(&mut app, Enter).is_none());
    assert!(matches!(
        app.dialog,
        Some(Dialog::Confirm(Op::Talk(Action::Decide(true)), _))
    ));
    assert!(key(&mut app, Enter).is_none());
    assert!(matches!(
        key(&mut app, Char('y')),
        Some((Op::Talk(Action::Decide(true)), _))
    ));
    let yes = app.make_request(Action::Decide(true), "ignore me").unwrap();
    assert_eq!(
        yes,
        json!({"action":"confirm","approve":true,"operation_id":"action","version":3,
        "project":"demo","expected_instance":"u-1"})
    );
    app.room.matters[0]["revision"] = json!(6);
    app.reset();
    assert!(!app
        .rows
        .iter()
        .any(|r| r.ops.contains(&Op::Talk(Action::Decide(true)))));
    app.room.matters[0]["revision"] = json!(5);
    app.room.messages.push(
        json!({"message_id":43,"operation_id":"action","kind":"decision",
            "body":{"action":"confirm","approve":false}}),
    );
    app.reset();
    assert!(!app
        .rows
        .iter()
        .any(|r| r.ops.contains(&Op::Talk(Action::Decide(true)))));
    app.jump(Section::Matters);
    let cancel = app.make_request(Action::Cancel, "").unwrap();
    assert_eq!(cancel["matter_id"], "tracked");
    assert_eq!(cancel["revision"], 5);
    assert_eq!(cancel["action"], "cancel");
}

#[test]
fn retries_and_follow_ups_keep_the_reviewed_scope() {
    let mut app = room();
    app.project.clear();
    app.jump(Section::Messages);
    let first = app.make_request(Action::AskFollow, "why?").unwrap();
    assert_eq!(first["project"], "demo");
    assert_eq!(first["expected_instance"], "u-1");
    assert_eq!(first["expected_policy_version"], 4);
    assert_eq!(first["reply_to"], 42);
    assert_eq!(first, app.make_request(Action::AskFollow, "why?").unwrap());
    let changed = app.make_request(Action::Follow, "why?").unwrap();
    assert_ne!(changed["request_id"], first["request_id"]);
    assert_eq!(changed["use_host"], false);
    let chat = app.make_request(Action::Chat, "hello").unwrap();
    assert!(chat["project"].is_null());
    assert!(chat["reply_to"].is_null());
    assert_eq!(chat["use_host"], false);
}

#[test]
fn paste_and_narrow_dialogs_never_convert_input_to_actions() {
    let mut app = room();
    for (width, height) in [(28, 10), (32, 12), (36, 14), (52, 17), (88, 25)] {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        app.switch(Tab::Conversation);
        key(&mut app, Char('i'));
        if let Some(Dialog::Write(_, editor)) = &mut app.dialog {
            editor.insert("检查\n登录\tQyL\u{1b}");
        } else {
            panic!("missing input field");
        }
        term.draw(|f| app.draw(f)).unwrap();
        key(&mut app, Enter);
        term.draw(|f| app.draw(f)).unwrap();
        assert!(
            matches!(app.dialog,Some(Dialog::Confirm(Op::Talk(Action::Write),ref s)) if s=="检查 登录 QyL")
        );
        key(&mut app, Esc);
        key(&mut app, Switch);
        term.draw(|f| app.draw(f)).unwrap();
        if width >= 32 {
            let screen = term
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(
                screen.contains("Q") && screen.contains("Settings"),
                "{screen}"
            );
        }
        assert!(!app.quit);
    }
}

#[test]
fn device_presets_separate_access_and_require_confirmation() {
    let mut app = room();
    app.switch(Tab::Settings);
    app.selected = app.rows.iter().position(|row| row.id == "pair").unwrap();
    for preset in [Access::Read, Access::Notes, Access::Approvals, Access::Work] {
        let action = Action::Pair(preset);
        app.begin(Op::Talk(action));
        key(&mut app, Char('A'));
        assert!(key(&mut app, Enter).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Confirm(..))));
        key(&mut app, Esc);
        let req = app.make_request(action, "A").unwrap();
        let allowed = items(&req["permissions"]);
        assert_eq!(req["expected_instance"], "u-1");
        assert!(allowed.contains(&json!("read")));
        assert!(!allowed.contains(&json!("model")));
        assert_eq!(
            allowed.contains(&json!("confirm")),
            preset == Access::Approvals
        );
        assert_eq!(allowed.contains(&json!("create")), preset == Access::Work);
    }
}
