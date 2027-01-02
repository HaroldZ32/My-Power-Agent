//! Protocol-only lifecycle coverage. Every user-facing content field is opaque.
use super::*;
use crate::orchestrator::environment::{AttemptFault, AttemptUpdate};
use crate::store::work::liveness;
mod meeting;

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn issue_order() -> (Store, Value, Value) {
    let (mut s, t) = lab(true, false);
    let rec = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
    let order = phase(&mut s, "finish", &job).unwrap()["update"]["goal"].clone();
    assert_eq!(view(&mut s, &rec)["order_id"], order);
    (s, t, rec)
}

fn issued() -> (Store, Value, Value) {
    let (mut s, _, rec) = issue_order();
    let work = s.next_work(None).unwrap().value;
    assert_eq!(work["order_id"], view(&mut s, &rec)["order_id"]);
    (s, rec, work)
}

fn current(s: &Store) -> Value {
    let page = list(&s.db, &json!({})).unwrap();
    let receipt = &page["items"][0]["assignment_handoffs"][0];
    assert!(receipt["progress"].is_null());
    receipt["local_status"].clone()
}

pub(super) fn complete(s: &mut Store, job: &Value, result: Value) -> Value {
    let run = field(job, "run").unwrap();
    s.work_control(WorkCommand::Stage {
        run: run.into(),
        result,
    })
    .unwrap();
    let reply = s.finish_work(run, false).unwrap().value;
    assert!(reply.get("error").is_none(), "{reply}");
    reply
}

fn delegate(s: &mut Store, root: &Value) -> Value {
    // The Leader supplies empty paths. The child inherits the read-only
    // ceiling without having to repeat the root's work_kind.
    assert_eq!(root["order"]["read_only"], true);
    let reply = complete(
        s,
        root,
        json!({"action":"wait","note":opaque(),
        "plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]},
        "actions":[
        {"action":"create","scope":opaque(),"outcome":opaque(),"acceptance":opaque(),"owner":"8382","write_paths":[]}]}),
    );
    assert_eq!(reply["state"], "WAITING", "{reply}");
    let child = s.next_work(None).unwrap().value;
    assert_eq!(child["order"]["parent"], root["order_id"], "{child}");
    assert_eq!(child["owner"], "8382");
    assert_eq!(child["order"]["read_only"], true);
    child
}

#[test]
fn assignment_matters_issued_goal_requires_a_live_destination() {
    for status in ["aborted", "deleted"] {
        let (mut s, rec, _) = issued();
        let item = matters::detail(&mut s, &rec).unwrap();
        let project = item["target"]["project"].as_str().unwrap();
        assert_eq!(
            s.db.execute(
                "UPDATE projects SET status='paused' WHERE name=?",
                [project]
            )
            .unwrap(),
            1
        );
        assert!(matters::detail(&mut s, &rec).is_ok());
        assert_eq!(
            s.db.execute(
                "UPDATE projects SET status=? WHERE name=?",
                [status, project]
            )
            .unwrap(),
            1
        );
        let page = s
            .secretary(&json!({"action":"personal.matters"}))
            .unwrap()
            .value;
        assert_eq!(page["items"], json!([]));
        assert_eq!(
            page["counts"],
            json!({"decision":0,"active":0,"review":0,"closed":0})
        );
        assert!(matters::detail(&mut s, &rec).is_err());
    }
}

