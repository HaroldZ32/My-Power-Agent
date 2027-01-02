use super::*;

fn setup() -> (Fixture, Store) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    (f, s)
}

fn interact(s: &mut Store, job: &Value, request: Value) -> Result<Value, String> {
    s.execute_control(ControlCommand::Work(W::Interact {
        run: job["run"].as_str().unwrap().into(),
        actor: job["owner"].as_str().unwrap().into(),
        request,
        observed: Value::Null,
    }))
    .map(|o| o.value)
    .map_err(|e| e.code().into())
}

#[test]
fn capture_releases_the_seat_retries_after_restart_and_fences_stale_attempts() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    write(&mut s, "a", goal());
    let a = internal(&mut s, W::Next);
    let run = a["run"].as_str().unwrap();
    let finish = |attempt, outcome: &str| W::CaptureFinish {
        run: run.into(),
        attempt,
        outcome: outcome.into(),
    };
    write(&mut s, "b", goal());
    assert!(internal(&mut s, W::Next)["run"].is_null());
    complete(&mut s, &a, json!({"action":"submit","evidence":"verified"}));
    let c = internal(&mut s, W::CaptureNext);
    assert_eq!(c["reply"]["final"]["state"], "SUBMITTED");
    assert_eq!(c["attempt"], 1);
    assert_eq!(c["run"], run);
    assert!(internal(&mut s, W::CaptureNext).is_null());
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    let b = internal(&mut s, W::Next);
    assert_eq!(b["project"], "b");
    assert_eq!(a["owner"], b["owner"]);
    assert_eq!(internal(&mut s, W::CaptureNext)["attempt"], 2);
    let old = s
        .execute_control(ControlCommand::Work(finish(1, "saved")))
        .err()
        .unwrap();
    assert_eq!(old.code(), "stale_capture_attempt");
    assert_eq!(internal(&mut s, finish(2, "retry"))["status"], "pending");
    let read = |s: &mut Store| user(s, "a", json!({"action":"run.capture","run":run}));
    assert_eq!(read(&mut s)["reason"], "memory_unavailable");
    f.db()
        .execute("UPDATE work_captures SET retry_ms=0 WHERE run=?", [run])
        .unwrap();
    assert_eq!(internal(&mut s, W::CaptureNext)["attempt"], 3);
    assert_eq!(internal(&mut s, finish(3, "saved"))["status"], "saved");
    assert!(internal(&mut s, W::CaptureNext).is_null());
    assert_eq!(read(&mut s)["attempts"], 3);
    assert_eq!(read(&mut s)["state"], "saved");
}

#[test]
fn work_context_survives_disabled_memory_questions_and_rework() {
    let (f, mut s) = setup();
    write(&mut s, "a", goal());
    let first = internal(&mut s, W::Next);
    let run = first["run"].as_str().unwrap();
    let id = &first["order_id"];
    internal(
        &mut s,
        W::Stage {
            run: run.into(),
            result: json!({"action":"wait","note":"deadline?",
        "checkpoint":"built parser","handoff":"private progress","remaining":"timeouts"}),
        },
    );
    let result = internal(
        &mut s,
        W::FinalizeWork {
            run: run.into(),
            capture: false,
        },
    );
    assert_eq!(result["state"], "WAITING");
    assert_eq!(
        user(&mut s, "a", json!({"action":"run.capture","run":run}))["reason"],
        "capture_disabled"
    );
    assert!(internal(&mut s, W::CaptureNext).is_null());
    drop(s);
    let mut s = f.open();
    write(
        &mut s,
        "a",
        json!({"action":"answer","id":id,"note":"30 seconds"}),
    );
    let second = internal(&mut s, W::Next);
    let ctx = &second["continuation"];
    assert_eq!(ctx["questions"][0]["question"], "deadline?");
    assert_eq!(ctx["questions"][0]["answer"], "30 seconds");
    assert_eq!(ctx["recent"][0]["checkpoint"], "built parser");
    assert_eq!(ctx["recent"][0]["handoff"], "private progress");
    assert_eq!(ctx["recent"][0]["remaining"], "timeouts");
    assert_eq!(ctx["goal"]["outcome"], "parse");
    complete(
        &mut s,
        &second,
        json!({"action":"submit","evidence":"new parser"}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"rework","id":id,"note":"test the deadline"}),
    );
    let third = internal(&mut s, W::Next);
    let refreshed = interact(&mut s, &third, json!({"action":"continuation"})).unwrap();
    assert_eq!(refreshed["feedback"][0]["note"], "test the deadline");
    assert_eq!(refreshed["feedback"][0]["delivery_run"], second["run"]);
    assert_eq!(refreshed["latest_delivery"]["evidence"], "new parser");
    assert_eq!(refreshed["recent"][1]["run"], first["run"]);
    assert_eq!(refreshed["questions"], ctx["questions"]);
}

