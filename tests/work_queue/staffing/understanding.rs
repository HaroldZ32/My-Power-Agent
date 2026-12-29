use super::*;

fn setup_call() -> (Fixture, Store, Value, Value) {
    let (fixture, mut s, q) = setup();
    internal(
        &mut s,
        delegation(json!({"action":"profile","version":0,"role":"secretary",
            "profile":{"harness":"pi","model":"review"}})),
    );
    let mut input = control(&q, &Value::Null, "cost", "interpret");
    input["text"] = json!("opaque");
    input["permit"] = json!("utterance_only");
    input["expected_policy_version"] = json!(1);
    (fixture, s, q, input)
}

fn finish(s: &mut Store, request: &Value, answer: Value) -> Value {
    internal(
        s,
        W::Secretary {
            request: json!({"action":"staffing","input":request,
        "phase":"finish","answer": answer.to_string(),"installed":["codex","pi"]}),
        },
    )
}

#[test]
fn interpretation_checks_scope_and_size_without_classifying_the_payload() {
    let (_fixture, mut s, _, mut input) = setup_call();
    for raw in [" ".into(), "a".repeat(1025)] {
        input["text"] = json!(raw);
        assert!(staff(&mut s, input.clone()).is_err());
    }
    for (i, raw) in ["2", "!opaque/path", "data\nopaque", "a,b?"]
        .iter()
        .enumerate()
    {
        input["text"] = json!(raw);
        input["request_id"] = json!(format!("key-{i}"));
        assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
        let result = finish(&mut s, &input, json!({"action":"add","count":1}));
        assert_eq!(result["original"], *raw);
        assert_eq!(result["intent"]["count"], 1);
        let mut cancel = control(&input, &result, &format!("cancel-{i}"), "cancel");
        cancel["expected_instance"] = input["expected_instance"].clone();
        staff(&mut s, cancel).unwrap();
    }
}

#[test]
fn consent_and_exact_revision_precede_dispatch_and_replay_never_calls_again() {
    let (fixture, mut s, q, input) = setup_call();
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
    let mut blocked = input.clone();
    blocked["permit"] = json!("not_authorized");
    assert!(staff(&mut s, blocked).is_err());
    let ticket = staff(&mut s, input.clone()).unwrap();
    assert_eq!(ticket["dispatch"], true);
    assert!(ticket.get("policy").is_none());
    let retry = staff(&mut s, input.clone()).unwrap();
    assert_eq!(retry["status"], "unknown");
    assert!(retry.get("dispatch").is_none());
    let mut conflict = input.clone();
    conflict["text"] = json!("other-payload");
    assert!(staff(&mut s, conflict).is_err());
    let draft = finish(&mut s, &input, json!({"action":"add","count":1}));
    assert_eq!(draft["reason"], "missing_leader");
    assert_eq!(draft["intent"]["count"], 1);
    assert_eq!(draft["original"], input["text"]);
    assert_eq!(draft["origin"], "interpreted");
    assert_eq!(staff(&mut s, q).unwrap()["team"], json!([]));
    drop(s);
    let mut s = fixture.open();
    assert_eq!(staff(&mut s, input).unwrap(), draft);
}

#[test]
fn stale_late_cancelled_or_untrusted_output_creates_no_proposal() {
    for bad in [
        json!({"action":"add","count":0}),
        json!({"action":"add","count":-1}),
        json!({"action":"add","request_id":"special","review_id":"permission"}),
        json!({"action":"add","agent_id":"1"}),
        json!({"action":"team","leader":"2","add":[{"agent":"3"}]}),
        json!({"action":"add","model":"$(id)"}),
        json!({"action":"execute","command":"ignored"}),
        json!({"action":"add","negative":true}),
    ] {
        let (_f, mut s, q, input) = setup_call();
        assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
        let answer = finish(&mut s, &input, bad);
        assert_eq!(answer["reason"], "not_understood");
        assert!(answer["draft_id"].is_null());
        assert_eq!(staff(&mut s, input).unwrap(), answer);
        assert_eq!(staff(&mut s, q).unwrap()["team"], json!([]));
    }
    for change in ["policy", "revision", "cancel"] {
        let (_f, mut s, q, input) = setup_call();
        staff(&mut s, input.clone()).unwrap();
        match change {
            "policy" => {
                internal(
                    &mut s,
                    delegation(
                        json!({"action":"profile","version":1,"role":"secretary","profile":null}),
                    ),
                );
            }
            "revision" => {
                staff(&mut s, turn(&q, &Value::Null, "local", json!({"count":3}))).unwrap();
            }
            _ => {
                let mut stop = q.clone();
                stop["action"] = json!("draft");
                stop["step"] = json!("interrupt");
                stop["request_id"] = input["request_id"].clone();
                assert_eq!(staff(&mut s, stop).unwrap()["status"], "interrupted");
            }
        }
        let late = finish(&mut s, &input, json!({"action":"add","count":1}));
        assert!(late["draft_id"].is_null());
        let mut current = q.clone();
        current["action"] = json!("draft");
        current["step"] = json!("current");
        let draft = staff(&mut s, current).unwrap();
        if change == "revision" {
            assert_eq!(draft["intent"]["count"], 3);
        } else {
            assert!(draft.is_null());
        }
    }
}