#[test]
fn assignment_direct_leader_review_is_distinct_from_independent_verification() {
    for required in [false, true] {
        let (mut s, t) = direct_setup(false);
        let mut item = direct_item(&s, &t, false, 1);
        let member = &t["project_refs"][0]["candidates"][0];
        assert_eq!(member["agent"], "8382");
        item["constraints"]["assignee_ref"] = member["assignee_ref"].clone();
        let restrictions = opaque();
        item["constraints"]["restrictions"] = json!(restrictions);
        if required {
            item["constraints"]["require_independent"] = json!(true);
        }
        let rec = s.secretary(&direct_call(&t, &item)).unwrap().value;
        let card = direct_card(&mut s, &rec);
        let effect = &card["effect"];
        assert_eq!(effect["assignee"], member["agent"]);
        assert_eq!(effect["input"]["require_independent"], required);
        let outcome = format!("{}\n{restrictions}", field(&item, "goal").unwrap());
        assert_eq!(effect["input"]["outcome"], outcome);
        let issued = s.secretary(&direct_consent(&card)).unwrap().value;
        let root = s.next_work(None).unwrap().value;
        assert_eq!(root["order_id"], issued["goal"]);
        assert_eq!(root["owner"], effect["leader"]);
        assert_eq!(root["order"]["outcome"], outcome);
        assert_eq!(root["order"]["dispatch_scope"]["assignee"], member["agent"]);
        assert_eq!(root["order"]["require_independent"] == true, required);

        let child = delegate(&mut s, &root);
        let evidence = opaque();
        complete(
            &mut s,
            &child,
            json!({"action":"submit","evidence":evidence}),
        );
        let follow = s.next_work(None).unwrap().value;
        assert_eq!(follow["order_id"], root["order_id"]);
        let inspect = |s: &mut Store, opened| {
            s.work_control(WorkCommand::InspectCandidate {
                run: field(&follow, "run").unwrap().into(),
                actor: field(&follow, "owner").unwrap().into(),
                order: Some(field(&child, "order_id").unwrap().into()),
                opened,
            })
            .unwrap()
            .value
        };
        let seen = inspect(&mut s, None);
        assert_eq!(seen["evidence"], evidence);
        let review = inspect(&mut s, Some(seen));
        assert!(review["review_ref"].is_string());
        let result = json!({"action":"submit","evidence":opaque(),"actions":[
            {"action":"accept","id":child["order_id"],"note":opaque(),"review_ref":review["review_ref"]}]});
        if required {
            let err = s
                .work_control(WorkCommand::Interact {
                    run: field(&follow, "run").unwrap().into(),
                    actor: field(&follow, "owner").unwrap().into(),
                    request: json!({"action":"preview","result":result}),
                    observed: Value::Null,
                })
                .unwrap_err();
            assert_eq!(err.code(), "independent_verification_required");
        } else {
            assert_eq!(complete(&mut s, &follow, result)["state"], "SUBMITTED");
        }
        verify(&s);
    }
}

#[test]
fn assignment_execution_tracks_member_review_rework_and_final_acceptance() {
    let (mut s, rec, root) = issued();
    let start = current(&s);
    let child = delegate(&mut s, &root);
    let run = field(&child, "run").unwrap();
    liveness::observe(&s.db, run, AttemptUpdate::Connected(None)).unwrap();
    let status = current(&s);
    assert_eq!(status["phase"], "running");
    assert_eq!(status["issued_ms"], start["issued_ms"]);
    assert_eq!(status.as_object().unwrap().len(), 3);
    let secret = opaque();
    let sub = complete(&mut s, &child, json!({"action":"submit","evidence":secret}));
    assert_eq!(sub["state"], "SUBMITTED");
    assert_ne!(current(&s)["phase"], "submitted");
    let follow = s.next_work(None).unwrap().value;
    assert_eq!(follow["order_id"], root["order_id"]);
    let reviewed = complete(
        &mut s,
        &follow,
        json!({"action":"submit","evidence":opaque(),"actions":[
        {"action":"accept","id":child["order_id"],"note":opaque(),"delivery_run":run,"version":2}]}),
    );
    assert_eq!(reviewed["state"], "SUBMITTED");
    let submitted = current(&s);
    assert_eq!(submitted["phase"], "submitted");
    let detail = matters::detail(&mut s, &rec).unwrap();
    assert_eq!(detail["lane"], "review");
    assert!(detail.get("assigned_to").is_none());
    assert_eq!(
        detail["target"]["order_version"],
        submitted["order_version"]
    );
    assert!(!detail.to_string().contains(&secret));
    assert!(!submitted.to_string().contains(&secret));
    assert!(view(&mut s, &rec).get("local_status").is_none());
    s.work_request(
        "delta",
        "0",
        &json!({"action":"rework","version":reviewed["version"],
        "request_id":opaque(),"id":root["order_id"],"note":opaque()}),
    )
    .unwrap();
    let rework = current(&s);
    assert_eq!(rework["phase"], "rework", "{rework}");
    s.db.execute("UPDATE projects SET status='paused' WHERE name='delta'", [])
        .unwrap();
    assert_eq!(current(&s)["phase"], "blocked");
    s.db.execute("UPDATE projects SET status='active' WHERE name='delta'", [])
        .unwrap();
    assert_eq!(current(&s), rework);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.db.execute(
        "INSERT INTO project_pauses VALUES(?,'0',?,?)",
        params![uid, opaque(), now_ms()],
    )
    .unwrap();
    assert_eq!(current(&s)["phase"], "blocked");
    s.db.execute("DELETE FROM project_pauses WHERE uid=?", [uid])
        .unwrap();
    assert_eq!(current(&s), rework);
    assert!(rework["order_version"].as_u64() > submitted["order_version"].as_u64());
    let retry = s.next_work(None).unwrap().value;
    let revised = complete(
        &mut s,
        &retry,
        json!({"action":"submit","evidence":opaque()}),
    );
    assert_eq!(current(&s)["phase"], "submitted");
    s.work_request(
        "delta",
        "0",
        &json!({"action":"accept","version":revised["version"],
        "request_id":opaque(),"id":root["order_id"],"note":opaque()}),
    )
    .unwrap();
    assert_eq!(current(&s)["phase"], "accepted");
    let detail = matters::detail(&mut s, &rec).unwrap();
    assert_eq!(detail["lane"], "closed");
    assert_eq!(detail["state"], "accepted");
    assert_eq!(
        detail["history"]["recent_events"].as_array().unwrap().len(),
        2
    );
    assert_eq!(current(&s)["issued_ms"], start["issued_ms"]);
    verify(&s);
}

