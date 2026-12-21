use super::*;
use ratatui::backend::TestBackend;
use KeyCode::{Char, Down, Enter, Esc, Right};

fn key(app: &mut App, code: KeyCode) -> Option<(Op, String)> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn page(section: &str) -> App {
    let mut app = App {
        tab: Tab::People,
        project: "original".into(),
        ..App::default()
    };
    app.people.query =
        json!({"action":"people.workspace","agent_id":"17","identity":"same-id","section":section});
    app.people.data = json!({"person":{"id":"17","display_name":"张琳","identity":"same-id"},
        "projects":[{"project":"alpha","instance":"old-1"},{"project":"beta","instance":"new-1"}],
        "appointments":[
            {"project":"alpha","instance":"old-1","mode":"on_demand","agent_id":"17","person_id":"17","appointment":"a-1","identity":"same-id","role":"member","version":2,"status":"active","runtime":{"harness":"pi"}},
            {"project":"beta","instance":"new-1","mode":"on_demand","agent_id":"17","person_id":"17","appointment":"b-2","identity":"same-id","role":"leader","version":9,"status":"active","runtime":{"harness":"codex"}}
        ],"items":[{"project":"alpha","instance":"old-1","order_id":"WO-01","outcome":"中文任务","state":"READY"}]});
    app.reset();
    app
}

#[test]
fn people_filters_and_editing_preserve_identity_and_the_selected_row() {
    let mut app = page("orders");
    app.people.query["cursor"] = json!("page-2");
    key(&mut app, Char('/'));
    app.people_paste("中😀文");
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Backspace);
    key(&mut app, Char('?'));
    let (op, payload) = key(&mut app, Enter).unwrap();
    assert!(op == Op::People);
    let query = &serde_json::from_str::<Value>(&payload).unwrap()["query"];
    assert_eq!(query["q"], "中?文");
    assert_eq!(query["identity"], "same-id");
    assert!(query.get("cursor").is_none());
    assert!(!app.people_editing());
    key(&mut app, Char('p'));
    key(&mut app, Down);
    key(&mut app, Down);
    let (_, filter) = key(&mut app, Enter).unwrap();
    let q = &serde_json::from_str::<Value>(&filter).unwrap()["query"];
    assert_eq!(q["instance"], "new-1");
    assert_eq!(q["project"], "beta");
    assert!(q.get("cursor").is_none());
    assert_eq!(app.project, "original");
    key(&mut app, Char('t'));
    key(&mut app, Esc);
    let (op, payload) = key(&mut app, Enter).unwrap();
    assert!(op == Op::Work);
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap(),
        json!({"view":"order","project":"alpha","instance":"old-1","order_id":"WO-01"})
    );
}

#[test]
fn team_effort_people_require_a_report_before_showing_verified() {
    for section in ["configuration", "runs"] {
        let mut app = page(section);
        for reported in [None, Some(""), Some("   "), Some("high")] {
            let sample = json!({"harness":"pi","requested":"bench","actual":"bench",
                "effort":"high","sent_effort":"high","effort_status":"verified",
                "reported_effort":reported});
            app.people.data["appointments"][0]["runtime"] = sample.clone();
            app.people.data["items"] = json!([sample]);
            app.reset();
            let detail = &app.rows[0].detail;
            let expected = if reported == Some("high") {
                tr("verified", "已核实")
            } else {
                tr("unverified", "未核实")
            };
            assert!(detail.contains(&format!("({expected})")), "{detail}");
        }
    }
}

#[test]
fn people_run_stages_use_the_same_labels_in_rows_and_filters() {
    let mut app = page("runs");
    let filter = app.people.filter("state");
    for (state, label) in [
        ("STARTING", tr("Starting", "启动中")),
        ("RUNNING", tr("In progress", "正在执行")),
        ("FINISHING", tr("Finishing", "收尾中")),
    ] {
        app.people.query["state"] = json!(state);
        app.people.data["items"][0]["state"] = json!(state);
        let row = &app.people_rows()[0];
        assert!(row.title.starts_with(label));
        assert!(row.detail.contains(label));
        assert!(app.people_heading().ends_with(label));
        assert!(filter
            .options
            .iter()
            .any(|(name, q)| name == label && q["state"] == state));
    }
    assert!(!page("orders")
        .people
        .filter("state")
        .options
        .iter()
        .any(|(_, q)| q["state"] == "STARTING"));
}

#[test]
fn people_configuration_passes_only_the_selected_assignment_to_the_picker() {
    let mut app = page("configuration");
    key(&mut app, Down);
    let (op, payload) = key(&mut app, Enter).unwrap();
    assert!(op == Op::Models);
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap(),
        json!({"view":"appointment",
        "project":"beta","instance":"new-1","mode":"on_demand","agent_id":"17","person_id":"17",
        "appointment":"b-2","identity":"same-id","role":"leader","version":9})
    );
    assert_eq!(app.project, "original");
    let (op, payload) = key(&mut app, Right).unwrap();
    assert!(op == Op::People);
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap()["query"]["section"],
        "summary"
    );
}

#[test]
fn people_navigation_renders_all_sections_and_narrow_wide_characters() {
    for section in SECTIONS {
        let mut app = page(section);
        for (w, h) in [(32, 12), (80, 24), (123, 34)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            let buffer = terminal.backend().buffer();
            assert!(buffer.content.iter().any(|cell| cell.symbol() == "▸"));
        }
    }
}

fn compact_screen(app: &mut App) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(32, 12)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    term.backend()
        .buffer()
        .content()
        .chunks(32)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn compact_people_navigation_keeps_help_and_selection_visible() {
    for section in ["directory"].into_iter().chain(SECTIONS) {
        let mut app = page(section);
        if section == "directory" {
            app.people.query = Panel::default().query;
            app.people.data["items"] = json!([app.people.data["person"]]);
        }
        app.people.data["person"]["display_name"] = json!("长姓名的成员张琳长姓名");
        app.reset();
        let screen = compact_screen(&mut app);
        for hint in ["Enter", "Esc", "? Help"] {
            assert!(screen[11].contains(hint), "{section}: {screen:?}");
        }
        assert!(screen[3].contains("1/"), "{section}: {screen:?}");
        assert!(screen.join("\n").contains("#17"), "{section}: {screen:?}");
    }
}

#[test]
fn no_appointment_shows_a_local_staffing_route_on_the_first_screen() {
    for section in ["directory", "summary", "appointments", "configuration"] {
        let mut app = page(section);
        app.people.data["appointments"] = json!([]);
        if section == "directory" {
            app.people.query = Panel::default().query;
            app.people.data["items"] = json!([app.people.data["person"]]);
        }
        app.reset();
        let screen = compact_screen(&mut app).join("\n");
        assert!(
            screen.contains("Local") && screen.contains("/staff"),
            "{screen}"
        );
        if matches!(section, "appointments" | "configuration") {
            assert!(!screen.contains("Enter Open"), "{screen}");
            assert!(key(&mut app, Enter).is_none());
        }
    }
}
