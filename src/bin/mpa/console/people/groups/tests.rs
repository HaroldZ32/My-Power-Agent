use super::*;
use ratatui::backend::TestBackend;
use KeyCode::{Char, Down, Enter, Esc};

fn key(app: &mut App, code: KeyCode) -> Option<(Op, String)> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn app() -> App {
    let mut app = App {
        tab: Tab::People,
        project: "unchanged".into(),
        ..App::default()
    };
    app.room.status = json!({"capabilities":["work.groups.v1","work.links.v1"]});
    app.composer.draft.editor.insert("不要发送");
    let person = json!({"display_name":"同名","agent_id":"18","identity":"profile-18",
        "appointment":"hired-3","role":"member","groups":["G-1"]});
    let one = json!({"group_id":"G-1","name":"后端","members":1,"contact":"18","orders":1,"blocked":0,"decisions":0,"archived":false});
    let two = json!({"group_id":"G-2","name":"后端","members":0,"orders":0,"blocked":0,"decisions":0,"archived":false});
    let order = json!({"project":"alpha","instance":"alpha-1","order_id":"WO-3","group_id":"G-1","outcome":"订单页","collaborators":[],"phase":"queued"});
    app.people.groups = Some(Groups {
        list: json!({"project":"alpha","instance":"alpha-1","version":4,"status":"active",
             "groups":[one,two],"roster":[person],"ungrouped":{"group_id":"ungrouped"}}),
        detail: json!({"group":one,"members":[person],"orders":[order]}),
        ..Groups::default()
    });
    app.reset();
    app
}

fn check_footer(app: &mut App, width: u16, expected: &str) {
    let mut ui = Terminal::new(TestBackend::new(width, 12)).unwrap();
    ui.draw(|f| app.draw(f)).unwrap();
    let screen = ui.backend().buffer().content();
    let footer = screen[screen.len() - usize::from(width)..]
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    // TestBackend inserts a blank continuation cell for each wide character.
    assert_eq!(
        footer.replace(' ', ""),
        expected.replace(' ', ""),
        "{footer}"
    );
}

fn review_pending_group(app: &mut App) {
    key(app, Enter);
    let group = app.people.groups.as_mut().unwrap();
    group.mode = Mode::Review {
        preview: group.pending.take().unwrap(),
        apply: Value::Null,
    };
    app.reset();
}