#[test]
fn assignment_execution_distinguishes_a_human_question_from_team_waits() {
    let (mut s, _, root) = issued();
    let note = opaque();
    let reply = complete(
        &mut s,
        &root,
        json!({"action":"wait","note":note,"options":[]}),
    );
    assert_eq!(reply["state"], "WAITING");
    let status = current(&s);
    assert_eq!(status["phase"], "decision", "{status}");
    assert!(!status.to_string().contains(&note));
}

#[test]
fn assignment_execution_pause_blocks_a_waiting_root_even_before_the_first_child_claim() {
    let (mut s, _, root) = issued();
    let result = complete(
        &mut s,
        &root,
        json!({"action":"wait","note":opaque(),
        "plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]},
        "actions":[{"action":"create","scope":opaque(),"outcome":opaque(),"acceptance":opaque(),
            "owner":"8382","work_kind":"read_only"}]}),
    );
    assert_eq!(result["state"], "WAITING");
    let prior = current(&s);
    assert_eq!(prior["phase"], "waiting", "{prior}");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.db.execute(
        "INSERT INTO project_pauses VALUES(?,'0',?,?)",
        params![uid, opaque(), now_ms()],
    )
    .unwrap();
    assert_eq!(current(&s)["phase"], "blocked");
    s.db.execute("DELETE FROM project_pauses WHERE uid=?", [uid])
        .unwrap();
    assert_eq!(current(&s), prior);
}

#[test]
fn assignment_execution_requires_the_actual_run_and_the_sealed_root_operation() {
    let (mut s, rec, job) = issued();
    let run = field(&job, "run").unwrap();
    let correct = current(&s);
    assert_eq!(correct["phase"], "claimed");
    s.db.execute("UPDATE work_runs SET owner='0' WHERE id=?", [run])
        .unwrap();
    assert_eq!(current(&s), json!({"phase":"unverified"}));
    let unverified = super::matters::detail(&mut s, &rec).unwrap();
    assert_eq!(unverified["state"], "unverified");
    assert!(unverified.get("target").is_none());
    assert_eq!(unverified["actions"], json!(["history"]));
    s.db.execute(
        "UPDATE work_runs SET owner=? WHERE id=?",
        params![field(&job, "owner").unwrap(), run],
    )
    .unwrap();
    assert_eq!(current(&s), correct);
    s.db.execute("UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.operation_id',?) WHERE action='root'",[opaque()]).unwrap();
    assert_eq!(current(&s), json!({"phase":"unverified"}));
}

