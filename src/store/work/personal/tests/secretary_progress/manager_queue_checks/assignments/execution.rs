//! Protocol-only lifecycle coverage. Every user-facing content field is opaque.
use super::*;
use crate::orchestrator::environment::{AttemptFault, AttemptUpdate};
use crate::store::work::liveness;
mod meeting;

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn issued() -> (Store, Value, Value) {
    let (mut s, t) = lab(true, false);
    let rec = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
    let order = phase(&mut s, "finish", &job).unwrap()["update"]["goal"].clone();
    let work = s.next_work(None).unwrap().value;
    assert_eq!(work["order_id"], order);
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
    let reply = complete(
        s,
        root,
        json!({"action":"wait","note":opaque(),
        "plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]},
        "actions":[
        {"action":"create","scope":opaque(),"outcome":opaque(),"acceptance":opaque(),"owner":"8382","work_kind":"read_only"}]}),
    );
    assert_eq!(reply["state"], "WAITING", "{reply}");
    let child = s.next_work(None).unwrap().value;
    assert_eq!(child["order"]["parent"], root["order_id"], "{child}");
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

#[test]
fn assignment_execution_cancel_preserves_the_unknown_result_warning() {
    let (mut s, rec, job) = issued();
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
