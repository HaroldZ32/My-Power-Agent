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
    key(&mut app, Esc);
    app
}

fn key(app: &mut App, code: KeyCode) -> Option<(Op, String)> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn choices_use_original_message_and_version_and_never_replace_approval_with_text() {
    let mut app = room();
    app.selected = 0;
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
fn lost_workbench_receipts_keep_the_same_request_after_reauthorization() {
    let mut app = room();
    let payload = mint_random_hex(16).unwrap();
    let first = app.make_request(Action::Private, &payload).unwrap();
    let other = app.make_request(Action::Chat, &payload).unwrap();
    assert_ne!(first["request_id"], other["request_id"]);
    app.disconnect_views();
    assert!(app.room.messages.is_empty());
    app.scope_changed("demo", "u-1");
    assert_eq!(app.make_request(Action::Private, &payload).unwrap(), first);
    app.composer.draft.received(&other["request_id"]);
    assert_ne!(app.make_request(Action::Chat, &payload).unwrap(), other);
    app.scope_changed("demo", "u-2");
    app.data["board"]["instance"] = json!("u-2");
    let changed = app.make_request(Action::Private, &payload).unwrap();
    assert_ne!(changed["request_id"], first["request_id"]);
    app.scope_changed("demo", "u-1");
    app.data["board"]["instance"] = json!("u-1");
    assert_eq!(app.make_request(Action::Private, &payload).unwrap(), first);
    app.composer.draft.received(&first["request_id"]);
    assert_ne!(app.make_request(Action::Private, &payload).unwrap(), first);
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

fn preview_draft(app: &mut App, expected: &str) {
    assert!(matches!(key(app, Enter), Some((Op::Preview, value)) if value == expected));
    assert!(app.dialog.is_none());
    assert_eq!(app.composer.draft.editor.text, expected);
}

#[test]
fn paste_and_narrow_dialogs_never_convert_input_to_actions() {
    let mut app = room();
    for (width, height) in [(28, 10), (32, 12), (36, 14), (52, 17), (88, 25)] {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        app.switch(Tab::Conversation);
        app.composer.browsing = false;
        app.composer.draft = Default::default();
        app.paste("检查\n登录\tQyL\u{1b}");
        assert!(app.dialog.is_none());
        term.draw(|f| app.draw(f)).unwrap();
        let message = "检查\n登录 QyL";
        preview_draft(&mut app, message);
        // Render the confirmation that follows a successful review response.
        app.dialog = Some(Dialog::Confirm(Op::Talk(Action::Write), message.into()));
        term.draw(|f| app.draw(f)).unwrap();
        assert!(key(&mut app, Esc).is_none());
        assert_eq!(app.composer.draft.editor.text, message);
        key(&mut app, KeyCode::BackTab);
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

fn requested() -> App {
    let mut app = delivery_app();
    app.room.messages.clear();
    app.room.status["capabilities"] = json!(["delivery.plan.v1"]);
    app.data["board"]["project"] = json!("demo");
    app.data["board"]["status"] = json!("active");
    app.data["board"]["automatic"] = json!(false);
    app.data["board"]["orders"] = json!([{
        "id":"WO-login","outcome":"Login tests","state":"ACCEPTED",
        "delivery_requests":[{"method":"archive"},{"method":"github","base_ref":"refs/heads/develop",
                               "pull_request":true,"merge":false}],
        "integration":{"promoted_revision":2,"snapshot_id":"a".repeat(32)}
    }]);
    app.room.matters[0]["order_id"] = json!("WO-login");
    app.room.matters[0]["receipt"] = json!({"steps":[{"receipt":{"intake":{"revision":1}}}]});
    app.reset();
    app.jump(Section::Deliveries);
    app
}

#[test]
fn delivery_targets_are_available_only_for_promoted_open_requests() {
    let app = requested();
    let row = &app.rows[app.selected];
    assert_eq!(row.id, "targets:WO-login");
    assert_eq!(row.ops.len(), 3);
    assert!(row.detail.contains("refs/heads/develop"));
    for i in 0..8 {
        let mut app = requested();
        match i {
            0 => app.room.status["capabilities"] = json!([]),
            1 => app.project.clear(),
            2 => app.room.matters.clear(),
            3 => app.room.matters[0]["instance"] = json!("old"),
            4 => app.data["board"]["orders"][0]["state"] = json!("SUBMITTED"),
            5 => app.data["board"]["orders"][0]["integration"]["promoted_revision"] = Value::Null,
            6 => app.data["board"]["status"] = json!("paused"),
            _ => app.room.delivery = delivery::Permissions::default(),
        }
        app.reset();
        assert!(app.rows.iter().all(|r| !r.id.starts_with("targets:")));
    }
}

fn field(app: &App) -> &Editor {
    let Some(Dialog::Targets(form)) = &app.dialog else {
        panic!("expected destination form")
    };
    form.editor()
}

fn paste(app: &mut App, value: &str) {
    let Some(Dialog::Targets(form)) = &mut app.dialog else {
        panic!("expected destination form")
    };
    form.paste(value);
}

fn source() -> Value {
    json!({"uid":"u-1","action":"version.promote","order_id":"WO-login","revision":2,
        "snapshot_id":"a".repeat(32),"verification":{"passed":true,"snapshot_id":"a".repeat(32)}})
}

#[test]
fn delivery_targets_require_review_of_the_source_and_both_exact_destinations() {
    let mut app = requested();
    for _ in 0..2 {
        assert!(key(&mut app, Enter).is_none());
    }
    for (i, s) in [
        "/tmp/源码 包.tar",
        "owner/story",
        "delivery/login",
        "Login tests",
    ]
    .iter()
    .enumerate()
    {
        if i == 1 {
            assert!(key(&mut app, KeyCode::Up).is_none());
            assert_eq!(field(&app).text, "/tmp/源码 包.tar");
            assert!(key(&mut app, Enter).is_none());
        }
        paste(&mut app, s);
        assert!(key(&mut app, Enter).is_none());
    }
    assert_eq!(field(&app).text, "1");
    assert!(key(&mut app, Enter).is_none());
    paste(&mut app, &"F".repeat(40));
    assert!(matches!(
        key(&mut app, Enter),
        Some((Op::Talk(Action::CheckTargets), _))
    ));
    let draft = app.room.targets.take().unwrap();
    assert!(draft.get("request_id").is_none());
    assert!(app.make_request(Action::SaveTargets, "overwrite").is_err());

    let base = json!({"uid":"u-1","revision":1,"snapshot_id":"b".repeat(32)});
    for k in [
        "uid",
        "action",
        "revision",
        "order_id",
        "snapshot_id",
        "verification",
    ] {
        let mut wrong = source();
        wrong[k] = Value::Null;
        assert!(app.show_targets(draft.clone(), &wrong, &base).is_err());
    }
    for k in ["uid", "revision", "snapshot_id"] {
        let mut wrong = base.clone();
        wrong[k] = Value::Null;
        assert!(app.show_targets(draft.clone(), &source(), &wrong).is_err());
    }
    assert!(app.take_targets().is_err());
    for cancel in [true, false] {
        app.show_targets(draft.clone(), &source(), &base).unwrap();
        let body = app.review_text(Action::SaveTargets, "overwrite");
        for v in [
            "demo",
            "WO-login",
            "u-1",
            "V2",
            "/tmp/源码 包.tar",
            "owner/story",
            "Login tests",
            "refs/heads/develop",
            "refs/heads/delivery/login",
            &"f".repeat(40),
            &"b".repeat(32),
            &"a".repeat(32),
        ] {
            assert!(body.contains(v), "{v}");
        }
        for (width, height) in [(32, 12), (52, 18), (96, 28)] {
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            for _ in 0..14 {
                term.draw(|f| app.draw(f)).unwrap();
                key(&mut app, KeyCode::Down);
            }
        }
        assert!(key(&mut app, Enter).is_none());
        if cancel {
            assert!(key(&mut app, Char('n')).is_none());
            assert!(app.take_targets().is_err());
        }
    }
    assert!(matches!(
        key(&mut app, Char('Y')),
        Some((Op::Talk(Action::SaveTargets), _))
    ));
    let mut req = app.take_targets().unwrap();
    assert!(req
        .as_object_mut()
        .unwrap()
        .remove("request_id")
        .unwrap()
        .is_string());
    assert_eq!(
        req,
        json!({"action":"delivery.plan","expected_instance":"u-1","version":9,
       "order_id":"WO-login","revision":2,"snapshot_id":"a".repeat(32),
       "targets":[{"method":"archive","destination":"/tmp/源码 包.tar"},
            {"method":"github","destination":{"repository":"owner/story","base_ref":"refs/heads/develop",
                "target_ref":"refs/heads/delivery/login","pull_request":{"title":"Login tests"}},
             "baseline":{"revision":1,"snapshot_id":"b".repeat(32),"commit":"f".repeat(40)}}]})
    );
    assert!(app.take_targets().is_err());
}

#[test]
fn delivery_targets_keep_methods_independent_and_fail_closed() {
    let mut app = requested();
    let plan = json!({"id":"WO-plan","state":"READY","delivery_plan":{
        "order_id":"WO-login","revision":2,"requests":[{"method":"archive"}],"delivery_ids":null}});
    app.data["board"]["orders"]
        .as_array_mut()
        .unwrap()
        .push(plan);
    app.reset();
    app.jump(Section::Deliveries);
    assert!(app.rows[app.selected].ops == [Op::Talk(Action::Prepare(Choice::Github))]);
    key(&mut app, Enter);
    for s in [
        "https://owner:secret@example.invalid",
        "a/b/c",
        "user@host/test",
        "line\nbreak",
    ] {
        paste(&mut app, s);
        assert!(key(&mut app, Enter).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Targets(_))));
        key(&mut app, Esc);
        assert!(app.room.targets.is_none());
        key(&mut app, Enter);
    }
    paste(&mut app, "demo/app");
    key(&mut app, Enter);
    paste(&mut app, "develop");
    key(&mut app, Enter);
    assert_eq!(field(&app).text, "develop");
    key(&mut app, Esc);
    app.data["board"]["orders"][1]["state"] = json!("CANCELLED");
    app.reset();
    app.jump(Section::Deliveries);
    assert_eq!(app.rows[app.selected].ops.len(), 3);
    app.data["board"]["orders"][1]["delivery_plan"]["delivery_ids"] = json!(["D-existing"]);
    app.reset();
    app.jump(Section::Deliveries);
    assert!(app.rows[app.selected].ops == [Op::Talk(Action::Prepare(Choice::Github))]);

    let mut app = requested();
    app.begin_targets(Choice::Archive);
    paste(&mut app, "../bad.tar");
    assert!(key(&mut app, Enter).is_none());
    assert_eq!(field(&app).text, "../bad.tar");
    key(&mut app, Esc);
    app.begin_targets(Choice::Archive);
    paste(&mut app, "/tmp/ok.tar");
    assert!(matches!(
        key(&mut app, Enter),
        Some((Op::Talk(Action::CheckTargets), _))
    ));
    let draft = app.room.targets.take().unwrap();
    app.show_targets(draft, &source(), &Value::Null).unwrap();
    assert!(!app.review_text(Action::SaveTargets, "").contains("develop"));
    app.data["board"]["version"] = json!(10);
    assert!(app.take_targets().is_err());
}

fn submitted_goal() -> App {
    let mut app = room();
    let board = &mut app.data["board"];
    board["project"] = json!("demo");
    board["status"] = json!("active");
    board["project_version"] = json!({"revision":3,"snapshot_id":"base"});
    board["orders"] = json!([
        {"id":"WO-login","state":"SUBMITTED","version":7,"owner":"41","outcome":"Login tests",
         "acceptance":"existing and new tests","result":"Leader checked both changes","delivery_run":"lead-review",
         "integration":{"kind":"goal","id":"group-2","state":"ready","check_id":"WO-check",
           "revision":3,"submission_version":7,"snapshot_id":"candidate",
           "verification":{"owner":"42","order_id":"WO-check","version":4,"run":"verified-run",
               "checks":"unit + integration","evidence":"8 passed\nEsc\u{1b}","passed":true,
               "snapshot_id":"candidate","root":"checked-root"}}},
        {"id":"WO-1","parent":"WO-login","state":"ACCEPTED","owner":"43",
         "outcome":"login failure","result":"negative tests","snapshot_id":"work-1"},
        {"id":"WO-check","parent":"WO-login","state":"ACCEPTED","owner":"42","delivery_run":"verified-run",
         "version":4,"result":"8 passed\nEsc\u{1b}","acceptance":"unit + integration"}
    ]);
    app.reset();
    app.selected = app.rows.iter().position(|r| r.id == "WO-login").unwrap();
    app
}

#[test]
fn text_acceptance_footer_clicks_use_the_visible_dialog() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    for (width, note) in [(88u16, false), (88, true), (48, false), (48, true)] {
        let mut app = room();
        app.pointer.enabled = true;
        app.data["board"]["project"] = json!("demo");
        app.data["board"]["status"] = json!("active");
        app.data["board"]["orders"] = json!([{
            "id":"WO-text","state":"SUBMITTED","owner":"41","owner_verified":true,
            "version":5,"result":mint_random_hex(8).unwrap(),"outcome":mint_random_hex(8).unwrap(),
            "text_acceptance":{"order_id":"WO-text","order_version":5,"review_id":mint_random_hex(16).unwrap()}
        }]);
        app.switch(Tab::Tasks);
        app.selected = app.rows.iter().position(|r| r.id == "WO-text").unwrap();
        key(&mut app, Enter);
        key(&mut app, Enter);
        let mut term = Terminal::new(TestBackend::new(width, 28)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let cells = &term.backend().buffer().content;
        let yes = cells.iter().rposition(|c| c.symbol() == "Y").unwrap();
        let pos = if note {
            yes + cells[yes..].iter().position(|c| c.symbol() == "E").unwrap()
        } else {
            yes
        };
        let event = |kind| MouseEvent {
            kind,
            column: pos as u16 % width,
            row: pos as u16 / width,
            modifiers: KeyModifiers::empty(),
        };
        assert!(app
            .mouse(event(MouseEventKind::Down(MouseButton::Left)))
            .is_none());
        let clicked = app.mouse(event(MouseEventKind::Up(MouseButton::Left)));
        if note {
            assert!(clicked.is_none());
            assert!(matches!(app.dialog, Some(Dialog::Write(Op::Accept, _))));
        } else {
            let Some((Op::AcceptText, shown)) = clicked else {
                panic!("confirmation missing at {width}")
            };
            assert_eq!(app.reviewed_text_request(&shown).unwrap()["id"], "WO-text");
            assert!(app.reviewed_text_request("null").is_err());
        }
    }
}

#[test]
fn text_acceptance_requires_a_fresh_explicit_confirmation_and_checks_the_receipt() {
    for tab in [Tab::Conversation, Tab::Tasks] {
        let mut app = room();
        let proof = mint_random_hex(16).unwrap();
        let evidence = mint_random_hex(8).unwrap();
        app.data["board"]["project"] = json!("demo");
        app.data["board"]["status"] = json!("active");
        app.data["board"]["orders"] = json!([{
            "id":"WO-text","state":"SUBMITTED","owner":"41","owner_verified":true,
            "version":5,"result":evidence,"outcome":mint_random_hex(8).unwrap(),
            "text_acceptance":{"order_id":"WO-text","order_version":5,"review_id":proof}
        }]);
        app.switch(tab);
        app.selected = app.rows.iter().position(|r| r.id == "WO-text").unwrap();
        for cancel in [true, false] {
            assert!(key(&mut app, Enter).is_none());
            assert!(key(&mut app, Enter).is_none());
            assert!(matches!(
                app.dialog,
                Some(Dialog::Confirm(Op::AcceptText, _))
            ));
            let mut terminal = Terminal::new(TestBackend::new(88, 28)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(screen.contains(&evidence) && !screen.contains(&proof));
            app.paste("Y\n\u{1b}");
            assert!(key(&mut app, Enter).is_none());
            if cancel {
                assert!(key(&mut app, Esc).is_none());
                assert!(app.dialog.is_none());
            }
        }
        assert!(key(&mut app, Char('e')).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Write(Op::Accept, _))));
        assert!(key(&mut app, Enter).is_none());
        let Some((Op::AcceptText, shown)) = key(&mut app, Char('Y')) else {
            panic!()
        };
        let req = app.reviewed_text_request(&shown).unwrap();
        assert_eq!(req["id"], "WO-text");
        assert_eq!(req["expected_instance"], "u-1");
        assert_eq!(req["text_acceptance"]["review_id"], proof);
        assert!(req.get("note").is_none());
        let receipt = json!({"id":"WO-text","version":10,"state":"ACCEPTED",
            "text_acceptance":req["text_acceptance"]});
        assert!(text_acceptance::check_receipt(&req, &receipt).is_ok());
        for field in ["id", "version", "state", "text_acceptance"] {
            let mut stale = receipt.clone();
            stale[field] = Value::Null;
            assert!(text_acceptance::check_receipt(&req, &stale).is_err());
        }
        app.data["board"]["version"] = json!(10);
        assert!(app.reviewed_text_request(&shown).is_err());
        app.data["board"]["orders"][0]["text_acceptance"] = Value::Null;
        key(&mut app, Enter);
        key(&mut app, Enter);
        assert!(key(&mut app, Enter).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Write(Op::Accept, _))));
        let note = format!("验{}收", mint_random_hex(8).unwrap());
        app.paste(&format!("{}\r\n\u{1b}Y", note));
        assert!(matches!(&app.dialog,Some(Dialog::Write(Op::Accept,editor))
            if editor.text.contains(&note) && !editor.text.chars().any(char::is_control)));
        assert!(key(&mut app, Enter).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Confirm(Op::Accept, _))));
        assert!(
            matches!(key(&mut app,Char('Y')),Some((Op::Accept,value)) if value.contains(&note))
        );
    }
}

