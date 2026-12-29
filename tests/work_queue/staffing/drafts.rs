use super::*;

fn turn(q: &Value, current: &Value, key: &str, intent: Value) -> Value {
    let mut r = control(q, current, key, "edit");
    r["intent"] = intent;
    r["text"] = json!("opaque");
    r
}

fn control(q: &Value, current: &Value, key: &str, step: &str) -> Value {
    let mut r = json!({"action":"draft","project":"demo","expected_instance":q["expected_instance"],
        "step":step,"request_id":key});
    if current["draft_id"].is_string() {
        r["draft_id"] = current["draft_id"].clone();
        r["revision"] = current["revision"].clone();
    }
    r
}

fn confirm(q: &Value, d: &Value, key: &str) -> Value {
    let mut request = control(q, d, key, "apply");
    request["review_id"] = d["review_id"].clone();
    request
}

#[test]
fn draft_adds_to_the_existing_team_without_creating_a_goal_or_authorizing_runs() {
    let (f, mut s, q) = setup();
    let initial = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
        {"agent":"1","harness":"codex"},{"agent":"2","harness":"pi"}]}),
        "seed",
    );
    staff(&mut s, initial).unwrap();
    internal(
        &mut s,
        W::Models {
            request: json!({"action":"create","profile_id":"dev","name":"dev","harness":"codex","model":"X","version":0,"request_id":"profile"}),
        },
    );
    let before = user(&mut s, "demo", json!({"action":"list"}));
    let edit = turn(
        &q,
        &Value::Null,
        "one",
        json!({"count":1,"harness":"codex","model":"X"}),
    );
    let d = staff(&mut s, edit.clone()).unwrap();
    assert_eq!(d["status"], "review", "{d}");
    assert_eq!(d["preview"]["added"], json!(["3"]));
    assert_eq!(d, staff(&mut s, edit).unwrap());
    let revised = staff(&mut s, turn(&q, &d, "two", json!({"harness":"pi"}))).unwrap();
    assert_eq!(revised["status"], "choose");
    assert_eq!(revised["intent"]["model"], "X");
    assert!(staff(&mut s, confirm(&q, &d, "stale")).is_err());
    assert_eq!(before, user(&mut s, "demo", json!({"action":"list"})));
    drop(s);
    let mut s = f.open();
    let undo = staff(&mut s, control(&q, &revised, "three", "undo")).unwrap();
    let request = confirm(&q, &undo, "join");
    let receipt = staff(&mut s, request.clone()).unwrap();
    assert_eq!(receipt["status"], "done");
    assert_eq!(receipt, staff(&mut s, request.clone()).unwrap());
    let mut different = request;
    different["review_id"] = json!("wrong");
    assert!(staff(&mut s, different).is_err());
    let after = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(after["seats"]["3"]["profile_id"], "dev");
    for k in ["orders", "automatic", "leader"] {
        assert_eq!(before[k], after[k]);
    }
    for id in ["1", "2"] {
        assert_eq!(before["seats"][id], after["seats"][id]);
    }
}

#[test]
fn draft_read_only_queries_leave_the_focused_revision_unchanged() {
    let (_f, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
        "seed",
    );
    staff(&mut s, seed).unwrap();
    let d = staff(&mut s, turn(&q, &Value::Null, "first", json!({"count":2}))).unwrap();
    let focused = json!({"action":"draft","project":"demo","step":"current","expected_instance":q["expected_instance"]});
    assert!(d["draft_id"].is_string());
    assert_eq!(staff(&mut s, focused.clone()).unwrap(), d);
    for step in ["inspect", "progress"] {
        let mut read = control(&q, &Value::Null, step, step);
        if step == "progress" {
            read["agent_id"] = json!("1");
        }
        let reply = staff(&mut s, read.clone()).unwrap();
        assert_eq!(reply["status"], "answer");
        assert_eq!(
            reply["reason"],
            if step == "progress" {
                "progress"
            } else {
                "read_only"
            }
        );
        assert_eq!(reply["instance"], q["expected_instance"]);
        assert_eq!(staff(&mut s, focused.clone()).unwrap(), d);
        read["expected_instance"] = json!("obsolete");
        assert!(staff(&mut s, read).is_err());
    }
    assert!(staff(&mut s, control(&q, &Value::Null, "cancel", "cancel")).is_err());
    assert_eq!(staff(&mut s, focused).unwrap(), d);
}

