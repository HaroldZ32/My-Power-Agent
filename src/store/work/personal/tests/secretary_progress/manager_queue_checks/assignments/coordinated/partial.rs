//! W13/V09. Follow one sealed request through four different outcomes.
//! All model-visible content is opaque. Only the protocol runs here.
use super::*;
mod verification;

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn item(receipt: &Value, n: i64) -> &Value {
    receipt["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["item"] == n)
        .unwrap()
}

fn setup(s: &mut Store) -> (Value, Value) {
    s.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
    team(s, "delta");
    for id in ["8921", "8922"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
    for name in ["omega", "epsilon", "sigma"] {
        manager_routing::direct::add_project(s, name);
    }
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    // The secretary can display all four. The manager has no grant for epsilon.
    s.director(
        &json!({"action":"appoint","agent":"8921","projects":["delta","omega","sigma"],
        "epoch":0,"level":2}),
        None,
        None,
    )
    .unwrap();
    let mut items = vec![];
    for (n, project) in [(7, "delta"), (31, "omega"), (19, "epsilon"), (5, "sigma")] {
        scope::access(s, project, true);
        items.push(
            json!({"item":n,"goal":opaque(),"project_ref":knowledge::uid(&s.db,project).unwrap(),
            "intent":"execute","constraints":{"work_kind":"read_only"}}),
        );
    }
    items[3]["constraints"]["review"] = json!("before_dispatch");
    let members: Vec<_> = [19, 5, 7, 31]
        .into_iter()
        .map(|n| {
            json!({
                "item":n,"required":true,"deliverable":opaque()
            })
        })
        .collect();
    let mut t = begin_turn(s);
    t["arrangement_format"] = json!(1);
    (
        t,
        json!({"items":items,"arrangement":{"anchor_item":7,"purpose":opaque(),
        "members":members,"joint_checks":[{"inputs":[7,19],"verifier_item":7}]}}),
    )
}

fn approve(s: &mut Store, rec: &Value) -> Value {
    let id: String =
        s.db.query_row(
            "SELECT id FROM chat_requests WHERE state='item_pending' AND body->>'assignment_ref'=?",
            [field(rec, "assignment_ref").unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let req = approval(&requests::get(&s.db, &id).unwrap());
    s.secretary(&req).unwrap();
    assert_eq!(s.secretary(&req).unwrap().value["replay"], true);
    req
}

fn issue_pair(s: &mut Store, receipt: &Value, batch: &Value) -> Vec<Value> {
    phase(s, "send", batch).unwrap();
    let mut choices = decision(batch);
    for choice in choices["items"].as_array_mut().unwrap() {
        choice["recommendation"] = json!("needs_review");
    }
    tool(s, batch, "manager_submit", &choices).unwrap();
    let replay = tool(s, batch, "manager_submit", &choices).unwrap();
    for row in replay["items"].as_array().unwrap() {
        assert_eq!(row["replay"], true);
    }
    for part in batch["tickets"].as_array().unwrap() {
        phase(s, "finish", part).unwrap();
        assert_eq!(phase(s, "finish", part).unwrap()["replay"], true);
    }
    assert_eq!(orders(s), 0);
    // Approve in reverse order, then submit and explicitly accept both roots.
    let second = approve(s, item(receipt, 31));
    assert_eq!(orders(s), 1);
    let first = approve(s, item(receipt, 7));
    assert_eq!(orders(s), 2);
    for _ in 0..2 {
        let job = s.next_work(None).unwrap().value;
        let result = execution::complete(
            s,
            &job,
            json!({"action":"submit","evidence":opaque(),
            "plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]}}),
        );
        assert_eq!(result["state"], "SUBMITTED");
        s.work_request(
            field(&job, "project").unwrap(),
            "0",
            &json!({
            "action":"accept","version":result["version"],"request_id":opaque(),
            "id":job["order_id"],"note":opaque()}),
        )
        .unwrap();
    }
    vec![first, second]
}

fn snapshot(s: &mut Store, receipt: &Value) -> Value {
    let a = item(receipt, 7);
    let mut detail = s
        .secretary(
            &json!({"action":"personal.matter","assignment_ref":a["assignment_ref"],
        "operation_id":a["operation_id"],"revision":1,"include_arrangement":true}),
        )
        .unwrap()
        .value;
    let arrangement = detail
        .as_object_mut()
        .unwrap()
        .remove("arrangement")
        .unwrap();
    assert_eq!(matters::detail(s, a).unwrap(), detail);
    arrangement
}

fn check_effects(s: &Store) {
    assert_eq!(count(s, "SELECT count(*) FROM assignments"), 4);
    assert_eq!(
        count(s, "SELECT count(*) FROM dispatch_sources WHERE sealed=1"),
        1
    );
    assert_eq!(count(s, "SELECT count(*) FROM dispatch_call_items"), 4);
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM arrangement_members WHERE required=1"
        ),
        4
    );
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
        ),
        3
    );
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND state='unknown'"
        ),
        1
    );
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='root'"
        ),
        2
    );
    assert_eq!(orders(s), 2);
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM order_dispatch o JOIN assignments a
        ON a.source_id=o.source AND a.item=o.slot+1 AND a.id=o.constraints_json->>'assignment_ref'
        AND a.bound_uid=o.uid WHERE a.item IN (7,31)"
        ),
        2
    );
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM work_boards b,json_each(b.body,'$.orders') o
        WHERE o.value->>'parent' IS NULL AND o.value->>'state'='ACCEPTED'"
        ),
        2
    );
    verify(s);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

