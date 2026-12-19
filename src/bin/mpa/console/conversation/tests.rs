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

fn card(seq: u64, state: &str) -> Value {
    json!({"message_id":seq,"operation_id":"remote","kind":"delivery","project":"demo","instance":"u-1",
        "body":{"id":"D-sample","method":"github","version":seq-42,"revision":8,"state":state,
        "destination":{"repository":"demo/app","base_ref":"refs/heads/develop",
                       "target_ref":"refs/heads/delivery/review","pull_request":{"title":"title"}},
        "actions":["create_branch","push","open_pr"],"leader":"41","executor":"42"}})
}

#[test]
fn unsupported_delivery_cards_are_never_regular_chat_or_quotable() {
    let mut app = room();
    app.room.messages.push(card(43, "WAITING_APPROVAL"));
    app.reset();
    assert!(app.rows.iter().all(|row| row.id != "message:43"));
    assert!(app.rows.iter().all(|row| !row.id.starts_with("delivery:")));
}

fn delivery_app() -> App {
    let mut app = room();
    app.room.delivery = delivery::Permissions::from_caps(&json!({
        "permissions":["read","delivery_read","delivery_confirm"],"delivery_confirmation":true,
        "capabilities":["conversation.v1","delivery.cards.v1","delivery.confirm.v1"]}));
    app.room.messages.push(card(43, "WAITING_APPROVAL"));
    app.reset();
    app.jump(Section::Deliveries);
    app
}

fn preview() -> Value {
    let m = card(43, "WAITING_APPROVAL");
    let b = &m["body"];
    json!({"id":b["id"],"version":b["version"],"instance":"u-1","operation_id":"remote",
        "review_id":"reviewed-123","expires_ms":4_102_444_800_000_i64,"digest":"bound-plan",
        "destination":b["destination"],"method":"github","source":{"revision":8,"snapshot_id":"snap-8"},
        "actions":b["actions"],"automatic":false,"leader":"41","executor":"42",
        "acceptance":"Use only the reviewed source\n\u{001b}[2J\u{202e}",
        "plan":{"method":"github","destination":b["destination"],"base_ref":"refs/heads/develop","target_ref":"refs/heads/delivery/review",
                "base_commit":"previous","commit":"candidate","changed_count":130,
                "changed_paths":["src/main.rs"],"truncated":true,"bytes":123,"entry_count":2,
                "digest":"sha256-receipt","pull_request":{"title":"title"}}})
}

#[test]
fn delivery_reviews_require_the_matching_server_preview_and_explicit_confirmation() {
    for approve in [true, false] {
        let mut app = delivery_app();
        assert_eq!(app.rows[app.selected].id, "delivery:remote");
        assert!(key(&mut app, Enter).is_none());
        if !approve {
            key(&mut app, KeyCode::Down);
        }
        let (op, _) = key(&mut app, Enter).unwrap();
        assert!(op == Op::Talk(Action::ReviewDelivery(approve)));
        let request = app
            .make_request(Action::ReviewDelivery(approve), "untrusted")
            .unwrap();
        assert_eq!(
            request,
            json!({"action":"delivery_preview","project":"demo","expected_instance":"u-1","operation_id":"remote","version":1})
        );
        let action = Action::DecideDelivery(approve);
        assert!(app.make_request(action, "forged").is_err());
        for key in [
            "operation_id",
            "version",
            "instance",
            "destination",
            "review_id",
            "actions",
            "id",
        ] {
            let mut bad = preview();
            bad[key] = Value::Null;
            assert!(app.show_delivery_review(approve, &bad).is_err());
            assert!(app.dialog.is_none());
        }
        for path in [
            "/plan/destination",
            "/plan/target_ref",
            "/plan/base_commit",
            "/plan/commit",
            "/plan/pull_request/title",
            "/digest",
            "/source/snapshot_id",
        ] {
            let mut bad = preview();
            *bad.pointer_mut(path).unwrap() = Value::Null;
            assert!(app.show_delivery_review(approve, &bad).is_err(), "{path}");
        }
        app.show_delivery_review(approve, &preview()).unwrap();
        let review = app.review_text(action, "forged");
        for value in [
            "demo/app",
            "refs/heads/develop",
            "previous",
            "candidate",
            "snap-8",
            "src/main.rs",
            "130",
            "123",
            "sha256-receipt",
        ] {
            assert!(review.contains(value), "{review}");
        }
        assert!(!review.contains(['\u{1b}', '\u{202e}']));
        assert!(key(&mut app, Enter).is_none());
        assert!(key(&mut app, Esc).is_none());
        assert!(app.make_request(action, "forged").is_err());
        app.show_delivery_review(approve, &preview()).unwrap();
        for (w, h) in [(32, 12), (52, 16), (102, 28)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            let output = term
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(output.contains("Esc") && output.contains("Y"), "{output}");
        }
        let (op, ignored) = key(&mut app, Char('y')).unwrap();
        assert!(op == Op::Talk(action));
        let req = app.make_request(action, &ignored).unwrap();
        assert_eq!(
            req,
            json!({"action":"delivery_decide","project":"demo","expected_instance":"u-1",
            "version":1,"operation_id":"remote","approve":approve,"review_id":"reviewed-123"})
        );
        assert!(app.make_request(action, "twice").is_err());
    }
}