#[test]
fn draft_respects_typed_counts_and_rejects_unmet_constraints() {
    for (intent, count) in [
        (json!({"count":1,"leader":true}), 1),
        (json!({"count":3,"leader":true}), 3),
        (json!({"count":2,"harness":"pi"}), 2),
    ] {
        let (_f, mut s, q) = setup();
        let d = staff(&mut s, turn(&q, &Value::Null, "count", intent)).unwrap();
        assert_eq!(d["intent"]["count"], count, "{d}");
        if count != 1 {
            assert!(!d["review_id"].is_string());
        }
    }
    let (_f, mut s, q) = setup();
    let reply = staff(&mut s, control(&q, &Value::Null, "look", "inspect")).unwrap();
    assert!(!reply["draft_id"].is_string() && !reply["review_id"].is_string());
    let d = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "effort",
            json!({"count":1,"leader":true,"harness":"codex","effort":"ultra"}),
        ),
    )
    .unwrap();
    assert_eq!(d["intent"]["effort"], "ultra");
    assert!(d["review_id"].is_null());
    let mut forged = control(&q, &d, "forged", "pick");
    forged["plan"] = json!({"kind":"goal"});
    assert!(staff(&mut s, forged).is_err());
    assert_eq!(staff(&mut s, q).unwrap()["team"], json!([]));
}

#[test]
fn unstructured_text_cannot_create_or_revise_a_staffing_draft() {
    let (_f, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
        "seed",
    );
    staff(&mut s, seed).unwrap();
    let before = user(&mut s, "demo", json!({"action":"list"}));
    let current = json!({"action":"draft","project":"demo","expected_instance":q["expected_instance"],"step":"current"});
    let mut old = control(&q, &Value::Null, "old", "edit");
    old["text"] = json!("opaque");
    assert!(staff(&mut s, old.clone()).is_err());
    assert!(staff(&mut s, current.clone()).unwrap().is_null());
    let draft = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "direct",
            json!({"count":2,"harness":"codex"}),
        ),
    )
    .unwrap();
    assert_eq!(draft["status"], "review");
    assert_eq!(draft["preview"]["added"], json!(["2", "3"]));
    old["draft_id"] = draft["draft_id"].clone();
    old["revision"] = draft["revision"].clone();
    assert!(staff(&mut s, old).is_err());
    assert_eq!(staff(&mut s, current).unwrap(), draft);
    assert_eq!(user(&mut s, "demo", json!({"action":"list"})), before);
    let done = staff(&mut s, confirm(&q, &draft, "confirm")).unwrap();
    assert_eq!(done["receipt"]["added"], json!(["2", "3"]));
}

#[test]
fn work_links_runtime_effects_retain_frozen_names_and_reject_a_reused_seat() {
    let (f, mut s, q) = setup();
    let team = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
        {"agent":"1","harness":"codex"},{"agent":"2","harness":"pi","model":"old"}]}),
        "team",
    );
    let roster = staff(&mut s, team).unwrap();
    let person = roster["team"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "2")
        .unwrap();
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
    let draft = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "choose",
            json!({"change":true,"agent_id":"2","model":"Y"}),
        ),
    )
    .unwrap();
    let effect = &draft["preview"]["effects"][0];
    assert!(person["identity"].is_string());
    assert_eq!(effect["identity"], person["identity"]);
    assert_eq!(effect["name"], person["name"]);
    assert!(draft.get("binding").is_none());
    let before = user(&mut s, "demo", json!({"action":"list"}));
    let req = confirm(&q, &draft, "apply");
    let db = f.db();
    db.execute(
        "UPDATE person_profiles SET identity='replacement' WHERE agent='2'",
        [],
    )
    .unwrap();
    let mut current = q.clone();
    current["action"] = json!("draft");
    current["step"] = json!("current");
    let retained = staff(&mut s, current.clone()).unwrap();
    assert_eq!(retained["preview"]["effects"][0], *effect);
    assert!(staff(&mut s, req.clone()).is_err());
    assert_eq!(user(&mut s, "demo", json!({"action":"list"})), before);
    db.execute(
        "UPDATE person_profiles SET identity=? WHERE agent='2'",
        [person["identity"].as_str().unwrap()],
    )
    .unwrap();
    let receipt = staff(&mut s, req.clone()).unwrap();
    assert_eq!(receipt["receipt"]["effects"][0], *effect);
    db.execute(
        "UPDATE person_profiles SET identity='replacement' WHERE agent='2'",
        [],
    )
    .unwrap();
    assert_eq!(staff(&mut s, current).unwrap(), receipt);
    assert_eq!(staff(&mut s, req).unwrap(), receipt);
}