#[test]
fn group_footers_keep_help_and_edit_keys_visible_in_both_languages() {
    // The CLI language is process-wide. Isolate the Chinese rendering so
    // other tests can keep drawing in English in parallel.
    const ZH: &str = "MPA_TEST_GROUP_FOOTERS_ZH";
    if std::env::var_os(ZH).is_some() {
        crate::language::toggle();
    } else {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(ZH, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let mut app = app();
    let narrow = |app: &mut App, en: &str, zh: &str| check_footer(app, 32, tr(en, zh));
    narrow(
        &mut app,
        "M Members G Assign A Ask ? Help",
        "M 成员 G 分配 A 询问 ? 帮助",
    );
    key(&mut app, Char('?'));
    assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
    key(&mut app, Esc);
    app.room.status = json!({"capabilities":["work.groups.v1"]});
    narrow(
        &mut app,
        "M Members G Assign D List ? Help",
        "M 成员 G 分配 D 小组 ? 帮助",
    );
    key(&mut app, Char('e'));
    narrow(&mut app, "Enter Review Esc Cancel", "Enter 核对 Esc 取消");
    key(&mut app, Esc);
    key(&mut app, Down);
    key(&mut app, Char('t'));
    narrow(&mut app, "Enter Review Esc Cancel", "Enter 核对 Esc 取消");
    key(&mut app, Esc);
    key(&mut app, Down);
    key(&mut app, Char('g'));
    narrow(
        &mut app,
        "Space Collab Enter Primary Esc",
        "空格 协作 Enter 主责 Esc 取消",
    );
    check_footer(
        &mut app,
        88,
        tr(
            "Space Collaborator Enter Primary Esc Cancel",
            "空格 协作组 Enter 主责组 Esc 取消",
        ),
    );
    key(&mut app, Esc);
    app.people.groups.as_mut().unwrap().detail = Value::Null;
    app.reset();
    narrow(
        &mut app,
        "N New Enter Open / Find ? Help",
        "N 新建 Enter 打开 / 查找 ? 帮助",
    );
    key(&mut app, Char('/'));
    narrow(&mut app, "Enter Search Esc Cancel", "Enter 搜索 Esc 取消");
    key(&mut app, Esc);
    key(&mut app, Char('n'));
    narrow(
        &mut app,
        "Enter Members Esc Cancel",
        "Enter 选成员 Esc 取消",
    );
    app.people_paste("Build");
    key(&mut app, Enter);
    narrow(
        &mut app,
        "Space✓ C Contact Enter Check Esc",
        "空格选 C联络人 Enter核对 Esc取消",
    );
    check_footer(
        &mut app,
        88,
        tr(
            "Space Member C Contact Enter Review Esc Cancel",
            "空格 成员 C 联络人 Enter 核对 Esc 取消",
        ),
    );
    review_pending_group(&mut app);
    narrow(
        &mut app,
        "Y Save ↑↓ Inspect Esc Cancel",
        "Y 保存 ↑↓ 逐条核对 Esc 取消",
    );
}

#[test]
fn group_member_selection_and_review_scroll_without_skipping_lines() {
    let mut app = app();
    key(&mut app, Char('m'));
    let mut ui = Terminal::new(TestBackend::new(32, 12)).unwrap();
    for review in [false, true] {
        if review {
            review_pending_group(&mut app);
        }
        let lines = (0..12).map(|i| format!("line-{i:02}")).collect::<Vec<_>>();
        app.rows[0].detail = lines.join("\n");
        for direction in [KeyCode::PageDown, KeyCode::PageUp] {
            let mut seen = BTreeSet::new();
            for _ in 0..=lines.len() {
                ui.draw(|f| app.draw(f)).unwrap();
                let screen = ui
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>();
                seen.extend(lines.iter().filter(|line| screen.contains(line.as_str())));
                key(&mut app, direction);
            }
            assert_eq!(
                seen.len(),
                lines.len(),
                "review={review} {direction:?} {seen:?}"
            );
        }
    }
}

#[test]
fn group_links_bind_instance_identity_and_ask_without_changing_the_draft() {
    let mut app = app();
    key(&mut app, Down);
    let (op, payload) = key(&mut app, Enter).unwrap();
    assert!(op == Op::People);
    let route: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(
        route["query"],
        json!({"action":"people.workspace","project":"alpha",
      "instance":"alpha-1","agent_id":"18","identity":"profile-18"})
    );
    key(&mut app, Down);
    let (op, payload) = key(&mut app, Enter).unwrap();
    assert!(op == Op::Work);
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap(),
        json!({"view":"order",
        "project":"alpha","instance":"alpha-1","order_id":"WO-3"})
    );
    let (op, payload) = key(&mut app, Char('a')).unwrap();
    assert!(op == Op::Work);
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap(),
        json!({"view":"ask",
        "project":"alpha","instance":"alpha-1","group_id":"G-1"})
    );
    app.room.status = json!({"capabilities":["work.groups.v1"]});
    assert!(key(&mut app, Char('a')).is_none());
    assert_eq!(app.composer.draft.editor.text, "不要发送");
    assert_eq!(app.project, "unchanged");
    for link in [
        json!({"view":"groups","project":"alpha"}),
        json!({"view":"groups","project":"alpha","instance":"alpha-1","group_id":"G-1","action":"groups.apply"}),
        json!({"view":"groups","project":"alpha","instance":"alpha-1","group_id":"G-1","order_id":"WO-3"}),
    ] {
        assert!(!valid_link(&link));
    }
}

