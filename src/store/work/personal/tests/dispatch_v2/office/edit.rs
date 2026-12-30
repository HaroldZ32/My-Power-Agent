use super::*;

#[test]
fn dispatch_v2_office_edit_supersedes_exactly_one_review_and_restarts() {
    for after_question in [false, true] {
        let (mut s, t, spec) = setup();
        let turn = if after_question {
            let question = ask(&mut s, &t);
            resume(&mut s, &t, &question)
        } else {
            t.clone()
        };
        let mut proposal = tool(
            &turn,
            &json!({"action":"set","project":"delta","enabled":false}),
        );
        proposal["tool"] = json!("chat_briefing");
        let first = s.secretary(&proposal).unwrap().value;
        let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
        assert_eq!(first["state"], "needs_review");
        finish(&s.db,&json!({"request_id":turn["request_id"],"attempt":turn["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
        let mut edit = json!({"action":"personal.decide","decision":"edit","id":q["id"],"revision":q["revision"],"text":mint_random_hex(8).unwrap()});
        assert_eq!(s.secretary(&edit).err().unwrap().code(), "stale_review");
        edit["review_id"] = json!(mint_random_hex(8).unwrap());
        assert_eq!(s.secretary(&edit).err().unwrap().code(), "stale_review");
        edit["review_id"] = q["review_id"].clone();
        let revised = s.secretary(&edit).unwrap().value;
        assert_eq!(revised["state"], "superseded");
        assert_eq!(
            s.secretary(&edit).unwrap().value["resume_id"],
            revised["resume_id"]
        );
        let obsolete = json!({"action":"personal.decide","decision":"approve","id":q["id"],"revision":q["revision"],"review_id":q["review_id"]});
        assert!(s.secretary(&obsolete).is_err());
        recover(&s.db).unwrap();
        let jobs = requests::items::unsent(&s.db).unwrap();
        assert_eq!(jobs[0]["request_id"], revised["resume_id"]);
        assert_eq!(requests::items::unsent(&s.db).unwrap(), json!([]));
        let job = launch(&s.db, field(&revised, "resume_id").unwrap()).unwrap();
        assert_eq!(job["continuation"]["change"], edit["text"]);
        assert_eq!(job["continuation"]["prior_input"], proposal["args"]);
        assert!(s.secretary(&tool(&job, &spec)).is_err());
        let job = if after_question {
            let more = ask(&mut s, &job);
            let next = resume(&mut s, &job, &more);
            assert_eq!(next["root_question_id"], first["root_question_id"]);
            assert_eq!(next["operation_id"], first["operation_id"]);
            assert_eq!(next["continuation"]["prior_input"], proposal["args"]);
            assert_eq!(next["continuation"]["change"], edit["text"]);
            assert_eq!(next["continuation"]["resume_tool"], proposal["tool"]);
            assert!(s.secretary(&tool(&next, &spec)).is_err());
            next
        } else {
            job
        };
        let mut next = tool(&job, &proposal["args"]);
        next["tool"] = proposal["tool"].clone();
        next["args"]["enabled"] = json!(true);
        let mut wrong = next.clone();
        wrong["args"]["item"] = json!(2);
        assert!(s.secretary(&wrong).is_err());
        let card = s.secretary(&next).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{card}");
        for key in ["root_question_id", "operation_id", "item"] {
            assert_eq!(card[key], first[key]);
        }
        let q2 = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
        assert_ne!(q["review_id"], q2["review_id"]);
        assert_eq!(q2["replaces"], q["id"]);
        assert_eq!(
            s.secretary(&next).unwrap().value["request"],
            card["request"]
        );
        assert_eq!(count(&s.db, "dispatch_call_items"), 1);
        do_review(&mut s, &card, Value::Null);
        assert_eq!(
            s.secretary(&json!({"action":"briefing.settings","project":"delta"}))
                .unwrap()
                .value["enabled"],
            true
        );
    }
}

#[test]
fn dispatch_v2_office_edit_uses_replaced_sources_only_for_the_edited_plan() {
    let mut s = store();
    let mut user = message(&s.db, "edit-import");
    user["dispatch_protocol"] = json!(2);
    user["text"] = json!(mint_random_hex(12).unwrap());
    user["local_sources"] = json!(["/tmp/initial"]);
    s.secretary(&user).unwrap();
    let turn = launch(&s.db, "edit-import").unwrap();
    let mut proposal = tool(&turn, &json!({"project":"portal"}));
    proposal["tool"] = json!("chat_import");
    let inspect = |s: &mut Store, call: &Value, location: &str| {
        let target = s.secretary(call).unwrap().value["local_inspection"].clone();
        assert_eq!(target["location"], location);
        let mut inspected = call.clone();
        inspected["platform"] = json!({"inspection":{"request":target,"source":{"kind":"directory","digest":"fixture","location":location}}});
        s.secretary(&inspected).unwrap().value
    };
    let first = inspect(&mut s, &proposal, "/tmp/initial");
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    let edit = json!({"action":"personal.decide","decision":"edit","id":q["id"],"revision":q["revision"],"review_id":q["review_id"],
        "text":mint_random_hex(12).unwrap(),"local_sources":["/tmp/replacement","/tmp/alternate"]});
    let update = s.secretary(&edit).unwrap().value;
    let mut sibling = proposal.clone();
    sibling["args"]["item"] = json!(2);
    assert_eq!(
        s.secretary(&sibling).unwrap().value["local_inspection"]["location"],
        "/tmp/initial"
    );
    finish(&s.db,&json!({"request_id":turn["request_id"],"attempt":turn["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    let job = launch(&s.db, field(&update, "resume_id").unwrap()).unwrap();
    assert_eq!(job["local_sources"], edit["local_sources"]);
    assert!(!job["continuation"].to_string().contains("/tmp/"));
    let mut request = tool(&job, &proposal["args"]);
    request["tool"] = proposal["tool"].clone();
    let choose = s.secretary(&request).unwrap().value;
    assert_eq!(choose["state"], "needs_input", "{choose}");
    let chosen = resume(&mut s, &job, &choose);
    assert_eq!(chosen["local_sources"], edit["local_sources"]);
    assert!(!chosen["continuation"].to_string().contains("/tmp/"));
    let mut next = tool(&chosen, &proposal["args"]);
    next["tool"] = proposal["tool"].clone();
    next["args"]["source"] = json!(1);
    let card = inspect(&mut s, &next, "/tmp/replacement");
    assert_eq!(card["state"], "needs_review");
    assert_eq!(card["operation_id"], first["operation_id"]);
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    s.secretary(&json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":"approve","review_id":q["review_id"]})).unwrap();
    let out = s
        .secretary(&json!({"action":"personal.perform","id":q["id"],"resume":true}))
        .unwrap()
        .value;
    assert_eq!(
        out["local_inspection"]["location"], "/tmp/replacement",
        "{out}"
    );
}