fn page(s: &mut Store) -> Value {
    s.secretary(&json!({"action":"personal.matters"}))
        .unwrap()
        .value
}

fn check_page(s: &mut Store, t: &Value, receipt: &Value, blocked: &str) -> Value {
    let before = s.db.total_changes();
    let home = page(s);
    let proposal = snapshot(s, receipt);
    assert_eq!(s.db.total_changes(), before);
    assert_eq!(
        home["counts"],
        json!({"closed":2,"decision":2,"active":0,"review":0}),
        "{home}"
    );
    assert_eq!(proposal["state"], "proposed");
    assert_eq!(proposal["arrangement_revision"], 1);
    assert_eq!(proposal["members"].as_array().unwrap().len(), 4);
    for n in [7, 31, 19, 5] {
        let original = item(receipt, n);
        let row = item(&home, n);
        assert_eq!(row["origin_turn"], t["request_id"]);
        for key in ["assignment_ref", "operation_id", "revision"] {
            assert_eq!(row[key], original[key]);
        }
        let member = proposal["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["assignment_ref"] == original["assignment_ref"])
            .unwrap();
        assert_eq!(member["required"], true);
        assert_eq!(member["needs_reconciliation"], n == 5);
        assert_eq!(member["state"], row["state"]);
        assert_eq!(member["reason"], row["reason"]);
        if n == 7 || n == 31 {
            assert_eq!(row["state"], "accepted");
            assert!(row["target"]["order_id"].is_string());
        } else {
            assert_eq!(row["lane"], "decision");
            assert!(row["target"].is_null());
        }
    }
    assert_eq!(item(&home, 19)["reason"], blocked);
    home
}

#[derive(PartialEq, Eq)]
enum Change {
    Withdraw,
    Recreate,
    Reauthorize,
}

fn recover(change: Change) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mailbox.sqlite3");
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    let (t, args) = setup(&mut s);
    let (receipt, batch) = ready_pair(&mut s, &t, &args);
    advance(&mut s);
    let approvals = issue_pair(&mut s, &receipt, &batch);
    let last = approve(&mut s, item(&receipt, 5));
    let sent = ticket(&mut s);
    assert_eq!(sent["assignment_ref"], item(&receipt, 5)["assignment_ref"]);
    let replay = register(&mut s, &t, &args, false).unwrap();
    assert_eq!(replay["items"], receipt["items"]);
    assert_eq!(replay["arrangement"], receipt["arrangement"]);
    let mut extra = args["items"][2].clone();
    extra["item"] = json!(99);
    assert_eq!(
        register(&mut s, &t, &extra, true).unwrap_err().code(),
        "assignment_source_sealed"
    );
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":t["request_id"],
        "attempt":t["starts"],"answer":opaque()}),
    )
    .unwrap();
    drop(s);

    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    for _ in 0..2 {
        s.secretary(&json!({"action":"recover_turns"})).unwrap();
        assert!(!advance(&mut s));
        assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
        assert!(phase(&mut s, "send", &sent).is_err());
        for req in approvals.iter().chain([&last]) {
            assert_eq!(s.secretary(req).unwrap().value["replay"], true);
        }
        check_effects(&s);
    }
    let original = check_page(&mut s, &t, &receipt, "manager_scope");
    let epoch = director::appointment(&s.db).unwrap()["epoch"].clone();
    // Even expanding the same manager's scope starts a new term.
    let manager = if change == Change::Recreate {
        "8921"
    } else {
        "8922"
    };
    s.director(
        &json!({"action":"appoint","agent":manager,"scope":"organization",
        "level":2,"epoch":epoch}),
        None,
        None,
    )
    .unwrap();
    assert!(!advance(&mut s));
    let expanded = check_page(&mut s, &t, &receipt, "manager_changed");
    for n in [7, 31] {
        assert_eq!(item(&original, n)["target"], item(&expanded, n)["target"]);
    }
    let mut later = begin_turn(&mut s);
    later["arrangement_format"] = json!(1);
    assert!(continuation::details(&mut s, &later, item(&receipt, 7))["continue_from"].is_null());
    for withdraw in [false, true] {
        assert_eq!(
            edit(&mut s, &later, item(&receipt, 5), withdraw)
                .unwrap_err()
                .code(),
            "assignment_reconcile_required"
        );
    }
    for n in [7, 31] {
        let done = edit(&mut s, &later, item(&receipt, n), false).unwrap();
        assert_eq!(done["state"], "already_issued");
        assert_eq!(done["order_id"], item(&original, n)["target"]["order_id"]);
    }
    check_effects(&s);
    let missing = item(&receipt, 19);
    if change == Change::Recreate {
        // Recreate while the required item is still live. Cancellation cannot
        // mask a lookup that accidentally treats a project name as identity.
        let old = knowledge::uid(&s.db, "epsilon").unwrap();
        scope::access(&mut s, "epsilon", false);
        s.execute_control(ControlCommand::DeleteProject {
            project_name: "epsilon".into(),
            force: true,
        })
        .unwrap();
        manager_routing::direct::add_project(&mut s, "epsilon");
        scope::access(&mut s, "epsilon", true);
        assert_ne!(old, knowledge::uid(&s.db, "epsilon").unwrap());
        assert_eq!(count(&s, "SELECT count(*) FROM assignment_revisions"), 4);
    } else if change == Change::Withdraw {
        let cancelled = edit(&mut s, &later, missing, true).unwrap();
        assert_eq!(cancelled["revision"], 2);
        assert_eq!(cancelled["operation_id"], missing["operation_id"]);
        assert_eq!(count(&s, "SELECT count(*) FROM assignment_revisions"), 5);
    }
    let restricted = json!({"state":"restricted","arrangement_revision":1,"latest_revision":1});
    assert!(!advance(&mut s));
    if change == Change::Reauthorize {
        assert_eq!(
            matters::detail(&mut s, missing).unwrap()["reason"],
            "manager_changed"
        );
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_actions d JOIN assignments a
            ON d.source=a.source_id AND d.slot=a.item-1 WHERE a.item=19"
            ),
            0
        );
    } else {
        assert_eq!(snapshot(&mut s, &receipt), restricted);
        assert!(matters::detail(&mut s, missing).is_err());
    }
    let remaining = page(&mut s);
    assert_eq!(
        remaining["items"].as_array().unwrap().len(),
        if change == Change::Reauthorize { 4 } else { 3 }
    );
    for n in [7, 31] {
        assert_eq!(item(&original, n)["target"], item(&remaining, n)["target"]);
    }
    assert_eq!(item(&remaining, 5)["lane"], "decision");
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
    check_effects(&s);

    // Exact late advice can settle the unknown send. It cannot authorize
    // a dispatch in the new term, even if the manager ID did not change.
    let mut wrong = sent.clone();
    wrong["attempt"] = json!(mint_random_hex(16).unwrap());
    assert!(tool(&mut s, &wrong, "manager_submit", &submit(&wrong)).is_err());
    tool(&mut s, &sent, "manager_submit", &submit(&sent)).unwrap();
    phase(&mut s, "finish", &sent).unwrap();
    assert_eq!(phase(&mut s, "finish", &sent).unwrap()["replay"], true);
    assert!(!advance(&mut s));
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND state='cancelled'"
        ),
        1
    );
    assert_eq!(orders(&s), 2);

    if change != Change::Withdraw {
        // Reusing the display number requires a new authenticated source,
        // a fresh binding and a separate manager consultation.
        let mut fresh = next(&mut s, &later);
        fresh["arrangement_format"] = json!(1);
        assert!(
            continuation::details(&mut s, &fresh, item(&receipt, 7))["continue_from"].is_null()
        );
        let uid = knowledge::uid(&s.db, "epsilon").unwrap();
        let new = register(
            &mut s,
            &fresh,
            &json!({"item":19,"project_ref":uid,"intent":"execute",
            "goal":opaque(),"constraints":{"work_kind":"read_only"}}),
            true,
        )
        .unwrap();
        assert_ne!(new["assignment_ref"], missing["assignment_ref"]);
        assert_ne!(new["operation_id"], missing["operation_id"]);
        assert!(advance(&mut s));
        let new_ticket = ticket(&mut s);
        assert_eq!(new_ticket["assignment_ref"], new["assignment_ref"]);
        assert_eq!(new_ticket["manager"], manager);
        assert_ne!(new_ticket["epoch"], sent["epoch"]);
        if manager != "8921" {
            assert!(tool(&mut s, &new_ticket, "manager_submit", &submit(&new_ticket)).is_err());
        }
        s.secretary(
            &json!({"action":"manager.queue","phase":"tool","actor":manager,
            "ticket":new_ticket,"tool":"manager_submit","args":submit(&new_ticket)}),
        )
        .unwrap();
        phase(&mut s, "finish", &new_ticket).unwrap();
        assert_eq!(orders(&s), 3);
        assert_eq!(
            count(&s, "SELECT count(*) FROM assignments WHERE item=19"),
            2
        );
        assert_eq!(
            count(
                &s,
                "SELECT count(DISTINCT source_id) FROM assignments WHERE item=19"
            ),
            2
        );
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
            ),
            4
        );
        let current = matters::detail(&mut s, &new).unwrap();
        assert_eq!(current["origin_turn"], fresh["request_id"]);
        assert_eq!(current["target"]["instance"], uid);
        if change == Change::Reauthorize {
            relink(&mut s, &receipt, &current);
        }
    }
    if change != Change::Reauthorize {
        assert_eq!(snapshot(&mut s, &receipt), restricted);
    }
    verify(&s);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn coordinated_partial_recovery_cancels_a_required_item_after_manager_replacement() {
    recover(Change::Withdraw);
}

