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