#[test]
fn integrated_goal_never_offers_ordinary_acceptance() {
    let app = submitted_goal();
    let row = &app.rows[app.selected];
    assert!(
        !row.ops.contains(&Op::Accept),
        "accept rejects integrated goals"
    );
    assert!(row.ops.contains(&Op::Rework));
    assert!(row.detail.contains("verified-run") && row.detail.contains("8 passed"));
}

#[test]
fn integrated_goal_pins_the_candidate_and_requires_explicit_review_on_both_consoles() {
    for (tab, width, height) in [(Tab::Conversation, 32, 12), (Tab::Tasks, 44, 14)] {
        let mut app = submitted_goal();
        app.switch(tab);
        app.selected = app.rows.iter().position(|r| r.id == "WO-login").unwrap();
        let row = &app.rows[app.selected];
        assert!(row.ops == [Op::Promote, Op::Rework]);
        for s in [
            "demo",
            "u-1",
            "v3 → v4",
            "candidate",
            "checked-root",
            "verified-run",
            "unit + integration",
            "Lead",
            "lead-review",
            "WO-1",
            "negative tests",
            "8 passed\\nEsc",
        ] {
            assert!(row.detail.contains(s), "{s}");
        }
        assert!(!row.detail.contains('\u{1b}'));
        assert!(app.promotion_request(" ").is_err());
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        for cancel in [true, false] {
            for _ in 0..3 {
                assert!(key(&mut app, Enter).is_none());
            }
            let Some(Dialog::Write(Op::Promote, editor)) = &mut app.dialog else {
                panic!("missing review note")
            };
            editor.insert(" reviewed Y\n通过 ");
            assert!(key(&mut app, Enter).is_none());
            assert!(matches!(app.dialog, Some(Dialog::Confirm(Op::Promote, _))));
            assert!(key(&mut app, Enter).is_none());
            let mut screens = String::new();
            for _ in 0..36 {
                term.draw(|f| app.draw(f)).unwrap();
                screens.extend(term.backend().buffer().content.iter().map(|c| c.symbol()));
                assert!(key(&mut app, KeyCode::Down).is_none());
            }
            for s in ["reviewed", "verified-run", "negative tests"] {
                assert!(screens.contains(s), "{s}");
            }
            if cancel {
                assert!(key(&mut app, Char('n')).is_none());
                assert!(app.dialog.is_none());
            }
        }
        let Some((Op::Promote, note)) = key(&mut app, Char('Y')) else {
            panic!("not promoted")
        };
        assert_eq!(
            app.promotion_request(&note).unwrap(),
            json!({
                "action":"version.promote","revision":3,"id":"WO-login","order_version":7,
                "integration_id":"group-2","snapshot_id":"candidate","verification_run":"verified-run",
                "note":"reviewed Y 通过"
            })
        );
        app.project = "different".into();
        assert!(app.promotion_request(&note).is_err());
    }
}

