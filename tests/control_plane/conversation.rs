use super::*;
#[path = "conversation/retries.rs"]
mod retries;

#[tokio::test]
async fn restricted_device_cannot_inherit_conversation_access() {
    let ws = TempWorkspace::new("scope");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    local
        .create_project("demo", &ws.repo_dir("demo"), false)
        .await
        .unwrap();
    let old = local
        .director(json!({"action":"pair","project":"demo","label":"legacy"}))
        .await
        .unwrap();
    let url = format!("{}/api/v1/conversation", daemon.http_url);
    let http = reqwest::Client::new();
    let caps = json!({"action":"capabilities","project":"demo"});
    let admin = http
        .post(&url)
        .bearer_auth(&daemon.token)
        .json(&caps)
        .send()
        .await
        .unwrap();
    assert_eq!(admin.status(), 200);
    let allowed: Value = admin.json().await.unwrap();
    assert!(allowed["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("conversation.v1")));
    let legacy = http
        .post(&url)
        .bearer_auth(old["token"].as_str().unwrap())
        .json(&caps)
        .send()
        .await
        .unwrap();
    assert_eq!(legacy.status(), 401);
    assert_eq!(
        http.post(&url).json(&caps).send().await.unwrap().status(),
        401
    );
    assert_eq!(
        http.post(&url)
            .bearer_auth(&daemon.token)
            .json(&json!({"action":"advance","step":"forged"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}

fn device(daemon: &HttpDaemonProcess, pair: &Value) -> AdminClient {
    AdminClient::connect_http(
        &daemon.http_url,
        Some(pair["token"].as_str().unwrap().to_owned()),
    )
    .unwrap()
}

async fn record(
    stream: &mut agent_channel::admin_client::ProjectEventStream,
) -> Option<ProjectEvent> {
    tokio::time::timeout(Duration::from_secs(6), stream.next_event())
        .await
        .expect("stream timeout")
        .unwrap()
}

// Simulate pre-upgrade decisions without asking the current server to
// derive a business operation from prose.
fn legacy_pending(ws: &TempWorkspace, project: &str, key: &str, agent: Option<&str>) -> Value {
    use rusqlite::{params, Connection};
    let db = Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    let (uid,version,board)=db.query_row("SELECT uid,version,coalesce((SELECT body->>'version' FROM work_boards WHERE project=?1),0) FROM project_instances,secretary_service WHERE project=?1",[project],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?))).unwrap();
    let mut plan = json!({"project":project,"instance":uid,"version":version,"expected_version":board,"status":"confirm",
        "operation_id":key,"request_id":key,"steps":[],"pending":[{"action":"automatic","on":true,"idempotency_key":key}]});
    if let Some(id) = agent {
        let identity: String = db
            .query_row(
                "SELECT identity FROM person_profiles WHERE agent=?",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        plan["pending"][0] = json!({"action":"team","idempotency_key":key});
        plan["personnel_changes"] = json!([{"project":project,"id":id,"agent":id,"from":null,"to":"leader","before":null,
            "after":{"id":id,"identity":identity,"role":"leader"}}]);
    }
    let input =
        json!({"action":"send","request_id":key,"project":project,"use_host":false,"text":key});
    db.execute(
        "INSERT INTO secretary_requests VALUES(?1,?1,?2,?3,0)",
        params![key, input.to_string(), plan.to_string()],
    )
    .unwrap();
    plan
}

fn appointment_confirmation(project: &str, pending: &Value) -> Value {
    assert_eq!(pending["status"], "confirm");
    assert_eq!(pending["personnel_changes"][0]["to"], "leader");
    json!({"action":"confirm","project":project,"approve":true,
        "operation_id":pending["operation_id"],"version":pending["version"]})
}

async fn approve_appointment(local: &AdminClient, project: &str, pending: &Value) -> Value {
    let decision = appointment_confirmation(project, pending);
    let (one, retry) = tokio::join!(
        local.conversation(decision.clone()),
        local.conversation(decision)
    );
    let one = one.unwrap();
    assert_eq!(one, retry.unwrap());
    assert_eq!(one["status"], "done");
    one
}

#[tokio::test]
async fn two_transports_share_history_decisions_and_revocation() {
    let ws = TempWorkspace::new("talk");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let daemon = start();
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("app");
    local.create_project("app", &root, false).await.unwrap();
    local
        .create_project("other", &ws.repo_dir("other"), false)
        .await
        .unwrap();
    local.spawn_orchestrator_agent("11", "seat").await.unwrap();
    local
        .secretary(
            json!({"action":"configure","version":0,"policy":{"roots":{"app":root},
        "team":[{"agent":"11","harness":"pi"}],"allow":["team","automatic","create"]}}),
        )
        .await
        .unwrap();
    let pair=local.conversation(json!({"action":"pair","project":"app","label":"mobile","permissions":["read","chat","confirm","create","track","cancel"]})).await.unwrap();
    let phone = device(&daemon, &pair);
    let readonly = local
        .conversation(
            json!({"action":"pair","project":"app","label":"viewer","permissions":["read"]}),
        )
        .await
        .unwrap();
    let guest = device(&daemon, &readonly);
    let list = local
        .conversation(json!({"action":"devices","project":"app"}))
        .await
        .unwrap();
    assert_eq!(list["devices"].as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains(pair["token"].as_str().unwrap()));
    let mut stream = phone.subscribe_conversation(Some("app"), 0).await.unwrap();
    let mut terminal = local.subscribe_conversation(Some("app"), 0).await.unwrap();
    assert!(guest.subscribe_conversation(None, 0).await.is_err());
    assert!(guest
        .subscribe_conversation(Some("other"), 0)
        .await
        .is_err());
    assert!(phone
        .director(json!({"action":"inbox","project":"app"}))
        .await
        .is_err());
    assert!(phone.secretary(json!({"action":"status"})).await.is_err());
    for req in [
        json!({"action":"messages"}),
        json!({"action":"messages","project":"other"}),
        json!({"action":"devices","project":"app"}),
        json!({"action":"chat","project":"app","text":"run","use_host":true,"request_id":"ask"}),
    ] {
        assert!(phone.conversation(req).await.unwrap_err().contains("403"));
    }
    let other = local
        .conversation(
            json!({"action":"track","project":"other","request_id":"private","text":"other-only"}),
        )
        .await
        .unwrap();
    assert!(phone.conversation(json!({"action":"cancel","request_id":"scope","project":"app","matter_id":other["matter_id"],"revision":1})).await.is_err());
    local.secretary(json!({"action":"remember","request_id":"note","text":"local-only","project":"app","kind":"preference"})).await.unwrap();
    local
        .secretary(
            json!({"action":"chat","request_id":"secret","text":"local-only","project":"app"}),
        )
        .await
        .unwrap();
    let cx = phone
        .conversation(json!({"action":"context","project":"app"}))
        .await
        .unwrap();
    assert!(!cx.to_string().contains("local-only"));
    for action in ["send", "preview"] {
        let err = phone
            .conversation(
                json!({"action":action,"project":"app","request_id":"take","text":"opaque"}),
            )
            .await
            .unwrap_err();
        assert!(err.contains("structured_action_required"), "{err}");
    }
    let message = local
        .conversation(
            json!({"action":"chat","project":"app","request_id":"message","text":"opaque"}),
        )
        .await
        .unwrap();
    let team = legacy_pending(&ws, "app", "take", Some("11"));
    let appointment = appointment_confirmation("app", &team);
    assert!(phone.conversation(appointment.clone()).await.is_err());
    let hired = approve_appointment(&local, "app", &team).await;
    assert_eq!(hired["operation_id"], team["operation_id"]);
    assert!(phone.conversation(appointment).await.is_err());
    assert_eq!(message["message_id"], message["cursor"]);
    let one = record(&mut stream).await.unwrap();
    assert_eq!(one.kind, "user");
    assert_eq!(one.seq, message["message_id"].as_u64().unwrap());
    let mut local_message = record(&mut terminal).await.unwrap().payload;
    assert_eq!(
        local_message["body"]
            .as_object_mut()
            .unwrap()
            .remove("_shared"),
        Some(json!(true))
    );
    assert_eq!(local_message, one.payload);
    drop(stream);
    drop(terminal);
    let replay = json!({"action":"messages","project":"app","after":one.seq});
    let page = phone.conversation(replay.clone()).await.unwrap();
    assert!(page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["instance"] == pair["instance"]));
    let msg = json!({"action":"follow_up","project":"app","request_id":"same","reply_to":one.seq,"text":"下一步呢？"});
    assert!(guest.conversation(msg.clone()).await.is_err());
    let confirmed = phone.conversation(msg.clone()).await.unwrap();
    assert_eq!(confirmed["request_id"], "same");
    assert_eq!(confirmed, phone.conversation(msg).await.unwrap());
    for i in 0..7 {
        local
            .conversation(json!({"action":"chat","project":"app","text":"newer",
            "request_id":format!("newer-{i}")}))
            .await
            .unwrap();
    }
    let quote = phone
        .conversation(json!({"action":"context","project":"app",
        "reply_to":one.seq,"budget":2048}))
        .await
        .unwrap();
    assert_eq!(quote["quoted"]["message_id"], one.seq);
    assert_eq!(quote["quoted"]["text"], "opaque");
    assert!(quote.to_string().len() <= 2048);
    assert!(phone
        .conversation(json!({"action":"context","project":"app",
        "reply_to":other["message_id"]}))
        .await
        .is_err());
    assert!(phone.conversation(json!({"action":"follow_up","project":"app","request_id":"x","reply_to":other["message_id"],"text":"hello"})).await.is_err());
    let bad = phone
        .conversation(json!({"action":"messages","project":"app","after":99_999_999}))
        .await
        .unwrap_err();
    assert!(bad.contains("409"));
    let ask = legacy_pending(&ws, "app", "schedule", None);
    let mut confirm = json!({"action":"confirm","project":"app","approve":true,"operation_id":ask["operation_id"],"version":ask["version"]});
    assert!(guest.conversation(confirm.clone()).await.is_err());
    let wrong = json!({"action":"confirm","project":"other","approve":true,"operation_id":ask["operation_id"],"version":ask["version"]});
    assert!(local.conversation(wrong).await.is_err());
    let (a, b) = tokio::join!(
        local.conversation(confirm.clone()),
        phone.conversation(confirm.clone())
    );
    let a = a.unwrap();
    assert_eq!(a, b.unwrap());
    assert_eq!(a["status"], "done");
    assert_eq!(a["steps"].as_array().unwrap().len(), 1);
    confirm["approve"] = json!(false);
    assert!(phone
        .conversation(confirm)
        .await
        .unwrap_err()
        .contains("409"));
    let read = json!({"action":"messages","project":"app","after":0});
    let all = phone.conversation(read.clone()).await.unwrap();
    assert!(!all.to_string().contains("local-only") && !all.to_string().contains("other-only"));
    assert_eq!(
        all["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["kind"] == "decision")
            .count(),
        2
    );
    drop(daemon);
    let daemon = start();
    let phone = device(&daemon, &pair);
    assert_eq!(phone.conversation(read.clone()).await.unwrap(), all);
    let mut stream = phone
        .subscribe_conversation(Some("app"), all["cursor"].as_u64().unwrap())
        .await
        .unwrap();
    let q = local
        .conversation(json!({"action":"chat","request_id":"same","project":"app","text":"opaque"}))
        .await
        .unwrap();
    assert_ne!(q["operation_id"], confirmed["operation_id"]);
    assert_eq!(
        record(&mut stream).await.unwrap().seq,
        q["message_id"].as_u64().unwrap()
    );
    assert_eq!(record(&mut stream).await.unwrap().kind, "reply");
    local
        .conversation(json!({"action":"unpair","project":"app","device_id":pair["device_id"]}))
        .await
        .unwrap();
    assert!(record(&mut stream).await.is_none());
    assert!(phone.conversation(read).await.unwrap_err().contains("401"));
    assert!(phone.subscribe_conversation(Some("app"), 0).await.is_err());
}

#[tokio::test]
async fn conversation_devices_expire_while_idle_and_cannot_follow_recreated_projects() {
    let ws = TempWorkspace::new("ttl");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    local
        .create_project("app", &ws.repo_dir("app"), false)
        .await
        .unwrap();
    let until = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 1400;
    let token=local.conversation(json!({"action":"pair","project":"app","label":"session","permissions":["read"],"expires_ms":until})).await.unwrap();
    let viewer = device(&daemon, &token);
    let mut live = viewer.subscribe_conversation(Some("app"), 0).await.unwrap();
    assert!(record(&mut live).await.is_none());
    assert!(viewer
        .conversation(json!({"action":"messages","project":"app"}))
        .await
        .unwrap_err()
        .contains("401"));
    let token = local
        .conversation(
            json!({"action":"pair","project":"app","label":"scoped","permissions":["read"]}),
        )
        .await
        .unwrap();
    let viewer = device(&daemon, &token);
    let mut live = viewer.subscribe_conversation(Some("app"), 0).await.unwrap();
    local.delete_project("app", true).await.unwrap();
    assert!(record(&mut live).await.is_none());
    local
        .create_project("app", &ws.repo_dir("next"), false)
        .await
        .unwrap();
    assert!(viewer
        .conversation(json!({"action":"messages","project":"app"}))
        .await
        .unwrap_err()
        .contains("401"));
}

#[tokio::test]
async fn device_ids_scope_retries_and_never_grant_more_than_the_user_policy() {
    let ws = TempWorkspace::new("device");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("p");
    local.create_project("p", &root, false).await.unwrap();
    local.spawn_orchestrator_agent("15", "seat").await.unwrap();
    let policy = json!({"roots":{"p":root},"team":[{"agent":"15","harness":"pi"}],"allow":["team","create"]});
    local
        .secretary(json!({"action":"configure","version":0,"policy":policy}))
        .await
        .unwrap();
    let proposed = legacy_pending(&ws, "p", "setup", Some("15"));
    approve_appointment(&local, "p", &proposed).await;
    let pair = |label: &str| {
        local.conversation(json!({"action":"pair","project":"p","label":label,"permissions":["read","create","automatic"]}))
    };
    let first = device(&daemon, &pair("first").await.unwrap());
    let second = device(&daemon, &pair("second").await.unwrap());
    let write = json!({"action":"work.submit","requires":"conversation.actions.v2","project":"p","expected_instance":proposed["instance"],
        "expected_policy_version":proposed["version"],"request_id":"write","operation":{"kind":"create","work_kind":"read_only","dispatch":"hold","outcome":"a"}});
    let result = first.conversation(write.clone()).await.unwrap();
    assert_eq!(result["status"], "done");
    assert_eq!(first.conversation(write.clone()).await.unwrap(), result);
    let receipt = json!({"action":"receipt","request_id":"write","project":"p"});
    assert_eq!(first.conversation(receipt.clone()).await.unwrap(), result);
    assert!(second.conversation(receipt).await.is_err());
    let mut changed = write.clone();
    changed["operation"]["outcome"] = json!("b");
    assert!(first
        .conversation(changed.clone())
        .await
        .unwrap_err()
        .contains("409"));
    let other = second.conversation(changed).await.unwrap();
    assert_ne!(result["operation_id"], other["operation_id"]);
    assert!(first
        .conversation(
            json!({"action":"work.preview","requires":"conversation.actions.v2","project":"p","expected_instance":proposed["instance"],"expected_policy_version":proposed["version"],"operation":{"kind":"automatic","expected_version":3,"on":true},"request_id":"auto"})
        )
        .await
        .is_err());
    let board = local.work("p", json!({"action":"list"})).await.unwrap();
    assert_eq!(board["orders"].as_array().unwrap().len(), 2);
    assert_eq!(board["automatic"], false);
}

#[tokio::test]
async fn console_settings_are_versioned_local_and_bound_to_the_reviewed_project() {
    let ws = TempWorkspace::new("settings");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let profile = json!({"action":"profile","version":0,"role":"secretary",
        "profile":{"harness":"pi","model":"sample/test"}});
    assert!(local.conversation(profile.clone()).await.is_err());
    let saved = local.secretary(profile.clone()).await.unwrap();
    assert_eq!(saved["policy"]["secretary"], profile["profile"]);
    assert!(local.secretary(profile).await.unwrap_err().contains("409"));
    local
        .create_project("app", &ws.repo_dir("app"), false)
        .await
        .unwrap();
    let caps = local
        .conversation(json!({"action":"capabilities","project":"app"}))
        .await
        .unwrap();
    let mut bind = json!({"action":"access","project":"app","instance":caps["instance"],
        "version":1,"enabled":true});
    assert!(local.conversation(bind.clone()).await.is_err());
    let policy = local.secretary(bind.clone()).await.unwrap();
    assert_eq!(policy["version"], 2);
    assert_eq!(policy["policy"]["secretary"], saved["policy"]["secretary"]);
    assert!(policy["policy"]["allow"]
        .as_array()
        .unwrap()
        .contains(&json!("create")));
    assert!(!policy["policy"]["allow"]
        .as_array()
        .unwrap()
        .contains(&json!("import")));
    let manager = local
        .secretary(json!({"action":"profile","version":2,"role":"manager",
        "profile":{"harness":"dsh","model":null}}))
        .await
        .unwrap();
    assert_eq!(manager["policy"]["roots"], policy["policy"]["roots"]);
    assert_eq!(manager["policy"]["secretary"], saved["policy"]["secretary"]);
    let bad = json!({"action":"profile","version":3,"role":"manager","profile":{"harness":"bad"}});
    assert!(local.secretary(bad).await.is_err());
    let swapped = json!({"action":"chat","project":"app","request_id":"wrong-host",
        "text":"sensitive","use_host":true,"expected_policy_version":2});
    assert!(local
        .conversation(swapped)
        .await
        .unwrap_err()
        .contains("409"));
    let pair = json!({"action":"pair","project":"app","label":"viewer",
        "permissions":["read"],"expected_instance":caps["instance"]});
    let reader = device(&daemon, &local.conversation(pair.clone()).await.unwrap());
    assert!(reader.secretary(bind.clone()).await.is_err());
    local.delete_project("app", true).await.unwrap();
    local
        .create_project("app", &ws.repo_dir("other"), false)
        .await
        .unwrap();
    bind["version"] = json!(3);
    let version = local.work("app", json!({"action":"list"})).await.unwrap()["version"].clone();
    let stale = json!({"action":"enable","request_id":"wrong-instance","version":version,
       "expected_instance":caps["instance"]});
    assert!(local.work("app", stale).await.unwrap_err().contains("409"));
    for request in [
        pair,
        json!({"action":"chat","project":"app","request_id":"stale",
         "text":"wrong project","expected_instance":caps["instance"]}),
    ] {
        assert!(local
            .conversation(request)
            .await
            .unwrap_err()
            .contains("409"));
    }
    assert!(local.secretary(bind).await.unwrap_err().contains("409"));
    let status = local
        .secretary(json!({"action":"profile","version":3,"role":"secretary","profile":null}))
        .await
        .unwrap();
    assert!(status["policy"]["secretary"].is_null());
    assert_eq!(status["policy"]["roots"], policy["policy"]["roots"]);
}

#[tokio::test]
async fn v26_create_and_track_use_independent_grants() {
    let ws = TempWorkspace::new("sf-device");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("app");
    local.create_project("app", &root, false).await.unwrap();
    local
        .spawn_orchestrator_agent("73121", "lead")
        .await
        .unwrap();
    let policy = json!({"roots":{"app":root},"team":[{"agent":"73121","harness":"pi"}],"allow":["team","create"]});
    local
        .secretary(json!({"action":"configure","version":0,"policy":policy}))
        .await
        .unwrap();
    let proposed = legacy_pending(&ws, "app", "setup", Some("73121"));
    approve_appointment(&local, "app", &proposed).await;
    let req = json!({"action":"work.submit","project":"app","expected_instance":proposed["instance"],
        "expected_policy_version":proposed["version"],"requires":"conversation.actions.v2","operation":{"kind":"create",
            "dispatch":"register","work_kind":"read_only","outcome":"a"},"request_id":"remote"});
    for (name, permissions) in [
        ("create", vec!["read", "create"]),
        ("track", vec!["read", "track"]),
        ("both", vec!["read", "track", "create"]),
    ] {
        let pair = local
            .conversation(
                json!({"action":"pair","project":"app","label":name,"permissions":permissions}),
            )
            .await
            .unwrap();
        let remote = device(&daemon, &pair);
        let mut attached = req.clone();
        attached["operation"]["follow_up"] = json!({"due_ms":1});
        assert!(remote.conversation(attached).await.is_err());
        let tracked = remote
            .conversation(
                json!({"action":"track","project":"app","request_id":"separate","text":"opaque"}),
            )
            .await;
        assert_eq!(tracked.is_ok(), name != "create");
        let result = remote.conversation(req.clone()).await;
        if name == "track" {
            assert!(result.is_err());
            continue;
        }
        let done = result.unwrap();
        assert_eq!(done["status"], "done");
        assert!(done["follow_up"].is_null());
        assert_eq!(remote.conversation(req.clone()).await.unwrap(), done);
        let caps = remote
            .conversation(json!({"action":"capabilities","project":"app"}))
            .await
            .unwrap();
        assert!(caps["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("secretary.followups.v1")));
        assert!(remote.conversation(json!({"action":"send","project":"app","request_id":"forged","text":"交办 任务","requires":"secretary.not_supported"})).await.is_err());
        local
            .conversation(json!({"action":"unpair","project":"app","device_id":pair["device_id"]}))
            .await
            .unwrap();
        assert!(remote.conversation(req.clone()).await.is_err());
    }
    let b = local.work("app", json!({"action":"list"})).await.unwrap();
    assert_eq!(b["orders"].as_array().unwrap().len(), 2);
    assert_eq!(b["automatic"], false);
}

#[tokio::test]
async fn meeting_devices_revalidate_read_speech_and_decision_at_commit_and_on_reconnect() {
    let ws = TempWorkspace::new("meeting-scope");
    // Opening and resuming recheck both seats, even with runtime launches off.
    let path = create_stub_harness_bin_dir(&ws.root, &["pi", "dsh"]);
    let start = || {
        HttpDaemonProcess::spawn_serve_with_path(
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            Some(&path),
        )
    };
    let daemon = start();
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    local
        .create_project("app", &ws.repo_dir("app"), false)
        .await
        .unwrap();
    let before = local
        .conversation(json!({"action":"capabilities","project":"app"}))
        .await
        .unwrap();
    assert!(!before["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("meetings.v1")));
    let mut goal = Value::Null;
    let mut version = 0;
    for mut item in [
        json!({"action":"enable"}),
        json!({"action":"join","agent":"51","harness":"pi"}),
        json!({"action":"join","agent":"52","harness":"dsh"}),
        json!({"action":"leader","agent":"51"}),
        json!({"action":"create","outcome":"Lock out after five failures","scope":"login","acceptance":"across devices"}),
    ] {
        if let Some(a) = item["agent"].as_str().filter(|_| item["action"] == "join") {
            local
                .spawn_orchestrator_agent(a, &format!("seat-{a}"))
                .await
                .unwrap();
        }
        item["version"] = json!(version);
        item["request_id"] = json!(format!("bootstrap-{version}"));
        goal = local.work("app", item).await.unwrap();
        version = goal["version"].as_u64().unwrap();
    }
    let pair = |label: &str, r: Value| {
        local.conversation(json!({"action":"pair","label":label,"project":"app","permissions":r}))
    };
    let old = device(
        &daemon,
        &pair(
            "old",
            json!(["read", "chat", "confirm", "finish", "revise"]),
        )
        .await
        .unwrap(),
    );
    let speaker = device(
        &daemon,
        &pair("speaker", json!(["read", "meeting_read", "meeting_speak"]))
            .await
            .unwrap(),
    );
    let first = pair("phone", json!(["read", "meeting_read", "meeting_decide"]))
        .await
        .unwrap();
    let second = pair("tablet", json!(["read", "meeting_read", "meeting_decide"]))
        .await
        .unwrap();
    let phone = device(&daemon, &first);
    let tablet = device(&daemon, &second);
    assert!(pair("partial", json!(["read", "meeting_decide"]))
        .await
        .is_err());
    let caps = phone
        .conversation(json!({"action":"capabilities","project":"app"}))
        .await
        .unwrap();
    assert!(caps["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("meetings.v1")));
    assert!(old.subscribe_meeting_updates("app", 0).await.is_err());
    let mut updates = phone.subscribe_meeting_updates("app", 0).await.unwrap();
    let mut sub = phone.subscribe_conversation(Some("app"), 0).await.unwrap();
    let instance = &caps["instance"];
    let mut req = json!({"action":"meeting.preview","goal":goal["id"],"expected_instance":instance,
        "kind":"reserved","topic":"private-session","question":"duration-v1","impact":"recovery","options":["10 min","30 min"]});
    let p = local.work("app", req.clone()).await.unwrap();
    assert_eq!(p["can_open"], true, "{p}");
    req["preview"] = p["preview"].clone();
    req["version"] = p["version"].clone();
    req["action"] = json!("meeting.open");
    req["request_id"] = json!("open");
    let card = local.work("app", req).await.unwrap();
    let m = &card["meeting_id"];
    let ping = record(&mut updates).await.unwrap();
    assert_eq!(ping.kind, "meeting_update");
    assert_eq!(ping.seq, 0);
    assert_eq!(ping.payload, json!({}));
    let invitation = record(&mut sub).await.unwrap();
    assert_eq!(record(&mut updates).await.unwrap().seq, invitation.seq);
    drop(updates);
    assert_eq!(
        invitation.seq,
        card["question"]["invitation"].as_u64().unwrap()
    );
    let call = |mut r: Value| {
        r["project"] = json!("app");
        r["expected_instance"] = instance.clone();
        r["meeting_id"] = m.clone();
        r
    };
    let detail = call(json!({"action":"meeting.get"}));
    for action in ["messages", "matters", "context"] {
        let req = json!({"action":action,"project":"app"});
        let history = old.conversation(req.clone()).await.unwrap().to_string();
        assert!(
            !history.contains("duration-v1")
                && !history.contains("private-session")
                && !history.contains(m.as_str().unwrap())
        );
        if action != "context" {
            assert!(phone
                .conversation(req)
                .await
                .unwrap()
                .to_string()
                .contains("duration-v1"))
        }
    }
    for request in [
        detail.clone(),
        call(json!({"action":"meeting.events"})),
        json!({"action":"finish","project":"app","request_id":"finish","matter_id":m,"revision":1}),
        json!({"action":"messages","project":"app","after":invitation.seq}),
        json!({"action":"follow_up","project":"app","reply_to":invitation.seq,"text":"A","request_id":"quote"}),
    ] {
        assert!(old.conversation(request).await.is_err());
    }
    old.conversation(
        json!({"action":"chat","project":"app","text":"I confirm A","request_id":"chat"}),
    )
    .await
    .unwrap();
    let question = &card["question"]["question_id"];
    let speak = call(
        json!({"action":"meeting.speak","request_id":"ask","revision":1,"question_id":question,
        "text":"What changes the unlock time?","kind":"clarify"}),
    );
    assert!(phone.conversation(speak.clone()).await.is_err());
    let clarification = speaker.conversation(speak.clone()).await.unwrap();
    assert_eq!(speaker.conversation(speak).await.unwrap(), clarification);
    let ask = phone.conversation(detail.clone()).await.unwrap();
    assert!(ask["question"]["decision"].is_null());
    let decide = |revision: u64, choice: &str, request_id: &str| {
        call(json!({"action":"meeting.decide",
        "revision":revision,"question_id":question,"request_id":request_id,"choice":choice}))
    };
    assert!(speaker
        .conversation(decide(1, "A", "denied"))
        .await
        .is_err());
    let mut wrong = decide(1, "B", "bad");
    wrong["actor"] = json!("0");
    assert!(phone.conversation(wrong).await.is_err());
    local.work("app",json!({"action":"meeting.amend","expected_instance":instance,"meeting_id":m,"question_id":question,
        "revision":1,"request_id":"amend","question":"duration-v2","impact":"lock duration","options":["15 min","20 min"]})).await.unwrap();
    assert!(phone.conversation(decide(1, "A", "stale")).await.is_err());
    let (a, b) = tokio::join!(
        phone.conversation(decide(2, "A", "choose")),
        tablet.conversation(decide(2, "B", "choose"))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let winner = a.or(b).unwrap();
    let choice = winner["choice"].as_str().unwrap();
    let cursor = winner["message_id"].as_u64().unwrap();
    for client in [&phone, &tablet] {
        let again = client
            .conversation(decide(2, choice, "again"))
            .await
            .unwrap();
        assert_eq!(again, winner);
    }
    drop(sub);
    drop(daemon);
    let daemon = start();
    let phone = device(&daemon, &first);
    let tablet = device(&daemon, &second);
    let mut resumed = phone
        .subscribe_conversation(Some("app"), invitation.seq)
        .await
        .unwrap();
    let mut seen = vec![];
    while seen.last().copied().unwrap_or_default() < cursor {
        let event = record(&mut resumed).await.unwrap();
        seen.push(event.seq);
    }
    assert_eq!(seen.iter().filter(|&&n| n == cursor).count(), 1);
    let c = tablet.conversation(detail).await.unwrap();
    assert_eq!(c["question"]["decision"]["message_id"], cursor);
    let original = tablet
        .conversation(call(json!({"action":"meeting.events","message_id":cursor})))
        .await
        .unwrap();
    assert_eq!(original["items"].as_array().unwrap().len(), 1);
    local
        .conversation(json!({"action":"unpair","project":"app","device_id":first["device_id"]}))
        .await
        .unwrap();
    assert!(phone
        .conversation(decide(2, choice, "again"))
        .await
        .is_err());
    assert!(record(&mut resumed).await.is_none());
}

#[tokio::test]
async fn v26_reviewed_actions_bind_the_original_operation_and_device() {
    let ws = TempWorkspace::new("reviewed");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    local
        .create_project("app", &ws.repo_dir("app"), false)
        .await
        .unwrap();
    let caps = local
        .conversation(json!({"action":"capabilities","project":"app"}))
        .await
        .unwrap();
    assert!(caps["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("secretary.cards.v1")));
    let mut version = 0;
    for mut step in [
        json!({"action":"enable"}),
        json!({"action":"join","agent":"71","harness":"pi"}),
        json!({"action":"join","agent":"72","harness":"dsh"}),
        json!({"action":"leader","agent":"71"}),
    ] {
        if step["action"] == "join" {
            local
                .spawn_orchestrator_agent(step["agent"].as_str().unwrap(), "fixture")
                .await
                .unwrap();
        }
        step["version"] = json!(version);
        step["request_id"] = json!(format!("seed-{version}"));
        version = local.work("app", step).await.unwrap()["version"]
            .as_u64()
            .unwrap();
    }
    let grant=local.secretary(json!({"action":"access","project":"app","version":0,"instance":caps["instance"],"enabled":true})).await.unwrap();
    let mut req = json!({"action":"work.preview","requires":"conversation.actions.v2","project":"app","request_id":"review","operation":{"kind":"create","work_kind":"read_only","outcome":"opaque","review":"before_dispatch"},
        "expected_instance":caps["instance"],"expected_policy_version":grant["version"]});
    let before = local
        .conversation(json!({"action":"messages","project":"app"}))
        .await
        .unwrap();
    let remote = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();
    assert!(!remote
        .conversation(json!({"action":"capabilities","project":"app"}))
        .await
        .unwrap()["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("secretary.cards.v1")));
    assert!(remote.conversation(req.clone()).await.is_ok());
    let view = local.conversation(req.clone()).await.unwrap();
    assert_eq!(view["status"], "review", "{view}");
    assert_eq!(view["card"]["may_start"], false);
    assert_eq!(
        before,
        local
            .conversation(json!({"action":"messages","project":"app"}))
            .await
            .unwrap()
    );
    let pair=local.conversation(json!({"action":"pair","project":"app","label":"tablet","permissions":["read","chat","create","confirm"]})).await.unwrap();
    let mobile = device(&daemon, &pair);
    let paired = mobile.conversation(req.clone()).await.unwrap();
    assert_ne!(paired["review_id"], view["review_id"]);
    req["action"] = json!("work.submit");
    req["approve"] = json!(true);
    for key in ["review_id", "operation_id", "revision"] {
        req[key] = view[key].clone();
    }
    assert!(mobile.conversation(req.clone()).await.is_err());
    let receipt = local.conversation(req.clone()).await.unwrap();
    assert_eq!(receipt["status"], "waiting", "{receipt}");
    assert_eq!(receipt["review_id"], view["review_id"]);
    assert_eq!(local.conversation(req.clone()).await.unwrap(), receipt);
    let progress =
        json!({"action":"progress","project":"app","expected_instance":caps["instance"]});
    assert!(mobile.conversation(progress.clone()).await.is_err());
    let current = local.conversation(progress).await.unwrap();
    assert_eq!(current["cards"], json!([]));
    assert_eq!(
        receipt["blocked"],
        "project_execution_authorization_required"
    );
    let caps = mobile
        .conversation(json!({"action":"capabilities","project":"app"}))
        .await
        .unwrap();
    let selection = agent_channel::admin_client::ProjectAction::from_capabilities(
        &caps,
        "typed".into(),
        agent_channel::store::action::api::Operation::Query {},
    )
    .unwrap();
    let read = mobile.work_preview(&selection).await.unwrap();
    let result = mobile
        .work_submit(&selection, Some(&read), None)
        .await
        .unwrap();
    assert_eq!(result["orders"], json!([]));
    let note = json!({"action":"private","text":"private-only","request_id":"private-once","project":"app","expected_instance":caps["instance"]});
    assert!(mobile.conversation(note.clone()).await.is_err());
    assert!(remote.conversation(note.clone()).await.is_err());
    let logged = local.conversation(note.clone()).await.unwrap();
    assert_eq!(local.conversation(note).await.unwrap(), logged);
    let history = json!({"action":"messages","project":"app"});
    assert!(local
        .secretary(history.clone())
        .await
        .unwrap()
        .to_string()
        .contains("private-only"));
    assert!(!mobile
        .conversation(history.clone())
        .await
        .unwrap()
        .to_string()
        .contains("private-only"));
    assert!(!local
        .conversation(history)
        .await
        .unwrap()
        .to_string()
        .contains("private-only"));
    req["use_host"] = json!(true);
    assert!(local.conversation(req).await.is_err());
}

#[tokio::test]
async fn private_turns_require_a_local_client_and_internal_transitions_are_not_public() {
    let ws = TempWorkspace::new("personal");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let admin = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();
    let list = json!({"action":"personal.list"});
    let view = local.secretary(list.clone()).await.unwrap();
    assert_eq!(view["items"], json!([]));
    assert_eq!(view["unavailable"], "service_host_not_configured");
    let absent = json!({"action":"personal.receipt","request_id":"unknown"});
    let (status, body) = local.personal_response(&absent).await.unwrap();
    assert_eq!(status, 404);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"], "unknown_personal_turn");
    assert!(admin.personal_response(&absent).await.is_err());
    assert!(local.subscribe_personal().await.is_ok());
    assert!(admin.subscribe_personal().await.is_err());
    assert!(admin.secretary(list.clone()).await.is_err());
    assert!(local.conversation(list.clone()).await.is_err());
    for action in [
        "personal.finish",
        "personal.acquire",
        "personal.tool",
        "personal.launch",
        "personal.live",
        "personal.ready",
        "personal.legacy_receipt",
    ] {
        assert!(local
            .secretary(json!({"action":action,"request_id":"forged","answer":"yes"}))
            .await
            .is_err());
    }
    let error=local.secretary(json!({"action":"personal.send","request_id":"unknown","to":view["peer"]["address"],"text":"x","fingerprint":"none"})).await.unwrap_err();
    assert!(error.contains("upgrade_required_dispatch_v2"), "{error}");
    assert!(local.secretary(json!({"action":"personal.send","dispatch_protocol":2,"request_id":"unknown","to":view["peer"]["address"],"text":"x","fingerprint":"none"})).await.is_err());
    let mut later = local.secretary(list).await.unwrap();
    assert!(view["view_epoch"].is_string());
    assert!(view["snapshot_seq"].as_u64().unwrap() > 0);
    assert!(later["snapshot_seq"].as_u64() > view["snapshot_seq"].as_u64());
    later["snapshot_seq"] = view["snapshot_seq"].clone();
    assert_eq!(view, later);
}

#[tokio::test]
async fn ordered_local_views_share_worker_order_and_fence_permission_changes() {
    let ws = TempWorkspace::new("ordered-views");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let daemon = start();
    let socket = ws.state_dir().join(ADMIN_SOCK_FILE);
    let plain = AdminClient::connect_unix(socket.clone());
    let local = AdminClient::connect_unix(socket).ordered_views();
    let admin = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone()))
        .unwrap()
        .ordered_views();
    let mut events = local.subscribe_views().await.unwrap();
    assert!(admin.subscribe_views().await.is_err());
    let capabilities = json!({"action":"capabilities"});
    let inbox = json!({"action":"inbox"});
    let legacy = plain.direct_messages(inbox.clone()).await.unwrap();
    assert!(!legacy.is_null() && legacy.get("view_epoch").is_none());
    assert!(plain
        .conversation(capabilities.clone())
        .await
        .unwrap()
        .get("snapshot_seq")
        .is_none());
    let home = local
        .secretary(json!({"action":"personal.list"}))
        .await
        .unwrap();
    let room = local.conversation(capabilities.clone()).await.unwrap();
    let mail = local.direct_messages(inbox.clone()).await.unwrap();
    assert!(home["view_epoch"].is_string());
    assert_eq!(room["view_epoch"], home["view_epoch"]);
    assert_eq!(mail["view_epoch"], home["view_epoch"]);
    assert!(room["snapshot_seq"].as_u64().unwrap() > home["snapshot_seq"].as_u64().unwrap());
    assert!(mail["snapshot_seq"].as_u64().unwrap() > room["snapshot_seq"].as_u64().unwrap());
    local
        .create_project("demo", &ws.repo_dir("demo"), false)
        .await
        .unwrap();
    let change = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            let ev = events.next_event().await.unwrap().unwrap();
            if ev.payload["view_epoch"] != home["view_epoch"] {
                break ev.payload;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(change.as_object().unwrap().len(), 2);
    assert!(change["snapshot_seq"].is_number());
    let fresh = local.conversation(capabilities.clone()).await.unwrap();
    assert_ne!(fresh["view_epoch"], home["view_epoch"]);
    drop(events);
    drop(daemon);
    let _restart = start();
    let after = local.direct_messages(inbox).await.unwrap();
    assert_ne!(after["view_epoch"], fresh["view_epoch"]);
    assert_eq!(
        after["view_epoch"],
        local.conversation(capabilities).await.unwrap()["view_epoch"]
    );
}

#[tokio::test]
async fn home_view_scope_and_service_restarts_invalidate_old_watermarks() {
    let ws = TempWorkspace::new("home-views");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let daemon = start();
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let mut events = local.subscribe_personal().await.unwrap();
    let list = json!({"action":"personal.list"});
    let old = local.secretary(list.clone()).await.unwrap();
    local
        .create_project("demo", &ws.repo_dir("demo"), false)
        .await
        .unwrap();
    let event = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            let ev = events.next_event().await.unwrap().unwrap();
            if ev.payload["view_epoch"].is_string() && ev.payload["view_epoch"] != old["view_epoch"]
            {
                return ev.payload;
            }
        }
    })
    .await
    .unwrap();
    assert!(event.get("items").is_none());
    assert!(event.get("project").is_none());
    let current = local.secretary(list.clone()).await.unwrap();
    assert_ne!(current["view_epoch"], old["view_epoch"]);
    if current["view_epoch"] == event["view_epoch"] {
        assert!(
            current["snapshot_seq"].as_u64().unwrap() > event["snapshot_seq"].as_u64().unwrap()
        );
    }
    drop(events);
    drop(daemon);
    let _restart = start();
    let again = local.secretary(list).await.unwrap();
    assert_ne!(again["view_epoch"], current["view_epoch"]);
    assert_ne!(again["view_epoch"], old["view_epoch"]);
}
