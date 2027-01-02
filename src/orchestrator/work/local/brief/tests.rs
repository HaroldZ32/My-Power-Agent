//! Structured claims only. Text in the order never selects a briefing.
use super::*;
use serde_json::json;

fn claim() -> Value {
    let root = json!({"id":"root","owner":"lead","parent":null,"planning":true,
        "dispatch_scope":{"exclude":[],"local_only":true}});
    json!({"leader":true, "order":root,
        "snapshot":{"input":"baseline","revision":1,"write_paths":[]},
        "board":{"leader":"lead","seats":{"lead":{"harness":"pi"},"member":{"harness":"pi"}},
            "total_orders":1,"orders":[root]}})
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

// Work claims include the current member's orders and seats, not the
// Leader's private root. Empty write_paths are omitted on the order.
fn member_claim(mut order: Value) -> Value {
    let mut job = claim();
    order["state"] = json!("RUNNING");
    job["leader"] = json!(false);
    job["snapshot"]["write_paths"] = order.get("write_paths").cloned().unwrap_or(json!([]));
    if let Some(check) = order.get("integration_check") {
        job["snapshot"]["input"] = check["snapshot_id"].clone();
    }
    job["board"]["orders"] = json!([order]);
    job["order"] = order;
    job
}

#[test]
fn member_submit_once_uses_only_ordinary_dsh_snapshot_claims() {
    for mut job in [member_claim(delivery()), member_claim(verification())] {
        job["seat"] = json!({"harness":"dsh"});
        assert!(member_submit_once(&job, true, false));
        let mut joint = job.clone();
        joint["joint_member"] = json!(true);
        assert!(!member_submit_once(&joint, true, false));
        assert!(!member_submit_once(&job, false, false));
        assert!(!member_submit_once(&job, true, true));
        for v in [json!("codex"), json!("pi"), json!("agy"), Value::Null] {
            let mut other = job.clone();
            other["seat"]["harness"] = v;
            assert!(!member_submit_once(&other, true, false));
        }
        for field in [
            "resolution",
            "scope_request",
            "git_check",
            "handover",
            "reconciliation",
        ] {
            let mut other = job.clone();
            other["order"][field] = json!({});
            assert!(!member_submit_once(&other, true, false), "{field}");
        }
        let mut incomplete = job.clone();
        incomplete["snapshot"] = Value::Null;
        assert!(!member_submit_once(&incomplete, true, false));
        job["order"]["integration_check"]["independent"] = json!(true);
        assert!(!member_submit_once(&job, true, false));
    }
    for mut leader in [claim(), review(), submit()] {
        leader["seat"] = json!({"harness":"dsh"});
        assert!(!member_submit_once(&leader, true, false));
    }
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
fn single_review_requires_offer_then_two_current_submissions() {
    let mut plan = claim();
    plan["order"]["planning"] = json!(false);
    assert!(snapshot(&plan).is_none());
    plan["order"]["single_review_available"] = json!(true);
    let brief = snapshot(&plan).unwrap();
    assert!(brief.contains("result.single_review"));
    assert!(brief.contains("Omit result.plan"));
    plan["order"]["require_independent"] = json!(true);
    assert!(snapshot(&plan).is_none());
    assert!(!leader_guidance(&plan["order"]).contains("result.single_review"));

    let mut job = submit();
    job["order"]["integration"]["kind"] = json!("single_review");
    assert!(snapshot(&job).is_none());
    job["board"]["orders"][2]["state"] = json!("SUBMITTED");
    for passed in [true, false] {
        job["board"]["orders"][0]["integration_check"]["passed"] = json!(passed);
        assert_eq!(phase(&job), Some(Phase::Joint));
        assert!(snapshot(&job)
            .unwrap()
            .contains("exactly two accept actions"));
    }
    job["board"]["orders"][0]["integration_check"]["independent"] = json!(true);
    assert!(snapshot(&job).is_none());
}

#[test]
fn text_delivery_keeps_copyable_results_separate_from_internal_checks() {
    let mut job = claim();
    assert!(text_delivery(&job["order"]).is_empty());
    job["order"]["read_only"] = json!(true);
    let ordinary = text_delivery(&job["order"]);
    assert!(ordinary.contains("order.outcome"));
    assert!(ordinary.contains("result.plan.acceptance"));
    assert!(ordinary.contains("result.evidence"));
    assert!(ordinary.contains("result.plan.verification"));
    assert!(ordinary.contains("result.handoff"));
    assert!(snapshot(&job).is_none());
    for planning in [true, false] {
        job["order"]["planning"] = json!(planning);
        job["order"]["outcome"] = json!(crate::store::mint_random_hex(12).unwrap());
        assert_eq!(text_delivery(&job["order"]), ordinary);
        assert!(snapshot(&job).is_none());
    }
    for key in [
        "parent",
        "delivery_plan",
        "integration",
        "integration_check",
        "git_check",
        "verifying",
        "resolution",
        "require_independent",
    ] {
        let mut other = job["order"].clone();
        other[key] = match key {
            "parent" => json!("root"),
            "require_independent" => json!(true),
            _ => json!({}),
        };
        assert!(text_delivery(&other).is_empty(), "{key}");
    }
}

#[test]
fn read_only_leader_preserves_participation_without_deciding_it_from_prose() {
    let mut job = claim();
    job["order"]["read_only"] = json!(true);
    let guidance = text_delivery(&job["order"]);
    for field in [
        "order.dispatch_scope.assignee",
        "no member participation is required",
        "result.action wait",
        "result.actions",
        "write_paths:[]",
        "project_candidate action evidence",
        "review_ref",
        "requested sequence",
        "report the gap",
    ] {
        assert!(guidance.contains(field), "{field}");
    }
    for assignee in [Value::Null, json!("member")] {
        job["order"]["dispatch_scope"]["assignee"] = assignee;
        for field in ["outcome", "scope", "acceptance"] {
            job["order"][field] = json!(crate::store::mint_random_hex(12).unwrap());
        }
        assert_eq!(text_delivery(&job["order"]), guidance);
        assert!(snapshot(&job).is_none());
    }
    let child = member_claim(json!({"owner":"member","parent":"root","read_only":true}));
    assert!(text_delivery(&child["order"]).is_empty());
}

#[test]
fn verification_preference_is_shared_without_creating_a_staffing_requirement() {
    for job in [claim(), review(), submit()] {
        let guidance = leader_guidance(&job["order"]);
        assert!(guidance.contains(PREFERRED_REVIEW));
        let short = snapshot(&job).unwrap();
        assert!(short.contains(&guidance));
        assert_eq!(short.matches("staffing.request").count(), 1);
        assert!(short.contains("mandatory check"));
        assert!(!short.contains("The author may verify unless"));
    }
    for job in [member_claim(delivery()), member_claim(verification())] {
        let short = snapshot(&job).unwrap();
        assert!(!short.contains(PREFERRED_REVIEW));
        assert!(!short.contains("staffing.request"));
    }

    let mut job = claim();
    job["board"]["seats"]["other"] = json!({});
    assert!(snapshot(&job).is_none());
    let preferred = leader_guidance(&job["order"]);
    assert!(preferred.contains(PREFERRED_REVIEW));
    assert!(preferred.contains(STAFFING));
    assert!(preferred.contains("false or absent"));
    assert!(preferred.contains("no extra reviewer"));
    job["order"]["require_independent"] = json!(false);
    job["order"]["acceptance"] = json!(crate::store::mint_random_hex(10).unwrap());
    assert_eq!(leader_guidance(&job["order"]), preferred);

    job["order"]["require_independent"] = json!(true);
    let required = leader_guidance(&job["order"]);
    assert!(required.contains(REQUIRED_REVIEW));
    assert!(required.contains("eligible non-leader"));
    assert!(required.contains("explain the missing capability and wait"));
    assert!(required.contains(STAFFING));
    assert!(required.contains("If forbidden or previously declined"));
    assert_eq!(required.matches("staffing.request").count(), 1);
    assert!(!super::super::LEAD.contains("staffing.request"));
    assert!(!required.contains(PREFERRED_REVIEW));
    job["board"]["seats"]
        .as_object_mut()
        .unwrap()
        .remove("other");
    assert!(snapshot(&job).is_none());
    assert_eq!(leader_guidance(&job["order"]), required);
}

#[test]
fn snapshot_brief_follows_the_bound_stage_and_ignores_prose() {
    for (mut job, expected, fields) in [
        (claim(), Phase::Plan, ["result.plan", "result.actions"]),
        (
            member_claim(delivery()),
            Phase::Implement,
            ["snapshot.write_paths", "scope.request"],
        ),
        (review(), Phase::Review, ["result.integrate", "review_ref"]),
        (
            member_claim(verification()),
            Phase::Verify,
            ["result.passed", "snapshot.input"],
        ),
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
        ("delivery_requests", json!({})),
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
    let mut job = member_claim(verification());
    job["snapshot"]["input"] = json!("baseline");
    assert!(snapshot(&job).is_none());
    job["snapshot"]["input"] = json!("integrated");
    job["order"]["integration_check"]["independent"] = json!(true);
    assert!(snapshot(&job).is_none());
}

#[test]
fn snapshot_brief_checks_live_seats_and_empty_delivery_requests() {
    let mut job = claim();
    job["order"]["delivery_requests"] = json!([]);
    job["order"]["dispatch_scope"]["local_only"] = json!(false);
    assert_eq!(phase(&job), Some(Phase::Plan));
    for assignee in [json!("lead"), json!("departed"), json!(""), json!(42)] {
        job["order"]["dispatch_scope"]["assignee"] = assignee;
        assert!(snapshot(&job).is_none());
    }
    let mut job = review();
    job["board"]["seats"]["member"] = Value::Null;
    assert!(snapshot(&job).is_none());
    let mut job = member_claim(delivery());
    job["board"]["seats"]["other"] = json!({"harness":"pi"});
    job["order"]["dispatch_scope"]["assignee"] = json!("other");
    assert!(snapshot(&job).is_none());
}

#[test]
fn snapshot_brief_rejects_nested_and_specialized_children() {
    for (field, value) in [("planning", json!(true)), ("integration", json!({}))] {
        let mut job = review();
        job["board"]["orders"][1][field] = value.clone();
        assert!(snapshot(&job).is_none());
        let mut worker = member_claim(delivery());
        worker["order"][field] = value;
        assert!(snapshot(&worker).is_none());
    }
    let mut job = review();
    job["board"]["orders"][1]["id"] = json!("branch");
    let mut descendant = delivery();
    descendant["parent"] = json!("branch");
    job["board"]["orders"]
        .as_array_mut()
        .unwrap()
        .push(descendant.clone());
    job["board"]["total_orders"] = json!(3);
    assert!(snapshot(&job).is_none());
    job["order"] = descendant;
    job["snapshot"]["write_paths"] = json!(["out"]);
    job["leader"] = json!(false);
    assert!(snapshot(&job).is_none());
}

#[test]
fn snapshot_brief_requires_bound_checks_and_revisions() {
    let mut job = member_claim(verification());
    job["snapshot"]["revision"] = Value::Null;
    job["order"]["integration_check"]["revision"] = Value::Null;
    assert!(snapshot(&job).is_none());
    let mut job = submit();
    job["order"]["integration"]["revision"] = Value::Null;
    job["board"]["orders"][0]["integration_check"]["revision"] = Value::Null;
    assert!(snapshot(&job).is_none());
    let mut job = submit();
    job["board"]["orders"][0]["owner"] = Value::Null;
    job["board"]["orders"][2]["owner"] = Value::Null;
    assert!(snapshot(&job).is_none());
    let mut job = submit();
    job["board"]["orders"][0]["integration_check"]["verifier"] = json!("other");
    assert!(snapshot(&job).is_none());
}

#[test]
fn planning_instructions_require_an_explicit_live_grant() {
    let active = planning(&claim()["order"]);
    assert!(active.contains("include result.plan"));
    assert!(active.contains("result.plan.acceptance"));
    for field in [
        "project_candidate",
        "meeting.open",
        "order.meeting_first",
        "order.decisions",
    ] {
        assert!(INPUT_LOCATIONS.contains(field));
    }
    assert!(snapshot(&claim()).unwrap().contains(INPUT_LOCATIONS));
    assert!(snapshot(&claim()).unwrap().contains(active));
    let inactive = planning(&json!({}));
    assert!(inactive.contains("Omit result.plan"));
    assert!(!inactive.contains("result.plan.acceptance"));
    assert!(inactive.contains("order.outcome"));
    for mut job in [review(), submit()] {
        job["order"].as_object_mut().unwrap().remove("planning");
        assert!(snapshot(&job).unwrap().contains(inactive));
        assert!(snapshot(&job).unwrap().contains(INPUT_LOCATIONS));
    }
    for value in [Value::Null, json!(false), json!("true"), json!(1)] {
        assert_eq!(planning(&json!({"planning":value})), inactive);
    }
    for (job, verifying) in [
        (member_claim(delivery()), false),
        (member_claim(verification()), true),
    ] {
        let prompt = snapshot(&job).unwrap();
        assert!(!prompt.contains("result.plan"));
        assert!(!prompt.contains(inactive));
        assert!(!prompt.contains(INPUT_LOCATIONS));
        assert_eq!(prompt.contains(CANDIDATE_CHECKS), verifying);
        assert_eq!(prompt.contains(SELF_CHECK), !verifying);
    }
}

#[test]
fn member_checks_follow_the_current_assignment_across_briefings() {
    assert!(SELF_CHECK.contains("order.acceptance"));
    assert!(SELF_CHECK.contains("continuation.goal.acceptance"));
    assert!(SELF_CHECK.contains("result.evidence"));
    for (field, value) in [
        ("feedback", json!([{"version":2}])),
        ("depends_on", json!(["prior"])),
    ] {
        let mut job = member_claim(delivery());
        job["order"][field] = value;
        assert!(snapshot(&job).is_none());
        assert_eq!(member_guidance(&job["order"], false), SELF_CHECK);
    }
    for (field, value) in [
        ("write_paths", json!([])),
        ("write_paths", Value::Null),
        ("read_only", json!(true)),
        ("resolution", json!({})),
        ("verifying", json!({})),
    ] {
        let mut order = delivery();
        order[field] = value;
        assert!(member_guidance(&order, false).is_empty(), "{field}");
    }

    let mut job = member_claim(verification());
    job["order"]["integration_check"]["independent"] = json!(true);
    assert!(snapshot(&job).is_none());
    assert_eq!(member_guidance(&job["order"], true), CANDIDATE_CHECKS);
}

#[test]
fn review_scope_preserves_actual_review_and_required_verification() {
    for job in [review(), submit()] {
        let prompt = snapshot(&job).unwrap();
        assert!(prompt.contains(REVIEW_SCOPE));
        assert!(prompt.contains(REVIEW));
        assert!(!prompt.contains(SELF_CHECK));
    }
    let mut order = claim()["order"].clone();
    order["require_independent"] = json!(true);
    let guidance = leader_guidance(&order);
    assert!(guidance.contains(REVIEW_SCOPE));
    assert!(guidance.contains(REQUIRED_REVIEW));
    for (field, value) in [("read_only", json!(true)), ("delivery_plan", json!({}))] {
        let mut other = order.clone();
        other[field] = value;
        assert!(!leader_guidance(&other).contains(REVIEW_SCOPE));
    }
}

#[test]
fn meeting_handoff_follows_archived_decisions_and_ignores_prose() {
    for mut job in [claim(), review()] {
        let ordinary = leader_guidance(&job["order"]);
        assert!(!ordinary.contains(MEETING_HANDOFF));
        job["order"]["decisions"] = json!([]);
        assert_eq!(leader_guidance(&job["order"]), ordinary);

        // Archiving clears meeting_first. A decision still needs the full briefing.
        job["order"]["decisions"] = json!([{"meeting_id":"m","minutes":1,"decided_by":"lead"}]);
        assert!(snapshot(&job).is_none());
        let guidance = leader_guidance(&job["order"]);
        assert_eq!(guidance.matches(MEETING_HANDOFF).count(), 1);
        for field in ["conclusion", "conditions"] {
            job["order"]["decisions"][0][field] = json!(crate::store::mint_random_hex(10).unwrap());
        }
        assert_eq!(leader_guidance(&job["order"]), guidance);
    }
}

#[test]
fn parallel_review_keeps_full_guidance_for_all_inputs() {
    let mut job = review();
    job["order"].as_object_mut().unwrap().remove("planning");
    job["board"]["seats"]["second"] = json!({"harness":"pi"});
    job["board"]["orders"] = json!([job["order"], delivery(),
        {"id":"peer","parent":"root","owner":"second","state":"RUNNING","write_paths":["other"]}]);
    job["board"]["total_orders"] = json!(3);
    assert!(snapshot(&job).is_none());
    assert!(planning(&job["order"]).contains("Omit result.plan"));
    for term in [
        "depends_on",
        "pinned input",
        "result.actions",
        "assembled candidate",
        "result.integrate.orders",
        "result.integrate.verifier",
        "result.integrate.checks",
        "order.integration.check_id",
    ] {
        assert!(DELEGATION.contains(term), "{term}");
    }
}
