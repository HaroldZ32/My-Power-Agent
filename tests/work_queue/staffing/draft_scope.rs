//! Structured draft edits and compatibility with old, already persisted receipts.
use super::*;

fn retired(q: &Value) -> Value {
    let mut request = control(q, &Value::Null, "cost", "interpret");
    request["text"] = json!(mint_random_hex(12).unwrap());
    request["permit"] = json!("utterance_only");
    request["expected_policy_version"] = json!(1);
    request
}

#[test]
fn retired_interpretation_cannot_dispatch_or_consume_output_in_any_phase() {
    let (f, mut s, q) = setup();
    internal(
        &mut s,
        delegation(json!({"action":"profile","version":0,"role":"secretary",
            "profile":{"harness":"pi","model":"review"}})),
    );
    let input = retired(&q);
    let before = staff(&mut s, q.clone()).unwrap();
    assert!(staff(&mut s, input.clone()).is_err());
    for phase in ["reserve", "check", "finish"] {
        let outcome = s.execute_control(ControlCommand::Work(W::Secretary {
            request: json!({"action":"staffing","input":input,"phase":phase,
                "answer":json!({"action":"add","count":1}).to_string(),"installed":["codex","pi"]}),
        }));
        assert!(outcome.is_err());
    }
    for field in [
        "permit",
        "expected_instance",
        "expected_policy_version",
        "request_id",
    ] {
        let mut invalid = input.clone();
        invalid.as_object_mut().unwrap().remove(field);
        assert!(staff(&mut s, invalid).is_err(), "{field}");
    }
    assert_eq!(staff(&mut s, q).unwrap(), before);
    for table in ["secretary_draft_receipts", "secretary_drafts"] {
        let count: i64 = f
            .db()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }
}

#[test]
fn draft_descriptions_are_opaque_and_replay_is_bound_to_the_exact_edit() {
    let (f, mut s, q) = setup();
    for raw in [" ".into(), "a".repeat(4097)] {
        let mut invalid = turn(&q, &Value::Null, "bad-size", json!({"count":1}));
        invalid["text"] = json!(raw);
        assert!(staff(&mut s, invalid).is_err());
    }
    for (i, raw) in ["2", "!opaque/path", "data\nopaque", "a,b?"]
        .into_iter()
        .enumerate()
    {
        let mut input = turn(&q, &Value::Null, &format!("key-{i}"), json!({"count":1}));
        input["text"] = json!(raw);
        let draft = staff(&mut s, input.clone()).unwrap();
        assert_eq!(draft["original"], raw);
        assert_eq!(draft["intent"]["count"], 1);
        assert_eq!(draft["reason"], "missing_leader");
        assert!(draft.get("dispatch").is_none() && draft.get("policy").is_none());
        let mut conflict = input.clone();
        conflict["text"] = json!(mint_random_hex(12).unwrap());
        assert!(staff(&mut s, conflict).is_err());
        drop(s);
        s = f.open();
        assert_eq!(staff(&mut s, input).unwrap(), draft);
        let cancel = control(&q, &draft, &format!("cancel-{i}"), "cancel");
        staff(&mut s, cancel).unwrap();
    }
    assert_eq!(staff(&mut s, q).unwrap()["team"], json!([]));
}

#[test]
fn invalid_constraints_cannot_authorize_a_change_or_choose_a_review() {
    let (_fixture, mut s, q) = setup();
    let before = staff(&mut s, q.clone()).unwrap();
    for bad in [
        Value::Null,
        json!({}),
        json!({"count":0}),
        json!({"count":-1}),
        json!({"action":"pick","candidate_ref":"x"}),
        json!({"action":"apply","review_id":"x"}),
        json!({"count":1,"request_id":"special","review_id":"permission"}),
        json!({"count":1,"negative":true}),
        json!({"create":true,"agent_id":"1"}),
        json!({"agent_id":"other"}),
        json!({"agent_id":"1","name":"1"}),
        json!({"change":true,"shortage":true}),
        json!({"action":"team","leader":"2","add":[{"agent":"3"}]}),
        json!({"model":"$(id)"}),
        json!({"harness":"other"}),
        json!({"name":"A","names":["A"]}),
        json!({"action":"execute","command":"ignored"}),
    ] {
        assert!(staff(&mut s, turn(&q, &Value::Null, "invalid", bad)).is_err());
    }
    let current = json!({"action":"draft","expected_instance":q["expected_instance"],
        "project":"demo","step":"current"});
    assert!(staff(&mut s, current).unwrap().is_null());
    assert_eq!(staff(&mut s, q).unwrap(), before);
}

