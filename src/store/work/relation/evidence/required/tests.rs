//! Store protocol only. The controlled clock affects this mailbox thread.
use super::*;
use crate::store::test_clock;
use std::time::Duration;
mod authority;
mod chain;
mod meeting_inputs;
mod snapshot_migration;

const NOW: i64 = 1_800_000_000_000;
const UNTIL: i64 = NOW + 10_000;
const A: &str = "consumer";
const B: &str = "publisher";

fn user(s: &mut Store, project: &str, r: Value) -> Value {
    s.work_request(project, "0", &r).unwrap().value
}

fn board(s: &mut Store) -> Value {
    user(s, A, json!({"action":"list"}))
}

fn write(s: &mut Store, project: &str, mut r: Value) -> Value {
    let list = user(s, project, json!({"action":"list"}));
    r["request_id"] = json!(mint_random_hex(12).unwrap());
    r["version"] = list["version"].clone();
    r["expected_instance"] = list["instance"].clone();
    user(s, project, r)
}

fn run(s: &mut Store, cmd: WorkCommand) -> Value {
    s.work_control(cmd).unwrap().value
}

fn op() -> Value {
    json!({"action":"create","scope":mint_random_hex(8).unwrap(),
        "outcome":mint_random_hex(8).unwrap(),"acceptance":mint_random_hex(8).unwrap()})
}

fn publish(s: &mut Store, relation: &Value, doc: &Value) {
    write(
        s,
        B,
        json!({"action":"relation.publish","relation":relation,
        "id":doc["id"],"revision":doc["revision"],"fields":["title","content"]}),
    );
}

fn adopt(s: &mut Store, relation: &Value, doc: &Value, index: usize) -> Value {
    adopt_for(s, A, relation, doc, index)
}

fn adopt_for(s: &mut Store, project: &str, relation: &Value, doc: &Value, index: usize) -> Value {
    let o = &user(s, project, json!({"action":"list"}))["orders"][index];
    let binding = write(
        s,
        project,
        json!({"action":"relation.adoption.bind","owner":o["owner"],
        "order_id":o["id"],"order_version":o["version"],"source":{"kind":"knowledge",
        "relation":relation,"purpose":"contract","id":doc["id"],"revision":doc["revision"],"fields":["content"]}}),
    );
    let scope = knowledge::uid(&s.db, project).unwrap();
    let review = user(
        s,
        project,
        json!({"action":"relation.input.review","id":binding["id"],
        "expected_instance":scope,"order_id":o["id"]}),
    );
    assert_eq!(review["entry"], json!({"content":doc["entry"]["content"]}));
    assert_eq!(review["step"]["acceptance"], o["acceptance"]);
    assert_eq!(review["source"]["revision"], doc["revision"]);
    assert!(!review
        .to_string()
        .contains(doc["entry"]["title"].as_str().unwrap()));
    json!({"action":"relation.input.set","id":binding["id"],"review_id":review["review_id"],
        "expected_instance":review["expected_instance"],"version":review["version"],
        "order_id":o["id"],"request_id":mint_random_hex(12).unwrap()})
}

fn contract() -> Value {
    json!({"title":mint_random_hex(8).unwrap(),"content":mint_random_hex(16).unwrap(),"kind":"contract",
        "basis":mint_random_hex(8).unwrap(),"source":mint_random_hex(8).unwrap(),
        "modules":["module"],"applies_to":"v1"})
}