#[test]
fn integrated_goal_keeps_rework_when_proof_is_missing_or_stale() {
    for (field, value) in [
        ("/instance", Value::Null),
        ("/project_version/revision", json!(4)),
        ("/orders/0/acceptance", Value::Null),
        ("/orders/0/outcome", json!("")),
        ("/orders/0/version", json!(8)),
        ("/orders/0/integration/verification", Value::Null),
        ("/orders/0/integration/verification/passed", json!(false)),
        (
            "/orders/0/integration/verification/snapshot_id",
            json!("different"),
        ),
        ("/orders/0/integration/verification/run", json!("")),
        ("/orders/0/integration/verification/root", Value::Null),
        ("/orders/0/integration/verification/owner", json!("41")),
        ("/orders/2/delivery_run", json!("new-run")),
        ("/orders/2/result", json!("retested")),
        ("/orders/2/state", json!("SUBMITTED")),
        ("/leader", json!("different")),
    ] {
        let mut app = submitted_goal();
        *app.data["board"].pointer_mut(field).unwrap() = value;
        assert!(app.promotion_request("yes").is_err(), "{field}");
        app.reset();
        assert!(app.rows[app.selected].ops == [Op::Rework], "{field}");
        assert!(key(&mut app, Enter).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Write(Op::Rework, _))));
    }
    let mut app = submitted_goal();
    app.data["board"]["orders"][0]["integration"] = Value::Null;
    app.reset();
    assert!(app.rows[app.selected].ops == [Op::Accept, Op::Rework]);
}

