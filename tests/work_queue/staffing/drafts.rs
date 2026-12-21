use super::*;

fn turn(q: &Value, current: &Value, key: &str, utterance: &str) -> Value {
    let mut r = json!({"action":"draft","project":"demo","expected_instance":q["expected_instance"],
        "step":"edit","request_id":key,"text":utterance});
    if current["draft_id"].is_string() {
        r["draft_id"] = current["draft_id"].clone();
        r["revision"] = current["revision"].clone();
    }
    r
}

fn confirm(q: &Value, d: &Value, key: &str) -> Value {
    let mut request = turn(q, d, key, "");
    request.as_object_mut().unwrap().remove("text");
    request["step"] = json!("apply");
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
        "这个项目再来个跑 Codex 的，模型选 X。",
    );
    let d = staff(&mut s, edit.clone()).unwrap();
    assert_eq!(d["status"], "review", "{d}");
    assert_eq!(d["preview"]["added"], json!(["3"]));
    assert_eq!(d, staff(&mut s, edit).unwrap());
    let revised = staff(&mut s, turn(&q, &d, "two", "换成 Pi，其他不动")).unwrap();
    assert_eq!(revised["status"], "choose");
    assert_eq!(revised["intent"]["model"], "X");
    assert!(staff(&mut s, confirm(&q, &d, "stale")).is_err());
    assert_eq!(before, user(&mut s, "demo", json!({"action":"list"})));
    drop(s);
    let mut s = f.open();
    let undo = staff(&mut s, turn(&q, &revised, "three", "撤回上一步")).unwrap();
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
fn draft_understands_counts_and_blocks_unmet_constraints_and_advisory_input() {
    for (phrase, count) in [
        ("看看谁有空，给我安排一个负责人和一名工程成员。", 1),
        ("安排 3 个工程成员和一位负责人", 3),
        ("加两名用 Pi 的 Agent", 2),
    ] {
        let (_f, mut s, q) = setup();
        let d = staff(&mut s, turn(&q, &Value::Null, "count", phrase)).unwrap();
        assert_eq!(d["intent"]["count"], count, "{d}");
        if count == 3 || !phrase.contains("负责人") {
            assert!(!d["review_id"].is_string());
        }
    }
    let (_f, mut s, q) = setup();
    for text in [
        "先看看谁能接，不要加人",
        "如果要加人怎么办？",
        "会议纪要：加两个工程成员",
        "引用报告：给项目加个 Agent",
    ] {
        let reply = staff(&mut s, turn(&q, &Value::Null, "look", text)).unwrap();
        assert!(!reply["draft_id"].is_string() && !reply["review_id"].is_string());
    }
    let d = staff(
        &mut s,
        turn(
            &q,
            &Value::Null,
            "effort",
            "加一名工程成员和负责人，用 Codex，effort 选 ultra",
        ),
    )
    .unwrap();
    assert_eq!(d["intent"]["effort"], "ultra");
    assert!(d["review_id"].is_null());
    let mut forged = turn(&q, &d, "forged", "第二个");
    forged["plan"] = json!({"kind":"goal"});
    assert!(staff(&mut s, forged).is_err());
    assert_eq!(staff(&mut s, q).unwrap()["team"], json!([]));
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
        turn(&q, &Value::Null, "choose", "@2 的模型换 Y，账号照旧"),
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
        turn(&q, &Value::Null, "plan", "@2 的模型换 Y，账号照旧"),
    )
    .unwrap();
    assert_eq!(draft["preview"]["kind"], "runtime", "{draft}");
    assert_eq!(draft["preview"]["effects"][0]["new"]["model"], "Y");
    assert_eq!(before, user(&mut s, "demo", json!({"action":"list"})));
    let expanded = staff(&mut s, turn(&q, &draft, "expand", "所有成员的模型改为 Y")).unwrap();
    assert_eq!(expanded["preview"]["effects"].as_array().unwrap().len(), 2);
    assert_eq!(expanded["intent"]["name"], Value::Null);
    let draft = staff(&mut s, turn(&q, &expanded, "narrow", "只改 @2 的模型换 Y")).unwrap();
    assert_eq!(draft["intent"]["all_members"], false);
    assert_eq!(draft["preview"]["effects"].as_array().unwrap().len(), 1);
    let r = confirm(&q, &draft, "confirmed");
    let reply = staff(&mut s, r.clone()).unwrap();
    assert_eq!(staff(&mut s, r).unwrap(), reply);
    let after = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(after["seats"]["2"]["model"], "Y");
    assert_eq!(after["seats"]["1"], before["seats"]["1"]);
    assert_eq!(after["seats"]["3"], before["seats"]["3"]);
    let d = staff(
        &mut s,
        turn(&q, &Value::Null, "add", "@3 的模型换 Y，账号照旧"),
    )
    .unwrap();
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    assert!(staff(&mut s, confirm(&q, &d, "late")).is_err());
    let pending = staff(&mut s, turn(&q, &d, "recheck", "刷新")).unwrap();
    assert_eq!(pending["may_start"], true);
    assert_eq!(
        staff(&mut s, turn(&q, &pending, "no", "取消")).unwrap()["status"],
        "cancelled"
    );
    assert_eq!(
        after["seats"],
        user(&mut s, "demo", json!({"action":"list"}))["seats"]
    );
}

mod understanding;
