use super::*;
use agent_channel::store::{Error, Wake};
fn address(s: &mut Store, request: Value) -> Value {
    internal(s, W::Contacts { request })["contacts"][0]["address"].clone()
}
fn person(s: &mut Store, id: &str) -> Value {
    address(s, json!({"id":id}))
}
fn dm(s: &mut Store, actor: &str, r: Value) -> Result<Value, Error> {
    if actor == "0" {
        let out = s.execute_control(ControlCommand::Work(W::Direct { request: r }))?;
        assert!(out.events.is_empty());
        Ok(out.value)
    } else {
        let (v, _, events) = s.execute_with_events(actor, &json!({"op":"direct","request":r}))?;
        assert!(events.is_empty());
        Ok(v)
    }
}
fn unread(s: &mut Store, id: &str) -> Value {
    dm(s, id, json!({"action":"inbox"})).unwrap()["pending"].clone()
}

#[test]
fn private_mail_is_atomic_retryable_and_invisible_to_every_project_feed() {
    let f = Fixture::new();
    let mut s = f.open();
    let human = person(&mut s, "0");
    let leader = address(&mut s, json!({"role":"leader","project":"demo"}));
    let other = person(&mut s, "3");
    let sender = person(&mut s, "2");
    let sec = address(&mut s, json!({"role":"secretary"}));
    let request =
        json!({"action":"send","to":[human,leader],"text":"private marker","request_id":"once"});
    let db = f.db();
    let activity = || {
        [
            "messages",
            "submissions",
            "secretary_messages",
            "secretary_events",
            "work_runs",
            "work_log",
        ]
        .map(|t| {
            db.query_row(&format!("SELECT count(*) FROM {t}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        })
    };
    let baseline = activity();
    db.execute_batch("CREATE TRIGGER fail_fanout BEFORE INSERT ON direct_parties
     WHEN (SELECT count(*) FROM direct_parties WHERE seq=new.seq)=2 BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert!(dm(&mut s, "2", request.clone()).is_err());
    db.execute("DROP TRIGGER fail_fanout", []).unwrap();
    assert_eq!(unread(&mut s, "0"), 0);
    assert_eq!(unread(&mut s, "1"), 0);
    let mut stale = request.clone();
    stale["to"][1]["term"] = json!("stale");
    assert_eq!(
        dm(&mut s, "2", stale).unwrap_err().code(),
        "contact_changed"
    );
    let (receipt, wake, events) = s
        .execute_with_events("2", &json!({"op":"direct","request":request}))
        .unwrap();
    assert_eq!(
        wake,
        Some((Wake::Direct, vec!["0".to_string(), "1".to_string()]))
    );
    assert!(events.is_empty());
    assert_eq!(receipt["status"], "delivered");
    assert!(!receipt.to_string().contains("private marker"));
    drop(s);
    let mut s = f.open();
    let (retry, wake) = s
        .execute("2", &json!({"op":"direct","request":request}))
        .unwrap();
    assert_eq!(retry, receipt);
    assert!(wake.is_none());
    let mut changed = request.clone();
    changed["text"] = json!("different");
    assert_eq!(
        dm(&mut s, "2", changed).unwrap_err().code(),
        "request_id_conflict"
    );
    let get = json!({"action":"get","message_id":receipt["message_id"]});
    let ack = json!({"action":"ack","message_id":receipt["message_id"],"request_id":"read"});
    for actor in ["3", sec["id"].as_str().unwrap()] {
        assert_eq!(
            dm(&mut s, actor, get.clone()).unwrap_err().code(),
            "direct_message_not_found"
        );
        assert!(dm(&mut s, actor, ack.clone()).is_err());
    }
    assert!(dm(&mut s, "2", ack.clone()).is_err());
    assert_eq!(
        dm(&mut s, "0", get.clone()).unwrap()["text"],
        "private marker"
    );
    assert_eq!(unread(&mut s, "0"), 1);
    let read = dm(&mut s, "0", ack.clone()).unwrap();
    assert_eq!(dm(&mut s, "0", ack).unwrap(), read);
    assert_eq!(unread(&mut s, "0"), 0);
    assert_eq!(unread(&mut s, "1"), 1);
    assert_eq!(
        dm(&mut s, "2", get.clone()).unwrap()["to"][0]["read_ms"],
        read["read_ms"]
    );
    let mut reply = json!({"action":"send","to":[sender,other],"text":"follow-up","reply_to":receipt["message_id"],"request_id":"answer"});
    assert_eq!(
        dm(&mut s, "0", reply.clone()).unwrap_err().code(),
        "direct_audience_changed"
    );
    reply["to"][1] = leader.clone();
    let sent = dm(&mut s, "0", reply).unwrap();
    assert_eq!(sent["thread_id"], receipt["thread_id"]);
    let page = dm(
        &mut s,
        "2",
        json!({"action":"list","thread_id":receipt["thread_id"],"limit":1}),
    )
    .unwrap();
    let rest = dm(
        &mut s,
        "2",
        json!({"action":"list","thread_id":receipt["thread_id"],"after":page["next"]}),
    )
    .unwrap();
    assert_eq!(rest["items"][0]["text"], "follow-up");
    assert_eq!(activity(), baseline);
    assert_eq!(
        s.execute("1", &json!({"op":"inbox"})).unwrap().0["pending"],
        0
    );
    db.execute(
        "UPDATE person_profiles SET identity='replacement' WHERE agent='1'",
        [],
    )
    .unwrap();
    assert_eq!(unread(&mut s, "1"), 0);
    assert!(dm(&mut s, "1", get).is_err());
    assert!(dm(
        &mut s,
        "0",
        json!({"action":"send","to":[leader],"request_id":"new","text":"no"})
    )
    .is_err());
}

#[test]
fn all_roles_can_reply_without_inheriting_a_role_or_project_permission() {
    let f = Fixture::new();
    let mut s = f.open();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "6".into(),
        name: "manager".into(),
        token_hash: sha256_hex("6"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    internal(
        &mut s,
        direct(
            json!({"action":"appoint","agent":"6","projects":["demo"],"level":1,"expires_ms":4102444800000i64,"epoch":0}),
        ),
    );
    let people = [
        person(&mut s, "0"),
        address(&mut s, json!({"role":"secretary"})),
        address(&mut s, json!({"role":"manager"})),
        address(&mut s, json!({"role":"leader","project":"demo"})),
        person(&mut s, "2"),
    ];
    for (i, from) in people.iter().enumerate() {
        for (j, to) in people.iter().enumerate() {
            if i == j {
                continue;
            }
            let a = from["id"].as_str().unwrap();
            let b = to["id"].as_str().unwrap();
            let to = if from["role"] == "secretary" && to["role"] == "leader" {
                // A directory entry grants a contact, not the right to resolve another team's leadership.
                assert_eq!(dm(&mut s,a,json!({"action":"send","request_id":"no-authority","to":[to],"text":"private"})).unwrap_err().code(),"leader_not_available");
                person(&mut s, b)
            } else {
                to.clone()
            };
            let first=dm(&mut s,a,json!({"action":"send","request_id":format!("a-{i}-{j}"),"to":[to],"text":"private"})).unwrap();
            let message = dm(
                &mut s,
                b,
                json!({"action":"get","message_id":first["message_id"]}),
            )
            .unwrap();
            assert_eq!(message["from"]["address"]["id"], a);
            let reply=dm(&mut s,b,json!({"action":"send","request_id":format!("b-{i}-{j}"),"reply_to":first["message_id"],
                "to":[message["from"]["address"]],"text":"reply"})).unwrap();
            assert_eq!(
                dm(
                    &mut s,
                    a,
                    json!({"action":"get","message_id":reply["message_id"]})
                )
                .unwrap()["text"],
                "reply"
            );
        }
    }
    let old = people[2].clone();
    internal(
        &mut s,
        direct(
            json!({"action":"appoint","agent":"6","projects":["demo"],"level":1,"expires_ms":4102444800000i64,"epoch":1}),
        ),
    );
    assert_eq!(
        dm(
            &mut s,
            "0",
            json!({"action":"send","to":[old],"text":"new","request_id":"changed"})
        )
        .unwrap_err()
        .code(),
        "contact_changed"
    );
    assert!(dm(&mut s, "2", json!({"action":"list","agent_id":"0"})).is_err());
}

#[test]
fn cross_project_reference_is_resolved_again_for_each_reader() {
    let f = Fixture::new();
    let mut s = f.open();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    automatic(&mut s, "private");
    let goal = write(
        &mut s,
        "private",
        json!({"action":"create","outcome":"HIDDEN requirement","scope":"secret","acceptance":"proof"}),
    );
    let board = user(&mut s, "private", json!({"action":"list"}));
    let source = json!({"project":"private","instance":board["instance"],"order_id":goal["id"],"version":board["orders"][0]["version"]});
    let to = [person(&mut s, "1"), person(&mut s, "3")];
    let send = json!({"action":"send","request_id":"x","text":"public question","to":to,"reference":source});
    let receipt = dm(&mut s, "0", send).unwrap();
    let get = json!({"action":"get","message_id":receipt["message_id"]});
    assert_eq!(
        dm(&mut s, "1", get.clone()).unwrap()["reference"]["outcome"],
        "HIDDEN requirement"
    );
    let outside = dm(&mut s, "3", get.clone()).unwrap();
    assert_eq!(outside["text"], "public question");
    assert_eq!(outside["reference"], json!({"unavailable":true}));
    assert!(!outside.to_string().contains("HIDDEN"));
    write(&mut s, "private", json!({"action":"leader","agent":"2"}));
    assert_eq!(
        dm(&mut s, "1", get).unwrap()["reference"],
        json!({"unavailable":true})
    );
}