#[test]
fn historical_receipts_survive_restart_and_interruption_remains_scoped_to_one_key() {
    let (f, mut s, q) = setup();
    let pending = json!({"kind":"interpret","status":"unknown","request_id":"cost","instance":q["expected_instance"]});
    let complete = json!({"kind":"interpret","status":"answer","request_id":"old","instance":q["expected_instance"]});
    let other = json!({"kind":"interpret","status":"answer","request_id":"foreign","instance":q["expected_instance"]});
    // These legacy records have no writer in the current version.
    for (owner, record) in [("0", &pending), ("0", &complete), ("1", &other)] {
        f.db()
            .execute(
                "INSERT INTO secretary_draft_receipts VALUES(?,?,?,?,?,1)",
                params![
                    q["expected_instance"].as_str().unwrap(),
                    owner,
                    record["request_id"].as_str().unwrap(),
                    sha256_hex(&record.to_string()),
                    record.to_string()
                ],
            )
            .unwrap();
    }
    let before = staff(&mut s, q.clone()).unwrap();
    for step in ["receipt", "recover_interpretation"] {
        assert_eq!(
            staff(&mut s, control(&q, &Value::Null, "cost", step)).unwrap(),
            pending
        );
        assert_eq!(
            staff(&mut s, control(&q, &Value::Null, "old", step)).unwrap(),
            complete
        );
        let mut wrong = control(&q, &Value::Null, "cost", step);
        wrong["expected_instance"] = json!("other");
        assert!(staff(&mut s, wrong).is_err());
    }
    assert!(staff(&mut s, control(&q, &Value::Null, "foreign", "receipt")).is_err());
    assert!(staff(&mut s, control(&q, &Value::Null, "old", "interrupt")).is_err());
    let cancel = control(&q, &Value::Null, "cost", "interrupt");
    let stopped = staff(&mut s, cancel.clone()).unwrap();
    assert_eq!(stopped["status"], "interrupted");
    assert!(staff(&mut s, retired(&q)).is_err());
    drop(s);
    let mut s = f.open();
    assert_eq!(staff(&mut s, cancel).unwrap(), stopped);
    assert_eq!(
        staff(&mut s, control(&q, &Value::Null, "cost", "receipt")).unwrap(),
        stopped
    );
    assert_eq!(
        staff(&mut s, control(&q, &Value::Null, "old", "receipt")).unwrap(),
        complete
    );
    assert_eq!(staff(&mut s, q).unwrap(), before);
}

#[test]
fn closing_a_missing_key_fences_late_submissions_without_reusing_other_drafts() {
    for (step, status) in [
        ("interrupt", "interrupted"),
        ("recover_interpretation", "unreserved"),
    ] {
        let (_f, mut s, q) = setup();
        let close = control(&q, &Value::Null, "cost", step);
        let result = staff(&mut s, close.clone()).unwrap();
        assert_eq!(result["status"], status);
        assert_eq!(staff(&mut s, close).unwrap(), result);
        assert!(staff(&mut s, retired(&q)).is_err());
        assert!(staff(&mut s, turn(&q, &Value::Null, "cost", json!({"count":1}))).is_err());
        let draft = staff(&mut s, turn(&q, &Value::Null, "fresh", json!({"count":3}))).unwrap();
        assert_eq!(draft["intent"]["count"], 3);
        assert_eq!(
            staff(&mut s, control(&q, &Value::Null, "cost", "receipt")).unwrap(),
            result
        );
    }
}

#[test]
fn typed_lists_require_unique_exact_names_and_preserve_their_order() {
    for (names, expected) in [
        (json!(["Nora", "Ellis"]), Some(["4", "5"])),
        (json!(["Jane Doe", "Nora"]), Some(["6", "4"])),
        (json!(["黄明", "林晓"]), Some(["11", "10"])),
        (json!(["黄明辉", "林晓"]), None),
        (json!(["Jane", "Jane Doe"]), Some(["7", "6"])),
        (json!(["Nora", "Alex"]), None),
        (json!(["Nora", "Nora"]), None),
        (json!(["Nora", "Ellison"]), None),
        (json!(["Nora", "Missing"]), None),
        (json!(["Nora"]), None),
    ] {
        for step in ["edit", "new"] {
            let (_fixture, mut s, q) = setup();
            let initial = approve(
                &mut s,
                &q,
                json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
                "seed",
            );
            staff(&mut s, initial).unwrap();
            for (id, name) in (4..).zip([
                "Nora", "Ellis", "Jane Doe", "Jane", "Alex", "Alex", "林晓", "黄明",
            ]) {
                s.execute_control(ControlCommand::SpawnAgent {
                    id: id.to_string(),
                    name: name.into(),
                    token_hash: sha256_hex(&id.to_string()),
                    credentials_path: "/unused".into(),
                })
                .unwrap();
            }
            let before = staff(&mut s, q.clone()).unwrap();
            let mut request = turn(
                &q,
                &Value::Null,
                "local",
                json!({"count":2,"names":names,"harness":"codex"}),
            );
            request["step"] = json!(step);
            let draft = staff(&mut s, request.clone()).unwrap();
            if let Some(ids) = expected {
                assert_eq!(draft["status"], "review", "{draft}");
                assert_eq!(draft["preview"]["added"], json!(ids));
                assert_eq!(draft["intent"]["harness"], "codex");
                assert_eq!(draft["preview"]["leader"], "1");
            } else {
                assert_eq!(draft["reason"], "unverified_member_list", "{draft}");
                assert!(draft.get("review_id").is_none() && draft.get("preview").is_none());
            }
            assert_eq!(staff(&mut s, request).unwrap(), draft);
            assert_eq!(staff(&mut s, q).unwrap(), before);
        }
    }
}

