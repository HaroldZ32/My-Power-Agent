use super::*;

fn key() -> String {
    recipient(&json!({"identity":"p","role":"secretary","id":"7"}))
}

fn app_at(dir: &Path) -> App {
    let mut app = App {
        tab: Tab::Conversation,
        ..Default::default()
    };
    app.personal.peer = json!({"address":{"identity":"p","role":"secretary","id":"7"}});
    app.personal.model = json!({"fingerprint":"f"});
    app.room.status = json!({"capabilities":["personal.dispatch.v2"]});
    let q = Queue::open(dir.join("outbox/queue"), &key()).unwrap();
    app.personal.outbox.queues.insert(key(), q);
    app
}

fn received(req: &Value) -> Value {
    let mut t = req.clone();
    t["ok"] = json!(true);
    t["seq"] = json!(1);
    t["status"] = json!("queued");
    t["source"] = json!("local_human_composer");
    t
}

#[test]
fn receipt_requires_exact_human_envelope_and_real_sequence() {
    let root = tempfile::tempdir().unwrap();
    let app = app_at(root.path());
    let r = app
        .personal
        .outgoing(&mint_random_hex(8).unwrap(), &["/a".into(), "/b".into()])
        .unwrap();
    let good = received(&r);
    assert!(verified(&r, &good));
    for (field, bad) in [
        ("seq", json!(0)),
        ("seq", json!(-1)),
        ("request_id", json!("other")),
        ("text", json!("other")),
        ("local_sources", json!(["/b", "/a"])),
        ("dispatch_protocol", Value::Null),
        ("resume_id", json!("resume")),
        ("result_event", json!(1)),
        ("source", json!("order_result")),
        ("to", json!({"identity":"p","role":"leader","id":"7"})),
        ("ok", json!(false)),
        ("status", json!("unknown")),
    ] {
        let mut wrong = good.clone();
        wrong[field] = bad;
        assert!(!verified(&r, &wrong), "{field}");
    }
}

fn enqueue(app: &mut App, jobs: &mut Jobs, raw: &str) {
    app.composer.draft.editor.multiline(raw);
    app.outbox_action(Operation::Send, raw, jobs).unwrap();
    assert!(app.composer.draft.editor.text.is_empty());
}

#[tokio::test]
async fn one_in_flight_and_unknown_head_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_at(root.path());
    let mut jobs = JoinSet::new();
    let raw = mint_random_hex(12).unwrap();
    // Do not yield the current-thread executor. No request can leave
    // this test, and no response can possibly enable the second item.
    for _ in 0..3 {
        enqueue(&mut app, &mut jobs, &raw);
    }
    let queue = &app.personal.outbox.queues[&key()];
    assert_eq!(jobs.len(), 1);
    assert!(Queue::open(queue.path.clone(), &key()).is_err());
    assert_eq!(fs::metadata(&queue.path).unwrap().mode() & 0o777, 0o600);
    let saved = queue.saved.messages.clone();
    assert_eq!(
        saved
            .iter()
            .map(|m| text(&m["request_id"]))
            .collect::<BTreeSet<_>>()
            .len(),
        3
    );
    let request_id = text(&saved[0]["request_id"]).to_owned();
    drop(jobs);
    drop(app);
    assert!(Queue::open(root.path().join("outbox/queue"), "another").is_err());
    let mut app = app_at(root.path());
    let mut jobs = JoinSet::new();
    let q = &app.personal.outbox.queues[&key()];
    assert_eq!(q.saved.messages, saved);
    assert_eq!(q.saved.state, State::Unknown);
    app.outbox_control(true);
    assert!(app.dialog.is_none());
    app.outbox_event(
        Event::Sent(key(), request_id.clone(), Outcome::Unknown),
        &mut jobs,
    )
    .unwrap();
    assert!(jobs.is_empty());
    app.composer.draft.editor.multiline(&raw);
    app.outbox_event(
        Event::Sent(key(), request_id, Outcome::Received(received(&saved[0]))),
        &mut jobs,
    )
    .unwrap();
    assert_eq!(app.composer.draft.editor.text, raw);
    assert!(jobs.is_empty());
    let q = &app.personal.outbox.queues[&key()];
    assert_eq!(q.saved.state, State::Paused);
    assert_eq!(q.saved.messages[0], saved[1]);
    assert_eq!(q.saved.messages.len(), 2);
}

