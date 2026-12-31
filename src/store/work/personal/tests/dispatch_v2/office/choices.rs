use super::*;

#[test]
fn dispatch_v2_office_homonym_choice_on_second_page_pins_one_identity() {
    for repeat_alias in [true, false] {
        let (mut s, t, _) = setup();
        let name = mint_random_hex(7).unwrap();
        for id in 8130..8140 {
            people::insert(&s.db, &id.to_string(), &name).unwrap();
        }
        let mut req = tool(
            &t,
            &json!({"action":"rename","person":name,"name":mint_random_hex(6).unwrap()}),
        );
        req["tool"] = json!("chat_person");
        let q = s.secretary(&req).unwrap().value;
        assert_eq!(q["state"], "needs_input", "{q}");
        let page=s.secretary(&json!({"action":"personal.decide","decision":"answer","id":q["request"],"revision":q["revision"],"choices":[8]})).unwrap().value;
        let job = resume(
            &mut s,
            &t,
            &json!({"request":page["next_id"],"revision":q["revision"]}),
        );
        assert_eq!(job["continuation"]["prior_input"]["person"], "8137");
        let mut answer = tool(&job, &req["args"]);
        answer["tool"] = req["tool"].clone();
        for (k, v) in [("name", "changed"), ("person", "8131"), ("person", "#8138")] {
            let mut wrong = answer.clone();
            wrong["args"][k] = json!(v);
            assert_eq!(
                s.secretary(&wrong).err().unwrap().code(),
                "dispatch_item_changed"
            );
        }
        if !repeat_alias {
            answer["args"]["person"] = json!("#8137");
        }
        let card = s.secretary(&answer).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{card}");
        assert_eq!(card["root_question_id"], q["request"]);
        assert_eq!(card["operation_id"], q["operation_id"]);
        assert_eq!(
            s.secretary(&answer).unwrap().value["request"],
            card["request"]
        );
        assert_eq!(count(&s.db, "dispatch_call_items"), 1);
        do_review(&mut s, &card, Value::Null);
        assert_eq!(
            address::person(&s.db, "8137").unwrap().name,
            req["args"]["name"]
        );
        assert_eq!(address::person(&s.db, "8131").unwrap().name, name);
        database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    }
}

