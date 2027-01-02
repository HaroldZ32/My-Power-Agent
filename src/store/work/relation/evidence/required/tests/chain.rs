//! This clock affects only synchronous operations on the test Store thread.
//! Revisit a project through a different revision and order. That is not a
//! cycle in the graph of actual uses.
use super::*;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

fn approve(item: &Value) -> Value {
    json!({"action":"knowledge.approve","id":item["id"],"revision":item["revision"],
        "note":mint_random_hex(8).unwrap()})
}

#[test]
fn required_input_chain_honors_the_earliest_expiry_without_a_wake_or_reload() {
    test_clock::at(NOW, || {
        let (mut s, _, _, first) = setup();
        user(&mut s, A, first.clone());
        let job = run(&mut s, WorkCommand::Next);
        let id = field(&job, "run").unwrap().to_owned();
        let mut result = submit();
        result["knowledge"] = json!([{"entry":contract()},{"entry":contract()}]);
        run(
            &mut s,
            WorkCommand::Stage {
                run: id.clone(),
                result,
            },
        );
        assert_eq!(
            run(&mut s, WorkCommand::Finish { run: id })["state"],
            "SUBMITTED"
        );
        write(&mut s, A, decision(&first, "accept"));
        let pending = user(
            &mut s,
            A,
            json!({"action":"knowledge.search","state":"PENDING"}),
        );
        let doc = write(&mut s, A, approve(&pending["items"][0]));
        let grant = json!({"action":"relation.grant","provider":A,"permissions":["contract"],
            "module":"module","applies_to":"v1","expires_ms":UNTIL+60_000});
        let link = write(&mut s, B, grant.clone());
        let mut publish = json!({"action":"relation.publish","relation":link["id"],
            "id":doc["id"],"revision":doc["revision"],"fields":["content"]});
        write(&mut s, A, publish.clone());
        write(&mut s, B, op());
        let second = adopt_for(&mut s, B, &link["id"], &doc, 0);
        user(&mut s, B, second.clone());
        publish["relation"] = write(&mut s, B, grant)["id"].clone();
        let get = json!({"action":"relation.input.get","expected_instance":second["expected_instance"],
            "order_id":second["order_id"]});
        // Even the nested validity checks must not load either projection.
        s.db.flush_prepared_statement_cache();
        s.db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "project_exports",
                column_name: "body",
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
        let project = Store::query_project(&s.db, B).unwrap().unwrap();
        let loaded = Board::load(&s.db, &project).unwrap();
        let step = &loaded.orders[loaded.index(field(&second, "order_id").unwrap()).unwrap()];
        assert_eq!(user(&mut s, B, get.clone())["state"], "active");
        let wakes = s.observe_home().unwrap();
        test_clock::advance(Duration::from_millis(9_999));
        assert!(!loaded.input_blocked(step));
        assert_eq!(test_clock::advance(Duration::from_millis(1)), UNTIL);
        assert!(loaded.input_blocked(step));
        assert!(wakes.take_adoption_wakes(&s).unwrap().is_empty());
        assert!(run(&mut s, WorkCommand::Next).is_null());
        assert_eq!(user(&mut s, B, get)["state"], "requires_review");
        assert_eq!(status(&mut s, &first)["order_state"], "ACCEPTED");
        assert_eq!(denied(&mut s, publish), BLOCKED);
        assert_eq!(denied(&mut s, approve(&pending["items"][1])), BLOCKED);
    });
}