#[tokio::test]
async fn rejected_head_requires_explicit_continue_after_discard() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_at(root.path());
    let mut jobs = JoinSet::new();
    for _ in 0..3 {
        enqueue(&mut app, &mut jobs, &mint_random_hex(12).unwrap());
    }
    let first = app.personal.outbox.queues[&key()].saved.messages[0].clone();
    drop(jobs);
    let mut jobs = JoinSet::new();
    app.outbox_event(
        Event::Sent(key(), text(&first["request_id"]).into(), Outcome::Rejected),
        &mut jobs,
    )
    .unwrap();
    app.outbox_control(true);
    app.outbox_action(Operation::Discard, "", &mut jobs)
        .unwrap();
    let queue = &app.personal.outbox.queues[&key()];
    assert_eq!(queue.saved.state, State::Paused);
    assert_eq!(queue.saved.messages.len(), 2);
    assert!(jobs.is_empty());
    app.outbox_control(false);
    app.outbox_action(Operation::RetrySend, "", &mut jobs)
        .unwrap();
    assert_eq!(jobs.len(), 1);
}

#[tokio::test]
async fn late_page_and_history_cannot_replace_current_decisions() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_at(root.path());
    let mut jobs = JoinSet::new();
    let peer = app.personal.peer.clone();
    let stale = json!({"peer":peer,"items":[],"pending":[{"id":"stale"}]});
    let fresh = json!({"peer":peer,"items":[],"pending":[{"id":"current"}]});
    let previous = app.personal.revision;
    app.personal.set_page(&fresh, false);
    app.outbox_event(
        Event::Page(previous, peer["address"].clone(), Ok(stale.clone())),
        &mut jobs,
    )
    .unwrap();
    app.personal.set_page(&stale, true);
    assert_eq!(app.personal.pending[0]["id"], "current");
}

#[test]
fn only_explicit_rejection_plus_missing_receipt_can_clear_uncertainty() {
    let root = tempfile::tempdir().unwrap();
    let app = app_at(root.path());
    let req = app
        .personal
        .outgoing(&mint_random_hex(8).unwrap(), &[])
        .unwrap();
    let missing = json!({"ok": false, "error":"unknown_personal_turn"});
    assert!(matches!(
        reconcile(&req, false, Some((404, missing.clone()))),
        Outcome::Unknown
    ));
    assert!(matches!(reconcile(&req, true, None), Outcome::Unknown));
    assert!(matches!(
        reconcile(&req, true, Some((403, missing.clone()))),
        Outcome::Unknown
    ));
    assert!(matches!(
        reconcile(&req, true, Some((404, missing))),
        Outcome::Rejected
    ));
    assert!(matches!(
        reconcile(&req, true, Some((200, received(&req)))),
        Outcome::Received(_)
    ));
}

#[tokio::test]
async fn different_seats_do_not_share_the_same_queue() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_at(root.path());
    let mut jobs = Jobs::new();
    enqueue(&mut app, &mut jobs, &mint_random_hex(8).unwrap());
    let peer = &mut app.personal.peer["address"];
    peer["id"] = json!("8");
    let new_key = recipient(peer);
    assert_ne!(key(), new_key);
    assert!(app.personal.outbox.rows(peer).is_empty());
    let q = Queue::open(root.path().join("outbox/second"), &new_key).unwrap();
    app.personal.outbox.queues.insert(new_key, q);
    enqueue(&mut app, &mut jobs, &mint_random_hex(8).unwrap());
    assert_eq!(jobs.len(), 2);
    assert_eq!(
        app.personal
            .outbox
            .rows(&app.personal.peer["address"])
            .len(),
        1
    );
}

#[tokio::test]
async fn navigation_routes_receipts_without_opening_a_suspended_panel() {
    let root = tempfile::tempdir().unwrap();
    let mut origin = app_at(root.path());
    let mut jobs = Jobs::new();
    for _ in 0..2 {
        enqueue(&mut origin, &mut jobs, &mint_random_hex(8).unwrap());
    }
    drop(jobs);
    let mut jobs = Jobs::new();
    origin.personal.outbox.loading = true;
    let owner = origin.personal.outbox.owner.clone();
    let req = origin.personal.outbox.queues[&key()].saved.messages[0].clone();
    let mut app = App::default();
    app.nav.origin = Some(Box::new(origin));
    Job {
        owner: owner.clone(),
        event: Event::Page(0, req["to"].clone(), Err("stale".into())),
    }
    .finish(&mut app, &mut jobs)
    .unwrap();
    Job {
        owner,
        event: Event::Sent(
            key(),
            text(&req["request_id"]).into(),
            Outcome::Received(received(&req)),
        ),
    }
    .finish(&mut app, &mut jobs)
    .unwrap();
    assert!(app.personal.turns.is_empty());
    let old = app.earlier().unwrap();
    assert!(!old.personal.outbox.loading);
    assert!(old.personal.outbox.dirty);
    assert_eq!(old.personal.turns.len(), 1);
    assert_eq!(old.personal.outbox.queues[&key()].saved.messages.len(), 1);
    assert_eq!(jobs.len(), 1);
}

