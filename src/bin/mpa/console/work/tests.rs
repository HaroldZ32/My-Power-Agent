use super::*;
use ratatui::backend::TestBackend;
use KeyCode::{Char, Enter, Esc, PageDown};

fn key(app: &mut App, code: KeyCode) -> Option<(Op, String)> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn panel(view: &str) -> Panel {
    let mut snapshot = json!({"view":view,"items":[]});
    if view != "projects" {
        snapshot["project"] = json!("other");
        snapshot["instance"] = json!("instance-2");
    }
    Panel {
        request: request(view, &snapshot),
        snapshot,
        ..Panel::default()
    }
}

fn app() -> App {
    let mut state = App {
        project: "original".into(),
        tab: Tab::Conversation,
        data: json!({"board":{"instance":"instance-1"}}),
        ..App::default()
    };
    state.room.status = json!({"capabilities":["work.overview.v1"]});
    state.composer.draft.editor.insert("保留我的原稿?");
    state.work = panel("orders");
    state.work.request["query"] = json!("任务");
    state.work.snapshot["items"] = json!([
        {"kind":"order","id":"WO-1","outcome":"任务一","owner":"44","phase":"waiting"},
        {"kind":"order","id":"WO-2","outcome":"任务二","owner":"43","phase":"queued","next":"dependency"}
    ]);
    state.switch(Tab::Work);
    state
}

#[test]
fn verifier_reassignment_recommends_a_new_check_in_the_task_view() {
    let mut app = app();
    for (next, expected) in [
        (
            "reissue_verification",
            tr("Issue a new verification task", "重新发起复验"),
        ),
        ("reassign", tr("Reassign task", "改派工单")),
        ("add_member", tr("Add a member", "增补成员")),
    ] {
        app.work.snapshot["items"][0]["next"] = json!(next);
        app.work.snapshot["items"][0]["blockers"] = json!(["needs_reassignment"]);
        app.reset();
        let detail = &app.rows[0].detail;
        assert!(detail.contains(expected), "{detail}");
        assert!(detail.contains(tr("Handover needed", "待交接")), "{detail}");
    }
}

#[test]
fn overview_run_details_distinguish_effort_status_from_reported_values() {
    let mut app = app();
    app.work = panel("runs");
    for (status, reported, expected) in [
        ("verified", Some("high"), tr("verified", "已核实")),
        ("mismatch", Some("low"), tr("mismatch", "不符")),
        ("rejected", None, tr("rejected", "已拒绝")),
        ("unverified", None, tr("unverified", "未核实")),
        ("verified", None, tr("unverified", "未核实")),
        ("", Some("high"), tr("unverified", "未核实")),
    ] {
        let mut run = json!({"kind":"run","id":"test-run","owner":"44","harness":"codex",
            "requested":"bench","effort":"high","sent_effort":"high",
            "reported":"bench","reported_effort":reported});
        if !status.is_empty() {
            run["effort_status"] = json!(status);
        }
        app.work.snapshot["items"] = json!([run]);
        app.reset();
        let detail = &app.rows[0].detail;
        assert!(detail.contains("bench / high") && detail.contains(tr("Sent effort", "传递强度")));
        assert!(detail.ends_with(&format!(" · {expected}")), "{detail}");
    }
}