#[test]
fn draft_existing_member_change_keeps_other_seats_and_rechecks_the_board() {
    let (_f, mut s, q) = setup();
    let req = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
        {"agent":"1","harness":"codex"},{"agent":"2","harness":"pi","model":"old"},{"agent":"3","harness":"pi","model":"other"}]}),
        "start",
    );
    staff(&mut s, req).unwrap();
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
            "plan",
            json!({"change":true,"agent_id":"2","model":"Y"}),
        ),
    )
    .unwrap();
    assert_eq!(draft["preview"]["kind"], "runtime", "{draft}");
    assert_eq!(draft["preview"]["effects"][0]["new"]["model"], "Y");
    assert_eq!(before, user(&mut s, "demo", json!({"action":"list"})));
    let expanded = staff(
        &mut s,
        turn(
            &q,
            &draft,
            "expand",
            json!({"change":true,"all_members":true,"model":"Y"}),
        ),
    )
    .unwrap();
    assert_eq!(expanded["preview"]["effects"].as_array().unwrap().len(), 2);
    assert_eq!(expanded["intent"]["name"], Value::Null);
    let draft = staff(
        &mut s,
        turn(
            &q,
            &expanded,
            "narrow",
            json!({"change":true,"agent_id":"2","model":"Y"}),
        ),
    )
    .unwrap();
    assert_eq!(draft["intent"]["all_members"], false);
    assert_eq!(draft["preview"]["effects"].as_array().unwrap().len(), 1);
    let r = confirm(&q, &draft, "confirmed");
    let reply = staff(&mut s, r.clone()).unwrap();
    assert_eq!(staff(&mut s, r).unwrap(), reply);
    let after = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(after["seats"]["2"]["model"], "Y");
    assert_eq!(after["seats"]["1"], before["seats"]["1"]);
    assert_eq!(after["seats"]["3"], before["seats"]["3"]);
    // A project setting alone is not a dispatch. Exercise the warning
    // against actual work awaiting its first claim.
    let mut assignment = goal();
    assignment["dispatch_intent"] = json!("execute");
    write(&mut s, "demo", assignment);
    write(&mut s, "demo", json!({"action":"automatic","on":false}));
    let d = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "add",
            json!({"change":true,"agent_id":"3","model":"Y"}),
        ),
    )
    .unwrap();
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    assert!(staff(&mut s, confirm(&q, &d, "late")).is_err());
    let pending = staff(&mut s, control(&q, &d, "recheck", "refresh")).unwrap();
    assert_eq!(pending["may_start"], true);
    assert!(pending["changes"]
        .as_array()
        .unwrap()
        .contains(&json!({"field":"automatic","old":false,"new":true})));
    assert_eq!(
        staff(&mut s, control(&q, &pending, "no", "cancel")).unwrap()["status"],
        "cancelled"
    );
    assert_eq!(
        after["seats"],
        user(&mut s, "demo", json!({"action":"list"}))["seats"]
    );
}

mod understanding;

#[test]
fn a_role_change_cannot_include_a_new_leader_in_a_revised_member_batch() {
    let (_f, mut s, q) = setup();
    let first = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
        {"agent":"1","harness":"codex"},{"agent":"2","harness":"codex"},{"agent":"3","harness":"codex"}]}),
        "start",
    );
    staff(&mut s, first).unwrap();
    let d = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "change",
            json!({"change":true,"all_members":true,"harness":"pi"}),
        ),
    )
    .unwrap();
    assert_eq!(d["preview"]["effects"].as_array().unwrap().len(), 2);
    write(&mut s, "demo", json!({"action":"leader","agent":"2"}));
    let refresh = staff(&mut s, control(&q, &d, "refresh", "refresh")).unwrap();
    assert_eq!(refresh["reason"], "candidate_changed");
    assert!(refresh["review_id"].is_null());
    let revised = staff(
        &mut s,
        turn(
            &q,
            &refresh,
            "again",
            json!({"change":true,"all_members":true,"harness":"pi"}),
        ),
    )
    .unwrap();
    let effects = revised["preview"]["effects"].as_array().unwrap();
    assert_eq!(effects.len(), 2);
    assert!(effects.iter().all(|e| e["agent"] != "2"));
}