#[tokio::test]
async fn leader_refresh_only_follows_own_issued_term_and_parks_old_draft() {
    let root = tempfile::tempdir().unwrap();
    let mut jobs = Jobs::new();
    let old = json!({"role":"leader","id":"7","identity":"p","project":"d","instance":"i","term":"before"});
    let mut next = old.clone();
    next["term"] = json!("issued");
    let turn = json!({"seq":4,"request_id":"own","to":old,"dispatch_role":"leader","status":"done","issued_term":"issued"});
    let fresh = json!({"ok":true,"peer":{"address":next},"items":[turn],"view_epoch":"daemon","snapshot_seq":2});
    let start = || {
        let mut app = app_at(root.path());
        app.personal.peer = json!({"address":old});
        app.personal.turns =
            vec![json!({"seq":4,"request_id":"own","to":old,"status":"generating"})];
        app.composer.draft.local_sources.push("private".into());
        app
    };
    {
        let mut app = start();
        // The committed board update invalidates the old view before rereading.
        app.personal_change(&json!({"view_epoch":"daemon","snapshot_seq":1}));
        assert!(app.personal.turns.is_empty());
        assert_eq!(app.personal.issuance_key().as_deref(), Some("own"));
        let revision = app.personal.revision;
        app.outbox_event(
            Event::Page(revision, old.clone(), Ok(fresh.clone())),
            &mut jobs,
        )
        .unwrap();
        assert_eq!(app.personal.peer["address"], next);
        assert!(app.personal.issuance_key().is_none());
        assert_eq!(app.personal.turns[0]["status"], "done");
        assert!(app.composer.draft.local_sources.is_empty());
        assert_eq!(
            app.personal.drafts[&old.to_string()].local_sources,
            ["private"]
        );
        assert!(Thread::check_page(&fresh, &old).is_err());
    }
    for (ptr, bad) in [
        ("/peer/address/identity", "other"),
        ("/peer/address/id", "8"),
        ("/peer/address/instance", "other"),
        ("/peer/address/term", "later"),
        ("/items/0/dispatch_role", "manager"),
        ("/items/0/to/term", "different"),
        ("/items/0/request_id", "another"),
    ] {
        let mut app = start();
        let mut forged = fresh.clone();
        *forged.pointer_mut(ptr).unwrap() = json!(bad);
        assert!(
            app.outbox_event(Event::Page(0, old.clone(), Ok(forged)), &mut jobs)
                .is_err(),
            "{ptr}"
        );
        assert_eq!(app.personal.peer["address"], old);
        assert!(app.personal.turns.is_empty());
        assert_eq!(app.composer.draft.local_sources, ["private"]);
    }
}

#[tokio::test]
async fn leader_refresh_after_claim_needs_the_same_appointment_and_session() {
    let old = json!({"role":"leader","id":"7","identity":"p","project":"d","instance":"i","term":"before"});
    let turn = json!({"seq":4,"request_id":"own","to":old,"dispatch_role":"leader","status":"done",
        "leader_appointment":"seat","session":"s","issued_term":"issued"});
    let mut page = json!({"ok":true,"peer":{"address":old},"items":[turn],"leader_appointment":"seat",
        "session":"s","view_epoch":"daemon","snapshot_seq":2});
    page["peer"]["address"]["term"] = json!("claimed");
    let mut thread = Thread {
        peer: json!({"address":old}),
        receipt_lookup: Some("own".into()),
        ..Default::default()
    };
    thread.check_refresh(&page).unwrap();
    thread.set_page(&page, false);
    assert_eq!(thread.issuance_key().as_deref(), Some("own"));
    page["peer"]["address"]["term"] = json!("waiting");
    thread.check_refresh(&page).unwrap();
    for ptr in [
        "/leader_appointment",
        "/session",
        "/items/0/status",
        "/items/0/dispatch_role",
        "/items/0/request_id",
        "/peer/address/identity",
        "/peer/address/id",
        "/peer/address/instance",
        "/items/0/to/project",
    ] {
        let mut wrong = page.clone();
        *wrong.pointer_mut(ptr).unwrap() = json!("other");
        assert!(thread.check_refresh(&wrong).is_err(), "{ptr}");
    }
}
