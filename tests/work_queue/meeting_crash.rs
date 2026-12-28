//! Drop the actor process before it can deliver its reply. The parent only
//! reads the durable state and retries the same actor command or recovery.
use super::*;
use std::process::{self, Command};

const CHILD: &str = "MPA_TEST_EXIT_AFTER_MEETING_COMMAND";

fn run_child(path: PathBuf) -> ! {
    let req: Value =
        serde_json::from_str(&std::env::var("MPA_TEST_MEETING_INPUT").unwrap()).unwrap();
    let mut store = Store::open(&path, 16, Default::default()).unwrap();
    let cmd = match req["op"].as_str().unwrap() {
        "user" => W::User {
            project: "a".into(),
            request: req["body"].clone(),
        },
        "stage" => W::Stage {
            run: req["run"].as_str().unwrap().into(),
            result: req["body"].clone(),
        },
        "finish" => W::Finish {
            run: req["run"].as_str().unwrap().into(),
        },
        _ => panic!("unexpected test command"),
    };
    let result = store.execute_control(ControlCommand::Work(cmd));
    assert_eq!(result.is_err(), req["reject"] == true);
    // No Store destructor, no delivery of notifications, no response to
    // the caller, no scheduler step between the transaction and exit.
    process::exit(29)
}

fn exit_after(f: &Fixture, req: &Value) {
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, &f.0)
        .env("MPA_TEST_MEETING_INPUT", req.to_string())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(29), "{result:?}");
}

fn interrupt(f: &Fixture, req: &Value, at: &str) {
    f.db()
        .execute_batch(&format!(
        "CREATE TRIGGER break_commit {at} BEGIN SELECT raise(ABORT,'fixture interruption'); END"
    ))
        .unwrap();
    let mut r = req.clone();
    r["reject"] = json!(true);
    exit_after(f, &r);
    f.db().execute_batch("DROP TRIGGER break_commit").unwrap();
}

#[test]
fn lost_replies_and_transaction_faults_do_not_repeat_invites_votes_or_release() {
    if let Some(path) = std::env::var_os(CHILD) {
        run_child(path.into());
    }
    let (f, mut s, spec) = setup(2);
    let count = |sql| f.db().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    let request = prepare(&mut s, &spec);
    let open = json!({"op":"user","body":request});
    interrupt(&f, &open, "AFTER INSERT ON meeting_receipts");
    assert_eq!(count("SELECT count(*) FROM requirement_meetings"), 0);
    assert_eq!(count("SELECT count(*) FROM meeting_events"), 0);
    exit_after(&f, &open);
    let m = user(&mut s, "a", request);
    assert_eq!(
        count("SELECT count(*) FROM meeting_events WHERE kind='invitation'"),
        1
    );
    for stage in ["ready", "ready", "opinion", "opinion", "review"] {
        let job = step(&mut s, stage);
        let result = match stage {
            "ready" => json!({"action":"ready"}),
            "opinion" => opinion(&job["owner"]),
            _ => conclusion(&job),
        };
        let run = job["run"].as_str().unwrap().to_owned();
        let stage_cmd = json!({"op":"stage","body":result,"run":run});
        exit_after(&f, &stage_cmd);
        exit_after(&f, &stage_cmd);
        if stage == "review" {
            interrupt(
                &f,
                &json!({"op":"finish","run":run}),
                "AFTER UPDATE OF receipt ON meeting_runs",
            );
            assert_eq!(get(&mut s, &m)["phase"], "REVIEW");
        }
        // A staged reply is authoritative. Recover twice with no re-claim.
        for _ in 0..2 {
            assert_eq!(internal(&mut s, W::Recover), json!([]));
            assert_eq!(
                internal(&mut s, W::Finish { run: run.clone() })["state"],
                "recorded"
            );
        }
    }
    let waiting = get(&mut s, &m);
    assert_eq!(waiting["phase"], "WAITING_USER");
    assert_eq!(count("SELECT count(*) FROM meeting_runs"), 5);
    let choose = command(&waiting, json!({"action":"meeting.decide","choice":"A"}));
    let vote = json!({"op":"user","body":choose});
    interrupt(&f, &vote, "AFTER INSERT ON meeting_receipts");
    assert!(get(&mut s, &m)["question"]["decision"].is_null());
    exit_after(&f, &vote);
    let decision = user(&mut s, "a", choose);
    assert_eq!(get(&mut s, &m)["question"]["decision"], decision);
    let job = step(&mut s, "review");
    exit_after(
        &f,
        &json!({"op":"stage","run":job["run"],"body":conclusion(&job)}),
    );
    let finish = json!({"op":"finish","run":job["run"]});
    for fault in [
        "AFTER INSERT ON meeting_minutes",
        "AFTER INSERT ON meeting_events WHEN new.kind='archived'",
        "AFTER UPDATE ON work_boards",
    ] {
        interrupt(&f, &finish, fault);
        assert_eq!(count("SELECT count(*) FROM meeting_minutes"), 1);
        assert_eq!(
            count("SELECT count(*) FROM meeting_events WHERE kind='archived'"),
            0
        );
        let b = board(&mut s);
        assert_eq!(b["orders"][0]["meeting_waits"], json!([m["meeting_id"]]));
    }
    exit_after(&f, &finish);
    exit_after(&f, &finish);
    drop(s);
    let mut s = f.open();
    assert_eq!(internal(&mut s, W::Recover), json!([]));
    assert_eq!(get(&mut s, &m)["phase"], "CLOSED");
    assert_eq!(
        count("SELECT count(*) FROM work_runs WHERE ended_ms IS NULL"),
        0
    );
    assert_eq!(count("SELECT count(*) FROM meeting_runs"), 6);
    assert_eq!(count("SELECT count(*) FROM meeting_minutes"), 2);
    for (kind, expected) in [
        ("invitation", 1),
        ("ready", 2),
        ("opinion", 2),
        ("decision", 1),
        ("archived", 1),
    ] {
        assert_eq!(
            f.db()
                .query_row(
                    "SELECT count(*) FROM meeting_events WHERE kind=?",
                    [kind],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            expected
        );
    }
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order_id"], spec["goal"]);
    assert_eq!(resumed["order"]["decisions"].as_array().unwrap().len(), 1);
}