#[test]
fn a_numeric_revision_preserves_the_native_model_not_a_similarly_named_profile() {
    let (_f, mut s, q) = setup();
    let first = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
        {"agent":"1","harness":"codex"}]}),
        "start",
    );
    staff(&mut s, first).unwrap();
    for (version, (id, name, model)) in [("first", "X", "B"), ("second", "real", "X")]
        .into_iter()
        .enumerate()
    {
        internal(
            &mut s,
            W::Models {
                request: json!({"action":"create","profile_id":id,"harness":"pi","model":model,"name":name,"version":version,"request_id":id}),
            },
        );
    }
    let initial = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "add",
            json!({"count":1,"harness":"pi","model":"X"}),
        ),
    )
    .unwrap();
    assert_eq!(initial["runtime"]["model"], "X");
    let revised = staff(&mut s, turn(&q, &initial, "more", json!({"count":2}))).unwrap();
    assert_eq!(revised["intent"]["model"], "X");
    assert_eq!(revised["preview"]["added"].as_array().unwrap().len(), 2);
    let again = staff(&mut s, turn(&q, &revised, "fewer", json!({"count":1}))).unwrap();
    assert_eq!(again["intent"]["model"], "X");
    assert_eq!(again["preview"]["added"].as_array().unwrap().len(), 1);
}

#[test]
fn draft_refresh_shows_the_changed_load_without_leaking_a_foreign_order() {
    let (_f, mut s, q) = setup();
    let first = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"3","add":[{"agent":"3","harness":"codex"}]}),
        "start",
    );
    staff(&mut s, first).unwrap();
    let draft = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "add",
            json!({"count":1,"harness":"codex"}),
        ),
    )
    .unwrap();
    assert_eq!(draft["preview"]["added"], json!(["1"]));
    assert_eq!(draft["selected"][0]["name"], "Agent 1");
    automatic(&mut s, "sensitive-other-work");
    let mut other_goal = goal();
    other_goal["outcome"] = json!("confidential-foreign-outcome");
    write(&mut s, "sensitive-other-work", other_goal);
    assert!(staff(&mut s, confirm(&q, &draft, "stale")).is_err());
    let fresh = staff(&mut s, control(&q, &draft, "again", "refresh")).unwrap();
    assert_eq!(fresh["status"], "review", "{}", fresh["reason"]);
    assert_ne!(fresh["review_id"], draft["review_id"]);
    assert!(fresh["changes"]
        .as_array()
        .unwrap()
        .contains(&json!({"field":"queued","agent":"1","old":0,"new":1})));
    assert!(!fresh.to_string().contains("sensitive-other-work"));
    assert!(!fresh.to_string().contains("confidential-foreign-outcome"));
    let same = staff(&mut s, control(&q, &fresh, "same", "refresh")).unwrap();
    assert!(same["changes"].is_null());
    assert_eq!(
        staff(&mut s, q).unwrap()["team"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn draft_pick_is_bound_to_visible_candidates_instance_and_revision() {
    let (fixture, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
        {"agent":"1","harness":"codex"},{"agent":"2","harness":"pi"},{"agent":"3","harness":"pi"}]}),
        "team",
    );
    staff(&mut s, seed).unwrap();
    let before = user(&mut s, "demo", json!({"action":"list"}));
    let draft = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "choose",
            json!({"change":true,"harness":"codex"}),
        ),
    )
    .unwrap();
    assert_eq!(draft["status"], "choose");
    let reference = |d: &Value| {
        d["choices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == "2")
            .unwrap()["candidate_ref"]
            .clone()
    };
    let first = reference(&draft);
    assert!(first.is_string());
    let mut pick = control(&q, &draft, "select", "pick");
    pick["candidate_ref"] = first.clone();
    let mut wrong = pick.clone();
    wrong["expected_instance"] = json!("elsewhere");
    assert!(staff(&mut s, wrong).is_err());
    let mut forged = pick.clone();
    forged["candidate_ref"] = json!("1");
    assert!(staff(&mut s, forged).is_err());
    let fresh = staff(&mut s, control(&q, &draft, "reload", "refresh")).unwrap();
    assert_ne!(reference(&fresh), first);
    assert!(staff(&mut s, pick.clone()).is_err());
    pick["revision"] = fresh["revision"].clone();
    assert!(staff(&mut s, pick.clone()).is_err());
    pick["candidate_ref"] = reference(&fresh);
    let mut spoof = pick.clone();
    spoof["runtime"] = json!({"harness":"pi"});
    assert!(staff(&mut s, spoof).is_err());
    drop(s);
    let mut s = fixture.open();
    let review = staff(&mut s, pick.clone()).unwrap();
    assert_eq!(review["status"], "review", "{review}");
    assert_eq!(review["preview"]["effects"][0]["agent"], "2");
    assert_eq!(staff(&mut s, pick.clone()).unwrap(), review);
    assert_eq!(user(&mut s, "demo", json!({"action":"list"})), before);

    let again = staff(&mut s, control(&q, &review, "undo", "undo")).unwrap();
    assert_eq!(again["status"], "choose");
    pick["revision"] = again["revision"].clone();
    pick["candidate_ref"] = reference(&again);
    pick["request_id"] = json!("id-reused");
    fixture
        .db()
        .execute(
            "UPDATE person_profiles SET identity='replacement' WHERE agent='2'",
            [],
        )
        .unwrap();
    let stale = staff(&mut s, pick).unwrap();
    assert_eq!(stale["reason"], "candidate_changed");
    assert!(stale["review_id"].is_null() && stale["preview"].is_null());
}