#[test]
fn team_staffing_feedback_actions_are_scoped_and_never_count_as_people() {
    let mut app = app();
    app.room.status["capabilities"] = json!(["work.overview.v1", "secretary.staffing.v1"]);
    app.work = panel("team");
    app.work.snapshot["staffing_available"] = json!(true);
    app.work.snapshot["items"] =
        json!([{"agent_id":"42","identity":"member-key","role":"leader","work":0}]);
    app.reset();
    assert_eq!(app.rows[0].id, "member-key");
    assert_eq!(app.work_count().as_deref(), Some("1/1"));
    for (shortcut, view) in [('+', "arrange"), ('m', "staff")] {
        let idx = app.rows.iter().position(|r| r.id == view).unwrap();
        let (op, raw) = key(&mut app, Char(shortcut)).unwrap();
        assert!(op == Op::Work);
        assert_eq!(
            serde_json::from_str::<Value>(&raw).unwrap(),
            json!({"view":view,"project":"other","instance":"instance-2"})
        );
        app.selected = idx;
        assert_eq!(app.work_count().as_deref(), Some("1"));
        assert_eq!(key(&mut app, Enter).unwrap().1, raw);
    }
    assert!(app.work_hints(true).contains('+'));
    assert!(app.work_hints(false).contains('+'));
    app.work.snapshot["cursor"] = json!({"after":"member-key"});
    let compact = app.work_hints(true);
    for hint in ["+ Add", "M Pick", "Enter", "→", "Esc", "? Help"] {
        assert!(compact.contains(hint), "{compact}");
    }
    assert!(ratatui::text::Line::from(compact).width() <= 32);
    app.work.snapshot.as_object_mut().unwrap().remove("cursor");
    assert_eq!(app.composer.draft.editor.text, "保留我的原稿?");
    for (field, value) in [("goal", "WO-1"), ("query", "alex")] {
        app.work.request[field] = json!(value);
        app.reset();
        assert!(app
            .rows
            .iter()
            .all(|r| !matches!(r.id.as_str(), "arrange" | "staff")));
        assert!(key(&mut app, Char('+')).is_none());
        assert!(key(&mut app, Char('m')).is_none());
        app.work.request.as_object_mut().unwrap().remove(field);
    }
    app.work.snapshot["staffing_available"] = json!(false);
    app.reset();
    assert!(key(&mut app, Char('+')).is_none());
    assert!(key(&mut app, Char('m')).is_none());
    app.work.snapshot["staffing_available"] = json!(true);
    app.work.request["query"] = json!("");
    app.room.status["capabilities"] = json!(["work.overview.v1"]);
    app.reset();
    assert!(key(&mut app, Char('+')).is_some());
    assert!(key(&mut app, Char('m')).is_none());
    assert!(!app.rows.iter().any(|r| r.id == "staff"));
}

#[test]
fn overview_returns_to_filter_scroll_and_stable_key_even_after_reordering() {
    let mut app = app();
    key(&mut app, KeyCode::Down);
    key(&mut app, PageDown);
    let scroll = app.scroll;
    let (op, value) = key(&mut app, Enter).unwrap();
    assert!(op == Op::Work);
    assert_eq!(
        serde_json::from_str::<Value>(&value).unwrap(),
        json!({"view":"order","project":"other","instance":"instance-2","order_id":"WO-2"})
    );
    app.push_page();
    app.work = panel("order");
    app.work.snapshot["order"] = json!({"id":"WO-2","outcome":"任务二","dependencies":["WO-1"]});
    app.reset();
    app.selected = 1;
    let (_, dep) = key(&mut app, Enter).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&dep).unwrap()["order_id"],
        "WO-1"
    );
    key(&mut app, Esc);
    assert_eq!(app.work.request["query"], "任务");
    assert_eq!(app.selected, 1);
    assert_eq!(app.scroll, scroll);
    app.switch(Tab::Settings);
    app.work.snapshot["items"].as_array_mut().unwrap().reverse();
    app.switch(Tab::Work);
    assert_eq!(app.selected, 0);
    assert_eq!(app.rows[app.selected].id, "order:WO-2");
    assert_eq!(app.scroll, scroll);
    key(&mut app, Esc);
    assert!(app.tab == Tab::Conversation);
    assert_eq!(app.project, "original");
    assert_eq!(app.composer.draft.editor.text, "保留我的原稿?");
}

#[test]
fn overview_search_is_editable_at_all_widths_and_never_becomes_a_command() {
    let mut app = app();
    app.work.request["cursor"] = json!({"context":"stale","after":"key"});
    key(&mut app, Char('/'));
    app.paste("中文\n");
    key(&mut app, Char('?'));
    assert!(app.dialog.is_none());
    for (w, h) in [(32, 12), (80, 24), (140, 40)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let output = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        // TestBackend leaves a continuation cell after each wide glyph.
        assert!(output.replace(' ', "").contains("任务中文?"), "{output}");
        let cursor = term.get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (12, h - 2));
    }
    let (op, v) = key(&mut app, Enter).unwrap();
    assert!(op == Op::Work);
    let query: Value = serde_json::from_str(&v).unwrap();
    assert_eq!(query["query"], "任务中文 ?");
    assert!(query.get("cursor").is_none());
    key(&mut app, Char('?'));
    assert!(matches!(app.dialog, Some(Dialog::Notice(_))));
    key(&mut app, Esc);
    assert_eq!(app.composer.draft.editor.text, "保留我的原稿?");
}

#[test]
fn overview_discarded_project_cannot_reopen_from_history() {
    let mut app = app();
    let orders = std::mem::replace(&mut app.work, panel("projects"));
    app.reset();
    app.push_page();
    app.work = orders;
    app.reset();
    app.push_page();
    app.work = panel("order");
    app.nav.drop_project(&app.work.snapshot["instance"]);
    app.back_page();
    assert_eq!(app.work.view(), "projects");
    assert!(app.work.snapshot["instance"].is_null());
}