fn setup() -> (Store, Value, Value, Value) {
    let mut s = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    let id = "8711";
    s.execute_control(ControlCommand::SpawnAgent {
        id: id.into(),
        name: id.into(),
        token_hash: sha256_hex(id),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    for project in [A, B] {
        s.execute_control(ControlCommand::CreateProject {
            name: project.into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        for r in [
            json!({"action":"enable"}),
            json!({"action":"join","agent":id,"harness":"codex"}),
            json!({"action":"leader","agent":id}),
            json!({"action":"automatic","on":true}),
        ] {
            write(&mut s, project, r);
        }
    }
    let link = write(
        &mut s,
        A,
        json!({"action":"relation.grant","provider":B,"permissions":["contract"],
        "module":"module","applies_to":"v1","expires_ms":UNTIL}),
    )["id"]
        .clone();
    let doc = write(
        &mut s,
        B,
        json!({"action":"knowledge.seed","entry":contract()}),
    );
    publish(&mut s, &link, &doc);
    write(&mut s, A, op());
    let request = adopt(&mut s, &link, &doc, 0);
    (s, link, doc, request)
}

fn status(s: &mut Store, req: &Value) -> Value {
    user(
        s,
        A,
        json!({"action":"relation.input.get","order_id":req["order_id"],"expected_instance":req["expected_instance"]}),
    )
}

fn release(req: &Value) -> Value {
    json!({"action":"relation.input.release","order_id":req["order_id"],"id":req["id"]})
}

fn card(s: &mut Store, req: &Value) -> Value {
    s.secretary(&json!({"action":"work.overview","view":"order","project":A,
        "instance":req["expected_instance"],"order_id":req["order_id"]}))
        .unwrap()
        .value["order"]
        .clone()
}

fn submit() -> Value {
    json!({"action":"submit","evidence":mint_random_hex(8).unwrap()})
}

fn decision(req: &Value, action: &str) -> Value {
    json!({"action":action,"id":req["order_id"],"note":mint_random_hex(8).unwrap()})
}

fn denied(s: &mut Store, mut request: Value) -> String {
    let list = board(s);
    request["version"] = list["version"].clone();
    request["expected_instance"] = list["instance"].clone();
    request["request_id"] = json!(mint_random_hex(12).unwrap());
    s.work_request(A, "0", &request).unwrap_err().code().into()
}

#[test]
fn required_input_preserves_exact_projection_across_claim_and_an_unrelated_change() {
    test_clock::at(NOW, || {
        let (mut s, _, doc, req) = setup();
        assert_eq!(status(&mut s, &req)["state"], "unbound");
        let mut stale = req.clone();
        stale["review_id"] = json!(mint_random_hex(32).unwrap());
        assert_eq!(denied(&mut s, stale), "input_review_changed");
        let receipt = user(&mut s, A, req.clone());
        assert_eq!(receipt["required"], true);
        assert_eq!(user(&mut s, A, req.clone()), receipt);
        let extra = write(&mut s, A, op());
        assert_ne!(extra["id"], req["order_id"]);
        let job = run(&mut s, WorkCommand::Next);
        assert_eq!(job["order_id"], req["order_id"]);
        let id = field(&job, "run").unwrap().to_string();
        let pin: String =
            s.db.query_row(
                "SELECT claim->>'required_input_pin' FROM run_environments WHERE run=?",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pin.len(), 64);
        for value in [
            job.clone(),
            board(&mut s),
            user(&mut s, A, json!({"action":"history"})),
        ] {
            let serialized = value.to_string();
            for private in [&req["id"], &req["review_id"], &doc["entry"]["content"]] {
                assert!(!serialized.contains(private.as_str().unwrap()));
            }
            assert!(!serialized.contains(&pin));
            assert!(!serialized.contains("required_input_pin"));
        }
        assert_eq!(run(&mut s, WorkCommand::Active { run: id.clone() }), true);
        assert_eq!(status(&mut s, &req)["state"], "active");
        let check = user(
            &mut s,
            A,
            json!({"action":"relation.adoption.check","id":req["id"],
            "expected_instance":req["expected_instance"]}),
        );
        assert_eq!(check["entry"]["content"], doc["entry"]["content"]);
        run(
            &mut s,
            WorkCommand::Stage {
                run: id.clone(),
                result: submit(),
            },
        );
        assert_eq!(
            run(&mut s, WorkCommand::Finish { run: id })["state"],
            "SUBMITTED"
        );
        write(&mut s, A, decision(&req, "accept"));
        test_clock::advance(Duration::from_millis(10_000));
        let old = status(&mut s, &req);
        assert_eq!(old["order_state"], "ACCEPTED");
        assert_eq!(old["state"], "requires_review");
        assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], extra["id"]);
    });
}

#[test]
fn required_input_expiry_is_checked_at_claim_use_staged_completion_and_signoff() {
    for phase in 0..4 {
        test_clock::at(NOW, || {
            let (mut s, _, _, req) = setup();
            user(&mut s, A, req.clone());
            test_clock::advance(Duration::from_millis(9_999));
            assert_eq!(status(&mut s, &req)["state"], "active");
            let mut id = String::new();
            if phase > 0 {
                let job = run(&mut s, WorkCommand::Next);
                id = field(&job, "run").unwrap().to_owned();
                if phase >= 2 {
                    run(
                        &mut s,
                        WorkCommand::Stage {
                            run: id.clone(),
                            result: submit(),
                        },
                    );
                }
                if phase == 3 {
                    assert_eq!(
                        run(&mut s, WorkCommand::Finish { run: id.clone() })["state"],
                        "SUBMITTED"
                    );
                }
            }
            assert_eq!(test_clock::advance(Duration::from_millis(1)), UNTIL);
            assert_eq!(status(&mut s, &req)["state"], "requires_review");
            match phase {
                0 => {
                    assert_eq!(board(&mut s)["orders"][0]["state"], "LOCKED");
                    let held = card(&mut s, &req);
                    assert_eq!(held["actor"], "user");
                    assert_eq!(held["next"], BLOCKED);
                    assert_eq!(held["decision"], true);
                    assert!(run(&mut s, WorkCommand::Next).is_null());
                    write(&mut s, A, release(&req));
                    assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
                }
                1 => {
                    assert_eq!(run(&mut s, WorkCommand::Active { run: id.clone() }), false);
                    for cmd in [
                        WorkCommand::Interact {
                            run: id.clone(),
                            actor: "8711".into(),
                            request: json!({"action":"read"}),
                            observed: Value::Null,
                        },
                        WorkCommand::RecallWork {
                            run: id.clone(),
                            candidates: vec![],
                        },
                        WorkCommand::DirectRun {
                            run: id.clone(),
                            actor: "8711".into(),
                            op: "direct".into(),
                            request: json!({"action":"send"}),
                        },
                        WorkCommand::InspectCandidate {
                            run: id.clone(),
                            actor: "8711".into(),
                            order: None,
                            direct: true,
                            opened: None,
                        },
                        WorkCommand::Knowledge {
                            run: id.clone(),
                            actor: "8711".into(),
                            request: json!({"op":"project_kb_search"}),
                        },
                    ] {
                        assert_eq!(s.work_control(cmd).unwrap_err().code(), BLOCKED);
                    }
                    assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
                    write(&mut s, A, decision(&req, "cancel"));
                }
                2 => {
                    let done = run(&mut s, WorkCommand::Finish { run: id });
                    assert_eq!(done["state"], "FAILED");
                    assert_eq!(done["error"], BLOCKED);
                    assert!(board(&mut s)["orders"][0]["result"].is_null());
                    write(&mut s, A, release(&req));
                    write(&mut s, A, decision(&req, "retry"));
                    assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
                }
                _ => {
                    let held = card(&mut s, &req);
                    assert_eq!(held["next"], "rework_required_input");
                    assert_eq!(held["blockers"], json!([BLOCKED]));
                    assert_eq!(denied(&mut s, decision(&req, "accept")), BLOCKED);
                    assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
                    write(&mut s, A, decision(&req, "rework"));
                    assert_eq!(board(&mut s)["orders"][0]["state"], "LOCKED");
                    write(&mut s, A, release(&req));
                }
            }
        });
    }
}

#[test]
fn required_input_revoked_after_sending_preserves_the_unknown_effect_fence() {
    use crate::orchestrator::environment::{AttemptUpdate, RunUpdate};
    test_clock::at(NOW, || {
        let (mut s, link, _, req) = setup();
        user(&mut s, A, req.clone());
        let job = run(&mut s, WorkCommand::Next);
        let id = field(&job, "run").unwrap().to_owned();
        run(
            &mut s,
            WorkCommand::ObserveRun {
                run: id.clone(),
                update: RunUpdate::Attempt(AttemptUpdate::Sending(None)),
            },
        );
        write(&mut s, A, json!({"action":"relation.revoke","id":link}));
        run(
            &mut s,
            WorkCommand::Stage {
                run: id.clone(),
                result: submit(),
            },
        );
        let done = run(&mut s, WorkCommand::Finish { run: id.clone() });
        assert_eq!(done["state"], "WAITING");
        assert_eq!(done["error"], BLOCKED);
        assert_eq!(board(&mut s)["orders"][0]["reconciliation"], id);
        assert_eq!(card(&mut s, &req)["next"], "reconcile");
        assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
        assert!(run(&mut s, WorkCommand::Next).is_null());
        write(
            &mut s,
            A,
            json!({"action":"run.reconcile","id":req["order_id"],
            "run":id,"no_effect":true,"note":mint_random_hex(8).unwrap()}),
        );
        assert!(run(&mut s, WorkCommand::Next).is_null());
        write(&mut s, A, release(&req));
        assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
    });
}

#[test]
fn required_input_replacement_is_explicit_and_old_receipts_do_not_reinstall_it() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, req) = setup();
        let receipt = user(&mut s, A, req.clone());
        let mut next = doc["entry"].clone();
        next["content"] = json!(mint_random_hex(16).unwrap());
        let new = write(
            &mut s,
            B,
            json!({"action":"knowledge.seed","id":doc["id"],"base":1,"entry":next}),
        );
        publish(&mut s, &link, &new);
        assert!(run(&mut s, WorkCommand::Next).is_null());
        assert_eq!(status(&mut s, &req)["id"], req["id"]);
        let mut replace = adopt(&mut s, &link, &new, 0);
        let expected = replace["review_id"].clone();
        replace["review_id"] = req["review_id"].clone();
        assert_eq!(denied(&mut s, replace.clone()), "input_review_changed");
        replace["review_id"] = expected;
        user(&mut s, A, replace.clone());
        assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
        assert_eq!(user(&mut s, A, req), receipt);
        assert_eq!(status(&mut s, &replace)["id"], replace["id"]);
        assert_eq!(status(&mut s, &replace)["state"], "active");
        write(&mut s, A, json!({"action":"relation.revoke","id":link}));
        assert_eq!(status(&mut s, &replace)["state"], "requires_review");
        write(&mut s, A, release(&replace));
        user(&mut s, A, replace.clone());
        assert_eq!(status(&mut s, &replace)["state"], "unbound");
    });
}

