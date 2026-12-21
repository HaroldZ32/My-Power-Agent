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