#[test]
fn dispatch_v2_office_shortage_is_only_revised_by_the_chosen_decision() {
    for choice in [1, 2] {
        let (mut s, t, _) = setup();
        models::write_model(&s.db,&json!({"action":"create","request_id":"sample","profile_id":"sample","name":"sample","version":models::version(&s.db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
        let mut req = tool(
            &t,
            &json!({"mode":"transfer","count":4,"project":"delta","harness":"pi"}),
        );
        req["tool"] = json!("chat_staffing");
        req["platform"] = json!({"installed":["pi"],"sources":[]});
        let q = s.secretary(&req).unwrap().value;
        assert_eq!(q["state"], "needs_input", "{q}");
        let decision=s.secretary(&json!({"action":"personal.decide","decision":"answer","id":q["request"],"revision":q["revision"],"choices":[choice]})).unwrap().value;
        if choice == 1 {
            assert_eq!(decision["state"], "denied");
            assert!(decision["resume_id"].is_null());
            assert_eq!(count(&s.db, "personal_turns"), 1);
            continue;
        }
        finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":"R"})).unwrap();
        let job = launch(&s.db, field(&decision, "resume_id").unwrap()).unwrap();
        let mut next = tool(&job, &job["continuation"]["prior_input"]);
        assert_ne!(next["args"]["mode"], "transfer");
        next["tool"] = req["tool"].clone();
        next["platform"] = req["platform"].clone();
        let mut wrong = next.clone();
        wrong["args"]["count"] = json!(5);
        assert!(s.secretary(&wrong).is_err());
        let card = s.secretary(&next).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{card}");
        assert_eq!(card["operation_id"], q["operation_id"]);
        assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    }
}

#[test]
fn dispatch_v2_office_two_recipient_answers_keep_the_first_binding() {
    let (mut s, t, _) = setup();
    let a = mint_random_hex(7).unwrap();
    let b = mint_random_hex(7).unwrap();
    for (id, name) in [("8131", &a), ("8132", &a), ("8133", &b), ("8134", &b)] {
        people::insert(&s.db, id, name).unwrap();
    }
    let mut req = tool(&t, &json!({"to":[a,b],"text":mint_random_hex(9).unwrap()}));
    req["tool"] = json!("chat_message");
    let first = s.secretary(&req).unwrap().value;
    assert_eq!(first["state"], "needs_input", "{first}");
    let one = resume(&mut s, &t, &first);
    let mut answer = tool(&one, &one["continuation"]["prior_input"]);
    answer["tool"] = req["tool"].clone();
    assert_eq!(answer["args"]["to"], json!(["8131", b]));
    let second = s.secretary(&answer).unwrap().value;
    assert_eq!(second["state"], "needs_input", "{second}");
    assert_eq!(second["operation_id"], first["operation_id"]);
    let two = resume(&mut s, &one, &second);
    let mut done = tool(&two, &two["continuation"]["prior_input"]);
    done["tool"] = req["tool"].clone();
    assert_eq!(done["args"]["to"], json!(["8131", "8133"]));
    for (index, other) in [(0, "8132"), (1, "8134")] {
        let mut wrong = done.clone();
        wrong["args"]["to"][index] = json!(other);
        assert_eq!(
            s.secretary(&wrong).err().unwrap().code(),
            "dispatch_item_changed"
        );
    }
    let card = s.secretary(&done).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(card["root_question_id"], first["request"]);
    assert_eq!(card["operation_id"], first["operation_id"]);
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    do_review(&mut s, &card, Value::Null);
}

#[test]
fn dispatch_v2_office_ambiguous_profile_pins_its_revision() {
    for change in [false, true] {
        let (mut s, t, _) = setup();
        let alias = mint_random_hex(6).unwrap();
        for id in ["prof-a", "prof-b"] {
            models::write_model(&s.db,&json!({"action":"create","request_id":id,"profile_id":id,"name":alias,"version":models::version(&s.db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
        }
        let mut req = tool(&t, &json!({"action":"profile_disable","profile":alias}));
        req["tool"] = json!("chat_model_config");
        req["platform"] = json!({"installed":["pi"],"sources":[]});
        let first = s.secretary(&req).unwrap().value;
        assert_eq!(first["state"], "needs_input", "{first}");
        let job = resume(&mut s, &t, &first);
        let mut next = tool(&job, &job["continuation"]["prior_input"]);
        next["tool"] = req["tool"].clone();
        next["platform"] = req["platform"].clone();
        let chosen = field(&next["args"], "profile").unwrap();
        assert_ne!(alias, chosen);
        let mut wrong = next.clone();
        wrong["args"]["profile"] = json!(if chosen == "prof-a" {
            "prof-b"
        } else {
            "prof-a"
        });
        assert_eq!(
            s.secretary(&wrong).err().unwrap().code(),
            "dispatch_item_changed"
        );
        if change {
            models::write_model(&s.db,&json!({"action":"edit","request_id":"rev","revision":1,"profile_id":chosen,"name":alias,"version":models::version(&s.db).unwrap(),"harness":"pi","model":"fixture/new"})).unwrap();
            assert_eq!(
                s.secretary(&next).err().unwrap().code(),
                "stale_model_choice"
            );
        } else {
            let card = s.secretary(&next).unwrap().value;
            assert_eq!(card["state"], "needs_review", "{card}");
        }
    }
}

#[test]
fn reviewed_leave_rechecks_the_appointment_after_the_turn_drops_rename_history() {
    for changed in [false, true] {
        let (mut s, t, _) = setup_v2(true);
        let identity = address::person(&s.db, "8382").unwrap().address.identity;
        let refs = json!({"people":[{"id":"8382","identity":identity,"renamed":true}]});
        let key = field(&t, "request_id").unwrap();
        s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.recent_references',json(?)) WHERE request_id=?",
            params![refs.to_string(),key]).unwrap();
        let mut req = tool(
            &t,
            &json!({"action":"leave","project":"delta","person":identity}),
        );
        req["tool"] = json!("chat_person");
        let card = s.secretary(&req).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{card}");
        let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
        assert_eq!(q["effect"]["reference_diff"]["renamed"], true);
        assert_eq!(q["effect"]["person"]["identity"], identity);
        finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":key,"attempt":t["starts"],
            "answer":mint_random_hex(8).unwrap()}),
        )
        .unwrap();
        assert!(receipt(&s.db, key).unwrap()["recent_references"].is_null());
        assert_eq!(approve_dispatch(&mut s, &card)["state"], "executing");
        if changed {
            s.db.execute("UPDATE work_boards SET body=json_set(body,'$.appointments.8382',?) WHERE project='delta'",
                [mint_random_hex(12).unwrap()]).unwrap();
        }
        let apply = json!({"action":"personal.perform","id":card["request"]});
        let done = s.secretary(&apply).unwrap().value;
        assert_eq!(
            done["state"],
            if changed { "obsolete" } else { "done" },
            "{done}"
        );
        if !changed {
            assert_eq!(s.secretary(&apply).unwrap().value["state"], "done");
        }
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        let b = Board::load(&s.db, &p).unwrap();
        assert_eq!(b.appointments.contains_key("8382"), changed);
        assert_eq!(b.leader.as_deref(), Some("8381"));
        assert_eq!(
            address::person(&s.db, "8382").unwrap().address.identity,
            identity
        );
        assert!(receipt(&s.db, key).unwrap()["recent_references"].is_null());
    }
}
