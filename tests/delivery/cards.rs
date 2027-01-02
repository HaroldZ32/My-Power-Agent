use super::*;
use agent_channel::admin::ADMIN_SOCK_FILE;
use agent_channel::admin_client::{AdminClient, ProjectEventStream};

pub(super) fn admin(p: &TestProject) -> AdminClient {
    AdminClient::connect_unix(p.ws.state_dir().join(ADMIN_SOCK_FILE))
}

pub(super) async fn pair(
    p: &TestProject,
    d: &DaemonGuard,
    label: &str,
    permissions: Value,
) -> (AdminClient, Value) {
    let pair = admin(p)
        .conversation(
            json!({"project":"snap","action":"pair","label":label,"permissions":permissions}),
        )
        .await
        .unwrap();
    (
        AdminClient::connect_http(
            &d.admin_http,
            Some(pair["token"].as_str().unwrap().to_owned()),
        )
        .unwrap(),
        pair,
    )
}

pub(super) async fn progress(p: &TestProject, c: &AdminClient) -> Value {
    use agent_channel::{admin_client::ProjectAction, store::action::api::Operation};
    let cap = json!({"action":"capabilities","project":"snap"});
    let previous = c.conversation(cap.clone()).await.unwrap();
    admin(p)
        .secretary(
            json!({"action":"access","version":previous["policy_version"],
        "project":"snap","instance":previous["instance"],"enabled":true}),
        )
        .await
        .unwrap();
    let current = c.conversation(cap).await.unwrap();
    let query = ProjectAction::from_capabilities(&current, "probe".to_owned(), Operation::Query {})
        .unwrap();
    let result = c.work_submit(&query, None, None).await.unwrap();
    assert_eq!(result, c.work_submit(&query, None, None).await.unwrap());
    result
}

pub(super) async fn messages(c: &AdminClient) -> Value {
    c.conversation(json!({"action":"messages","project":"snap","after":0}))
        .await
        .unwrap()
}

async fn event(s: &mut ProjectEventStream) -> Value {
    let e = tokio::time::timeout(Duration::from_secs(5), s.next_event())
        .await
        .expect("missing delivery event")
        .unwrap()
        .unwrap();
    assert_eq!(e.kind, "delivery");
    assert_eq!(e.seq, e.payload["message_id"]);
    e.payload
}

pub(super) fn preview(o: &Value) -> Value {
    json!({"action":"delivery_preview","project":"snap","operation_id":o["operation_id"],
        "version":o["serial"],"expected_instance":o["uid"]})
}

pub(super) fn decide(v: &Value, approve: bool) -> Value {
    json!({"action":"delivery_decide","project":"snap","operation_id":v["operation_id"],
        "version":v["version"],"review_id":v["review_id"],"approve":approve,"expected_instance":v["instance"]})
}

async fn denied(c: &AdminClient, request: Value, code: &str) {
    let e = c.conversation(request.clone()).await.unwrap_err();
    assert!(e.contains(code), "{e} for {request}");
}