#[test]
fn integrated_goal_shows_the_approved_version_after_the_project_moves_on() {
    let mut app = submitted_goal();
    let board = &mut app.data["board"];
    board["project_version"]["revision"] = json!(6);
    let goal = &mut board["orders"][0];
    goal["state"] = json!("ACCEPTED");
    goal["integration"]["promoted_revision"] = json!(4);
    goal["note"] = json!("reviewed");
    app.reset();
    let row = &app.rows[app.selected];
    assert!(row.ops.is_empty());
    for s in ["v4", "candidate", "verified-run", "8 passed", "reviewed"] {
        assert!(row.detail.contains(s), "{s}");
    }
    assert!(!row.detail.contains("v6"));
}

fn discussion() -> App {
    let mut app = room();
    app.data["board"]["orders"] = json!([
        {"id":"WO-login","owner":"41","outcome":"Login","state":"QUEUED"},
        {"id":"WO-note","parent":"WO-login","outcome":"Instructions","state":"QUEUED"}]);
    app.room.meetings = meetings::Meetings {
        read: true,
        speak: true,
        decide: true,
        manage: true,
        cards: vec![json!({
        "meeting_id":"RM-sample","instance":"u-1","project":"demo","revision":14,"topic":"跨设备登录",
        "goal":"WO-login","phase":"WAITING_USER","next":"decision","participants":3,"ready":3,"opinions":3,"round":1,"draft_ready":true,
        "question":{"text":"锁定多久？","impact":"重试测试","options":["十分钟","三十分钟"],"question_id":"Q-period","revision":2,
        "required":true,"invitation":50}})],
        ..Default::default()
    };
    app.room.messages.push(json!({"message_id":50,"kind":"meeting","matter_id":"RM-sample",
        "project":"demo","instance":"u-1","body":{"event":"invitation","meeting_id":"RM-sample","data":{"question":{"revision":1,"text":"旧题"}}}}));
    app.room.matters.push(json!({"matter_id":"RM-sample","instance":"u-1","project":"demo","goal":"锁定多久？","revision":2}));
    app.reset();
    app.jump(Section::Meetings);
    app
}