#[test]
fn required_input_withdrawal_locks_only_one_consumer_step() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, first) = setup();
        user(&mut s, A, first.clone());
        write(&mut s, A, op());
        let second = adopt(&mut s, &link, &doc, 1);
        let mut crossed = second.clone();
        crossed["order_id"] = first["order_id"].clone();
        assert_eq!(denied(&mut s, crossed), "publication_unavailable");
        user(&mut s, A, second.clone());
        write(
            &mut s,
            A,
            json!({"action":"relation.adoption.cancel","id":first["id"]}),
        );
        assert_eq!(status(&mut s, &first)["state"], "requires_review");
        assert_eq!(status(&mut s, &second)["state"], "active");
        let next = run(&mut s, WorkCommand::Next);
        assert_eq!(next["order_id"], second["order_id"]);
        write(&mut s, A, decision(&first, "cancel"));
        assert_eq!(
            run(
                &mut s,
                WorkCommand::Active {
                    run: field(&next, "run").unwrap().into()
                }
            ),
            true
        );
    });
}

#[test]
fn required_input_local_adoption_status_does_not_visit_upstream_tables() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    test_clock::at(NOW, || {
        let (mut s, _, _, req) = setup();
        user(&mut s, A, req.clone());
        let query = json!({"action":"relation.adoption.status",
            "expected_instance":req["expected_instance"],"id":req["id"]});
        s.db.flush_prepared_statement_cache();
        s.db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "project_exports" | "project_links" | "project_knowledge",
                ..
            }
            | AuthAction::Read {
                table_name: "publication_adoptions",
                column_name: "proof" | "step_digest" | "fields" | "provider" | "link",
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
        assert_eq!(
            s.work_request(A, "8711", &query).unwrap_err().code(),
            "requires_work_project"
        );
        let mut stale = query.clone();
        stale["expected_instance"] = json!(mint_random_hex(16).unwrap());
        assert_eq!(
            s.work_request(A, "0", &stale).unwrap_err().code(),
            "stale_project_instance"
        );
        let mut forged = query.clone();
        forged["provider"] = json!(B);
        assert_eq!(s.work_request(A, "0", &forged).unwrap_err().code(), INVALID);
        let result = run(
            &mut s,
            WorkCommand::User {
                project: A.into(),
                request: query.clone(),
            },
        );
        assert_eq!(result["state"], "recorded");
        assert_eq!(result["order_id"], req["order_id"]);
        test_clock::advance(Duration::from_secs(11));
        assert_eq!(user(&mut s, A, query)["reason"], "expired");
    });
}