fn tally(p: &TestProject, event: &str) -> i64 {
    p.db()
        .query_row(
            "SELECT count(*) FROM delivery_events WHERE event=?",
            [event],
            |r| r.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn concurrent_cards_preview_once_and_replay_the_same_decision_across_transports() {
    let (p, mut d, v) = ready();
    let local = admin(&p);
    let (phone, pair) = pair(
        &p,
        &d,
        "personal",
        json!(["read", "delivery_read", "delivery_confirm"]),
    )
    .await;
    let caps = phone
        .conversation(json!({"project":"snap","action":"capabilities"}))
        .await
        .unwrap();
    assert_eq!(caps["delivery_confirmation"], true);
    let mut stream = phone.subscribe_conversation(Some("snap"), 0).await.unwrap();
    let dest = p.ws.root.join("one.tar");
    let order = create(&p, &v, "archive", &dest);
    let card = event(&mut stream).await;
    assert_eq!(card["body"]["state"], "WAITING_APPROVAL");
    assert_eq!(card["body"]["destination"], json!(dest));
    assert_eq!(card["body"]["revision"], v["revision"]);
    assert_eq!(card["operation_id"], order["operation_id"]);
    assert_eq!(card["body"]["version"], order["serial"]);
    assert_eq!(messages(&local).await["messages"][0], card);
    let r = preview(&order);
    let (one, two) = tokio::join!(phone.conversation(r.clone()), local.conversation(r));
    let reviewed = one.unwrap();
    assert_eq!(reviewed, two.unwrap());
    assert_eq!(reviewed["source"]["root"], v["root"]);
    assert_eq!(reviewed["actions"], order["actions"]);
    assert_eq!(reviewed["destination"], json!(dest));
    assert_eq!(reviewed["automatic"], false);
    assert!(!dest.exists());
    assert!(reviewed["review_id"].is_string());
    let yes = decide(&reviewed, true);
    let (a, b) = tokio::join!(
        phone.conversation(yes.clone()),
        local.conversation(yes.clone())
    );
    let result = a.unwrap();
    assert_eq!(result, b.unwrap());
    assert_eq!(result["approved"], true);
    assert_eq!(result["state"], "QUEUED");
    assert_eq!(tally(&p, "authorized"), 1);
    assert!(!dest.exists());
    denied(&phone, decide(&reviewed, false), "409").await;
    let queued = event(&mut stream).await;
    assert_eq!(queued["body"]["state"], "QUEUED");
    assert_eq!(queued["body"]["grant"]["actions"], reviewed["actions"]);
    assert_eq!(
        queued["body"]["grant"]["expires_ms"],
        reviewed["expires_ms"]
    );
    assert!(queued["body"]["grant"]["approved_ms"].is_number());
    assert!(queued["body"]["grant"]["device_id"].is_null());
    assert_eq!(queued["message_id"], result["message_id"]);
    let o = p.work(request(&order, "get"));
    let done = p.work(request(&o, "execute"));
    assert_eq!(done["state"], "SUCCEEDED");
    let receipt = loop {
        let row = event(&mut stream).await;
        if row["body"]["state"] == "SUCCEEDED" {
            break row;
        }
    };
    assert_eq!(
        receipt["body"]["receipt"]["digest"],
        done["receipt"]["digest"]
    );
    let log = messages(&phone).await;
    assert!(!log.to_string().contains(pair["token"].as_str().unwrap()));
    assert!(!log.to_string().contains("authorization"));
    assert_eq!(
        log["messages"].as_array().unwrap().last().unwrap(),
        &receipt
    );
    drop(stream);
    d.stop();
    let _d = p.start();
    assert_eq!(admin(&p).conversation(yes).await.unwrap(), result);
    assert_eq!(messages(&admin(&p)).await, log);
    assert_eq!(tally(&p, "authorized"), 1);
    assert_eq!(tally(&p, "completed"), 1);
}

#[tokio::test]
async fn delivery_cards_require_fresh_and_separate_device_permissions() {
    let (p, d, v) = ready();
    let (ordinary, _) = pair(&p, &d, "ordinary", json!(["read", "chat", "confirm"])).await;
    let order = create(&p, &v, "directory", &p.ws.root.join("private-target"));
    let local = admin(&p);
    let project = json!({"project":"snap","action":"capabilities"});
    assert_eq!(
        ordinary.conversation(project).await.unwrap()["delivery_confirmation"],
        false
    );
    assert!(messages(&ordinary).await["messages"]
        .as_array()
        .unwrap()
        .is_empty());
    let probe = progress(&p, &ordinary).await;
    assert!(probe["orders"].is_array());
    assert!(probe.get("deliveries").is_none());
    assert!(!probe.to_string().contains("private-target"));
    denied(&ordinary, preview(&order), "403").await;
    let card = messages(&local).await["messages"][0].clone();
    let cursor = &card["message_id"];
    denied(
        &ordinary,
        json!({"action":"messages","project":"snap","after":cursor}),
        "409",
    )
    .await;
    denied(&ordinary,json!({"action":"follow_up","project":"snap","request_id":"quote","text":"quote","reply_to":cursor}),"403").await;
    assert!(!messages(&ordinary)
        .await
        .to_string()
        .contains(order["id"].as_str().unwrap()));
    let (viewer, _) = pair(
        &p,
        &d,
        "delivery-view",
        json!(["read", "confirm", "delivery_read"]),
    )
    .await;
    assert_eq!(messages(&viewer).await["messages"][0], card);
    denied(&viewer, preview(&order), "403").await;
    let (phone, device) = pair(
        &p,
        &d,
        "phone",
        json!(["read", "delivery_read", "delivery_confirm"]),
    )
    .await;
    let reviewed = phone.conversation(preview(&order)).await.unwrap();
    let yes = decide(&reviewed, true);
    denied(&ordinary, yes.clone(), "403").await;
    denied(&viewer, yes.clone(), "403").await;
    denied(&ordinary,json!({"action":"confirm","project":"snap","version":1,"operation_id":order["operation_id"],"approve":true}),"403").await;
    for field in [
        "actions",
        "destination",
        "digest",
        "_device",
        "_preview",
        "expires_ms",
    ] {
        let mut forged = yes.clone();
        forged[field] = json!("override");
        denied(&phone, forged, "400").await;
    }
    let mut forged = yes.clone();
    forged["review_id"] = json!("bad");
    denied(&phone, forged, "409").await;
    let mut wrong = yes.clone();
    wrong["project"] = json!("elsewhere");
    wrong.as_object_mut().unwrap().remove("expected_instance");
    denied(&phone, wrong, "403").await;
    let mut stream = phone.subscribe_conversation(Some("snap"), 0).await.unwrap();
    let queued = phone.conversation(yes.clone()).await.unwrap();
    assert_eq!(queued["state"], "QUEUED");
    let o = p.work(request(&order, "get"));
    local
        .conversation(json!({"action":"unpair","project":"snap","device_id":device["device_id"]}))
        .await
        .unwrap();
    denied(&phone, yes, "401").await;
    denied(&phone, json!({"action":"messages","project":"snap"}), "401").await;
    assert_eq!(p.work(request(&o, "execute"))["state"], "REVOKED");
    assert!(!p.ws.root.join("private-target").exists());
    let end = tokio::time::timeout(Duration::from_secs(5), async {
        while stream.next_event().await.unwrap().is_some() {}
    })
    .await;
    assert!(end.is_ok());
}

#[tokio::test]
async fn cards_expire_on_board_changes_target_replacement_or_decline() {
    let (p, _d, v) = ready();
    let admin = admin(&p);
    let parent = p.ws.root.join("folder");
    fs::create_dir(&parent).unwrap();
    let dir = parent.join("new");
    let o = create(&p, &v, "directory", &dir);
    let old = admin.conversation(preview(&o)).await.unwrap();
    p.write(json!({"action":"priority","priority":77}));
    denied(&admin, decide(&old, true), "409").await;
    let next = admin.conversation(preview(&o)).await.unwrap();
    assert_ne!(old["review_id"], next["review_id"]);
    fs::rename(&parent, p.ws.root.join("saved")).unwrap();
    fs::create_dir(&parent).unwrap();
    denied(&admin, decide(&next, true), "409").await;
    let fresh = admin.conversation(preview(&o)).await.unwrap();
    p.db()
        .execute("UPDATE delivery_reviews SET expires_ms=0", [])
        .unwrap();
    denied(&admin, decide(&fresh, true), "409").await;
    let new = admin.conversation(preview(&o)).await.unwrap();
    let no = decide(&new, false);
    let rejected = admin.conversation(no.clone()).await.unwrap();
    assert_eq!(rejected["approved"], false);
    assert_eq!(rejected["version"], new["version"]);
    assert_eq!(rejected["state"], "CANCELLED");
    assert_eq!(admin.conversation(no).await.unwrap(), rejected);
    denied(&admin, decide(&new, true), "409").await;
    denied(&admin, preview(&o), "409").await;
    assert_eq!(tally(&p, "authorized"), 0);
    assert!(!dir.exists());
}

#[tokio::test]
async fn assignment_private_admin_only_even_for_a_live_project_device() {
    let (p, d, _) = ready();
    let local = admin(&p);
    let (phone, _) = pair(&p, &d, "reader", json!(["read"])).await;
    let capabilities = json!({"project":"snap","action":"capabilities"});
    assert!(phone.conversation(capabilities.clone()).await.is_ok());
    let page = local
        .secretary(json!({"action":"personal.matters"}))
        .await
        .unwrap();
    assert_eq!(page["items"], json!([]));
    assert!(page["view_epoch"].is_string() && page["snapshot_seq"].is_number());
    let remote = AdminClient::connect_http(
        &d.admin_http,
        Some(
            fs::read_to_string(p.ws.state_dir().join("admin.token"))
                .unwrap()
                .trim()
                .to_owned(),
        ),
    )
    .unwrap();
    let lookup = agent_channel::store::mint_random_hex(16).unwrap();
    for expired in [false, true] {
        if expired {
            p.db()
                .execute("UPDATE conversation_devices SET expires_ms=0", [])
                .unwrap();
            denied(&phone, capabilities.clone(), "401").await;
        }
        for query in [
            json!({"action":"personal.matters"}),
            json!({"action":"personal.matter","assignment_ref":lookup,"operation_id":lookup,"revision":1}),
            json!({"action":"personal.matter","assignment_ref":lookup,"operation_id":lookup,"revision":1,
            "arrangement_preview":{"members":[
                {"assignment_ref":lookup,"operation_id":lookup,"revision":1,"required":true},
                {"assignment_ref":agent_channel::store::mint_random_hex(16).unwrap(),
                    "operation_id":agent_channel::store::mint_random_hex(16).unwrap(),"revision":1,"required":false}
            ]}}),
            json!({"action":"personal.notices"}),
            json!({"action":"personal.notice_ack","notice_id":lookup,"stage":"read"}),
        ] {
            let refusal = phone.secretary(query.clone()).await.unwrap_err();
            assert!(refusal.contains("401") && !refusal.contains(&lookup));
            let refusal = remote.secretary(query).await.unwrap_err();
            assert!(refusal.contains("local_secretary_only") && !refusal.contains(&lookup));
        }
    }
}

#[tokio::test]
async fn expired_device_cannot_start_an_authorized_delivery() {
    let (p, d, v) = ready();
    let (phone, _) = pair(
        &p,
        &d,
        "mobile",
        json!(["read", "delivery_read", "delivery_confirm"]),
    )
    .await;
    let dest = p.ws.root.join("never-written.tar");
    let o = create(&p, &v, "archive", &dest);
    let preview = phone.conversation(preview(&o)).await.unwrap();
    let yes = decide(&preview, true);
    phone.conversation(yes.clone()).await.unwrap();
    let queued = p.work(request(&o, "get"));
    p.db()
        .execute("UPDATE conversation_devices SET expires_ms=0", [])
        .unwrap();
    denied(&phone, yes, "401").await;
    let revoked = p.work(request(&queued, "execute"));
    assert_eq!(revoked["state"], "REVOKED");
    assert_eq!(revoked["revoked"], "delivery_device_revoked");
    assert!(!dest.exists());
}