#[test]
fn meeting_actions_answer_only_the_current_question_and_do_not_edit_ordinary_matters() {
    let mut app = discussion();
    let choose = Op::Talk(Action::Meeting(Meet::Choose(1)));
    assert!(app.rows[app.selected].ops.contains(&choose));
    assert!(app.pick_label(choose).contains("三十分钟"));
    assert!(app.rows[app.selected].detail.contains("3/3"));
    app.begin(choose);
    assert!(key(&mut app, Enter).is_none());
    assert!(matches!(key(&mut app,Char('y')),Some((op,_)) if op==choose));
    assert_eq!(
        app.meeting_request(Meet::Choose(1), "ignored").unwrap(),
        json!({"action":"meeting.decide",
        "meeting_id":"RM-sample","project":"demo","expected_instance":"u-1","question_id":"Q-period","revision":2,"choice":"B"})
    );
    let clarify = app
        .meeting_request(Meet::Speak("clarify"), "Whose account?")
        .unwrap();
    assert_eq!(clarify["action"], "meeting.speak");
    assert_eq!(clarify["kind"], "clarify");
    assert_eq!(
        app.meeting_request(Meet::Version, "1").unwrap()["revision"],
        1
    );
    assert!(app.meeting_request(Meet::Version, "0").is_err());
    for id in ["message:50", "matter:RM-sample"] {
        let row = app.rows.iter().find(|r| r.id == id).unwrap();
        assert!(row.ops.iter().all(|op| matches!(
            op,
            Op::Talk(Action::Meeting(Meet::Locate) | Action::Inspect)
        )));
    }
    app.room.meetings.cards[0]["question"]["decision"] =
        json!({"selection":"十分钟","message_id":56});
    app.reset();
    app.jump(Section::Meetings);
    assert!(app.meeting_request(Meet::Choose(1), "").is_err());
    assert!(!app.rows[app.selected].ops.contains(&choose));
    assert!(app.rows[app.selected].detail.contains("#56"));
    app.data["board"]["instance"] = json!("replacement");
    assert!(app.meeting_request(Meet::Speak("comment"), "hi").is_err());
}

