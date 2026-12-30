//! Queue fixtures use an actual linked decision and inject the versioned
//! draft at the boundary where the staffing editor would persist it.
use super::*;

#[test]
fn personal_control_resume_draft_goes_to_tail_and_keeps_progress_and_identity() {
    let (mut s, t, spec) = setup();
    let mut call = tool(
        &t,
        &json!({"action":"set","project":"delta","enabled":false}),
    );
    call["tool"] = json!("chat_briefing");
    let first = s.secretary(&call).unwrap().value;
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":1,"answer":mint_random_hex(8).unwrap()})).unwrap();
    let edit = json!({"action":"personal.decide","decision":"edit","id":q["id"],"revision":q["revision"],"review_id":q["review_id"],"text":mint_random_hex(8).unwrap()});
    let id = s.secretary(&edit).unwrap().value["resume_id"].clone();
    let key = id.as_str().unwrap();
    let operation = q["operation_id"].as_str().unwrap();
    s.db.execute("INSERT INTO staffing_drafts(draft_ref,draft_revision,source_id,op_kind,item,identity,session,audience,parent_turn,instance,operation_id,root_question_id,format,phase,seats,selections,patch_digest,created_ms)
        SELECT 'D',1,m.source_id,'chat_staffing:hire',m.item,?1,?2,'human:0',?3,?4,?5,?6,'staffing.seats.v1','blocked',?7,'{}','digest',?8 FROM dispatch_call_items m WHERE operation_id=?5",
        params![t["to"]["identity"].as_str(),t["session"].as_str(),t["request_id"].as_str(),spec["project_ref"].as_str(),operation,
            q["root_question_id"].as_str(),json!([{"name":"N","runtime":{"model":"M","private":"hidden"}}]).to_string(),now_ms()]).unwrap();
    s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.draft_ref','D','$.draft_revision',1,'$.progress.write_rejections',2) WHERE request_id=?",[key]).unwrap();
    let first = launch(&s.db, key).unwrap();
    recovery::dispatch(&s.db, &json!({"request_id":key,"attempt":first["starts"]})).unwrap();
    let activity = |s: &Store| list(&s.db, &json!({})).unwrap()["activity"].clone();
    let current = &activity(&s)[0];
    let stop = json!({"action":"personal.control","action_kind":"stop","activity_ref":current["activity_ref"],"version":current["version"],"request_id":mint_random_hex(16).unwrap()});
    s.secretary(&stop).unwrap();
    finish(&s.db,&json!({"action":"personal.finish","request_id":id,"attempt":1,"reason":"service_interrupted"})).unwrap();
    let draft = &activity(&s)[0];
    assert_eq!(draft["actions"], json!(["resume_draft"]));
    assert_eq!(draft["seats"][0]["model"], "M");
    assert!(!draft.to_string().contains("hidden"));
    for key in ["a", "b"] {
        let mut next = message(&s.db, key);
        next["dispatch_protocol"] = json!(2);
        next["text"] = json!(mint_random_hex(16).unwrap());
        s.secretary(&next).unwrap();
    }
    let resume = json!({"action":"personal.control","action_kind":"resume_draft","activity_ref":draft["activity_ref"],"version":draft["version"],
        "request_id":mint_random_hex(16).unwrap(),"draft_ref":"D","draft_revision":1});
    let received = s.secretary(&resume).unwrap().value;
    assert_eq!(received["state"], "queued");
    assert_eq!(received["_resume"]["request_id"], id);
    assert_eq!(received["_resume"]["resume_decision_id"], q["id"]);
    assert_eq!(received["_resume"]["progress"]["write_rejections"], 2);
    assert_eq!(
        received["_resume"]["prior_attempts"][0]["dispatch"]["phase"],
        "sent"
    );
    assert_eq!(
        received["_resume"]["round"],
        first["round"].as_u64().unwrap() + 1
    );
    assert_eq!(
        s.secretary(&resume).unwrap().value["control_id"],
        received["control_id"]
    );
    let queue = activity(&s);
    assert_eq!(queue[0]["parent_turn"], "a");
    assert_eq!(queue[1]["parent_turn"], "b");
    assert_eq!(queue[2]["activity_ref"], draft["activity_ref"]);
    assert!(!ready(&s.db, key).unwrap());

    // This resume still has starts=1 and no dispatch. Both recovery
    // modes must retain its explicit rearm and position behind a and b.
    requests::items::recover(&s.db, false).unwrap();
    assert_eq!(requests::items::unsent(&s.db).unwrap()[0]["request_id"], id);
    requests::items::recover(&s.db, true).unwrap();
    let tasks = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(tasks["jobs"][0]["turn"]["request_id"], id);
    assert!(!ready(&s.db, key).unwrap());
    for other in ["a", "b"] {
        let launched = launch(&s.db, other).unwrap();
        finish(&s.db,&json!({"request_id":other,"attempt":launched["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    }
    let rerun = launch(&s.db, key).unwrap();
    assert_eq!(rerun["starts"], 2);
    assert!(receipt(&s.db, key).unwrap()["resume_rearmed"].is_null());
    let response = mint_random_hex(16).unwrap();
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":key,"attempt":2,"answer":response}),
    )
    .unwrap();
    let after = receipt(&s.db, field(&t, "request_id").unwrap()).unwrap();
    let followups = after["followups"].as_array().unwrap();
    assert_eq!(followups.len(), 1);
    assert_eq!(followups[0]["request"], q["id"]);
    assert_eq!(followups[0]["answer"], response);
    assert!(followups[0]["reason"].is_null());
    assert!(receipt(&s.db, key).unwrap()["prior_attempts"][0]["reason"].is_string());
}