#[test]
fn cancellation_before_reservation_fences_a_delayed_request() {
    let (_f, mut s, q, request) = setup_call();
    let cancel = json!({"action":"draft","step":"interrupt","project":"demo",
        "expected_instance":q["expected_instance"],"request_id":request["request_id"]});
    let reply = staff(&mut s, cancel.clone()).unwrap();
    assert_eq!(reply["status"], "interrupted");
    assert_eq!(staff(&mut s, cancel).unwrap(), reply);
    assert!(staff(&mut s, request).is_err());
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
        for interpreted in [true, false] {
            let (_fixture, mut s, q, input) = setup_call();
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
            let request = if interpreted {
                input
            } else {
                turn(
                    &q,
                    &Value::Null,
                    "local",
                    json!({"count":2,"names":names,"harness":"codex"}),
                )
            };
            let reply = staff(&mut s, request.clone()).unwrap();
            let draft = if interpreted {
                assert_eq!(reply["dispatch"], true);
                finish(
                    &mut s,
                    &request,
                    json!({"action":"add","count":2,"names":names,"harness":"codex"}),
                )
            } else {
                reply
            };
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
fn an_unnamed_interpreted_headcount_can_still_review_two_recommendations() {
    let (_fixture, mut s, q, mut input) = setup_call();
    let initial = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
        "seed",
    );
    staff(&mut s, initial).unwrap();
    let before = staff(&mut s, q.clone()).unwrap();
    input["text"] = json!("opaque-pair");
    assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
    let d = finish(&mut s, &input, json!({"action":"add","count":2}));
    assert_eq!(d["status"], "review", "{d}");
    assert_eq!(d["preview"]["added"].as_array().unwrap().len(), 2);
    assert_eq!(staff(&mut s, q).unwrap(), before);
}

#[test]
fn interpreted_member_is_bound_to_the_menu_selection_before_and_after_the_call() {
    let (f, mut s, q, mut input) = setup_call();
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
    let mention = &board["member_refs"]["2"];
    assert_eq!(mention["agent_id"], "2");
    for bad in [
        Value::Null,
        json!({"agent_id":"2"}),
        json!({"agent_id":"3","member_ref":mention["member_ref"]}),
    ] {
        input["mention"] = bad;
        assert!(staff(&mut s, input.clone()).is_err());
    }
    input["mention"] = mention.clone();
    for (i, answer) in [
        json!({"action":"progress"}),
        json!({"action":"progress","name":"2"}),
    ]
    .into_iter()
    .enumerate()
    {
        input["request_id"] = json!(format!("read-{i}"));
        assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
        let result = finish(&mut s, &input, answer);
        assert_eq!(result["people"][0]["id"], "2");
        assert_eq!(result["people"][0]["name"], "other");
        assert_eq!(staff(&mut s, input.clone()).unwrap(), result);
    }
    input["request_id"] = json!("stale");
    assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
    db.execute(
        "UPDATE person_profiles SET revision=revision+1 WHERE agent='2'",
        [],
    )
    .unwrap();
    let answer = json!({"action":"configure","name":"2","harness":"codex"});
    assert_eq!(
        finish(&mut s, &input, answer.clone())["status"],
        "discarded"
    );
    input["request_id"] = json!("fresh");
    assert!(staff(&mut s, input.clone()).is_err());
    let current =
        internal(&mut s, direct(json!({"action":"inbox","project":"demo"})))["board"].clone();
    input["mention"] = current["member_refs"]["2"].clone();
    assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
    let draft = finish(&mut s, &input, answer);
    assert_eq!(draft["preview"]["effects"][0]["agent"], "2", "{draft}");
    assert_eq!(draft["selected"][0]["name"], "other");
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
        let (_fixture, mut s, q, input) = setup_call();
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
        let mut answer = json!({"action":"add","leader":true,"names":names,"harness":"codex"});
        if let Some(count) = explicit {
            answer["count"] = json!(count);
        }
        assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
        let draft = finish(&mut s, &input, answer);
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