#[test]
fn shared_acceptance_reaches_each_claim_without_replacing_a_required_input() {
    for dependent in [false, true] {
        let (_f, mut s) = setup();
        write(
            &mut s,
            "a",
            json!({"action":"join","agent":"3","harness":"codex"}),
        );
        write(
            &mut s,
            "a",
            json!({"action":"create","outcome":"g","planning":true,
                "work_kind":"change","write_paths":["p"]}),
        );
        let leader = internal(&mut s, W::Next);
        // The shorter private handoff limit must not truncate the shared criteria.
        let shared = mint_random_hex(2048).unwrap();
        let mut batch = json!({"action":"wait","note":"n",
        "plan":{"scope":"s","acceptance":shared,"verification":"v","write_paths":["p"]},
        "actions":[
            {"action":"create","owner":"2","ref":"x","outcome":"a","scope":"a","acceptance":"u","write_paths":["p/a"]},
            {"action":"create","owner":"3","outcome":"b","scope":"b","acceptance":"w","write_paths":["p/b"]}
        ]});
        if dependent {
            batch["actions"][1]["depends_on"] = json!(["x"]);
        }
        let result = complete(&mut s, &leader, batch);
        assert_eq!(result["state"], "WAITING", "{result}");
        let a = internal(&mut s, W::Next);
        let b = internal(&mut s, W::Next);
        let board = user(&mut s, "a", json!({"action":"list"}));
        let root = &board["orders"][0];
        assert!(root["acceptance"].as_str().unwrap().starts_with(&shared));
        assert!(root["acceptance"].as_str().unwrap().ends_with('v'));
        assert_eq!(a["owner"], "2");
        assert_eq!(
            a["continuation"]["goal"],
            json!({"id":leader["order_id"],"outcome":"g","acceptance":root["acceptance"]})
        );
        let mut other = a.clone();
        other["owner"] = json!("3");
        assert_eq!(
            interact(&mut s, &other, json!({"action":"continuation"})).unwrap_err(),
            "stale_run"
        );
        if dependent {
            assert!(b.is_null());
            assert_eq!(board["orders"][2]["depends_on"], json!([a["order_id"]]));
        } else {
            assert_eq!(b["owner"], "3");
            assert_eq!(b["continuation"]["goal"], a["continuation"]["goal"]);
            assert_eq!(b["order"]["acceptance"], "w");
            assert_eq!(b["order"]["write_paths"], json!(["p/b"]));
            assert_eq!(b["dependencies"], json!([]));
        }
    }
}

#[test]
fn v08_read_only_assistants_bind_each_source_and_replay_without_a_second_turn() {
    let (f, mut s) = setup();
    write(&mut s, "a", goal());
    let job = internal(&mut s, W::Next);
    assert!(job["continuation"]["goal"].get("assistant_limit").is_none());
    let call = |s: &mut Store, r: Value| interact(s, &job, r);
    for (n, role) in ["reader", "reader", "reviewer", "worker"]
        .iter()
        .enumerate()
    {
        let request = json!({"action":"assistant.reserve","role":role,"request_id":format!("look-{n}"),"digest":format!("source-{n}")});
        if *role == "worker" {
            assert_eq!(
                call(&mut s, request).unwrap_err(),
                "assistant_not_authorized"
            );
            continue;
        }
        let turn = call(&mut s, request.clone()).unwrap();
        assert_eq!(turn["status"], "reserved");
        let again = call(&mut s, request.clone()).unwrap();
        assert_eq!(again["ticket"], turn["ticket"]);
        assert_eq!(again["status"], "running");
        assert!(again.get("seat").is_none());
        let mut changed = request.clone();
        changed["digest"] = json!("other");
        assert!(call(&mut s, changed).is_err());
        let mut done = request.clone();
        done["action"] = json!("assistant.finish");
        done["answer"] = json!(if n == 2 {
            "verified another fact"
        } else {
            "limited finding"
        });
        done["ticket"] = turn["ticket"].clone();
        let receipt = call(&mut s, done).unwrap();
        assert_eq!(receipt["status"], "completed");
        assert_eq!(call(&mut s, request).unwrap(), receipt);
        assert!(receipt.get("seat").is_none());
        let found: i64 = f
            .db()
            .query_row(
                "SELECT count(*) FROM order_checkpoints WHERE run=?",
                [job["run"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, if n == 2 { 2 } else { 1 });
    }
}

#[test]
fn v08_a_pause_between_reservation_and_return_withholds_the_answer() {
    let (f, mut s) = setup();
    write(&mut s, "a", goal());
    let job = internal(&mut s, W::Next);
    let mut request = json!({"action":"assistant.reserve","role":"reviewer","request_id":"read","digest":"scope"});
    let turn = interact(&mut s, &job, request.clone()).unwrap();
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    request["action"] = json!("assistant.finish");
    request["ticket"] = turn["ticket"].clone();
    request["answer"] = json!("one finding");
    let reply = interact(&mut s, &job, request.clone()).unwrap();
    assert_eq!(reply["status"], "interrupted");
    assert!(reply["answer"].is_null());
    let found: i64 = f
        .db()
        .query_row(
            "SELECT count(*) FROM order_checkpoints WHERE run=?",
            [job["run"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(found, 0);
    request["action"] = json!("assistant.reserve");
    request["request_id"] = json!("read-next");
    assert!(interact(&mut s, &job, request).is_err());
}