#[test]
fn pairing_separates_meeting_speech_and_decision_and_fails_closed_without_capabilities() {
    let mut app = room();
    assert!(app
        .make_request(Action::Pair(Access::MeetingFull), "demo")
        .is_err());
    let mut app = discussion();
    for (access, speak, decide) in [
        (Access::MeetingRead, false, false),
        (Access::MeetingSpeak, true, false),
        (Access::MeetingDecide, false, true),
        (Access::MeetingFull, true, true),
    ] {
        let req = app.make_request(Action::Pair(access), "demo").unwrap();
        let allowed = items(&req["permissions"]);
        assert!(allowed.contains(&json!("meeting_read")));
        assert_eq!(allowed.contains(&json!("meeting_speak")), speak);
        assert_eq!(allowed.contains(&json!("meeting_decide")), decide);
        assert!(!allowed.contains(&json!("confirm")));
        app.room.meetings.manage = false;
        app.room.meetings.speak = speak;
        app.room.meetings.decide = decide;
        app.reset();
        app.jump(Section::Meetings);
        assert_eq!(app.meeting_request(Meet::Choose(0), "").is_ok(), decide);
        assert_eq!(
            app.meeting_request(Meet::Speak("comment"), "hello").is_ok(),
            speak
        );
        assert!(app.meeting_request(Meet::Cancel, "").is_err());
        app.room.meetings.speak = true;
        app.room.meetings.decide = true;
    }
}

#[test]
fn meeting_form_reviews_one_goal_with_the_explicit_subset_and_cancels_without_writing() {
    let mut app = discussion();
    let start = Op::Talk(Action::Meeting(Meet::Start));
    assert!(!app
        .rows
        .iter()
        .find(|row| row.id == "WO-note")
        .unwrap()
        .ops
        .contains(&start));
    app.selected = app
        .rows
        .iter()
        .position(|row| row.id == "WO-login")
        .unwrap();
    assert!(app.rows[app.selected].ops.contains(&start));
    app.begin(start);
    assert!(key(&mut app, Enter).is_none());
    for input in [
        "跨设备登录",
        "锁定多久？",
        "验收时间",
        "十分钟 | 三十分钟",
        "WO-note",
        "41，42",
        "技术",
    ] {
        let Some(Dialog::Meeting(f)) = &mut app.dialog else {
            panic!("missing meeting form")
        };
        f.paste(input);
        for (w, h) in [(28, 10), (40, 14), (84, 26)] {
            Terminal::new(TestBackend::new(w, h))
                .unwrap()
                .draw(|frame| app.draw(frame))
                .unwrap();
        }
        let op = key(&mut app, Enter);
        if input == "技术" {
            assert!(matches!(
                op,
                Some((Op::Talk(Action::Meeting(Meet::Preview)), _))
            ))
        } else {
            assert!(op.is_none());
        }
    }
    let q = app.meeting_request(Meet::Preview, "").unwrap();
    assert_eq!(
        q,
        json!({"action":"meeting.preview","expected_instance":"u-1","goal":"WO-login",
        "topic":"跨设备登录","question":"锁定多久？","impact":"验收时间","options":["十分钟","三十分钟"],
        "affected":["WO-note"],"participants":["41","42"],"kind":"technical"})
    );
    assert!(app.meeting_request(Meet::Open, "").is_err());
    app.begin(start);
    key(&mut app, Esc);
    assert!(app.room.meetings.proposal.is_none());
    assert!(app.meeting_request(Meet::Preview, "").is_err());
}

