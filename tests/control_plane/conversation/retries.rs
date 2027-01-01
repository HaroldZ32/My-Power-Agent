//! Paired clients may independently choose the same request ID. Bind their
//! original operation, then order each authority change on either side of the
//! commit. Only the retries race, with no sleeps or live model calls.
use super::*;

struct Fixture {
    local: AdminClient,
    first: AdminClient,
    other: AdminClient,
    device_id: Value,
    request: Value,
    daemon: HttpDaemonProcess,
    ws: TempWorkspace,
}

async fn update(local: &AdminClient, mut change: Value) {
    let board = local.work("p", json!({"action":"list"})).await.unwrap();
    change["version"] = board["version"].clone();
    change["request_id"] = json!(format!("seat-{}", board["version"]));
    local.work("p", change).await.unwrap();
}

async fn pair(local: &AdminClient, label: &str) -> Value {
    local
        .conversation(json!({"action":"pair","project":"p","label":label,
        "permissions":["read","create","confirm"]}))
        .await
        .unwrap()
}

async fn enable(local: &AdminClient, instance: &Value) -> Value {
    update(local, json!({"action":"enable"})).await;
    for id in ["91", "92"] {
        update(local, json!({"action":"join","agent":id,"harness":"pi"})).await;
    }
    update(local, json!({"action":"leader","agent":"91"})).await;
    let status = local.secretary(json!({"action":"status"})).await.unwrap();
    let grant = local
        .secretary(
            json!({"action":"access","project":"p","version":status["version"],
            "instance":instance,"enabled":true}),
        )
        .await
        .unwrap();
    grant["version"].clone()
}

impl Fixture {
    async fn open() -> Self {
        let ws = TempWorkspace::new("v03");
        let daemon =
            HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
        let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
        local
            .create_project("p", &ws.repo_dir("p"), false)
            .await
            .unwrap();
        let caps = local
            .conversation(json!({"action":"capabilities","project":"p"}))
            .await
            .unwrap();
        for id in ["91", "92"] {
            local.spawn_orchestrator_agent(id, "fixture").await.unwrap();
        }
        let version = enable(&local, &caps["instance"]).await;
        let a = pair(&local, "a").await;
        let first = device(&daemon, &a);
        let other = device(&daemon, &pair(&local, "b").await);
        let request = json!({"action":"work.submit","requires":"conversation.actions.v2",
            "project":"p","expected_instance":caps["instance"],"expected_policy_version":version,
            "request_id":"same","operation":{"kind":"create","work_kind":"read_only",
                "dispatch":"hold","outcome":"opaque"}});
        Self {
            local,
            first,
            other,
            device_id: a["device_id"].clone(),
            request,
            daemon,
            ws,
        }
    }

