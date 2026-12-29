use super::*;
use crate::store::dispatch::{Action, Item};

#[test]
fn m76_structured_routing_is_bound_to_item_and_living_grant() {
    let mut s = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let uid = knowledge::uid(&s.db, &p.name).unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":p.name,"instance":uid,"enabled":true}),
    )
    .unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    let tx = s.db.transaction().unwrap();
    let db = &*tx;
    let to = peer(db, &Value::Null).unwrap().address;
    let data = mint_random_hex(16).unwrap();
    let t = json!({"to":to,"dispatch_protocol":2,"session":"s","source":"local_human_composer",
        "reply_protocol":1,"business_reads":true,"model":{"origin":"secretary","fingerprint":"f"},"text":data});
    db.execute(
        "INSERT INTO chat_sessions VALUES(?,'s','f')",
        [&to.identity],
    )
    .unwrap();
    db.execute(
        "INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms)
        VALUES(?,'r','x','done',?,1,1)",
        params![to.identity, t.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
        VALUES('c','s','r','chat_goal','local','{}','{}',1)",
        [],
    )
    .unwrap();
    let src = crate::store::dispatch::Source {
        issuer: "0",
        device: "local",
        request: "r",
        audience: &to.identity,
        session: "s",
        original: &data,
    }
    .record(db)
    .unwrap();
    db.execute("UPDATE dispatch_sources SET sealed=1 WHERE id=?", [&src])
        .unwrap();
    let b = Board::default();
    let route = |root| access(db, &uid, &p, root, &b).unwrap();
    for (slot, quiet) in [(0_i64, true), (1, false)] {
        let root = format!("q{slot}");
        let op = format!("op{slot}");
        let limits = json!({"dispatch_protocol":2,"project":p.name,"manager_version":v,"policy_version":v,
                          "create":{"project_ref":uid,"item":slot+1,"no_reply":quiet}});
        db.execute(
            "INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,call_id)
            VALUES(?,2,'root',?,?,'c')",
            params![src, slot + 1, op],
        )
        .unwrap();
        db.execute(
            "INSERT INTO dispatch_items(source,slot,uid,evidence,constraints_json)
            VALUES(?,?,?,?,?)",
            params![src, slot, uid, op, limits.to_string()],
        )
        .unwrap();
        let item = Item {
            uid: &uid,
            source: &src,
            slot: slot as u64,
        };
        item.reserve(db, Action::Root, &op, &op).unwrap();
        item.complete(db, Action::Root, &op, &json!({"goal":root}))
            .unwrap();
        assert!(
            access(db, &uid, &p, &root, &b).unwrap()
                == Some(if quiet {
                    Route::LocalOnly
                } else {
                    Route::Secretary
                })
        );
    }
    db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert!(route("q0").is_none() && route("q1").is_none());
    // A paired request has no permission to be sent to the secretary's model.
    let input = json!({"_device":"d","expected_instance":uid,"project":p.name,
                    "action":"work.submit","request_id":"r"})
    .to_string();
    db.execute(
        "UPDATE dispatch_sources SET device='d',session=?1,audience=?1,original=?2",
        params![uid, input],
    )
    .unwrap();
    db.execute(
        "UPDATE dispatch_call_items SET call_id=NULL,api_ref=operation_id",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO secretary_requests VALUES('op0','k',?,?,1)",
        params![
            input,
            json!({"dispatch_protocol":2,"source_id":src}).to_string()
        ],
    )
    .unwrap();
    db.execute("INSERT INTO conversation_devices VALUES('d','test',?,'test','[\"read\",\"delivery_read\"]',?)",
        params![uid,now_ms()+60000]).unwrap();
    assert!(route("q0") == Some(Route::LocalOnly));
    assert!(route("q1").is_none());
    db.execute(
        "UPDATE conversation_devices SET permissions='[\"read\"]'",
        [],
    )
    .unwrap();
    assert!(route("q0").is_none());
}