#[test]
fn meeting_retries_only_the_selected_participant_and_displays_project_pauses() {
    let mut app = discussion();
    let m = &mut app.room.meetings.cards[0];
    m["phase"] = json!("EXCHANGE");
    m["next"] = json!("verify_or_resume_meeting");
    m["project_status"] = json!("paused");
    m["failures"] = json!([{"agent":"42","run":"r1"},{"agent":"43","run":"r2"}]);
    app.reset();
    app.jump(Section::Meetings);
    let action = Meet::Retry(Some(1));
    let row = &app.rows[app.selected];
    assert!(row.ops.contains(&Op::Talk(Action::Meeting(action))));
    assert!(row.detail.contains(tr("Project paused", "项目已暂停")));
    assert!(app.meeting_label(action).contains("#43"));
    let r = app.meeting_request(action, "").unwrap();
    assert_eq!(r["run"], "r2");
    assert_eq!(r["meeting_revision"], 14);
    assert!(r["no_effect"].is_null());
    assert!(app.meeting_request(Meet::Retry(Some(2)), "").is_err());
    app.room.meetings.cards[0]["reconciliation"] = json!(["r2"]);
    assert!(app
        .meeting_label(action)
        .contains(tr("Verify no effect", "核实未生效")));
    let r = app.meeting_request(action, "").unwrap();
    assert_eq!(r["no_effect"], true);
    assert!(r["note"].is_string());
    let other = app.meeting_request(Meet::Retry(Some(0)), "").unwrap();
    assert!(other["no_effect"].is_null());
}

#[test]
fn start_in_composer_keeps_hotkeys_and_pasted_commands_literal() {
    let mut app = App {
        tab: Tab::Conversation,
        project: "demo".to_owned(),
        data: json!({"board":{"instance":"u-1"}}),
        ..App::default()
    };
    app.reset();
    for c in "qPriL9中文".chars() {
        assert!(key(&mut app, Char(c)).is_none());
    }
    assert!(!app.quit);
    assert!(app.dialog.is_none());
    preview_draft(&mut app, "qPriL9中文");
    key(&mut app, Switch);
    key(&mut app, KeyCode::BackTab);
    preview_draft(&mut app, "qPriL9中文");
}