#[test]
fn assignment_execution_uncertain_child_is_not_an_ordinary_wait() {
    let (mut s, rec, root) = issued();
    let job = delegate(&mut s, &root);
    let run = field(&job, "run").unwrap();
    unknown(&mut s, run);
    let status = current(&s);
    assert_eq!(status["phase"], "reconcile", "{status}");
    assert!(!status.to_string().contains(run));
    assert!(view(&mut s, &rec).get("local_status").is_none());
    s.db.execute(
        "UPDATE order_attempts SET waiting_for='checked_no_effect' WHERE run=?",
        [run],
    )
    .unwrap();
    assert_eq!(current(&s), json!({"phase":"unverified"}));
}

#[test]
fn assignment_execution_checks_every_sibling_before_projecting_priority() {
    let (mut s, _, root) = issued();
    let job = delegate(&mut s, &root);
    let run = field(&job, "run").unwrap();
    unknown(&mut s, run);
    let mut b: Value =
        s.db.query_row(
            "SELECT body FROM work_boards WHERE project='delta'",
            [],
            |r| stored_json(r.get(0)?),
        )
        .unwrap();
    let orders = b["orders"].as_array_mut().unwrap();
    assert_eq!(orders.len(), 2);
    let mut parent = orders
        .iter()
        .find(|o| o["id"] == root["order_id"])
        .unwrap()
        .clone();
    let child = orders
        .iter()
        .find(|o| o["id"] == job["order_id"])
        .unwrap()
        .clone();
    let check = |orders: Vec<Value>, expected: &str| {
        for reverse in [false, true] {
            let mut board = b.clone();
            let mut items = orders.clone();
            if reverse {
                items.reverse()
            }
            board["orders"] = json!(items);
            s.db.execute(
                "UPDATE work_boards SET body=? WHERE project='delta'",
                [board.to_string()],
            )
            .unwrap();
            assert_eq!(current(&s)["phase"], expected, "reverse={reverse}");
        }
    };
    check(vec![parent.clone(), child.clone()], "reconcile");
    let mut failed = child.clone();
    failed["state"] = json!("FAILED");
    failed["reconciliation"] = Value::Null;
    let mut ready = parent.clone();
    ready["state"] = json!("READY");
    ready["feedback"] = json!([opaque()]);
    check(vec![ready, failed], "rework");
    let mut invalid = child.clone();
    invalid["id"] = json!(opaque());
    check(
        vec![parent.clone(), child.clone(), invalid.clone()],
        "unverified",
    );
    invalid["state"] = json!("RUNNING");
    invalid["reconciliation"] = Value::Null;
    check(vec![parent.clone(), child.clone(), invalid], "unverified");
    for (state, expected) in [
        ("ACCEPTED", "accepted"),
        ("CANCELLED", "cancelled"),
        ("FAILED", "failed"),
        ("UNKNOWN", "unverified"),
    ] {
        parent["state"] = json!(state);
        check(vec![parent.clone(), child.clone()], expected);
    }
    parent["state"] = json!("WAITING");
    parent["scope_request"] = json!({"requires_user":true,"version":parent["version"],"status":"pending","scope_id":opaque()});
    check(vec![parent.clone(), child.clone()], "decision");
    parent["state"] = json!("RUNNING");
    parent["run"] = root["run"].clone();
    let root_run = field(&root, "run").unwrap();
    s.db.execute(
        "UPDATE order_attempts SET state='running',ended_ms=NULL WHERE run=?",
        [root_run],
    )
    .unwrap();
    s.db.execute("UPDATE work_runs SET ended_ms=NULL WHERE id=?", [root_run])
        .unwrap();
    check(vec![parent.clone(), child.clone()], "reconcile");
    s.db.execute("UPDATE work_runs SET owner='0' WHERE id=?", [root_run])
        .unwrap();
    check(vec![parent, child], "unverified");
}

fn unknown(s: &mut Store, run: &str) -> Value {
    liveness::observe(&s.db, run, AttemptUpdate::Sending(None)).unwrap();
    liveness::observe(&s.db, run, AttemptUpdate::Fault(AttemptFault::Silent)).unwrap();
    s.work_control(WorkCommand::Stage {
        run: run.into(),
        result: json!({"error":opaque()}),
    })
    .unwrap();
    let reply = s.finish_work(run, false).unwrap().value;
    assert_eq!(reply["state"], "WAITING", "{reply}");
    reply["version"].clone()
}

fn read(s: &mut Store, turn: &Value, name: &str, args: Value) -> Value {
    let mut req = dispatch_v2::tool(turn, &args);
    req["tool"] = json!(name);
    let result = s.secretary(&req).unwrap().value;
    assert_eq!(result["state"], "verified", "{result}");
    result
}