#[test]
fn revising_a_member_list_checks_the_latest_names_and_undo_restores_the_review() {
    let (f, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
        "seed",
    );
    staff(&mut s, seed).unwrap();
    for (id, name) in [("4", "Nora"), ("5", "Ellis")] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: name.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
    let before = staff(&mut s, q.clone()).unwrap();
    let first = staff(&mut s, turn(&q, &Value::Null, "one", json!({"count":2}))).unwrap();
    assert_eq!(first["preview"]["added"], json!(["2", "3"]));
    let edit = turn(
        &q,
        &first,
        "two",
        json!({"count":2,"names":["Nora","Ellis"]}),
    );
    let named = staff(&mut s, edit.clone()).unwrap();
    assert_eq!(named["preview"]["added"], json!(["4", "5"]));
    assert_eq!(named["original"], first["original"]);
    assert_eq!(named, staff(&mut s, edit).unwrap());
    assert!(staff(&mut s, confirm(&q, &first, "stale")).is_err());
    let bad = staff(
        &mut s,
        turn(
            &q,
            &named,
            "three",
            json!({"count":2,"names":["Nora","missing"]}),
        ),
    )
    .unwrap();
    assert_eq!(bad["reason"], "unverified_member_list");
    assert!(bad.get("review_id").is_none());
    drop(s);
    let mut s = f.open();
    let mut current = bad;
    for key in ["refresh", "adjust"] {
        let request = if key == "refresh" {
            control(&q, &current, key, "refresh")
        } else {
            turn(&q, &current, key, json!({"harness":"pi"}))
        };
        current = staff(&mut s, request).unwrap();
        assert_eq!(current["reason"], "unverified_member_list");
        assert!(current.get("preview").is_none());
    }
    let previous = staff(&mut s, control(&q, &current, "undo-harness", "undo")).unwrap();
    assert_eq!(previous["reason"], "unverified_member_list");
    let restored = staff(&mut s, control(&q, &previous, "undo-list", "undo")).unwrap();
    assert_eq!(restored["preview"]["added"], json!(["4", "5"]));
    assert_eq!(staff(&mut s, q.clone()).unwrap(), before);
    let receipt = staff(&mut s, confirm(&q, &restored, "apply")).unwrap();
    assert_eq!(receipt["status"], "done");
    assert_eq!(receipt["receipt"]["added"], json!(["4", "5"]));
}

#[test]
fn numeric_mentions_never_select_a_different_member_with_the_same_display_name() {
    let (f, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"},{"agent":"2","harness":"pi","model":"old"},{"agent":"3","harness":"pi","model":"other"}]}),
        "seed",
    );
    staff(&mut s, seed).unwrap();
    let db = f.db();
    for (id, display) in [("2", "9"), ("3", "2")] {
        assert_eq!(
            db.execute(
                "UPDATE person_profiles SET display_name=?, revision=revision+1 WHERE agent=?",
                [display, id]
            )
            .unwrap(),
            1
        );
    }
    let version = internal(
        &mut s,
        W::Models {
            request: json!({"action":"list"}),
        },
    )["version"]
        .clone();
    internal(
        &mut s,
        W::Models {
            request: json!({"action":"create","profile_id":"new","name":"new","harness":"pi","model":"Y","version":version,"request_id":"next"}),
        },
    );
    let before = user(&mut s, "demo", json!({"action":"list"}));
    let draft = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "missing",
            json!({"change":true,"agent_id":"9","model":"Y"}),
        ),
    )
    .unwrap();
    assert_eq!(draft["reason"], "unknown_member");
    assert!(draft.get("review_id").is_none());
    let corrected = staff(
        &mut s,
        turn(
            &q,
            &draft,
            "exact",
            json!({"change":true,"agent_id":"2","model":"Y"}),
        ),
    )
    .unwrap();
    assert_eq!(corrected["preview"]["effects"][0]["agent"], "2");
    assert_eq!(corrected["selected"][0]["id"], "2");
    assert_eq!(corrected["selected"][0]["name"], "9");
    assert_eq!(before, user(&mut s, "demo", json!({"action":"list"})));
    let done = staff(&mut s, confirm(&q, &corrected, "apply")).unwrap();
    assert_eq!(done["status"], "done");
    let after = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(after["seats"]["2"]["model"], "Y");
    assert_eq!(after["seats"]["3"], before["seats"]["3"]);
}

