//! Structured claims only. Text in the order never selects a briefing.
use super::*;
use serde_json::json;

fn claim() -> Value {
    let root = json!({"id":"root","owner":"lead","parent":null,"planning":true,
        "dispatch_scope":{"exclude":[],"local_only":true}});
    json!({"leader":true, "order":root,
        "snapshot":{"input":"baseline","revision":1,"write_paths":[]},
        "board":{"seats":{"lead":{},"member":{}},"total_orders":1,"orders":[root]}})
}

fn delivery() -> Value {
    json!({"id":"source","owner":"member","parent":"root","state":"SUBMITTED",
        "write_paths":["out"],"snapshot_id":"candidate","delivery_run":"implementation",
        "dispatch_scope":{"exclude":[],"local_only":true}})
}

fn verification() -> Value {
    json!({"id":"check","owner":"member","parent":"root","state":"SUBMITTED",
        "dispatch_scope":{"exclude":[],"local_only":true},
        "integration_check":{"composition":"group","target":"root","verifier":"member",
            "snapshot_id":"integrated","revision":1,"independent":false,"passed":true}})
}

fn review() -> Value {
    let mut job = claim();
    job["order"]["planning"] = json!(false);
    job["board"]["orders"] = json!([job["order"], delivery()]);
    job["board"]["total_orders"] = json!(2);
    job
}

fn submit() -> Value {
    let mut job = review();
    job["snapshot"]["input"] = json!("integrated");
    job["order"]["integration"] = json!({"kind":"goal","state":"ready","id":"group",
        "check_id":"check","snapshot_id":"integrated","revision":1});
    let mut source = delivery();
    source["state"] = json!("ACCEPTED");
    // Order on the board is irrelevant.
    job["board"]["orders"] = json!([verification(), job["order"], source]);
    job["board"]["total_orders"] = json!(3);
    job
}

#[test]
fn snapshot_brief_follows_the_bound_stage_and_ignores_prose() {
    let mut worker = claim();
    worker["leader"] = json!(false);
    worker["order"] = delivery();
    worker["snapshot"]["write_paths"] = json!(["out"]);
    let mut verifier = worker.clone();
    verifier["order"] = verification();
    verifier["snapshot"]["write_paths"] = json!([]);
    verifier["snapshot"]["input"] = json!("integrated");
    for (mut job, expected, fields) in [
        (claim(), Phase::Plan, ["result.plan", "result.actions"]),
        (
            worker,
            Phase::Implement,
            ["snapshot.write_paths", "scope.request"],
        ),
        (review(), Phase::Review, ["result.integrate", "review_ref"]),
        (verifier, Phase::Verify, ["result.passed", "snapshot.input"]),
        (
            submit(),
            Phase::Submit,
            ["result.integration_id", "check_id"],
        ),
    ] {
        assert_eq!(phase(&job), Some(expected));
        let guidance = snapshot(&job).unwrap();
        assert!(fields.iter().all(|field| guidance.contains(*field)));
        job["order"]["outcome"] = json!(crate::store::mint_random_hex(10).unwrap());
        job["order"]["note"] = job["order"]["outcome"].clone();
        assert_eq!(snapshot(&job).as_deref(), Some(guidance.as_str()));
    }
    for field in [
        "result.action",
        "result.note",
        "result.evidence",
        "review_id",
        "request_id",
        "work_preview_changed",
    ] {
        assert!(SUBMISSION.contains(field));
    }
}

#[test]
fn snapshot_brief_preserves_specialized_or_incomplete_workflows() {
    for (key, value) in [
        ("dispatch_scope", Value::Null),
        ("read_only", json!(true)),
        ("require_independent", json!(true)),
        ("meeting_first", json!(true)),
        ("meeting_after", json!(true)),
        ("feedback", json!([{}])),
        ("delivery_plan", json!({})),
        ("delivery_requests", json!([{}])),
        ("verifying", json!({})),
        ("scope_request", json!({})),
        ("resolution", json!({})),
        ("issues", json!(["issue"])),
    ] {
        let mut job = claim();
        job["order"][key] = value;
        assert!(snapshot(&job).is_none(), "{key}");
    }
    let mut job = claim();
    job["board"]["seats"]["extra"] = json!({});
    assert!(snapshot(&job).is_none());
    job["order"]["dispatch_scope"]["assignee"] = json!("member");
    assert_eq!(phase(&job), Some(Phase::Plan));
    job["board"]["next_after"] = json!("cursor");
    assert!(snapshot(&job).is_none());
    let mut job = review();
    job["board"]["orders"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"extra","parent":"root","state":"RUNNING"}));
    job["board"]["total_orders"] = json!(3);
    assert!(snapshot(&job).is_none());
}

#[test]
fn snapshot_brief_keeps_failed_stale_and_independent_checks_on_full_guidance() {
    for (key, value) in [
        ("passed", json!(false)),
        ("target", json!("other")),
        ("composition", json!("other")),
        ("snapshot_id", json!("other")),
        ("revision", json!(2)),
        ("independent", json!(true)),
    ] {
        let mut job = submit();
        job["board"]["orders"][0]["integration_check"][key] = value;
        assert!(snapshot(&job).is_none(), "{key}");
    }
    let mut job = claim();
    job["leader"] = json!(false);
    job["order"] = verification();
    assert!(snapshot(&job).is_none());
    job["snapshot"]["input"] = json!("integrated");
    job["order"]["integration_check"]["independent"] = json!(true);
    assert!(snapshot(&job).is_none());
}
