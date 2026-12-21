use super::*;

fn setup_call() -> (Fixture, Store, Value, Value) {
    let (fixture, mut s, q) = setup();
    internal(
        &mut s,
        delegation(json!({"action":"profile","version":0,"role":"secretary",
            "profile":{"harness":"pi","model":"review"}})),
    );
    let mut input = turn(&q, &Value::Null, "cost", "咱们缺位搭档，想来一位搭把手");
    input["step"] = json!("interpret");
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
fn permission_to_interpret_does_not_reserve_paths_or_forwarded_text() {
    let (_fixture, mut s, _, input) = setup_call();
    for raw in [
        "转发：请查看/home/demo/private.txt",
        "请查看：/home/demo/private.txt",
        "请查看../private.txt",
        "转发：咱们缺位搭档",
    ] {
        let mut blocked = input.clone();
        blocked["text"] = json!(raw);
        assert!(staff(&mut s, blocked).is_err(), "{raw}");
    }
    // A refused turn must leave the request ID free for the approved utterance.
    assert_eq!(staff(&mut s, input).unwrap()["dispatch"], true);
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
    blocked["text"] = json!("引用会议纪要：启动项目并加一个成员");
    assert!(staff(&mut s, blocked).is_err());
    let ticket = staff(&mut s, input.clone()).unwrap();
    assert_eq!(ticket["dispatch"], true);
    assert!(ticket.get("policy").is_none());
    let retry = staff(&mut s, input.clone()).unwrap();
    assert_eq!(retry["status"], "unknown");
    assert!(retry.get("dispatch").is_none());
    let mut conflict = input.clone();
    conflict["text"] = json!("换个人吧");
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
        json!({"action":"add","count":17}),
        json!({"action":"add","count":16}),
        json!({"action":"add","request_id":"special","review_id":"permission"}),
        json!({"action":"add","name":"invented"}),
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
                staff(&mut s, turn(&q, &Value::Null, "local", "加三名工程成员")).unwrap();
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
fn an_interpreted_headcount_never_substitutes_other_people_for_a_named_pair() {
    for (phrase, names, matched) in [
        (
            "Could you bring Nora and Ellis onto this project?",
            ["Nora", "Ellis"],
            true,
        ),
        (
            "Let's invite Ellis & Nora to this project",
            ["Nora", "Ellis"],
            true,
        ),
        ("Please invite Nora and Ellis.", ["Nora", "Ellis"], true),
        (
            "Could you bring Nora and Ellis Smith onto this project?",
            ["Nora", "Ellis"],
            false,
        ),
        (
            "Could you bring Jane Doe and Ellis onto this project?",
            ["Doe", "Ellis"],
            false,
        ),
        (
            "Could you bring Jane Doe and Ellis onto this project?",
            ["Jane Doe", "Ellis"],
            true,
        ),
        (
            "Please invite two engineers, not Nora and Ellis.",
            ["Nora", "Ellis"],
            false,
        ),
        ("请小云和小柏一起过来吧", ["小云", "小柏"], true),
        (
            "Please invite two engineers, Nora and Ellis.",
            ["other", "person"],
            false,
        ),
        ("请让林晓和黄明辉一起过来吧", ["林晓", "黄明"], false),
        ("请让王林晓和黄明一起过来吧", ["林晓", "黄明"], false),
        ("请让林晓和黄明辉一起过来吧", ["林晓", "黄明辉"], true),
        (
            "请让林晓和黄明辉一起过来吧",
            ["林晓和黄明辉", "黄明辉"],
            false,
        ),
        (
            "Could you bring Nora and Ellis onto this project?",
            ["Nora", "Ellison"],
            false,
        ),
        (
            "Could you bring Nora and Ellis onto this project?",
            ["Nora", "Nora"],
            false,
        ),
        (
            "Could you bring Nora and Ellis onto this project?",
            ["other", "person"],
            false,
        ),
        (
            "Could you bring Nora or Ellis onto this project?",
            ["Nora", "Ellis"],
            false,
        ),
    ] {
        let (_fixture, mut s, q, mut input) = setup_call();
        let initial = approve(
            &mut s,
            &q,
            json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
            "seed",
        );
        staff(&mut s, initial).unwrap();
        for (id, name) in ["4", "5"].into_iter().zip(names) {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: name.into(),
                token_hash: sha256_hex(id),
                credentials_path: "/unused".into(),
            })
            .unwrap();
        }
        let before = staff(&mut s, q.clone()).unwrap();
        input["text"] = json!(phrase);
        assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
        let draft = finish(&mut s, &input, json!({"action":"add","count":2}));
        if matched {
            assert_eq!(draft["status"], "review", "{phrase} {draft}");
            let mut ids = draft["preview"]["added"].as_array().unwrap().clone();
            ids.sort_by_key(|id| id.to_string());
            assert_eq!(ids, vec![json!("4"), json!("5")], "{phrase}");
            assert_eq!(draft["preview"]["leader"], "1");
        } else {
            assert_eq!(draft["reason"], "unverified_member_list", "{phrase}");
            assert!(draft.get("review_id").is_none() && draft.get("preview").is_none());
        }
        assert_eq!(staff(&mut s, input).unwrap(), draft);
        assert_eq!(staff(&mut s, q.clone()).unwrap(), before);
    }
}

