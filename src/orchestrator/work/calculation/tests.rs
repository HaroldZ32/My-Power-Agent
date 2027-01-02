use super::*;

fn claim(leader: bool) -> WorkLease {
    let owner = if leader { "1" } else { "2" };
    WorkLease::new(json!({
        "owner":owner,"run":"r","board":{"leader":"1"},"leader":leader,
        "order":{"owner":owner,"run":"r","state":"RUNNING","read_only":true}
    }))
}

fn request(steps: Value) -> Value {
    json!({"op":"project_context","action":"calculate","steps":steps})
}

#[test]
fn calculation_references_are_local_and_division_is_euclidean() {
    let lease = claim(true);
    let steps = json!([
        {"op":"subtract","left":"9007199254740993","right":"9007199254741008"},
        {"op":"divmod","left":{"step":1},"right":"-4"},
        {"op":"multiply","left":{"step":2,"part":"quotient"},"right":"-4"},
        {"op":"add","left":{"step":3},"right":{"step":2,"part":"remainder"}},
        {"op":"divmod","left":{"step":4},"right":"3"}
    ]);
    let expected = json!({"results":[
        {"step":1,"value":"-15"},
        {"step":2,"quotient":"4","remainder":"1"},
        {"step":3,"value":"-16"},
        {"step":4,"value":"-15"},
        {"step":5,"quotient":"-5","remainder":"0"}
    ]});
    assert_eq!(run(&lease, &request(steps.clone())), expected);
    let stale = request(json!([steps[1]]));
    assert_eq!(
        run(&lease, &stale)["error"],
        "invalid_calculation_reference"
    );
    for (index, bad) in [
        (1, json!({"step":0})),
        (1, json!({"step":3})),
        (1, json!({"step":"1"})),
        (1, json!({"step":1.0})),
        (1, json!({"step":1,"part":"quotient"})),
        (1, json!({"step":1,"part":null})),
        (1, json!({"step":1,"value":"8"})),
        (2, json!({"step":2})),
        (2, json!({"step":2,"part":"value"})),
        (2, json!({"step":2,"part":"remainder","run":"r"})),
    ] {
        let mut invalid = steps.clone();
        invalid[index]["left"] = bad;
        assert_eq!(
            run(&lease, &request(invalid)),
            json!({"ok":false,"error":"invalid_calculation_reference","step":index+1})
        );
    }
}

#[test]
fn calculation_rejects_inexact_inputs_and_never_returns_partial_results() {
    let lease = claim(false);
    let min = i128::MIN.to_string();
    let max = i128::MAX.to_string();
    let mut steps = json!([{"op":"add","left":min,"right":max},{}]);
    for (op, left, right) in [
        ("add", &max, "1"),
        ("subtract", &min, "1"),
        ("multiply", &max, "2"),
        ("divmod", &min, "-1"),
    ] {
        steps[1] = json!({"op":op,"left":left,"right":right});
        assert_eq!(
            run(&lease, &request(steps.clone())),
            json!({"ok":false,"error":"calculation_overflow","step":2})
        );
    }
    steps[1]["right"] = json!("0");
    assert_eq!(
        run(&lease, &request(steps.clone())),
        json!({"ok":false,"error":"calculation_division_by_zero","step":2})
    );
    for bad in json!([
        0,
        1.25,
        null,
        true,
        [],
        {},
        "",
        "+1",
        "00",
        "-0",
        "1.0",
        "3e2",
        "1+2",
        " 1",
        "2\n",
        "9".repeat(39),
        "0".repeat(41)
    ])
    .as_array()
    .unwrap()
    {
        steps[1] = json!({"op":"multiply","left":bad,"right":"2"});
        let failure = run(&lease, &request(steps.clone()));
        assert_eq!(failure["ok"], false);
        assert_eq!(failure["step"], 2);
        assert!(failure.get("results").is_none());
    }
}

#[test]
fn calculation_bounds_and_request_fields_are_strict() {
    let lease = claim(false);
    let step = json!({"op":"add","left":"1","right":"2"});
    let batch = |n| request(json!(vec![step.clone(); n]));
    let full = run(&lease, &batch(MAX_CALCULATION_STEPS));
    assert_eq!(
        full["results"].as_array().unwrap().len(),
        MAX_CALCULATION_STEPS
    );
    for bad in [
        batch(0),
        batch(MAX_CALCULATION_STEPS + 1),
        request(step.clone()),
        request(json!([{"op":"add","left":"1"}])),
        request(json!([{"op":"divide","left":"1","right":"2"}])),
        request(json!([{"op":"add","left":"1","right":"2","query":null}])),
        json!({"action":"calculate"}),
        json!({"action":"reader","steps":[step]}),
    ] {
        assert_eq!(run(&lease, &bad)["ok"], false);
    }
    for field in [
        "query",
        "source",
        "request_id",
        "question",
        "run",
        "project",
    ] {
        let mut extra = batch(1);
        extra[field] = Value::Null;
        assert_eq!(run(&lease, &extra)["error"], "invalid_calculation");
    }
}

#[tokio::test(start_paused = true)]
async fn calculation_requires_a_live_read_only_leader_or_member_claim() {
    let req = request(json!([{"op":"add","left":"1","right":"2"}]));
    for leader in [true, false] {
        let mut lease = claim(leader);
        assert!(eligible(&lease));
        lease.job["snapshot"] = json!({"write_paths":[]});
        assert_eq!(run(&lease, &req)["results"][0]["value"], "3");
        for (key, value) in [
            ("read_only", json!(false)),
            ("read_only", json!("true")),
            ("run", json!("other")),
            ("owner", json!("other")),
            ("state", json!("READY")),
            ("write_paths", json!(["."])),
            ("git_check", json!({})),
            ("integration_check", json!({})),
        ] {
            let mut denied = lease.clone();
            denied.job["order"][key] = value;
            assert_eq!(run(&denied, &req)["error"], "run_operation_denied");
        }
        for (key, value) in [
            ("joint_member", json!(true)),
            ("leader", json!(!leader)),
            ("snapshot", json!({"write_paths":["."]})),
        ] {
            let mut denied = lease.clone();
            denied.job[key] = value;
            assert!(!eligible(&denied));
        }
        // Advance only the lease's monotonic clock. No host is involved.
        tokio::time::advance(crate::secretary::STALL_AFTER).await;
        assert!(!eligible(&lease));
        assert_eq!(run(&lease, &req)["error"], "run_operation_denied");
    }
}