#[test]
fn required_input_board_and_claim_verify_metadata_without_reading_published_fields() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    test_clock::at(NOW, || {
        let (mut s, _, _, req) = setup();
        user(&mut s, A, req.clone());
        s.db.flush_prepared_statement_cache();
        s.db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "project_exports",
                column_name: "body",
            }
            | AuthAction::Read {
                table_name: "project_knowledge",
                column_name: "doc",
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
        assert_eq!(status(&mut s, &req)["state"], "active");
        // Claiming also reads the consumer's own project knowledge briefing.
        // The approved upstream export must stay unread throughout the claim.
        s.db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "project_exports",
                column_name: "body",
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
        assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
    });
}

#[test]
fn required_input_restoring_step_text_requires_a_fresh_review() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, req) = setup();
        user(&mut s, A, req.clone());
        let original = board(&mut s)["orders"][0].clone();
        for acceptance in [
            json!(mint_random_hex(8).unwrap()),
            original["acceptance"].clone(),
        ] {
            let mut revise = decision(&req, "revise");
            revise["acceptance"] = acceptance;
            revise["outcome"] = original["outcome"].clone();
            write(&mut s, A, revise);
            assert_eq!(status(&mut s, &req)["state"], "requires_review");
            assert!(run(&mut s, WorkCommand::Next).is_null());
        }
        let check = json!({"action":"relation.adoption.check","id":req["id"],
            "expected_instance":req["expected_instance"]});
        assert_eq!(
            s.work_request(A, "0", &check).unwrap_err().code(),
            "publication_unavailable"
        );
        let fresh = adopt(&mut s, &link, &doc, 0);
        assert_ne!(fresh["id"], req["id"]);
        user(&mut s, A, fresh);
        assert_eq!(status(&mut s, &req)["state"], "active");
        assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
    });
}