#[test]
fn group_edits_only_stage_a_review_and_y_reuses_the_approved_request() {
    let mut app = app();
    assert!(key(&mut app, Char('y')).is_none());
    key(&mut app, Char('n'));
    app.people_paste("体验😀组");
    key(&mut app, Enter);
    key(&mut app, Char('c'));
    key(&mut app, Enter);
    let state = app.people.groups.as_mut().unwrap();
    let request = state.pending.take().unwrap();
    assert_eq!(request["action"], "groups.preview");
    assert_eq!(request["version"], 4);
    assert_eq!(request["plan"]["members"][0]["identity"], "profile-18");
    assert_eq!(request["plan"]["name"], "体验😀组");
    assert_eq!(request["plan"]["contact"], "18");
    let apply = json!({"action":"groups.apply","request_id":"once","review_id":"approved","plan":request["plan"]});
    state.mode = Mode::Review {
        preview: request,
        apply: apply.clone(),
    };
    assert!(key(&mut app, Enter).is_none());
    assert!(key(&mut app, Char('r')).is_none());
    for _ in 0..2 {
        let (op, route) = key(&mut app, Char('y')).unwrap();
        assert!(op == Op::People);
        assert!(!route.contains("groups.apply"));
        assert_eq!(
            app.people.groups.as_mut().unwrap().pending.take().unwrap(),
            apply
        );
    }
    key(&mut app, Esc);
    assert!(!app.people_editing());
    assert!(app.people.groups.as_ref().unwrap().pending.is_none());
}

#[test]
fn a_move_and_a_collaborator_assignment_stay_distinct_at_narrow_widths() {
    let mut app = app();
    key(&mut app, Down);
    key(&mut app, Char('t'));
    assert_eq!(app.rows.len(), 1);
    key(&mut app, Enter);
    let state = app.people.groups.as_mut().unwrap();
    let request = state.pending.take().unwrap();
    assert_eq!(
        request["plan"],
        json!({"kind":"move","from":"G-1","group_id":"G-2",
        "member":{"agent_id":"18","identity":"profile-18","appointment":"hired-3"}})
    );
    key(&mut app, Esc);
    key(&mut app, Down);
    key(&mut app, Char('g'));
    key(&mut app, Char(' '));
    key(&mut app, Down);
    for (w, h) in [(32, 12), (88, 24), (144, 40)] {
        let mut ui = Terminal::new(TestBackend::new(w, h)).unwrap();
        ui.draw(|f| app.draw(f)).unwrap();
        assert!(ui
            .backend()
            .buffer()
            .content
            .iter()
            .any(|c| c.symbol() == "▸"));
    }
    key(&mut app, Enter);
    let request = app.people.groups.as_mut().unwrap().pending.take().unwrap();
    assert_eq!(
        request["plan"],
        json!({"kind":"assign","order_id":"WO-3","group_id":"G-2","collaborators":["G-1"]})
    );
}

#[test]
fn stale_scope_is_removed_from_group_and_person_history() {
    let mut app = app();
    app.push_page();
    app.people = Panel::default();
    app.people.query = json!({"action":"people.workspace","project":"alpha","instance":"alpha-1","agent_id":"18","identity":"profile-18"});
    app.push_page();
    app.people = Panel::default();
    app.nav.drop_project(&json!("alpha-1"));
    app.back_page();
    assert!(app.tab == Tab::Conversation);
    assert_eq!(app.composer.draft.editor.text, "不要发送");
}

#[test]
fn group_search_distinguishes_same_names_by_id_or_current_member() {
    let mut app = app();
    let state = app.people.groups.as_mut().unwrap();
    state.detail = Value::Null;
    state.list["groups"][1]["archived"] = json!(true);
    app.reset();
    key(&mut app, Char('/'));
    app.people_paste("后端");
    key(&mut app, Enter);
    assert_eq!(app.rows.len(), 2);
    key(&mut app, Char('f'));
    assert_eq!(app.rows[0].id, "group:G-1");
    key(&mut app, Char('f'));
    assert_eq!(app.rows[0].id, "group:G-2");
    key(&mut app, Char('x'));
    key(&mut app, Char('/'));
    app.people_paste("#18");
    key(&mut app, Enter);
    assert_eq!(app.rows.len(), 1);
    let (op, link) = key(&mut app, Enter).unwrap();
    assert!(op == Op::People);
    assert_eq!(
        serde_json::from_str::<Value>(&link).unwrap()["group_id"],
        "G-1"
    );
}

#[test]
fn group_save_receipt_remains_visible_after_a_repaint_until_the_next_edit() {
    let mut app = app();
    app.people.groups.as_mut().unwrap().last_receipt = Some("group-transaction".into());
    app.notice.clear();
    app.reset();
    assert!(app.rows[0].detail.contains("group-transaction"));
    key(&mut app, Char('m'));
    assert!(!app.rows[0].detail.contains("group-transaction"));
    key(&mut app, Esc);
    assert!(!app.rows[0].detail.contains("group-transaction"));
}
