use super::*;

fn contacts(s: &mut Store, request: Value) -> Value {
    internal(s, W::Contacts { request })
}

fn agent(r: Value) -> Value {
    json!({"op":"contacts","request":r})
}

#[test]
fn contacts_disambiguate_names_and_recheck_personal_and_service_addresses() {
    let f = Fixture::new();
    let mut s = f.open();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "7".into(),
        name: "Agent 2".into(),
        token_hash: sha256_hex("7"),
        credentials_path: "/private".into(),
    })
    .unwrap();
    let all = contacts(&mut s, json!({}));
    assert_eq!(all["me"]["address"]["id"], "0");
    assert_eq!(all["contacts"][0]["address"]["role"], "human");
    assert!(!all.to_string().contains("/private"));
    assert!(!all.to_string().contains("demo"));
    let first = contacts(&mut s, json!({"name":"Ａgent  2","limit":1}));
    assert_eq!(first["status"], "ambiguous");
    assert_eq!(first["next"], "2");
    let last = contacts(&mut s, json!({"name":"agent 2","cursor":first["next"]}));
    assert_eq!(last["status"], "ambiguous");
    assert_eq!(last["contacts"][0]["address"]["id"], "7");
    let sec = contacts(&mut s, json!({"role":"secretary"}))["contacts"][0].clone();
    assert!(!["0", "1", "2", "3", "7"].contains(&sec["address"]["id"].as_str().unwrap()));
    drop(s);
    s = f.open();
    let dir = s
        .execute("3", &agent(json!({"role":"secretary"})))
        .unwrap()
        .0;
    assert_eq!(dir["contacts"][0], sec);
    assert_eq!(dir["me"]["address"]["id"], "3");
    assert!(s.execute("3", &agent(json!({"agent_id":"0"}))).is_err());
    assert!(s.execute("3", &agent(json!({"role":"manager"}))).is_err());
    let manager = |epoch| {
        direct(json!({"action":"appoint","agent":"7","projects":["demo"],
        "epoch":epoch,"level":1,"expires_ms":4102444800000i64}))
    };
    internal(&mut s, manager(0));
    let binding = contacts(&mut s, json!({"role":"manager"}))["contacts"][0]["address"].clone();
    assert_eq!(binding["id"], "7");
    internal(&mut s, manager(1));
    assert_eq!(
        s.execute("3", &agent(json!({"address":binding})))
            .unwrap_err()
            .code(),
        "contact_changed"
    );
    let personal = first["contacts"][0]["address"].clone();
    f.db()
        .execute(
            "UPDATE person_profiles SET identity='different' WHERE agent='2'",
            [],
        )
        .unwrap();
    assert_eq!(
        s.execute("3", &agent(json!({"address":personal})))
            .unwrap_err()
            .code(),
        "contact_changed"
    );
}

#[test]
fn contacts_bind_leader_to_a_project_appointment_without_leaking_another_team() {
    let f = Fixture::new();
    let mut s = f.open();
    let query = json!({"role":"leader","project":"demo"});
    let old = s.execute("2", &agent(query.clone())).unwrap().0["contacts"][0]["address"].clone();
    assert_eq!(old["id"], "1");
    s.execute_control(ControlCommand::SpawnAgent {
        id: "8".into(),
        name: "elsewhere".into(),
        credentials_path: "/private".into(),
        token_hash: sha256_hex("8"),
    })
    .unwrap();
    assert_eq!(
        s.execute("8", &agent(query.clone())).unwrap_err().code(),
        "leader_not_available"
    );
    for id in ["3", "1"] {
        s.execute_control(ControlCommand::SetProjectLeader {
            project_name: "demo".into(),
            agent_id: id.into(),
        })
        .unwrap();
        assert!(s.execute("2", &agent(json!({"address":old}))).is_err());
        assert_eq!(
            contacts(&mut s, query.clone())["contacts"][0]["address"]["id"],
            id
        );
    }
    f.db().execute("DELETE FROM project_members", []).unwrap();
    automatic(&mut s, "team");
    let query = json!({"role":"leader","project":"team"});
    let new = contacts(&mut s, query)["contacts"][0]["address"].clone();
    assert_ne!(old["term"], new["term"]);
    assert!(!new["instance"].is_null());
    write(&mut s, "team", json!({"action":"leader","agent":"2"}));
    assert!(s.execute("1", &agent(json!({"address":new}))).is_err());
}
