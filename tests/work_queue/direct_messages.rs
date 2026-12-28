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

fn permission(s: &mut Store, to: &Value, from: &Value, project: &str) -> Value {
    let pre = dm(
        s,
        "0",
        json!({"action":"policy.preview","to":to,"from":from,"project":project}),
    )
    .unwrap();
    json!({"action":"policy.set","scope":pre["scope"],"version":pre["version"],"to":to,"from":from,
        "project":project,"request_id":mint_random_hex(16).unwrap()})
}

#[test]
fn historical_grants_and_their_exact_receipts_cannot_authorize_a_new_reply() {
    for old_remaining in [0, 1] {
        let f = Fixture::new();
        let mut s = f.open();
        let to = person(&mut s, "2");
        let from = person(&mut s, "0");
        let mut old = permission(&mut s, &to, &from, "demo");
        old["budget"] = json!(1);
        old["version"] = json!(6);
        let response =
            json!({"status":"enabled","version":7,"remaining":1,"request_id":old["request_id"]});
        f.db()
            .execute(
                "INSERT INTO direct_permissions VALUES(?1,'2',7,'{}',?2,9223372036854775807,0)",
                params![to["identity"].as_str(), old_remaining],
            )
            .unwrap();
        f.db()
            .execute(
                "INSERT INTO direct_receipts VALUES(?1,?2,?3,?4)",
                params![
                    from["identity"].as_str(),
                    old["request_id"].as_str(),
                    sha256_hex(&old.to_string()),
                    response.to_string()
                ],
            )
            .unwrap();
        assert_eq!(dm(&mut s, "0", old.clone()).unwrap(), response);
        old["budget"] = json!(2);
        assert!(dm(&mut s, "0", old).is_err());
        let send = |k: &str| json!({"action":"send","to":[to],"text":k,"request_id":k});
        dm(&mut s, "0", send("waiting")).unwrap();
        assert!(internal(&mut s, W::Next).is_null());
        let new = permission(&mut s, &to, &from, "demo");
        assert_eq!(new["version"], 8);
        let mut stale = new.clone();
        stale["version"] = json!(7);
        assert_eq!(
            dm(&mut s, "0", stale).unwrap_err().code(),
            "stale_dialogue_policy"
        );
        assert_eq!(dm(&mut s, "0", new).unwrap()["version"], 9);
        assert!(internal(&mut s, W::Next).is_null());
        dm(&mut s, "0", send("authorized")).unwrap();
        assert_eq!(internal(&mut s, W::Next)["dialogue"]["text"], "authorized");
        assert_eq!(
            f.db()
                .query_row("SELECT budget FROM direct_permissions", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            old_remaining
        );
    }
}

#[test]
fn private_replies_follow_the_sender_without_starting_work_or_an_answer_loop() {
    let f = Fixture::new();
    let mut s = f.open();
    let a = person(&mut s, "2");
    let b = person(&mut s, "3");
    let send = |k: &str| json!({"action":"send","to":[a],"text":"not authority","request_id":k});
    dm(&mut s, "3", send("unauthorized")).unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    let enable = permission(&mut s, &a, &b, "demo");
    assert!(dm(&mut s, "3", enable.clone()).is_err());
    let mut old = enable.clone();
    old["budget"] = json!(1);
    assert_eq!(
        dm(&mut s, "0", old).unwrap_err().code(),
        "upgrade_client_direct_reply_scope"
    );
    let enabled = dm(&mut s, "0", enable.clone()).unwrap();
    assert!(enabled["deadline_ms"].is_null() && enabled.get("remaining").is_none());
    assert!(internal(&mut s, W::Next).is_null());
    let reverse = permission(&mut s, &b, &a, "demo");
    dm(&mut s, "0", reverse).unwrap();
    dm(&mut s, "0", send("another-sender")).unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    let sent = dm(&mut s, "3", send("yes")).unwrap();
    let notice = s.execute("2", &json!({"op":"whoami"})).unwrap().0;
    assert_eq!(notice["direct_unread"], 3);
    assert!(!notice.to_string().contains("not authority"));
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    let job = internal(&mut s, W::Next);
    assert_eq!(job["dialogue"]["text"], "not authority");
    assert!(job["board"].is_null() && job["order"].is_null());
    let run = job["run"].as_str().unwrap().to_owned();
    assert_eq!(internal(&mut s, W::Active { run: run.clone() }), true);
    assert!(internal(&mut s, W::Next).is_null());
    assert!(s
        .execute_control(ControlCommand::Work(W::Stage {
            run: run.clone(),
            result: goal()
        }))
        .is_err());
    let reply = W::DirectFinish {
        run: run.clone(),
        result: json!({"action":"reply","text":"hello"}),
    };
    let done = internal(&mut s, reply.clone());
    assert_eq!(done["thread_id"], sent["thread_id"]);
    assert_eq!(done["turn"], "replied");
    assert!(s.execute_control(ControlCommand::Work(reply)).is_err());
    assert_eq!(unread(&mut s, "3"), 1);
    assert_eq!(unread(&mut s, "2"), 2);
    assert_eq!(dm(&mut s, "0", enable).unwrap(), enabled);
    internal(&mut s, W::DirectStopped { run });
    assert!(internal(&mut s, W::Next).is_null());
    for n in 0..12 {
        let text = format!("ordinary-{n}");
        let mut req = send(&text);
        req["text"] = json!(text);
        let sent = dm(&mut s, "3", req.clone()).unwrap();
        assert_eq!(dm(&mut s, "3", req).unwrap(), sent);
    }
    for n in 0..12 {
        let job = internal(&mut s, W::Next);
        assert_eq!(job["dialogue"]["text"], format!("ordinary-{n}"));
        assert!(job["deadline_ms"].is_null() && job.get("timeout_seconds").is_none());
        let run = job["run"].as_str().unwrap().to_owned();
        let done = internal(
            &mut s,
            W::DirectFinish {
                run: run.clone(),
                result: json!({"action":"reply","text":"hello"}),
            },
        );
        assert_eq!(done["turn"], "replied");
        internal(&mut s, W::DirectStopped { run });
    }
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(unread(&mut s, "3"), 13);
    assert_eq!(unread(&mut s, "2"), 2);
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM work_runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn revoke_expiry_read_or_interruption_preserves_unanswered_mail_and_prevents_relaunch() {
    let f = Fixture::new();
    let mut s = f.open();
    let to = person(&mut s, "1");
    let from = person(&mut s, "0");
    for how in ["revoke", "expire", "read", "restart", "invalid"] {
        let mut req = permission(&mut s, &to, &from, "demo");
        if how == "expire" {
            req["seconds"] = json!(7200);
        }
        let state = dm(&mut s, "0", req).unwrap();
        let sent = dm(
            &mut s,
            "0",
            json!({"action":"send","to":[to],"text":"no work","request_id":how}),
        )
        .unwrap();
        let job = internal(&mut s, W::Next);
        let run = job["run"].as_str().unwrap().to_owned();
        match how {
            "revoke" => {
                dm(&mut s,"0",json!({"action":"policy.revoke","to":to,"version":state["version"],"request_id":"off"})).unwrap();
            }
            "expire" => {
                f.db()
                    .execute("UPDATE direct_reply_scopes SET deadline=1", [])
                    .unwrap();
            }
            "read" => {
                dm(
                    &mut s,
                    "1",
                    json!({"action":"ack","message_id":sent["message_id"],"request_id":"read"}),
                )
                .unwrap();
            }
            "restart" => {
                drop(s);
                s = f.open();
                internal(&mut s, W::Recover);
            }
            _ => {}
        }
        let result = if how == "invalid" {
            goal()
        } else {
            json!({"action":"reply","text":"late"})
        };
        let end = s.execute_control(ControlCommand::Work(W::DirectFinish {
            run: run.clone(),
            result,
        }));
        if how != "restart" {
            assert_ne!(end.unwrap().value["turn"], "replied");
            internal(&mut s, W::DirectStopped { run });
        }
        assert!(internal(&mut s, W::Next).is_null());
    }
    assert_eq!(unread(&mut s, "1"), 4);
    assert_eq!(unread(&mut s, "0"), 0);
}

#[test]
fn active_run_only_sees_its_own_mail_and_idle_replies_wait_until_after_work() {
    let f = Fixture::new();
    let mut s = f.open();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    automatic(&mut s, "other");
    write(&mut s, "other", goal());
    let job = internal(&mut s, W::Next);
    let to = person(&mut s, "1");
    let from = person(&mut s, "0");
    let enable = permission(&mut s, &to, &from, "other");
    dm(&mut s, "0", enable).unwrap();
    dm(
        &mut s,
        "0",
        json!({"action":"send","to":[to],"text":"working","request_id":"one"}),
    )
    .unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    let runmail = |actor: &str, op: &str, request: Value| W::DirectRun {
        run: job["run"].as_str().unwrap().into(),
        actor: actor.into(),
        op: op.into(),
        request,
    };
    assert!(s
        .execute_control(ControlCommand::Work(runmail("2", "contacts", json!({}))))
        .is_err());
    assert_eq!(internal(&mut s, runmail("1", "notice", json!({}))), 1);
    let mail = internal(
        &mut s,
        runmail("1", "direct", json!({"action":"list","unread":true})),
    );
    assert_eq!(mail["items"][0]["text"], "working");
    complete(&mut s, &job, json!({"action":"wait","note":"question"}));
    assert!(s
        .execute_control(ControlCommand::Work(runmail(
            "1",
            "direct",
            json!({"action":"inbox"})
        )))
        .is_err());
    assert_eq!(internal(&mut s, W::Next)["dialogue"]["text"], "working");
}

#[test]
fn private_acknowledgement_wakes_only_the_original_sender_once() {
    let f = Fixture::new();
    let mut s = f.open();
    let a = person(&mut s, "2");
    let other = person(&mut s, "3");
    let sent = dm(
        &mut s,
        "0",
        json!({"action":"send","to":[a,other],"request_id":"message","text":"private"}),
    )
    .unwrap();
    let request = |key: &str| json!({"op":"direct","request":{"action":"ack","message_id":sent["message_id"],"request_id":key}});
    let (receipt, wake, events) = s.execute_with_events("2", &request("read")).unwrap();
    assert!(events.is_empty());
    assert_eq!(wake, Some((Wake::Direct, vec!["0".to_owned()])));
    for key in ["read", "read-again"] {
        let (again, wake, events) = s.execute_with_events("2", &request(key)).unwrap();
        assert_eq!(again["read_ms"], receipt["read_ms"]);
        assert!(wake.is_none() && events.is_empty());
    }
}

#[test]
fn resident_running_order_defers_an_idle_reply_without_advancing_the_cursor() {
    let f = Fixture::new();
    let mut s = f.open();
    let a = person(&mut s, "2");
    let b = person(&mut s, "3");
    let permit = permission(&mut s, &a, &b, "demo");
    dm(&mut s, "0", permit).unwrap();
    let g = write(&mut s, "demo", goal());
    let mcp = |q: Value| json!({"op":"project_plan","action":"work","request":q});
    let child = s
        .execute(
            "1",
            &mcp(json!({"action":"create","owner":"2","parent":g["id"],
      "outcome":"change","scope":"child","acceptance":"test","request_id":"delegate","version":1})),
        )
        .unwrap()
        .0;
    s.execute(
        "2",
        &mcp(json!({"action":"start","id":child["id"],"version":2,"request_id":"start"})),
    )
    .unwrap();
    dm(
        &mut s,
        "3",
        json!({"action":"send","to":[a],"text":"later","request_id":"incoming"}),
    )
    .unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(
        f.db()
            .query_row("SELECT through_seq FROM direct_reply_scopes", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    s.execute("2",&mcp(json!({"action":"submit","id":child["id"],"version":3,"request_id":"done","evidence":"checked"}))).unwrap();
    assert_eq!(internal(&mut s, W::Next)["dialogue"]["text"], "later");
}

#[test]
fn private_reply_is_delivered_but_the_owner_is_reserved_until_host_exit() {
    for engineering in [true, false] {
        let f = Fixture::new();
        let mut s = f.open();
        f.db().execute("DELETE FROM project_members", []).unwrap();
        automatic(&mut s, "other");
        let to = person(&mut s, "1");
        let from = person(&mut s, "0");
        let policy = permission(&mut s, &to, &from, "other");
        dm(&mut s, "0", policy).unwrap();
        for id in ["first", "second"] {
            dm(
                &mut s,
                "0",
                json!({"action":"send","to":[to],"text":id,"request_id":id}),
            )
            .unwrap();
        }
        let first = internal(&mut s, W::Next);
        let run = first["run"].as_str().unwrap().to_owned();
        assert_eq!(first["dialogue"]["text"], "first");
        internal(
            &mut s,
            W::DirectStarted {
                run: run.clone(),
                group: 4096,
            },
        );
        assert!(s
            .execute_control(ControlCommand::Work(W::DirectStopped { run: run.clone() }))
            .is_err());
        internal(
            &mut s,
            W::DirectFinish {
                run: run.clone(),
                result: json!({"action":"reply","text":"one"}),
            },
        );
        assert_eq!(unread(&mut s, "0"), 1);
        assert_eq!(unread(&mut s, "1"), 1);
        assert_eq!(internal(&mut s, W::Active { run: run.clone() }), false);
        if engineering {
            write(&mut s, "other", goal());
        }
        // No second slot can use the owner during a slow or failed stop.
        assert!(internal(&mut s, W::Next).is_null());
        if !engineering {
            drop(s);
            s = f.open();
            let pending = internal(&mut s, W::Recover);
            assert_eq!(pending[0]["dialogue_group"], 4096);
            assert_eq!(pending[0]["run"], run);
            assert!(internal(&mut s, W::Next).is_null());
        }
        internal(&mut s, W::DirectStopped { run: run.clone() });
        assert_eq!(unread(&mut s, "0"), 1);
        let next = internal(&mut s, W::Next);
        assert_eq!(next["owner"], "1");
        if engineering {
            assert!(next["order"].is_object());
        } else {
            assert_eq!(next["dialogue"]["text"], "second");
        }
        assert!(s
            .execute_control(ControlCommand::Work(W::DirectStopped { run }))
            .is_err());
    }
}