#[test]
fn an_unnamed_headcount_can_still_review_two_recommendations() {
    let (_fixture, mut s, q) = setup();
    let initial = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
        "seed",
    );
    staff(&mut s, initial).unwrap();
    let before = staff(&mut s, q.clone()).unwrap();
    let d = staff(&mut s, turn(&q, &Value::Null, "pair", json!({"count":2}))).unwrap();
    assert_eq!(d["status"], "review", "{d}");
    assert_eq!(d["preview"]["added"].as_array().unwrap().len(), 2);
    assert_eq!(staff(&mut s, q).unwrap(), before);
}

#[test]
fn exact_member_and_revision_are_rechecked_before_apply() {
    let (f, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"},{"agent":"2","harness":"pi"},{"agent":"3","harness":"pi"}]}),
        "seed",
    );
    staff(&mut s, seed).unwrap();
    let db = f.db();
    for (id, display) in [("2", "other"), ("3", "2")] {
        db.execute(
            "UPDATE person_profiles SET display_name=?, revision=revision+1 WHERE agent=?",
            [display, id],
        )
        .unwrap();
    }
    let board =
        internal(&mut s, direct(json!({"action":"inbox","project":"demo"})))["board"].clone();
    let mut input = control(&q, &Value::Null, "progress", "progress");
    input["agent_id"] = json!("2");
    let answer = staff(&mut s, input.clone()).unwrap();
    assert_eq!(answer["people"][0]["id"], "2");
    assert_eq!(answer["people"][0]["name"], "other");
    input["name"] = json!("2");
    assert!(staff(&mut s, input).is_err());
    let change = json!({"change":true,"agent_id":"2","harness":"codex"});
    let draft = staff(&mut s, turn(&q, &Value::Null, "review", change)).unwrap();
    assert_eq!(draft["preview"]["effects"][0]["agent"], "2", "{draft}");
    assert_eq!(draft["selected"][0]["name"], "other");
    db.execute(
        "UPDATE person_profiles SET revision=revision+1 WHERE agent='2'",
        [],
    )
    .unwrap();
    assert!(staff(&mut s, confirm(&q, &draft, "stale")).is_err());
    let current =
        internal(&mut s, direct(json!({"action":"inbox","project":"demo"})))["board"].clone();
    assert_ne!(current["member_refs"]["2"], board["member_refs"]["2"]);
    assert_eq!(current["seats"], board["seats"]);
    let refreshed = staff(&mut s, control(&q, &draft, "refresh", "refresh")).unwrap();
    assert_eq!(refreshed["preview"]["effects"][0]["agent"], "2");
    assert_ne!(draft["review_id"], refreshed["review_id"]);
    assert_eq!(
        current,
        internal(&mut s, direct(json!({"action":"inbox","project":"demo"})))["board"].clone()
    );
}

#[test]
fn named_team_infers_only_members_after_filling_a_vacant_leader_slot() {
    for (incumbent, explicit, names, leader) in [
        (false, None, json!(["Nora", "Ellis"]), "4"),
        (false, Some(1), json!(["Nora", "Ellis"]), "4"),
        (false, Some(2), json!(["Nora", "Ellis"]), ""),
        (false, None, json!(["Nora"]), "4"),
        (true, None, json!(["Nora", "Ellis"]), "1"),
    ] {
        let (_fixture, mut s, q) = setup();
        if incumbent {
            let initial = approve(
                &mut s,
                &q,
                json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
                "seed",
            );
            staff(&mut s, initial).unwrap();
        }
        for (id, name) in [("4", "Nora"), ("5", "Ellis")] {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: name.into(),
                token_hash: sha256_hex(id),
                credentials_path: "/unused".into(),
            })
            .unwrap();
        }
        let before = staff(&mut s, q.clone()).unwrap();
        let mut answer = json!({"leader":true,"names":names,"harness":"codex"});
        if let Some(count) = explicit {
            answer["count"] = json!(count);
        }
        let draft = staff(&mut s, turn(&q, &Value::Null, "team", answer)).unwrap();
        if leader.is_empty() {
            assert_eq!(draft["reason"], "unverified_member_list");
            assert!(draft["review_id"].is_null());
        } else {
            assert_eq!(draft["status"], "review", "{draft}");
            assert_eq!(draft["preview"]["leader"], leader);
            assert_eq!(
                draft["preview"]["added"],
                if names.as_array().unwrap().len() == 1 {
                    json!(["4"])
                } else {
                    json!(["4", "5"])
                }
            );
        }
        assert_eq!(staff(&mut s, q).unwrap(), before);
    }
}