#[test]
fn overview_rejects_duplicate_invalidations_and_restarts_after_a_gap() {
    let mut last = 0;
    for (seq, should_read) in [
        (7, true),
        (6, false),
        (7, false),
        (8, true),
        (0, true),
        (2, true),
    ] {
        assert_eq!(navigation::accept_event(&mut last, seq), should_read);
    }
}

#[test]
fn overview_strips_terminal_controls_from_untrusted_titles_and_evidence() {
    let mut app = app();
    app.work = panel("order");
    app.work.snapshot["order"] = json!({"id":"WO-1","outcome":"one\n\u{001b}[2J\u{202e}two",
        "evidence":"first\nsecond\u{2067}"});
    app.reset();
    let row = &app.rows[0];
    assert!(!row.title.contains(['\n', '\u{001b}', '\u{202e}']));
    assert!(row.detail.contains("first\nsecond"));
    assert!(!row.detail.contains(['\u{001b}', '\u{202e}', '\u{2067}']));
}

#[test]
fn overview_empty_picker_search_never_selects_an_unrelated_command() {
    let mut app = app();
    app.dialog = Some(Dialog::Pick(vec![Op::Refresh], 0));
    app.paste("没有匹配结果");
    assert!(app.choices(&[Op::Refresh]).is_empty());
    key(&mut app, KeyCode::Down);
    assert!(key(&mut app, Enter).is_none());
    assert!(matches!(app.dialog, Some(Dialog::Pick(..))));
    key(&mut app, Esc);
    assert!(app.dialog.is_none());
}

#[test]
fn v10_project_order_panel_limits_pause_to_an_open_root_or_idle_child() {
    let mut app = app();
    app.data["board"] = json!({"enabled":true,"status":"active","orders":[]});
    assert_eq!(
        order_hold_action(&app.data["board"], &json!({"state":"RUNNING"})),
        None
    );
    let actions = |app: &mut App, state: &str, parent: Value, hold: bool| {
        app.data["board"]["orders"] = json!([{"id":"WO-a","outcome":"target",
            "state":state,"parent":parent,"hold":hold,"meeting_waits":["discussion"]}]);
        app.legacy_rows(Tab::Tasks)
            .into_iter()
            .find(|row| row.id == "WO-a")
            .unwrap()
            .ops
            .into_iter()
            .filter(|op| matches!(op, Op::HoldOrder | Op::ReleaseOrder))
            .collect::<Vec<_>>()
    };
    for state in [
        "READY",
        "LOCKED",
        "RUNNING",
        "WAITING",
        "FAILED",
        "SUBMITTED",
    ] {
        assert!(actions(&mut app, state, Value::Null, false) == [Op::HoldOrder]);
        assert!(actions(&mut app, state, Value::Null, true) == [Op::ReleaseOrder]);
    }
    for state in ["DRAFT", "CANCELLED", "ACCEPTED"] {
        assert!(actions(&mut app, state, Value::Null, true).is_empty());
    }
    assert!(actions(&mut app, "RUNNING", json!("parent"), false).is_empty());
    assert!(actions(&mut app, "READY", json!("parent"), true) == [Op::ReleaseOrder]);
    app.data["board"]["status"] = json!("aborted");
    assert!(actions(&mut app, "READY", Value::Null, false).is_empty());
}

#[test]
fn overview_linked_actions_require_a_focused_review_and_explicit_confirmation() {
    let mut app = app();
    app.switch(Tab::Conversation);
    app.composer.browsing = true;
    for op in [Op::ApproveOrder, Op::HoldOrder, Op::ReleaseOrder] {
        assert!(app.begin(op).is_none());
        assert!(matches!(app.dialog, Some(Dialog::Confirm(..))));
        assert!(key(&mut app, Enter).is_none());
        assert!(key(&mut app, Esc).is_none());
        assert!(app.dialog.is_none());
        app.begin(op);
        assert!(matches!(key(&mut app, Char('Y')), Some((chosen,_)) if chosen == op));
    }
}