#[test]
fn delivery_card_groups_one_operation_and_preserves_its_last_receipt() {
    let mut app = delivery_app();
    app.project.clear();
    app.show_delivery_review(true, &preview()).unwrap();
    let mut last = card(46, "SUCCEEDED");
    last["body"]["receipt"] = json!({"commit":"candidate","pull_request":"https://github.com/demo/app/pull/12",
        "number":12,"digest":"recorded","confirmed_ms":1000,"reconciled":true});
    last["body"]["grant"] =
        json!({"approved_ms":100,"expires_ms":999,"actions":["open_pr"],"via_device":true});
    app.room
        .messages
        .extend([card(44, "QUEUED"), card(45, "ISSUED"), last]);
    app.reset();
    app.jump(Section::Deliveries);
    assert_eq!(
        app.rows
            .iter()
            .filter(|r| r.id == "delivery:remote")
            .count(),
        1
    );
    let row = &app.rows[app.selected];
    assert!(row.ops == [Op::Talk(Action::Inspect)]);
    assert!(row.detail.contains("https://github.com/demo/app/pull/12"));
    assert!(
        row.detail.contains("candidate")
            && row.detail.contains("recorded")
            && row.detail.contains("open_pr")
    );
    assert_eq!(app.selected_source().unwrap()["message_id"], 46);
    for action in [
        Action::ReviewDelivery(true),
        Action::DecideDelivery(true),
        Action::Follow,
        Action::AskFollow,
    ] {
        assert!(app.make_request(action, "stale").is_err());
    }
}

#[test]
fn delivery_access_needs_both_server_capabilities_and_explicit_permissions() {
    let mut app = delivery_app();
    let can_pair = |app: &mut App, access| {
        app.switch(Tab::Settings);
        app.rows
            .iter()
            .find(|r| r.id == "pair")
            .unwrap()
            .ops
            .contains(&Op::Talk(Action::Pair(access)))
    };
    assert!(can_pair(&mut app, Access::DeliveryView));
    assert!(can_pair(&mut app, Access::DeliveryConfirm));
    assert_eq!(
        Access::DeliveryConfirm.permissions(),
        json!(["read", "delivery_read", "delivery_confirm"])
    );
    assert_eq!(
        Access::DeliveryView.permissions(),
        json!(["read", "delivery_read"])
    );
    for (flag, caps, scope) in [
        (
            true,
            json!(["delivery.cards.v1"]),
            json!(["read", "delivery_read", "delivery_confirm"]),
        ),
        (
            true,
            json!(["delivery.cards.v1", "delivery.confirm.v1"]),
            json!(["read", "delivery_read", "confirm"]),
        ),
        (
            false,
            json!(["delivery.cards.v1", "delivery.confirm.v1"]),
            json!(["read", "delivery_read", "delivery_confirm"]),
        ),
    ] {
        app.room.delivery = delivery::Permissions::from_caps(
            &json!({"delivery_confirmation":flag,"capabilities":caps,"permissions":scope}),
        );
        assert!(!can_pair(&mut app, Access::DeliveryConfirm));
        assert!(can_pair(&mut app, Access::DeliveryView));
        app.switch(Tab::Conversation);
        app.jump(Section::Deliveries);
        assert!(app.rows[app.selected].ops == [Op::Talk(Action::Inspect)]);
        assert!(app.make_request(Action::ReviewDelivery(false), "").is_err());
    }
    app.room.delivery = Default::default();
    assert!(!can_pair(&mut app, Access::DeliveryView));
}
