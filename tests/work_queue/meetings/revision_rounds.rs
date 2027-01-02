//! W23 / V16. Isolate the daemon switch from concurrent legacy tests.
use super::*;

pub(super) fn with_revision_rounds(check: impl FnOnce()) {
    const SWITCH: &str = "MPA_MEETING_REVISION_ROUNDS";
    if std::env::var(SWITCH).as_deref() == Ok("on") {
        check();
        return;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(SWITCH, "on")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

pub(super) fn amendment() -> Value {
    json!({"action":"meeting.amend","question":opaque(),"impact":opaque(),"options":[opaque(),opaque()]})
}

pub(super) fn request_round(brief: &Value, source: &Value) -> Value {
    json!({"action":"round","agent":"2","question":opaque(),"impact":opaque(),
        "sources":[brief["opinions"][0]["seq"],source]})
}

fn reviewable() -> (Fixture, Store, Value) {
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!("technical");
    let m = open(&mut s, &spec);
    collect_round(&mut s, 2);
    (f, s, m)
}

#[test]
fn v16_revision_rounds_reject_prose_and_honor_distinct_manual_requests() {
    with_revision_rounds(|| {
        let (f, mut s, m) = reviewable();
        let note = op(
            &mut s,
            &m,
            json!({"action":"meeting.speak","kind":"comment","text":opaque()}),
        );
        let review = step(&mut s, "review");
        let brief = &review["meeting"];
        assert_eq!(brief["allowed_actions"], json!(["conclude", "ask"]));
        assert!(brief["round_requires"]["amendment_source"].is_null());
        let blocked = request_round(brief, &note["source"]);
        assert_eq!(complete(&mut s, &review, blocked)["phase"], "REVIEW");
        op(
            &mut s,
            &m,
            json!({"action":"meeting.speak","kind":"clarify","text":opaque()}),
        );
        let held = get(&mut s, &m);
        assert_eq!(held["stopped"], "no_new_material");
        assert_eq!(held["round"], 1);
        assert!(held["question"]["invitation"].is_null());
        assert!(internal(&mut s, W::Next).is_null());

        // A new explicit request is independent of the wording of a previous
        // one. A lost receipt with the same operation ID is only a replay.
        let manual = json!({"action":"meeting.speak","kind":"round","text":opaque()});
        for round in [2, 3] {
            let r = command(&m, manual.clone());
            let receipt = user(&mut s, "a", r.clone());
            assert_eq!(receipt["phase"], "PREPARING");
            assert_eq!(user(&mut s, "a", r), receipt);
            assert_eq!(get(&mut s, &m)["round"], round);
            collect_round(&mut s, 2);
        }
        assert_eq!(
            board(&mut s)["orders"][0]["meeting_waits"],
            json!([m["meeting_id"]])
        );
        let review = step(&mut s, "review");
        assert_eq!(
            complete(&mut s, &review, conclusion(&review))["phase"],
            "CLOSED"
        );
        assert_eq!(
            f.db()
                .query_row(
                    "SELECT count(*) FROM meeting_events WHERE kind='material'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    });
}

#[test]
fn v16_revision_rounds_bind_one_effective_amendment_across_recovery() {
    with_revision_rounds(|| {
        let (f, mut s, m) = reviewable();
        let first = op(&mut s, &m, amendment());
        let pending = step(&mut s, "review");
        let stale = &pending["meeting"]["round_requires"]["amendment_source"];
        assert!(stale.is_number());
        let second = op(&mut s, &first, amendment());
        assert_eq!(second["question"]["revision"], 3);
        rejected(&mut s, command(&first, amendment()));
        let late = request_round(&pending["meeting"], stale);
        assert_eq!(complete(&mut s, &pending, late)["state"], "superseded");
        let review = step(&mut s, "review");
        assert_ne!(
            review["meeting"]["round_requires"]["amendment_source"],
            *stale
        );
        let wrong = request_round(&review["meeting"], stale);
        assert_eq!(complete(&mut s, &review, wrong)["phase"], "REVIEW");
        assert_eq!(get(&mut s, &m)["stopped"], "no_new_material");

        let current = op(&mut s, &second, amendment());
        assert!(current["stopped"].is_null());
        assert_eq!(current["question"]["required"], true);
        let review = step(&mut s, "review");
        let brief = &review["meeting"];
        assert_eq!(
            brief["allowed_actions"],
            json!(["conclude", "round", "ask"])
        );
        let source = &brief["round_requires"]["amendment_source"];
        let event = op(
            &mut s,
            &m,
            json!({"action":"meeting.events","source":source}),
        );
        let row = &event["items"][0];
        assert_eq!(row["kind"], "amended");
        assert_eq!(row["actor"], "0");
        assert_eq!(
            row["body"]["question"]["revision"],
            current["question"]["revision"]
        );
        let run = review["run"].as_str().unwrap().to_owned();
        internal(
            &mut s,
            W::Stage {
                run: run.clone(),
                result: request_round(brief, source),
            },
        );
        f.db()
            .execute_batch(
                "CREATE TRIGGER round_fault AFTER UPDATE OF receipt ON meeting_runs
            BEGIN SELECT RAISE(ABORT,'fault'); END",
            )
            .unwrap();
        assert!(s
            .execute_control(ControlCommand::Work(W::Finish { run: run.clone() }))
            .is_err());
        assert_eq!(get(&mut s, &m)["round"], 1);
        f.db().execute_batch("DROP TRIGGER round_fault").unwrap();
        drop(s);

        let mut s = f.open();
        for _ in 0..2 {
            internal(&mut s, W::Recover);
            assert_eq!(
                internal(&mut s, W::Finish { run: run.clone() })["phase"],
                "PREPARING"
            );
            assert_eq!(get(&mut s, &m)["round"], 2);
        }
        collect_round(&mut s, 2);
        let review = step(&mut s, "review");
        let brief = &review["meeting"];
        assert_eq!(brief["allowed_actions"], json!(["conclude", "ask"]));
        assert!(brief["round_requires"]["amendment_source"].is_null());
        assert_eq!(brief["previous"][1]["seq"], *source);
        let duplicate = request_round(brief, source);
        assert_eq!(complete(&mut s, &review, duplicate)["phase"], "REVIEW");
        assert_eq!(get(&mut s, &m)["stopped"], "no_new_material");
        let answer = op(
            &mut s,
            &current,
            json!({"action":"meeting.decide","choice":"A"}),
        );
        let review = step(&mut s, "review");
        assert_eq!(review["meeting"]["allowed_actions"], json!(["conclude"]));
        assert_eq!(
            complete(&mut s, &review, conclusion(&review))["phase"],
            "CLOSED"
        );
        let minutes = op(&mut s, &m, json!({"action":"meeting.minutes"}));
        assert_eq!(minutes["round"], 2);
        assert_eq!(minutes["review"]["decision_source"], answer["source"]);
        assert_eq!(minutes["excerpt"]["decided_by"], "0");
    });
}

#[test]
fn v16_revision_rounds_do_not_clear_unknown_sends() {
    use agent_channel::orchestrator::environment::RunUpdate;
    with_revision_rounds(|| {
        let (f, mut s, m) = reviewable();
        let review = step(&mut s, "review");
        let run = review["run"].as_str().unwrap().to_owned();
        f.db()
            .execute("UPDATE run_environments SET host='{}' WHERE run=?", [&run])
            .unwrap();
        internal(
            &mut s,
            W::ObserveRun {
                run: run.clone(),
                update: RunUpdate::MeetingSending(23456),
            },
        );
        drop(s);
        let mut s = f.open();
        internal(&mut s, W::Recover);
        let receipt = internal(&mut s, W::Finish { run: run.clone() });
        assert_eq!(receipt["reason"], "meeting_receipt_check_required");
        let current = op(&mut s, &m, amendment());
        assert_eq!(current["stopped"], "meeting_receipt_check_required");
        let manual = json!({"action":"meeting.speak","kind":"round","text":opaque()});
        rejected(&mut s, command(&current, manual));
        let after = get(&mut s, &m);
        assert_eq!(after["round"], 1);
        assert_eq!(after["reconciliation"], json!([run]));
        assert!(internal(&mut s, W::Next).is_null());
    });
}