#[test]
fn required_input_export_reappearing_cannot_restore_a_revoked_binding() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, req) = setup();
        user(&mut s, A, req.clone());
        s.db.execute("DELETE FROM project_exports", []).unwrap();
        publish(&mut s, &link, &doc);
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        assert!(run(&mut s, WorkCommand::Next).is_null());
    });
}

#[test]
fn required_input_rejects_drift_in_the_selected_projection_or_work_definition() {
    for change in ["projection", "owner", "acceptance"] {
        test_clock::at(NOW, || {
            let (mut s, _, _, req) = setup();
            user(&mut s, A, req.clone());
            match change {
                "projection" => {
                    s.db.execute(
                        "UPDATE project_exports SET body=json_set(body,'$.entry.content',?)",
                        [mint_random_hex(8).unwrap()],
                    )
                    .unwrap();
                }
                "owner" => {
                    s.db.execute(
                        "UPDATE person_profiles SET identity=? WHERE agent='8711'",
                        [mint_random_hex(16).unwrap()],
                    )
                    .unwrap();
                }
                _ => {
                    let mut revise = decision(&req, "revise");
                    revise["acceptance"] = json!(mint_random_hex(8).unwrap());
                    revise["outcome"] = board(&mut s)["orders"][0]["outcome"].clone();
                    write(&mut s, A, revise);
                }
            }
            assert_eq!(status(&mut s, &req)["state"], "requires_review", "{change}");
            assert!(run(&mut s, WorkCommand::Next).is_null());
        });
    }
}
