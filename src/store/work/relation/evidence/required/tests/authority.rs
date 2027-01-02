use super::*;

#[test]
fn required_input_returning_leader_needs_a_new_review() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, req) = setup();
        let receipt = user(&mut s, A, req.clone());
        let agent = "8712";
        s.execute_control(ControlCommand::SpawnAgent {
            id: agent.into(),
            name: agent.into(),
            token_hash: sha256_hex(agent),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        write(
            &mut s,
            A,
            json!({"action":"join","agent":agent,"harness":"codex"}),
        );
        assert_eq!(status(&mut s, &req)["state"], "active");
        for leader in [agent, "8711"] {
            write(&mut s, A, json!({"action":"leader","agent":leader}));
            assert_eq!(board(&mut s)["orders"][0]["owner"], leader);
            assert_eq!(status(&mut s, &req)["state"], "requires_review");
            assert!(run(&mut s, WorkCommand::Next).is_null());
        }
        assert_eq!(user(&mut s, A, req.clone()), receipt);
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        let fresh = adopt(&mut s, &link, &doc, 0);
        user(&mut s, A, fresh);
        assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
    });
}

#[test]
fn required_input_identity_loss_fences_both_preview_and_existing_review() {
    for installed in [false, true] {
        test_clock::at(NOW, || {
            let (mut s, _, _, req) = setup();
            if installed {
                user(&mut s, A, req.clone());
            }
            let identity: String =
                s.db.query_row(
                    "SELECT identity FROM person_profiles WHERE agent='8711'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            s.db.execute(
                "UPDATE person_profiles SET identity=? WHERE agent='8711'",
                [mint_random_hex(16).unwrap()],
            )
            .unwrap();
            let preview = json!({"action":"relation.input.review","order_id":req["order_id"],
                "id":req["id"],"expected_instance":req["expected_instance"]});
            assert_eq!(
                s.work_request(A, "0", &preview).unwrap_err().code(),
                "publication_unavailable"
            );
            assert_eq!(denied(&mut s, req.clone()), "publication_unavailable");
            if !installed {
                assert_eq!(status(&mut s, &req)["state"], "unbound");
                return;
            }
            assert_eq!(status(&mut s, &req)["state"], "requires_review");
            write(&mut s, A, json!({"action":"priority","priority":7}));
            s.db.execute(
                "UPDATE person_profiles SET identity=? WHERE agent='8711'",
                [&identity],
            )
            .unwrap();
            assert_eq!(board(&mut s)["orders"][0]["owner_verified"], true);
            assert_eq!(status(&mut s, &req)["state"], "requires_review");
            assert!(run(&mut s, WorkCommand::Next).is_null());
            write(&mut s, A, release(&req));
            assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
        });
    }
}

// Model an existing project grant independently from the order's own paths.
fn grant(s: &Store, paths: &[&str]) {
    s.db.execute(
        "UPDATE secretary_service SET policy=json_set(policy,'$.snapshots.consumer',json(?))",
        [json!({"digest":"a".repeat(64),"write_paths":paths}).to_string()],
    )
    .unwrap();
}

fn scoped_order(s: &mut Store, link: &Value, doc: &Value) -> Value {
    grant(s, &["src"]);
    let mut create = op();
    create["write_paths"] = json!(["src/lib"]);
    write(s, A, create);
    assert_eq!(board(s)["orders"][1]["bound_to_policy"], true);
    let req = adopt(s, link, doc, 1);
    user(s, A, req.clone());
    req
}

#[test]
fn required_input_write_grant_loss_prevents_signoff_even_after_restoration() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, first) = setup();
        write(&mut s, A, decision(&first, "cancel"));
        let req = scoped_order(&mut s, &link, &doc);
        let job = run(&mut s, WorkCommand::Next);
        assert_eq!(job["order_id"], req["order_id"]);
        let id = field(&job, "run").unwrap().to_owned();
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
        assert_eq!(status(&mut s, &req)["state"], "active");
        grant(&s, &["other"]);
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        assert_eq!(denied(&mut s, decision(&req, "accept")), BLOCKED);
        write(&mut s, A, json!({"action":"priority","priority":7}));
        grant(&s, &["src"]);
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        assert_eq!(denied(&mut s, decision(&req, "accept")), BLOCKED);
        write(&mut s, A, decision(&req, "rework"));
        assert!(run(&mut s, WorkCommand::Next).is_null());
    });
}

#[test]
fn required_input_policy_change_retires_only_orders_that_lost_permission() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, first) = setup();
        user(&mut s, A, first.clone());
        let req = scoped_order(&mut s, &link, &doc);
        grant(&s, &["src/lib"]);
        for on in [false, true] {
            write(&mut s, A, json!({"action":"automatic","on":on}));
            assert_eq!(status(&mut s, &req)["state"], "active");
        }
        // Restore immediately, with no intervening work request or board save.
        s.secretary(&json!({"action":"configure","version":0,"policy":{},"sources":{}}))
            .unwrap();
        grant(&s, &["src"]);
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        assert_eq!(status(&mut s, &first)["state"], "active");
        assert_eq!(
            run(&mut s, WorkCommand::Next)["order_id"],
            first["order_id"]
        );
    });
}