#[test]
fn local_headcounts_respect_exact_names_and_keep_unnamed_recommendations() {
    for (phrase, expected) in [
        (
            "Please add two engineers, Nora and Ellis.",
            Some(["4", "5"]),
        ),
        (
            "Please add two engineers, Nora and Jane Doe.",
            Some(["4", "6"]),
        ),
        ("Please add two engineers, Nora and Ellis Smith.", None),
        ("Please add two engineers, Nora and Alex.", None),
        ("Please add two engineers, not Nora and Ellis.", None),
        ("Please add two engineers and use Codex.", Some(["2", "3"])),
        (
            "Please add two engineers, Nora and Ellis and use Codex.",
            Some(["4", "5"]),
        ),
        (
            "Please add two engineers and use Codex, Nora and Ellis.",
            Some(["4", "5"]),
        ),
        ("Please add two engineers, Unknown and Missing.", None),
        ("Please add two engineers, Nora and use Codex.", None),
        (
            "Please add two engineers, Unknown and Missing and use Codex.",
            None,
        ),
        ("Please add two engineers.", Some(["2", "3"])),
        ("Bring two teammates aboard.", Some(["2", "3"])),
        ("请加两名成员，林晓和黄明。", Some(["10", "11"])),
        ("请加两名成员：黄明与林晓。", Some(["11", "10"])),
        ("请加两名成员，林晓以及黄明，用 Codex。", Some(["10", "11"])),
        ("请加两名成员，林晓和不存在。", None),
        ("请加两名成员，林晓。", None),
        ("请加两名成员：未知。", None),
        ("Please add two engineers, Nora.", None),
        ("Please add two engineers, use Codex.", Some(["2", "3"])),
        ("给我加两个成员，麻烦你不要动负责人。", Some(["2", "3"])),
        ("请加两名成员，黄明与林晓辉。", None),
        ("请加两名成员，未知甲以及未知乙。", None),
        ("请加两名成员，林晓或黄明。", None),
        ("请加两名成员，林晓、黄明。", Some(["10", "11"])),
        ("请加两名成员，林晓，黄明。", Some(["10", "11"])),
        ("请加两名成员，林晓，未知。", None),
        ("请加两名成员，用 Codex。", Some(["2", "3"])),
        ("请加两名成员，用 Codex，账号照旧。", Some(["2", "3"])),
        ("请加两名成员，来源照旧，用 Codex。", Some(["2", "3"])),
        (
            "请加两名成员，用 Codex，模型 X，账号照旧。",
            Some(["2", "3"]),
        ),
        ("请加两名成员，林晓，来源照旧，用 Codex。", None),
        (
            "请加两名成员，林晓，黄明，用 Codex，账号照旧。",
            Some(["10", "11"]),
        ),
        (
            "Please add two engineers, use Codex, keep the leader.",
            Some(["2", "3"]),
        ),
        (
            "负责人照旧，给工程加两名成员，用 Codex，模型 X。",
            Some(["2", "3"]),
        ),
        ("请加两名成员，用 Codex 和模型 X。", Some(["2", "3"])),
    ] {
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
        if phrase.contains("模型 X") {
            internal(
                &mut s,
                W::Models {
                    request: json!({"action":"create","profile_id":"dev","name":"dev","harness":"codex","model":"X","version":0,"request_id":"profile"}),
                },
            );
        }
        let before = staff(&mut s, q.clone()).unwrap();
        let input = turn(&q, &Value::Null, "local", phrase);
        let draft = staff(&mut s, input.clone()).unwrap();
        if let Some(ids) = expected {
            assert_eq!(draft["status"], "review", "{phrase} {draft}");
            assert_eq!(draft["preview"]["added"], json!(ids), "{phrase}");
            if phrase.contains("use Codex") || phrase.contains("用 Codex") {
                assert_eq!(draft["intent"]["harness"], "codex", "{phrase}");
            }
            assert_eq!(draft["preview"]["leader"], "1");
        } else {
            assert_eq!(draft["reason"], "unverified_member_list", "{phrase}");
            assert!(draft.get("review_id").is_none() && draft.get("preview").is_none());
        }
        assert_eq!(staff(&mut s, input).unwrap(), draft);
        assert_eq!(staff(&mut s, q).unwrap(), before);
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
    let first = staff(
        &mut s,
        turn(&q, &Value::Null, "one", "Please add two engineers."),
    )
    .unwrap();
    assert_eq!(first["preview"]["added"], json!(["2", "3"]));
    let edit = turn(
        &q,
        &first,
        "two",
        "Please add two engineers, Nora and Ellis.",
    );
    let named = staff(&mut s, edit.clone()).unwrap();
    assert_eq!(named["preview"]["added"], json!(["4", "5"]));
    assert_eq!(named["original"], first["original"]);
    assert_eq!(named, staff(&mut s, edit).unwrap());
    assert!(staff(&mut s, confirm(&q, &first, "stale")).is_err());
    let bad = staff(
        &mut s,
        turn(&q, &named, "three", "请加两名成员，Nora和未知。"),
    )
    .unwrap();
    assert_eq!(bad["reason"], "unverified_member_list");
    assert!(bad.get("review_id").is_none());
    drop(s);
    let mut s = f.open();
    let mut current = bad;
    for (key, text) in [("refresh", "刷新"), ("adjust", "换成 Pi")] {
        current = staff(&mut s, turn(&q, &current, key, text)).unwrap();
        assert_eq!(current["reason"], "unverified_member_list");
        assert!(current.get("preview").is_none());
    }
    let previous = staff(&mut s, turn(&q, &current, "undo-harness", "撤回上一步")).unwrap();
    assert_eq!(previous["reason"], "unverified_member_list");
    let restored = staff(&mut s, turn(&q, &previous, "undo-list", "撤回上一步")).unwrap();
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
        turn(&q, &Value::Null, "missing", "@9 的模型换 Y，账号照旧"),
    )
    .unwrap();
    assert_eq!(draft["reason"], "unknown_member");
    assert!(draft.get("review_id").is_none());
    let corrected = staff(&mut s, turn(&q, &draft, "exact", "@2 的模型换 Y，账号照旧")).unwrap();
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
    input["text"] = json!("Please invite two engineers.");
    assert_eq!(staff(&mut s, input.clone()).unwrap()["dispatch"], true);
    let d = finish(&mut s, &input, json!({"action":"add","count":2}));
    assert_eq!(d["status"], "review", "{d}");
    assert_eq!(d["preview"]["added"].as_array().unwrap().len(), 2);
    assert_eq!(staff(&mut s, q).unwrap(), before);
}