#[tokio::test(start_paused = true)]
async fn delayed_receipt_retries_only_the_lookup_and_filters_buffered_output() {
    let mut attempts = 0;
    let mut buffered = PendingDeltas::default();
    buffered.push("other", "foreign");
    buffered.push("mine", "首");
    buffered.push("mine", "尾");
    let op = lookup_turn(|| {
        attempts += 1;
        let attempt = attempts;
        async move {
            match attempt {
                1 => std::future::pending().await,
                2 => Err("transient".into()),
                _ => Ok(json!({"operation_id":"mine"})),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(attempts, 3);
    assert_eq!(buffered.take(&op), "首尾");
    assert_eq!(buffered.take("other"), "");
    let mut attempts = 0;
    assert!(lookup_turn(|| {
        attempts += 1;
        async { Err("still offline".into()) }
    })
    .await
    .is_none());
    assert_eq!(attempts, 5);
}

#[test]
fn meeting_room_command_and_goal_open_an_independent_view() {
    let mut app = discussion();
    let task = app.rows.iter().find(|r| r.id == "WO-login").unwrap();
    assert!(task.ops.contains(&Op::Talk(Action::Meeting(Meet::Goal))));
    assert!(matches!(
        app.begin(Op::Talk(Action::Jump(Section::Meetings))),
        Some((Op::Talk(Action::Meeting(Meet::Center)), _))
    ));
    let mut previous = room();
    previous.project = String::new();
    previous.scroll = 11;
    previous.selected = 1;
    previous.composer.draft.editor.insert("带回原项目");
    app.room.meetings.search = true;
    app.room.meetings.cards.extend([
        json!({"meeting_id":"old","redirect":"second","phase":"CANCELLED"}),
        json!({"meeting_id":"second","redirect":"RM-sample","phase":"CANCELLED"}),
    ]);
    let index = app.current_meeting("old").unwrap();
    assert_eq!(index, 0);
    app.room.meetings.cards[2]["redirect"] = json!("old");
    assert!(app.current_meeting("old").is_err());
    app.set_conference(&mut previous, index);
    for (w, h) in [(32, 12), (84, 26), (46, 15)] {
        Terminal::new(TestBackend::new(w, h))
            .unwrap()
            .draw(|frame| app.draw(frame))
            .unwrap();
    }
    key(&mut app, Char('/'));
    app.paste("会议\n材料");
    key(&mut app, Esc);
    assert!(app.conference.is_some());
    assert!(matches!(
        key(&mut app, Char('t')),
        Some((Op::Talk(Action::Meeting(Meet::Events)), _))
    ));
    assert_eq!(
        app.meeting_request(Meet::Choose(1), "").unwrap()["revision"],
        2
    );
    key(&mut app, Esc);
    assert!(app.project.is_empty());
    assert_eq!((app.selected, app.scroll), (1, 11));
    assert_eq!(app.composer.draft.editor.text, "带回原项目");
    assert!(app.composer.browsing);
}

#[test]
fn v26_retired_run_is_never_matched_as_project_start() {
    for capabilities in [
        json!([]),
        json!(["execution.grants.v1"]),
        json!(["order.dispatch.v1"]),
    ] {
        let mut app = room();
        app.composer.browsing = false;
        app.data["board"]["capabilities"] = capabilities;
        for ch in "/run".chars() {
            assert!(key(&mut app, Char(ch)).is_none());
        }
        assert!(key(&mut app, Enter).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
    }
}

#[test]
fn v26_project_forms_never_copy_the_draft_or_downgrade_to_send() {
    let mut app = room();
    app.composer.draft.editor.insert("unshared");
    assert!(app.make_request(Action::Write, "unshared").is_err());
    assert!(app.begin_action(Some(Form::Read)).is_none());
    assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
    app.data["action_caps"] = json!({"project":"demo","instance":"u-1","policy_version":4,"capabilities":["conversation.actions.v2"]});
    let (op, raw) = app.begin_action(Some(Form::Query)).unwrap();
    assert!(op == Op::ReviewAction);
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap(),
        json!({"kind":"query"})
    );
    assert!(app.begin_action(Some(Form::Move)).is_none());
    for value in ["WO-1", "2"] {
        app.paste(value);
        assert!(key(&mut app, Enter).is_none());
    }
    app.paste("1");
    let (op, raw) = key(&mut app, Enter).unwrap();
    assert!(op == Op::ReviewAction);
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap(),
        json!({"kind":"move","order_id":"WO-1","order_version":2,"position":1,"board_version":9})
    );
    assert_eq!(app.composer.draft.editor.text, "unshared");
}

#[test]
fn verified_mention_follows_only_the_unchanged_selection_in_this_panel() {
    use composer::Draft;
    use KeyCode::{Char, Enter};
    let press = |app: &mut App, code| assert!(app.key(KeyEvent::from(code)).is_none());
    let mut app = App {
        project: "demo".into(),
        tab: Tab::Conversation,
        data: json!({"board":{"instance":"v","seats":{"42":{"display_name":"person"}}}}),
        ..App::default()
    };
    app.reset();
    app.room.status = json!({"version":1,"policy":{"secretary":{"harness":"pi","model":"fixture"}},"capabilities":["secretary.interpret.v1"]});
    let reference = json!({"agent_id":"42","member_ref":"ref-a"});
    app.data["board"]["member_refs"]["42"] = reference.clone();
    press(&mut app, Char('@'));
    press(&mut app, Enter);
    press(&mut app, Char('x'));
    let original = app.composer.draft.editor.text.clone();
    assert_eq!(
        app.composer.draft.mention(&app.data["board"]).unwrap(),
        Some(reference)
    );
    assert!(!original.contains("ref-a"));
    app.dialog = None;
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Delete);
    app.paste("@");
    assert_eq!(app.composer.draft.editor.text, original);
    assert!(app.composer.draft.mention(&app.data["board"]).is_err());
    app.composer.draft = Draft::default();
    app.paste(&original);
    assert!(app
        .composer
        .draft
        .mention(&app.data["board"])
        .unwrap()
        .is_none());
    app.dialog = None;
    app.composer.draft = Draft::default();
    press(&mut app, Char('@'));
    app.data["board"]["member_refs"]["42"]["member_ref"] = json!("ref-b");
    press(&mut app, Enter);
    assert!(app.composer.draft.mention(&app.data["board"]).is_err());
    app.composer.draft = Draft::default();
    press(&mut app, Char('@'));
    press(&mut app, Enter);
    app.switch(Tab::Work);
    app.switch(Tab::Conversation);
    assert!(app.composer.draft.mention(&app.data["board"]).is_err());
}
