use super::*;

// Shift random hex digits into a range with the desired UTF-8 width.
fn opaque(base: u32, count: usize) -> String {
    mint_random_hex(count.div_ceil(2))
        .unwrap()
        .bytes()
        .take(count)
        .map(|b| char::from_u32(base + u32::from(b)).unwrap())
        .collect()
}

fn reviewable(kind: &str) -> (Fixture, Store, Value) {
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!(kind);
    spec["topic"] = json!(opaque(0x4e00, 512));
    spec["question"] = json!(opaque(0x4e00, 2048));
    spec["impact"] = json!(opaque(0x4e00, 1536));
    spec["options"] = json!([opaque(0x20000, 768), opaque(0x4e00, 768)]);
    let m = open(&mut s, &spec);
    if kind == "reserved" {
        let choice = &spec["options"][0];
        let decision = op(
            &mut s,
            &m,
            json!({"action":"meeting.decide","choice":choice}),
        );
        assert_eq!(&decision["selection"], choice);
    }
    let position = opaque(0x4e00, 1536);
    for stage in ["ready", "opinion"] {
        for _ in 0..2 {
            let job = step(&mut s, stage);
            let mut result = json!({"action":stage});
            if stage == "opinion" {
                result["position"] = json!(position);
                result["basis"] = json!(opaque(0x20000, 1536));
            }
            assert_eq!(complete(&mut s, &job, result)["state"], "recorded");
        }
    }
    let current = get(&mut s, &m);
    assert_eq!(current["draft"]["consensus"][0]["position"], position);
    (f, s, m)
}

fn review(job: &Value, text: String) -> Value {
    let mut reply = conclusion(job);
    reply["conclusion"] = json!(text);
    reply["basis"] = json!(opaque(0x4e00, 2048));
    reply["conditions"] = json!(opaque(0x20000, 2048));
    reply["dissent"] = json!(opaque(0x20000, 1024));
    reply
}

#[test]
fn meeting_unicode_staged_conclusion_survives_restart_and_handoff_once() {
    let (f, mut s, m) = reviewable("reserved");
    let job = step(&mut s, "review");
    let text = opaque(0x4e00, 627) + &opaque(0, 835) + &opaque(0x100, 1);
    assert_eq!((text.chars().count(), text.len()), (1463, 2718));
    let reply = review(&job, text);
    let run = job["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: reply.clone(),
        },
    );
    drop(s);

    let mut s = f.open();
    for _ in 0..2 {
        assert_eq!(internal(&mut s, W::Recover), json!([]));
        assert_eq!(get(&mut s, &m)["phase"], "CLOSED");
        let receipt = internal(&mut s, W::Finish { run: run.clone() });
        assert_eq!(receipt["minutes"], 2);
    }
    let minutes = op(&mut s, &m, json!({"action":"meeting.minutes"}));
    assert_eq!(minutes["revision"], 2);
    assert_eq!(minutes["review"], reply);
    let events = op(&mut s, &m, json!({"action":"meeting.events"}));
    let items = events["items"].as_array().unwrap();
    for kind in ["invitation", "decision", "review", "archived"] {
        assert_eq!(
            items.iter().filter(|e| e["kind"] == kind).count(),
            1,
            "{kind}"
        );
    }
    let work = internal(&mut s, W::Next);
    assert_eq!(work["order_id"], m["goal"]);
    let decisions = work["order"]["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 1);
    for key in ["conclusion", "conditions"] {
        assert_eq!(decisions[0][key], reply[key]);
    }
    assert_eq!(decisions[0]["selection"], minutes["question"]["options"][0]);
    let encoded = work.to_string();
    for key in ["basis", "dissent"] {
        assert!(!encoded.contains(reply[key].as_str().unwrap()));
    }
}