    // Compare the original instance's durable links and execution count,
    // including after the old board has been removed.
    fn counts(&self) -> (i64, i64, i64) {
        let db = rusqlite::Connection::open_with_flags(
            self.ws.state_dir().join("mailbox.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        db.query_row(
            "SELECT (SELECT count(*) FROM dispatch_items WHERE uid=?1),
            (SELECT count(*) FROM order_dispatch WHERE uid=?1),
            (SELECT count(*) FROM work_runs)",
            [self.request["expected_instance"].as_str().unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    }

    async fn reviewed(&self, member: bool) -> Value {
        let mut req = self.request.clone();
        if member {
            let mut query = req.clone();
            query["request_id"] = json!("directory");
            query["operation"] = json!({"kind":"query"});
            let directory = self.first.conversation(query).await.unwrap();
            let candidate = &directory["candidates"][0]["assignee_ref"];
            assert!(candidate.is_string());
            req["operation"]["assignee_ref"] = candidate.clone();
        }
        req["action"] = json!("work.preview");
        req["operation"]["review"] = json!("before_dispatch");
        let card = self.first.conversation(req.clone()).await.unwrap();
        assert_eq!(card["requires_confirm"], true);
        req["action"] = json!("work.submit");
        req["approve"] = json!(true);
        for k in ["operation_id", "review_id", "revision"] {
            req[k] = card[k].clone();
        }
        req
    }
}

fn rejected(response: std::result::Result<Value, String>) {
    let error = response.unwrap_err();
    assert!(
        [
            "HTTP 400:",
            "HTTP 401:",
            "HTTP 403:",
            "HTTP 404:",
            "HTTP 409:"
        ]
        .iter()
        .any(|status| error.starts_with(status)),
        "unexpected response: {error}"
    );
}

fn receipt() -> Value {
    json!({"action":"receipt","project":"p","request_id":"same"})
}

#[tokio::test]
async fn v03_concurrent_device_retries_keep_two_independent_roots() {
    let f = Fixture::open().await;
    let (a, b, x, y) = tokio::join!(
        f.first.conversation(f.request.clone()),
        f.other.conversation(f.request.clone()),
        f.first.conversation(f.request.clone()),
        f.other.conversation(f.request.clone())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(x.unwrap(), a);
    assert_eq!(y.unwrap(), b);
    for row in [&a, &b] {
        assert_eq!(row["status"], "done");
        assert!(row["order_id"].is_string());
    }
    assert_ne!(a["operation_id"], b["operation_id"]);
    assert_ne!(a["order_id"], b["order_id"]);
    assert_eq!(f.first.conversation(receipt()).await.unwrap(), a);
    assert_eq!(f.other.conversation(receipt()).await.unwrap(), b);
    assert_eq!(f.counts(), (2, 2, 0));
}

#[tokio::test]
async fn v03_review_retries_straddle_each_authority_change() {
    for change in ["unpair", "reappoint", "leader", "recreate"] {
        for first in [true, false] {
            let f = Fixture::open().await;
            let req = f.reviewed(change == "reappoint").await;
            let previous = if first {
                let (a, b, foreign) = tokio::join!(
                    f.first.conversation(req.clone()),
                    f.first.conversation(req.clone()),
                    f.other.conversation(req.clone())
                );
                let result = a.unwrap();
                assert_eq!(result, b.unwrap());
                rejected(foreign);
                assert_eq!(result["operation_id"], req["operation_id"]);
                assert_eq!(result["status"], "done");
                assert!(result["order_id"].is_string());
                assert_eq!(f.counts(), (1, 1, 0));
                Some(result)
            } else {
                assert_eq!(f.counts(), (0, 0, 0));
                None
            };
            let mut recreated = None;
            match change {
                "unpair" => {
                    f.local
                        .conversation(
                            json!({"action":"unpair","project":"p","device_id":f.device_id}),
                        )
                        .await
                        .unwrap();
                }
                "reappoint" => {
                    update(&f.local, json!({"action":"leave","agent":"92"})).await;
                    update(
                        &f.local,
                        json!({"action":"join","agent":"92","harness":"pi"}),
                    )
                    .await;
                }
                "leader" => update(&f.local, json!({"action":"leader","agent":"92"})).await,
                _ => {
                    f.local.delete_project("p", true).await.unwrap();
                    f.local
                        .create_project("p", &f.ws.repo_dir("next"), false)
                        .await
                        .unwrap();
                    let current = f
                        .local
                        .conversation(json!({"action":"capabilities","project":"p"}))
                        .await
                        .unwrap();
                    assert_ne!(current["instance"], req["expected_instance"]);
                    let mut request = req.clone();
                    request["expected_instance"] = current["instance"].clone();
                    request["expected_policy_version"] =
                        enable(&f.local, &current["instance"]).await;
                    recreated = Some(request);
                }
            }
            // Only reuse the label when the original pairing is gone.
            let label = if matches!(change, "leader" | "reappoint") {
                "c"
            } else {
                "a"
            };
            let fresh = pair(&f.local, label).await;
            assert_ne!(fresh["device_id"], f.device_id);
            let replacement = device(&f.daemon, &fresh);
            let before = f.counts();
            if change != "recreate" {
                let n = i64::from(first);
                assert_eq!(before, (n, n, 0));
            }
            let (one, two, other, new) = tokio::join!(
                f.first.conversation(req.clone()),
                f.first.conversation(req.clone()),
                f.other.conversation(req.clone()),
                replacement.conversation(req.clone())
            );
            rejected(other);
            if let Some(mut refreshed) = recreated {
                // The new project grants exactly the same work. A fresh
                // preview succeeds, but neither the old envelope nor the
                // old operation ID under the new review can be reused.
                assert!(new.unwrap_err().starts_with("HTTP 409:"));
                let mut preview = refreshed.clone();
                preview["action"] = json!("work.preview");
                for key in ["approve", "review_id", "revision", "operation_id"] {
                    preview.as_object_mut().unwrap().remove(key);
                }
                let fresh = replacement.conversation(preview).await.unwrap();
                assert_eq!(fresh["requires_confirm"], true);
                assert_eq!(fresh["instance"], refreshed["expected_instance"]);
                assert_ne!(fresh["operation_id"], req["operation_id"]);
                assert_ne!(fresh["review_id"], req["review_id"]);
                for key in ["review_id", "revision"] {
                    refreshed[key] = fresh[key].clone();
                }
                let error = replacement.conversation(refreshed).await.unwrap_err();
                assert!(error.starts_with("HTTP 409:"), "{error}");
            } else {
                rejected(new);
            }
            rejected(replacement.conversation(receipt()).await);
            rejected(f.other.conversation(receipt()).await);
            if let Some(saved) = previous.filter(|_| matches!(change, "leader" | "reappoint")) {
                assert_eq!(one.unwrap(), saved);
                assert_eq!(two.unwrap(), saved);
                assert_eq!(f.first.conversation(receipt()).await.unwrap(), saved);
            } else {
                rejected(one);
                rejected(two);
                rejected(f.first.conversation(receipt()).await);
            }
            assert_eq!(f.counts(), before);
            let expected = usize::from(first && change != "recreate");
            assert_eq!(
                f.local.work("p", json!({"action":"list"})).await.unwrap()["orders"]
                    .as_array()
                    .unwrap()
                    .len(),
                expected
            );
        }
    }
}