#[test]
fn assignment_progress_identifies_the_blocked_office_without_granting_roster_access() {
    for access in [false, true] {
        let (mut s, t) = lab(false, access);
        let rec = create(&mut s, &t, 1, false);
        assert!(!advance(&mut s));
        let turn = next(&mut s, &t);
        let query = json!({"assignment_ref":rec["assignment_ref"]});
        let page = read(&mut s, &turn, "assignment_read", json!({}));
        let detail = read(&mut s, &turn, "assignment_read", query.clone());
        for entry in [
            &turn["assignments"]["items"][0],
            &page["items"][0],
            &detail["assignment"],
        ] {
            assert_eq!(entry["blocked"], "manager_offline");
            assert_eq!(entry["blocker_role"], "general_manager");
            assert_eq!(
                entry["leader"],
                if access { json!("8381") } else { Value::Null }
            );
            assert!(entry.get("manager").is_none());
            assert!(entry["assigned_to"].is_null() && entry["order_id"].is_null());
        }
        if access {
            let team = read(
                &mut s,
                &turn,
                "chat_lookup",
                json!({"view":"team_leader","project":"delta"}),
            );
            assert_eq!(team["people"][0]["role"], "leader");
            assert_eq!(
                team["people"][0]["agent_id"],
                detail["assignment"]["leader"]
            );
            // The manager is still offline. A changed leader now takes precedence.
            s.work_request(
                "delta",
                "0",
                &json!({"action":"leader","agent":"8382",
                "version":team["version"],"request_id":opaque()}),
            )
            .unwrap();
            let changed = read(&mut s, &turn, "assignment_read", query);
            assert_eq!(changed["assignment"]["blocked"], "leader_changed");
            assert_eq!(changed["assignment"]["blocker_role"], "project_leader");
            assert_eq!(changed["assignment"]["leader"], "8382");
        }
        assert_eq!(orders(&s), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    }
}

#[test]
fn assignment_progress_keeps_private_status_out_of_delegated_manager_lookups() {
    let (mut s, t) = lab(true, false);
    let rec = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    let op = &job["operation_id"];
    assert!(tool(
        &mut s,
        &job,
        "assignment_read",
        &json!({"operation_id":op,"assignment_ref":rec["assignment_ref"]})
    )
    .is_err());
    let target = tool(
        &mut s,
        &job,
        "chat_lookup",
        &json!({"operation_id":op,"view":"assignee"}),
    )
    .unwrap();
    assert_eq!(
        target,
        json!({"operation_id":op,
        "assignee":{"assignee_ref":job["assignee_ref"],"role":"leader"}})
    );
    assert_eq!(orders(&s), 0);
}

#[test]
fn assignment_progress_distinguishes_issuance_and_an_unknown_launch_outcome() {
    let (mut s, t, rec) = issue_order();
    let turn = next(&mut s, &t);
    let issued = &turn["assignments"]["items"][0];
    assert_eq!(issued["state"], "issued");
    assert!(issued.get("blocker_role").is_none());
    assert_eq!(issued["issued_via"], "manager");
    assert_eq!(issued["assigned_to"], "8381");
    assert_eq!(issued["assigned_role_at_issue"], "project_leader");
    assert_eq!(issued["claimed"], false);
    assert!(issued["leader"].is_null() && issued["progress"].is_null());
    let work = s.next_work(None).unwrap().value;
    let run = field(&work, "run").unwrap();
    unknown(&mut s, run);
    let detail = read(
        &mut s,
        &turn,
        "assignment_read",
        json!({"assignment_ref":rec["assignment_ref"]}),
    );
    let a = &detail["assignment"];
    assert_eq!(a["state"], "issued");
    assert_eq!(a["claimed"], true);
    assert_eq!(
        a["assigned_role_at_issue"],
        issued["assigned_role_at_issue"]
    );
    assert!(a["leader"].is_null() && a["progress"].is_null());
    assert!(a.get("local_status").is_none());

    let page = read(
        &mut s,
        &turn,
        "chat_lookup",
        json!({"view":"progress","project":"delta"}),
    );
    let one = read(
        &mut s,
        &turn,
        "chat_lookup",
        json!({"view":"attention","project":"delta","order_id":a["order_id"]}),
    );
    for row in [
        &page["orders"][0],
        &page["lines"][1],
        &one["order"],
        &one["lines"][1],
    ] {
        assert_eq!(row["order_id"], a["order_id"]);
        assert_eq!(row["owner"], a["assigned_to"]);
        assert!(row["owner_name"].is_string());
        assert_eq!(row["owner_role"], "project_leader");
        assert_eq!(row["state"], "WAITING");
        assert_eq!(row["next"], "reconcile");
        assert_eq!(row["actor"], "user");
        assert_eq!(row["execution_attempt"], "outcome_unknown");
        assert!(!row.to_string().contains(run));
    }
    assert!(page["orders"][0].get("title").is_none());
    assert_eq!(orders(&s), 1);
    assert_eq!(count(&s, "SELECT count(*) FROM order_attempts"), 1);
    assert!(!liveness::can_resume(
        &s.db,
        field(a, "project_ref").unwrap(),
        field(a, "order_id").unwrap()
    )
    .unwrap());

    // Keep the same board lock but remove its matching unknown receipt.
    s.db.execute(
        "UPDATE order_attempts SET waiting_for='checked_no_effect' WHERE run=?",
        [run],
    )
    .unwrap();
    let stale = read(
        &mut s,
        &turn,
        "chat_lookup",
        json!({"view":"progress","project":"delta"}),
    );
    assert_ne!(stale["reused"], true);
    assert_eq!(stale["orders"][0]["next"], "reconcile");
    assert!(stale["orders"][0].get("execution_attempt").is_none());
}

#[test]
fn assignment_progress_rechecks_an_off_roster_owner_and_a_missing_attempt() {
    let (mut s, t, _) = issue_order();
    let turn = next(&mut s, &t);
    let root = s.next_work(None).unwrap().value;
    let child = delegate(&mut s, &root);
    let run = field(&child, "run").unwrap();
    unknown(&mut s, run);
    // The order retains its recorded owner after the seat is gone. Change
    // the profile and the receipt independently of the board revision.
    s.db.execute(
        "UPDATE work_boards SET body=json_remove(body,'$.seats.8382','$.appointments.8382') WHERE project='delta'",
        [],
    ).unwrap();
    s.db.execute(
        "UPDATE order_attempts SET waiting_for='checked_no_effect' WHERE run=?",
        [run],
    )
    .unwrap();
    let lookup = |s: &mut Store| {
        read(
            s,
            &turn,
            "chat_lookup",
            json!({"view":"attention","project":"delta","order_id":child["order_id"]}),
        )
    };
    let first = lookup(&mut s);
    assert_eq!(first["order"]["owner"], "8382");
    assert!(first["order"]["owner_role"].is_null());
    assert!(first["order"]["execution_attempt"].is_null());
    assert_eq!(lookup(&mut s)["reused"], true);
    let identity = address::person(&s.db, "8382").unwrap().address.identity;
    let replace = |s: &Store, id: &str| {
        s.db.execute(
            "UPDATE person_profiles SET identity=? WHERE agent='8382'",
            [id],
        )
        .unwrap();
    };
    replace(&s, &opaque());
    let hidden = lookup(&mut s);
    assert_ne!(hidden["reused"], true);
    assert_eq!(hidden["order"]["owner"], "");
    assert!(hidden["order"]["owner_name"].is_null());
    replace(&s, &identity);
    let restored = lookup(&mut s);
    assert_ne!(restored["reused"], true);
    assert_eq!(restored["order"]["owner"], "8382");
    assert_eq!(
        restored["order"]["owner_name"],
        first["order"]["owner_name"]
    );
    let new_name = opaque();
    s.db.execute(
        "UPDATE person_profiles SET display_name=? WHERE agent='8382'",
        [&new_name],
    )
    .unwrap();
    let renamed = lookup(&mut s);
    assert_ne!(renamed["reused"], true);
    assert_eq!(renamed["order"]["owner_name"], new_name);
    assert!(renamed["order"]["owner_role"].is_null());
    s.db.execute(
        "UPDATE order_attempts SET waiting_for=NULL WHERE run=?",
        [run],
    )
    .unwrap();
    let pending = lookup(&mut s);
    assert_ne!(pending["reused"], true);
    assert_eq!(pending["order"]["execution_attempt"], "outcome_unknown");
    assert_eq!(pending["version"], first["version"]);
    assert_eq!(pending["activity_version"], first["activity_version"]);
    let missing = json!({"view":"progress","project":"delta","order_id":opaque()});
    assert_eq!(
        read(&mut s, &turn, "chat_lookup", missing.clone())["found"],
        false
    );
    assert_eq!(read(&mut s, &turn, "chat_lookup", missing)["reused"], true);
}

#[test]
fn assignment_progress_distinguishes_member_work_and_historical_ownership() {
    let (mut s, t, _) = issue_order();
    let turn = next(&mut s, &t);
    let root = s.next_work(None).unwrap().value;
    let child = delegate(&mut s, &root);
    let query = json!({"view":"progress","project":"delta","order_id":child["order_id"]});
    let active = read(&mut s, &turn, "chat_lookup", query.clone());
    assert_eq!(active["order"]["owner_role"], "project_member");
    assert!(active["order"].get("execution_attempt").is_none());
    complete(
        &mut s,
        &child,
        json!({"action":"submit","evidence":opaque()}),
    );
    let follow = s.next_work(None).unwrap().value;
    complete(
        &mut s,
        &follow,
        json!({"action":"submit","evidence":opaque(),"actions":[
        {"action":"accept","id":child["order_id"],"note":opaque(),"delivery_run":child["run"],"version":2}]}),
    );
    let closed = read(&mut s, &turn, "chat_lookup", query.clone());
    assert_eq!(closed["order"]["phase"], "accepted");
    assert_eq!(closed["order"]["owner"], "8382");
    assert_eq!(closed["order"]["owner_role"], "historical_owner");
    assert!(closed["order"].get("execution_attempt").is_none());
    assert_eq!(closed["lines"][1]["owner_role"], "historical_owner");
    s.db.execute(
        "UPDATE person_profiles SET identity=? WHERE agent='8382'",
        [opaque()],
    )
    .unwrap();
    let replaced = read(&mut s, &turn, "chat_lookup", query);
    assert_ne!(replaced["reused"], true);
    assert_eq!(replaced["order"]["owner"], "");
    assert!(replaced["order"]["owner_name"].is_null());
    assert!(replaced["order"].get("owner_role").is_none());
}

#[test]
fn assignment_execution_cancel_preserves_the_unknown_result_warning() {
    let (mut s, t, rec) = issue_order();
    let job = s.next_work(None).unwrap().value;
    let version = unknown(&mut s, field(&job, "run").unwrap());
    let status = current(&s);
    assert_eq!(status["phase"], "reconcile");
    s.work_request(
        "delta",
        "0",
        &json!({"action":"cancel","version":version,
        "request_id":opaque(),"id":job["order_id"],"note":opaque()}),
    )
    .unwrap();
    assert_eq!(current(&s)["phase"], "cancelled");
    assert_eq!(current(&s)["needs_reconciliation"], true);
    let d = matters::detail(&mut s, &rec).unwrap();
    assert_eq!(d["state"], "cancelled");
    assert_eq!(d["lane"], "decision");
    assert_eq!(d["actions"], json!(["history", "inspect_run"]));
    let turn = next(&mut s, &t);
    let page = read(
        &mut s,
        &turn,
        "chat_lookup",
        json!({"view":"progress","project":"delta"}),
    );
    assert_eq!(page["orders"][0]["owner_role"], "historical_owner");
    assert_eq!(page["orders"][0]["execution_attempt"], "outcome_unknown");
    s.db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.leader','8382') WHERE project='delta'",
        [],
    )
    .unwrap();
    let receipt = view(&mut s, &rec);
    assert_eq!(receipt["assigned_to"], "8381");
    assert_eq!(receipt["assigned_role_at_issue"], "project_leader");
}

#[test]
fn assignment_execution_stale_dispatch_cannot_break_chat_history() {
    let (s, _, _) = issued();
    let stale = opaque();
    for table in ["order_dispatch", "dispatch_items"] {
        s.db.execute(&format!("UPDATE {table} SET constraints_json=json_set(constraints_json,'$.create.project_ref',?)"),[&stale]).unwrap();
    }
    assert_eq!(current(&s), json!({"phase":"unverified"}));
}