#[test]
fn coordinated_partial_recovery_needs_fresh_authority_for_a_same_name_project() {
    recover(Change::Recreate);
}

#[test]
fn coordinated_partial_recovery_links_a_newly_authorized_item_from_the_original_matter() {
    recover(Change::Reauthorize);
}

// This is a local human edit after the manager has independently issued the
// replacement. It keeps the old manager's frozen item in the original journal.
fn relink(s: &mut Store, receipt: &Value, new: &Value) {
    let old = snapshot(s, receipt);
    let previous = item(receipt, 19);
    let anchor = item(receipt, 7);
    assert_eq!(old["state"], "proposed");
    let mut members = vec![];
    for member in old["members"].as_array().unwrap() {
        assert_eq!(member["needs_reconciliation"], false);
        let current = if member["assignment_ref"] == previous["assignment_ref"] {
            new
        } else {
            member
        };
        members.push(json!({"assignment_ref":current["assignment_ref"],"revision":current["revision"],
            "operation_id":current["operation_id"],"required":member["required"],"deliverable":member["deliverable"]}));
    }
    let check = json!({"inputs":[anchor["assignment_ref"],new["assignment_ref"]],"verifier_ref":anchor["assignment_ref"]});
    let req = json!({"action":"personal.arrangement.save","request_id":mint_random_hex(16).unwrap(),
        "assignment_ref":anchor["assignment_ref"],"revision":anchor["revision"],"operation_id":anchor["operation_id"],
        "expected_revision":old["arrangement_revision"],"purpose":old["purpose"],"members":members,"joint_checks":[check]});
    let save = |s: &mut Store, enabled| {
        let tx = s.db.transaction().unwrap();
        let who = crate::store::work::personal::peer(&tx, &Value::Null).unwrap();
        let saved =
            crate::store::work::assignment::arrangement(&tx, &who.address.identity, &req, enabled)
                .unwrap();
        tx.commit().unwrap();
        saved
    };
    let saved = save(s, true);
    assert_eq!(saved["assignment_ref"], anchor["assignment_ref"]);
    assert_eq!(saved["arrangement_revision"], 2);
    assert_eq!(saved["changes"]["added"], json!([new["assignment_ref"]]));
    assert_eq!(
        saved["changes"]["removed"][0]["assignment_ref"],
        previous["assignment_ref"]
    );
    assert_eq!(saved["joint_checks"], json!([check]));
    let added = saved["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["assignment_ref"] == new["assignment_ref"])
        .unwrap();
    assert_eq!(added["required"], true);
    assert_eq!(added["order_version"], new["target"]["order_version"]);
    assert_eq!(save(s, false), saved);
    assert_eq!(snapshot(s, receipt), saved);
    let history = s
        .secretary(&json!({"action":"personal.arrangement.get",
        "assignment_ref":anchor["assignment_ref"],"operation_id":anchor["operation_id"],
        "revision":anchor["revision"],"arrangement_revision":1}))
        .unwrap()
        .value;
    assert_eq!(history["members"], old["members"]);
    assert_eq!(history["joint_checks"], old["joint_checks"]);
    assert_eq!(history["latest_revision"], 2);
    assert!(!advance(s));
    assert_eq!(phase(s, "pending", &Value::Null).unwrap(), json!([]));
    assert_eq!(orders(s), 3);
    assert_eq!(count(s, "SELECT count(*) FROM arrangement_revisions"), 2);
}
