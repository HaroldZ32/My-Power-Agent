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
