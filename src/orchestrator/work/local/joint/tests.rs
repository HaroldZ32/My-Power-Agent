use super::*;

fn claim() -> Value {
    json!({
        "joint_member":true,"leader":false,"owner":"2","run":"r",
        "board":{"leader":"1"},"snapshot":{"write_paths":[]},
        "order":{"id":"o","parent":"p","state":"RUNNING","read_only":true,"owner":"2","run":"r"}
    })
}

#[test]
fn joint_compare_requires_an_admitted_read_only_child_on_this_run() {
    let mut context = claim();
    let mut active = lease(&mut context);
    assert!(context.get("joint_member").is_none());
    let action = json!({"action":"joint_compare"});
    assert_eq!(protocol(&active), json!({"joint_member":true}));
    assert!(allows(&active, &action));
    for key in [
        "run",
        "owner",
        "token",
        "plans",
        "source",
        "request_id",
        "result",
        "verification_ref",
    ] {
        let mut extra = action.clone();
        extra[key] = Value::Null;
        assert!(!allows(&active, &extra));
    }
    active.work_preview = Some(Default::default());
    assert_eq!(protocol(&active), json!({"joint_member":true}));
    active.member_submit_once = true;
    assert_eq!(protocol(&active), json!({}));
    assert!(!allows(&active, &action));
    assert!(!submit_once(&active));
    let mut resumed = claim();
    resumed["continuation"] = json!({"checkpoint": "opaque"});
    let restored = lease(&mut resumed);
    assert_eq!(protocol(&restored), json!({"joint_member":true}));
    assert!(allows(&restored, &action));
    assert!(blocks(&restored, &json!({"op":"direct"})));
    assert!(!submit_once(&restored));
    for (path, invalid) in [
        ("/joint_member", Value::Null),
        ("/joint_member", json!("true")),
        ("/leader", json!(true)),
        ("/board/leader", json!("2")),
        ("/board/leader", Value::Null),
        ("/order/parent", Value::Null),
        ("/order/parent", json!("")),
        ("/order/read_only", json!(false)),
        ("/order/owner", json!("3")),
        ("/order/run", json!("other")),
        ("/order/state", json!("READY")),
        ("/snapshot/write_paths", json!(["."])),
        ("/snapshot/write_paths", Value::Null),
    ] {
        let mut job = claim();
        *job.pointer_mut(path).unwrap() = invalid;
        let denied = lease(&mut job);
        assert_eq!(protocol(&denied), json!({}), "{path}");
        assert!(!allows(&denied, &action));
    }
    for field in [
        "integration_check",
        "git_check",
        "verifying",
        "resolution",
        "write_paths",
        "reconciliation",
        "scope_request",
        "handover",
    ] {
        let mut job = claim();
        job["order"][field] = if field == "write_paths" {
            json!(["."])
        } else {
            json!({})
        };
        assert!(!eligible(&lease(&mut job)), "{field}");
    }
    let mut ordinary = claim();
    ordinary.as_object_mut().unwrap().remove("joint_member");
    ordinary["order"]["joint_member"] = json!(true);
    let mut ordinary = lease(&mut ordinary);
    assert_eq!(protocol(&ordinary), json!({}));
    ordinary.member_submit_once = true;
    assert_eq!(protocol(&ordinary), json!({"member_submit_once":true}));
    ordinary.work_preview = Some(Default::default());
    assert_eq!(
        protocol(&ordinary),
        json!({"member_submit_once":true,"confirm_preview":true})
    );
    assert!(!allows(&ordinary, &action));
}

#[tokio::test(start_paused = true)]
async fn joint_compare_expires_with_the_attempt() {
    let mut job = claim();
    let active = lease(&mut job);
    let action = json!({"action":"joint_compare"});
    assert!(allows(&active, &action));
    tokio::time::advance(crate::secretary::STALL_AFTER).await;
    assert_eq!(protocol(&active), json!({}));
    assert!(!allows(&active, &action));
}

#[test]
fn joint_compare_restricts_outbound_calls_even_when_not_eligible() {
    let mut job = claim();
    let mut protected = lease(&mut job);
    let ordinary = lease(&mut job);
    for valid in [true, false] {
        protected.member_submit_once = !valid;
        assert_eq!(eligible(&protected), valid);
        for action in ["progress", "checkpoint", "submit_once"] {
            let request = json!({"op":"project_work","action":action});
            assert!(blocks(&protected, &request));
            assert!(!blocks(&ordinary, &request));
        }
        for op in ["direct", "contacts", "project_question", "project_context"] {
            let request = json!({"op":op});
            assert!(blocks(&protected, &request));
            assert!(!blocks(&ordinary, &request));
        }
        for action in ["read", "receipt", "preview", "confirm", "joint_compare"] {
            assert!(!blocks(
                &protected,
                &json!({"op":"project_work","action":action})
            ));
        }
    }
}

#[test]
fn joint_compare_projects_only_checked_observations_and_hides_failures() {
    let reference = "d".repeat(32);
    let mut result = json!({"state":"observed","verification_ref":reference,
        "matches":true,"checks":[{"index":0,"matches":true},{"index":1,"matches":true}],
        "reviewed":false,"accepted":false});
    for matches in [true, false] {
        result["matches"] = json!(matches);
        result["checks"][1]["matches"] = json!(matches);
        let mut private = result.clone();
        private["plans"] = json!([{"token":"opaque"}]);
        private["checks"][0]["digest"] = json!("opaque");
        assert_eq!(receipt(Some(&private)), result);
    }
    let denied = json!({"ok":false,"error":"joint_comparison_unavailable"});
    assert_eq!(receipt(None), denied);
    for (path, invalid) in [
        ("/state", json!("preview")),
        ("/verification_ref", json!("z".repeat(32))),
        ("/verification_ref", json!("e".repeat(31))),
        ("/matches", json!(true)),
        ("/checks", json!([])),
        ("/checks/0/index", json!(1)),
        ("/checks/1/matches", json!("false")),
        ("/reviewed", json!(true)),
        ("/accepted", json!(true)),
    ] {
        let mut bad = result.clone();
        *bad.pointer_mut(path).unwrap() = invalid;
        assert_eq!(receipt(Some(&bad)), denied, "{path}");
    }
    let direct =
        json!({"action":"submit","evidence":"opaque","verification_ref":reference,"passed":false});
    assert!(super::super::parse_work_result(&direct.to_string()).is_err());
}