#[test]
fn draft_pick_resolves_the_reviewed_model_not_the_display_index() {
    let (_fixture, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
        "seed",
    );
    staff(&mut s, seed).unwrap();
    for (version, model) in ["A", "B"].into_iter().enumerate() {
        internal(
            &mut s,
            W::Models {
                request: json!({"action":"create","profile_id":model,"name":model,"harness":"pi","model":model,"version":version,"request_id":model}),
            },
        );
    }
    let draft = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "choice",
            json!({"count":1,"harness":"pi","model":"absent"}),
        ),
    )
    .unwrap();
    assert_eq!(draft["status"], "choose");
    let choice = draft["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["runtime"]["model"] == "B")
        .unwrap();
    let mut pick = control(&q, &draft, "pick", "pick");
    pick["candidate_ref"] = choice["candidate_ref"].clone();
    let review = staff(&mut s, pick).unwrap();
    assert_eq!(review["status"], "review", "{review}");
    assert_eq!(review["runtime"], choice["runtime"]);
    assert_eq!(
        staff(&mut s, q).unwrap()["team"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn draft_pick_never_rebinds_a_login_after_its_revision_changes() {
    let (_fixture, mut s, q) = setup();
    let seed = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex"}]}),
        "seed",
    );
    staff(&mut s, seed).unwrap();
    let login = |id: &str, revision: u32| json!({"alias":"same","harness":"pi","source_ref":{"source_id":id,"revision":revision,"kind":"pi"},"available":true});
    let dispatch = |s: &mut Store, input: Value, version: u32| {
        internal(
            s,
            W::Secretary {
                request: json!({"action":"staffing","input":input,"installed":["codex","pi"],"sources":[login("a",1),login("b",version)]}),
            },
        )
    };
    let edit = turn(
        &q,
        &Value::Null,
        "choice",
        json!({"count":1,"harness":"pi","source":"same"}),
    );
    let draft = dispatch(&mut s, edit, 1);
    assert_eq!(draft["reason"], "choose_source", "{draft}");
    let mut pick = control(&q, &draft, "pick", "pick");
    pick["candidate_ref"] = draft["choices"][1]["candidate_ref"].clone();
    let stale = dispatch(&mut s, pick, 2);
    assert_eq!(stale["reason"], "model_source_unavailable", "{stale}");
    assert!(stale["preview"].is_null() && stale["review_id"].is_null());
    assert_eq!(
        staff(&mut s, q).unwrap()["team"].as_array().unwrap().len(),
        1
    );
}
