use super::*;
mod arrangement;

pub(super) fn detail(s: &mut Store, r: &Value) -> Result<Value> {
    Ok(s.secretary(
        &json!({"action":"personal.matter","assignment_ref":r["assignment_ref"],
        "revision":r["revision"],"operation_id":r["operation_id"]}),
    )?
    .value)
}

fn page(s: &mut Store) -> Value {
    s.secretary(&json!({"action":"personal.matters"}))
        .unwrap()
        .value
}

#[test]
fn assignment_matters_registration_distinguishes_record_from_dispatch_queue() {
    let (mut s, t) = lab(true, false);
    let task = create(&mut s, &t, 1, false);
    let active = s
        .secretary(&json!({"action":"personal.matters","lane":"active"}))
        .unwrap()
        .value;
    assert_eq!(active["counts"]["active"], 1, "{active}");
    assert_eq!(active["counts"]["closed"], 0);
    assert_eq!(active["items"][0]["assignment_ref"], task["assignment_ref"]);
    assert_eq!(active["items"][0]["state"], "dispatch_queued");
    assert_eq!(active["items"][0]["handler"], "intake");
    let t = next(&mut s, &t);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let mut req = dispatch_v2::tool(
        &t,
        &json!({"item":1,"goal":mint_random_hex(10).unwrap(),
        "project_ref":uid,"intent":"record","constraints":{"work_kind":"read_only"}}),
    );
    req["tool"] = json!("assignment_create");
    let record = s.secretary(&req).unwrap().value;
    let closed = s
        .secretary(&json!({"action":"personal.matters","lane":"closed"}))
        .unwrap()
        .value;
    assert_eq!(closed["counts"]["closed"], 1, "{closed}");
    assert_eq!(
        closed["items"][0]["assignment_ref"],
        record["assignment_ref"]
    );
    assert_eq!(closed["items"][0]["state"], "registered");
    assert!(closed["items"][0]["handler"].is_null());
}

#[test]
fn assignment_matters_page_is_private_and_scoped_before_counts() {
    let (mut s, mut t) = lab(false, false);
    let mut refs = vec![];
    for _ in 0..10 {
        refs.push(create(&mut s, &t, 1, false));
        t = next(&mut s, &t);
    }
    advance(&mut s);
    let first = page(&mut s);
    let explicit_nulls = s
        .secretary(&json!({"action":"personal.matters","lane":null,"after":null}))
        .unwrap()
        .value;
    assert_eq!(explicit_nulls, first);
    assert_eq!(
        first["counts"],
        json!({"decision":10,"active":0,"review":0,"closed":0}),
        "{first}"
    );
    assert_eq!(first["items"].as_array().unwrap().len(), 8);
    let tail = s
        .secretary(&json!({"action":"personal.matters","lane":"decision","after":first["cursor"]}))
        .unwrap()
        .value;
    assert!(tail["cursor"].is_null());
    assert_eq!(tail["items"].as_array().unwrap().len(), 2);
    let mut ids = Vec::new();
    for row in [&first, &tail] {
        for entry in row["items"].as_array().unwrap() {
            assert_eq!(entry["reason"], "manager_offline");
            assert_eq!(entry["alert"]["item"], entry["item"]);
            assert_eq!(entry["actions"], json!(["history"]));
            assert!(entry["alert"]["notice_id"].is_string());
            ids.push(entry["assignment_ref"].clone());
        }
    }
    assert_eq!(
        ids,
        refs.iter()
            .rev()
            .map(|r| r["assignment_ref"].clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(orders(&s), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    for k in ["to", "identity", "device", "audience", "project"] {
        assert!(s
            .secretary(&json!({"action":"personal.matters",(k):mint_random_hex(10).unwrap()}))
            .is_err());
    }
    // Deleted and superseded sessions must be filtered out before any
    // stale alert can cause a private brief to be deserialized.
    s.db.execute(
        "UPDATE chat_sessions SET session=?",
        [mint_random_hex(12).unwrap()],
    )
    .unwrap();
    assert_eq!(
        s.db.execute("UPDATE assignment_revisions SET sources='[{}]'", [])
            .unwrap(),
        10
    );
    assert_eq!(page(&mut s)["items"], json!([]));
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert!(detail(&mut s, &refs[0]).is_err());
    assert_eq!(
        page(&mut s),
        json!({"items":[],"cursor":null,"counts":{"decision":0,"active":0,"review":0,"closed":0}})
    );
    assert!(s
        .secretary(&json!({"action":"personal.matters","after":first["cursor"]}))
        .is_err());
}

#[test]
fn assignment_matters_expansion_requires_current_operation_and_revision() {
    let (mut s, t) = lab(false, false);
    let rec = create(&mut s, &t, 1, false);
    advance(&mut s);
    let initial = detail(&mut s, &rec).unwrap();
    let turn = next(&mut s, &t);
    edit(&mut s, &turn, &rec, false).unwrap();
    advance(&mut s);
    assert!(detail(&mut s, &initial).is_err());
    let mut updated = page(&mut s)["items"][0].clone();
    let live = detail(&mut s, &updated).unwrap();
    assert_eq!(live["origin_turn"], initial["origin_turn"]);
    assert_eq!(live["history"]["revisions"][0]["kind"], "revise");
    assert_eq!(live["history"]["revisions"][1]["kind"], "create");
    for (before, valid) in [
        (Value::Null, true),
        (json!(1), false),
        (json!(2), true),
        (json!(3), false),
    ] {
        let result = s.secretary(
            &json!({"action":"personal.matter","assignment_ref":updated["assignment_ref"],
            "operation_id":updated["operation_id"],"revision":updated["revision"],"before":before}),
        );
        assert_eq!(result.is_ok(), valid, "{before}");
    }
    updated["operation_id"] = json!(mint_random_hex(32).unwrap());
    assert!(detail(&mut s, &updated).is_err());
    verify(&s);
}

#[test]
fn assignment_matters_revision_can_change_session_without_losing_its_origin() {
    let (mut s, t) = lab(false, false);
    let rec = create(&mut s, &t, 1, false);
    advance(&mut s);
    let initial = detail(&mut s, &rec).unwrap();
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(12).unwrap()})).unwrap();
    s.db.execute(
        "UPDATE chat_sessions SET session=?",
        [mint_random_hex(16).unwrap()],
    )
    .unwrap();
    assert_eq!(page(&mut s)["items"], json!([]));
    let turn = begin_turn(&mut s);
    let receipt = edit(&mut s, &turn, &rec, false).unwrap();
    advance(&mut s);
    let live = detail(&mut s, &receipt).unwrap();
    assert_eq!(live["revision"], 2);
    assert_eq!(live["origin_turn"], initial["origin_turn"]);
    assert_eq!(page(&mut s)["items"].as_array().unwrap().len(), 1);
    assert!(detail(&mut s, &rec).is_err());
    verify(&s);
}