#[test]
fn a_submitted_order_distinguishes_earlier_waits_from_delivery_evidence() {
    let mut state = app();
    state.work = panel("order");
    state.work.snapshot["order"] = json!({"id":"goal","state":"SUBMITTED","phase":"user_review",
        "note":"Waiting for verification","evidence":"Verified all 8 cases"});
    let entries = state.work.entries(&state);
    let detail = &entries[0].row.detail;
    assert!(detail.contains(tr(
        "Earlier note  Waiting for verification",
        "此前记录  Waiting for verification",
    )));
    assert!(detail.contains("Verified all 8 cases"));
}

#[test]
fn aborted_project_shows_history_without_live_actions() {
    let mut state = app();
    state.work = panel("order");
    state.room.status["capabilities"] =
        json!(["work.overview.v1", "work.links.v1", "work.groups.v1"]);
    state.work.snapshot["historical"] = json!(true);
    state.work.snapshot["order"] = json!({"id":"closed","outcome":"Closed work","evidence":"Evidence",
        "parent":"goal","dependencies":["older"],"staffing":["need"],"meetings":["meeting"]});
    state.reset();
    let entries = state.work.entries(&state);
    assert!(entries[0].row.detail.contains("Evidence"));
    assert!(entries
        .iter()
        .any(|e| e.target["view"] == "runs" && e.target["order_id"] == "closed"));
    assert!(entries.iter().any(|e| e.target["order_id"] == "older"));
    assert!(entries
        .iter()
        .all(|e| e.target.is_null() || matches!(text(&e.target["view"]), "order" | "runs")));
    for compact in [true, false] {
        let hints = state.work_hints(compact);
        assert!(!hints.contains("Next"), "{hints}");
        assert!(hints.contains("? Help"), "{hints}");
        assert!(!hints.contains('/'), "{hints}");
    }
    for c in "xbtodga+m/".chars() {
        assert!(key(&mut state, Char(c)).is_none());
        assert!(!state.work_editing());
    }
}

#[test]
fn overview_long_evidence_is_rendered_once_even_with_many_dependencies() {
    let mut app = app();
    app.work = panel("order");
    let evidence = "recorded proof ".repeat(2048);
    let upstream = (0..256).map(|n| format!("WO-{n}")).collect::<Vec<_>>();
    app.work.snapshot["order"] = json!({"id":"WO-300","phase":"queued","outcome":"one task","dependencies":upstream,"evidence":evidence});
    app.reset();
    assert_eq!(
        app.rows.iter().filter(|r| r.id.starts_with("dep:")).count(),
        256
    );
    assert_eq!(
        app.rows
            .iter()
            .filter(|r| r.detail.contains(&evidence))
            .count(),
        1
    );
    assert!(app.rows[0].detail.contains(&evidence));
}

#[test]
fn overview_next_page_action_never_counts_as_an_extra_task() {
    let mut app = app();
    app.work.snapshot["cursor"] = json!({"after":"work:WO-2","context":"fixture"});
    app.reset();
    assert_eq!(app.rows.len(), 3);
    assert_eq!(app.work_count().as_deref(), Some("1/2+"));
    key(&mut app, KeyCode::End);
    assert_eq!(app.work_count().as_deref(), Some("2+"));
    app.work = panel("orders");
    app.reset();
    assert_eq!(app.work_count().as_deref(), Some("0"));
}

#[test]
fn work_links_keep_the_selected_meeting_or_task_on_related_pages() {
    let mut app = app();
    app.room.status = json!({"capabilities":["work.overview.v1","work.links.v1"]});
    for (view, item, key_name, expected) in [
        (
            "decisions",
            json!({"kind":"meeting","id":"meeting-2"}),
            "meeting_id",
            "meeting-2",
        ),
        (
            "meetings",
            json!({"kind":"meeting","id":"meeting-3"}),
            "meeting_id",
            "meeting-3",
        ),
        (
            "deliveries",
            json!({"kind":"delivery","id":"delivery-1","order_id":"WO-2"}),
            "order_id",
            "WO-2",
        ),
        (
            "history",
            json!({"kind":"event","id":"1","order_id":"WO-3"}),
            "order_id",
            "WO-3",
        ),
        (
            "runs",
            json!({"kind":"run","id":"run-1","order_id":"WO-4"}),
            "order_id",
            "WO-4",
        ),
    ] {
        app.work = panel(view);
        app.work.snapshot["items"] = json!([item]);
        app.reset();
        let (op, raw) = key(&mut app, Char('a')).unwrap();
        assert!(op == Op::Work);
        let q: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(q["view"], "ask");
        assert_eq!(q["instance"], "instance-2");
        assert_eq!(q[key_name], expected, "{view}");
    }
}