#[test]
fn meeting_unicode_review_lists_survive_recovery_and_release_only_settled_work() {
    let (f, mut s, m) = reviewable("technical");
    let job = step(&mut s, "review");
    let mut reply = review(&job, opaque(0, 32));
    reply["dissent"] = json!([opaque(0x20000, 480), opaque(0x4e00, 544)]);
    reply["unresolved"] = json!([]);
    internal(
        &mut s,
        W::Stage {
            run: job["run"].as_str().unwrap().into(),
            result: reply.clone(),
        },
    );
    drop(s);
    let mut s = f.open();
    for _ in 0..2 {
        internal(&mut s, W::Recover);
        assert_eq!(get(&mut s, &m)["phase"], "CLOSED");
        let minutes = op(&mut s, &m, json!({"action":"meeting.minutes"}));
        assert_eq!(minutes["review"], reply);
        assert_eq!(minutes["revision"], 2);
    }
    let work = internal(&mut s, W::Next);
    assert_eq!(work["order_id"], m["goal"]);
    assert_eq!(work["order"]["decisions"].as_array().unwrap().len(), 1);
    assert!(!work
        .to_string()
        .contains(reply["dissent"][0].as_str().unwrap()));
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn meeting_unicode_review_note_lists_validate_every_item_and_keep_holds() {
    let (_f, mut s, m) = reviewable("technical");
    for (field, bad) in [
        ("dissent", json!([opaque(0, 4), 42])),
        ("dissent", json!([opaque(0, 4), " "])),
        ("unresolved", json!([[opaque(0, 4)]])),
        ("unresolved", json!([opaque(0, 4), null])),
        ("unresolved", json!([opaque(0, 4), "\u{1b}"])),
        (
            "dissent",
            json!([opaque(0x20000, 512), opaque(0x4e00, 513)]),
        ),
    ] {
        let job = step(&mut s, "review");
        let mut reply = review(&job, opaque(0, 16));
        reply[field] = bad;
        let receipt = complete(&mut s, &job, reply);
        assert!(
            matches!(
                receipt["reason"].as_str(),
                Some("invalid_dissent" | "invalid_unresolved" | "invalid_meeting_text")
            ),
            "{receipt}"
        );
        let current = get(&mut s, &m);
        assert!(internal(&mut s, W::Next).is_null());
        op(&mut s, &current, json!({"action":"meeting.retry"}));
    }
    let job = step(&mut s, "review");
    let mut reply = review(&job, opaque(0, 16));
    reply["dissent"] = json!([]);
    reply["unresolved"] = json!([opaque(0, 4), opaque(0, 4)]);
    complete(&mut s, &job, reply);
    assert_eq!(get(&mut s, &m)["stopped"], "owner_review_needed");
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn meeting_unicode_invalid_review_stays_stopped_until_explicit_retry() {
    let (f, mut s, m) = reviewable("technical");
    for text in [
        opaque(0x20000, 2049),
        opaque(0, 2048) + "\u{301}",
        opaque(0x4e00, 16) + "\u{1b}",
    ] {
        let job = step(&mut s, "review");
        let receipt = complete(&mut s, &job, review(&job, text));
        assert_eq!(receipt["reason"], "invalid_meeting_text");
        drop(s);
        s = f.open();
        internal(&mut s, W::Recover);
        let current = get(&mut s, &m);
        assert_eq!(current["stopped"], "invalid_meeting_text");
        assert!(internal(&mut s, W::Next).is_null());
        let minutes = op(&mut s, &m, json!({"action":"meeting.minutes"}));
        assert_eq!(minutes["kind"], "draft");
        op(&mut s, &current, json!({"action":"meeting.retry"}));
    }
    let job = step(&mut s, "review");
    let reply = review(&job, opaque(0x20000, 2048));
    assert_eq!(complete(&mut s, &job, reply.clone())["phase"], "CLOSED");
    let minutes = op(&mut s, &m, json!({"action":"meeting.minutes"}));
    assert_eq!(minutes["revision"], 2);
    assert_eq!(minutes["review"], reply);
}

#[test]
fn meeting_unicode_search_and_staged_reply_budgets_remain_in_bytes() {
    let (f, mut s, m) = reviewable("technical");
    let mut request = json!({"action":"meeting.list","expected_instance":m["instance"],
        "search":opaque(0x20000, 64)});
    user(&mut s, "a", request.clone());
    request["search"] = json!(opaque(0x20000, 64) + &opaque(0, 1));
    rejected(&mut s, request);

    let job = step(&mut s, "review");
    let options: Vec<_> = (0..12).map(|_| opaque(0x20000, 768)).collect();
    let reply = json!({"action":"ask","options":options,"question":opaque(0, 16),
        "impact":opaque(0, 16),"sources":[job["meeting"]["opinions"][0]["seq"]]});
    let encoded = reply.to_string();
    assert!(encoded.chars().count() < 32768 && encoded.len() > 32768);
    complete(&mut s, &job, reply);
    let error: String = f
        .db()
        .query_row(
            "SELECT result->>'error' FROM work_runs WHERE id=?",
            [job["run"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(error, "meeting_reply_too_large");
    assert!(get(&mut s, &m)["question"]["invitation"].is_null());
}