// Reproducible developer probe, not a wall-clock CI assertion.
#[test]
#[ignore = "manual local scale check"]
fn assignment_matters_cold_and_warm_pages_at_scale() {
    use std::time::Instant;
    let (mut s, mut t) = lab(false, false);
    let db_id = knowledge::uid(&s.db, "delta").unwrap();
    let mut refs = Vec::new();
    let start = Instant::now();
    for i in 1..=1000 {
        let mut req = dispatch_v2::tool(
            &t,
            &json!({"item":1,"goal":mint_random_hex(10).unwrap(),
            "project_ref":db_id,"intent":"record","constraints":{"work_kind":"read_only"}}),
        );
        req["tool"] = json!("assignment_create");
        let item = s.secretary(&req).unwrap().value;
        assert!(item["assignment_ref"].is_string(), "{item}");
        refs.push(item);
        t = next(&mut s, &t);
        if [10, 100, 500, 1000].contains(&i) {
            let built = start.elapsed();
            let mut samples = Vec::new();
            for _ in 0..3 {
                let begin = Instant::now();
                let current = page(&mut s);
                let elapsed = begin.elapsed();
                assert_eq!(current["counts"]["closed"], i);
                assert_eq!(
                    current["items"][0]["assignment_ref"],
                    refs[i - 1]["assignment_ref"]
                );
                assert_eq!(current["items"].as_array().unwrap().len(), 8);
                let begin = Instant::now();
                let more = s
                    .secretary(&json!({"action":"personal.matters","after":current["cursor"]}))
                    .unwrap()
                    .value;
                let next_time = begin.elapsed();
                assert_eq!(
                    more["items"][0]["assignment_ref"],
                    refs[i - 9]["assignment_ref"]
                );
                let begin = Instant::now();
                let one = detail(&mut s, &refs[0]).unwrap();
                assert_eq!(one["assignment_ref"], refs[0]["assignment_ref"]);
                samples.push((elapsed, next_time, begin.elapsed()));
            }
            eprintln!("matter samples n={i} total_setup={built:?} first/next/detail={samples:?}");
        }
    }
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert_eq!(page(&mut s)["items"], json!([]));
    assert!(detail(&mut s, &refs[0]).is_err());
}