#[test]
fn every_detail_line_can_be_read_in_a_two_row_viewport() {
    let mut app = app();
    let lines: Vec<_> = (0..17).map(|n| format!("detail-{n:02}")).collect();
    app.rows[app.selected].detail = lines.join("\n");
    let mut term = Terminal::new(TestBackend::new(32, 12)).unwrap();
    for direction in [PageDown, KeyCode::PageUp] {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..=lines.len() + 2 {
            term.draw(|f| app.draw(f)).unwrap();
            let screen = term
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            seen.extend(lines.iter().filter(|s| screen.contains(s.as_str())));
            key(&mut app, direction);
        }
        assert_eq!(seen.len(), lines.len(), "{direction:?} {seen:?}");
    }
}

#[test]
fn work_header_keeps_the_complete_observation_time_and_navigation_when_resized() {
    let mut app = app();
    let observed = 1_798_099_260_000;
    let timestamp = conversation::time_label(observed);
    let mut term = Terminal::new(TestBackend::new(32, 12)).unwrap();
    for view in ["projects", "order", "runs"] {
        app.work = panel(view);
        app.work.snapshot["observed_ms"] = json!(observed);
        if view != "projects" {
            app.work.snapshot["project"] = json!("research-team");
        }
        app.reset();
        for (width, height) in [(32, 12), (80, 24), (120, 36), (33, 12)] {
            term.backend_mut().resize(width, height);
            term.draw(|f| app.draw(f)).unwrap();
            let screen = term
                .backend()
                .buffer()
                .content()
                .chunks(width.into())
                .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
                .collect::<Vec<_>>();
            let header = screen[..2].join("\n");
            assert!(header.contains(&timestamp), "{header}");
            if view != "projects" {
                assert!(header.contains("research-team"), "{header}");
            }
            let footer = screen.last().unwrap();
            for hint in ["Enter", "Esc", "? Help"] {
                assert!(footer.contains(hint), "{view}: {footer}");
            }
            assert_eq!(footer.contains('/'), view != "runs", "{footer}");
        }
    }
}

#[test]
fn legacy_owner_overview_marks_historical_ids_and_avoids_unverified_links() {
    let mut state = app();
    state.room.status["capabilities"] = json!(["work.overview.v1", "people.workspace.v1"]);
    state.work = panel("order");
    let marker = tr("Identity unverified", "身份未核实");
    let historical = tr("Historical ID", "历史编号");
    state.work.snapshot["order"] = json!({
        "id":"WO-1","owner":"2","owner_verified":false,"display_name":"Successor",
        "person":{"agent_id":"2","identity":"new","display_name":"Successor"}
    });
    let entries = state.work.entries(&state);
    let detail = &entries[0].row.detail;
    assert!(
        detail.contains(marker) && detail.contains(historical) && detail.contains("#2"),
        "{detail}"
    );
    assert!(!detail.contains("Successor"));
    assert!(!entries.iter().any(|e| e.target["view"] == "person"));
    // A snapshot from an older daemon may contain an unproven person link.
    state.work.snapshot["order"]
        .as_object_mut()
        .unwrap()
        .remove("owner_verified");
    assert!(!state
        .work
        .entries(&state)
        .iter()
        .any(|e| e.target["view"] == "person"));
    state.work.snapshot["order"]["owner_verified"] = json!(true);
    let verified = state.work.entries(&state);
    assert!(verified
        .iter()
        .any(|e| e.target["view"] == "person" && e.target["identity"] == "new"));
    state.work.snapshot["order"]["person"] = Value::Null;
    state.work.snapshot["order"]["display_name"] = Value::Null;
    let closed = state.work.entries(&state);
    assert!(closed[0].row.detail.contains("#2"));
    assert!(!closed[0].row.detail.contains(marker));
    state.work.snapshot["order"]["owner"] = json!("");
    assert!(!state.work.entries(&state)[0].row.detail.contains('#'));

    state.work = panel("runs");
    state.work.snapshot["items"] = json!([
        {"kind":"run","id":"old","owner":"2","owner_verified":false},
        {"kind":"run","id":"current","owner":"2","owner_verified":true},
        {"kind":"run","id":"unknown","owner":""}
    ]);
    let runs = state.work.entries(&state);
    let old = &runs[0].row.detail;
    assert!(
        old.contains(marker) && old.contains(historical) && old.contains("#2"),
        "{old}"
    );
    assert!(runs[1].row.detail.contains("#2") && !runs[1].row.detail.contains(marker));
    assert!(!runs[2].row.detail.contains('#'));
}
