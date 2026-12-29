use super::*;

fn start(ws: &TempWorkspace) -> HttpDaemonProcess {
    HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir())
}

async fn configure(c: &AdminClient, source: &Path, commit: Option<&str>) -> Value {
    for member in ["73001", "73002"] {
        c.spawn_orchestrator_agent(member, "temporary")
            .await
            .unwrap();
    }
    let (preview, _) = approved(c, inputs("app", source, commit), "unused").await;
    let policy = json!({"roots":{"app":source},"team":[{"agent":"73001","harness":"codex"},{"agent":"73002","harness":"pi"}],
        "snapshots":{"app":{"digest":preview["digest"],"commit":commit,"write_paths":["tests","src/login"]}},
        "allow":["import","team","create","automatic"]});
    let status = c
        .secretary(json!({"action":"configure","version":0,"policy":policy}))
        .await
        .unwrap();
    assert_eq!(status["policy"]["snapshots"], policy["snapshots"]);
    assert!(status["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("secretary.snapshots.v1")));
    assert!(c.list_projects().await.unwrap().is_empty());
    preview
}

fn send(key: &str) -> Value {
    json!({"action":"delegate","project":"app","request_id":key,"expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":"o1"})
}

async fn approve_team(c: &AdminClient, pending: Value) -> Value {
    assert_eq!(pending["status"], "confirm", "{pending}");
    assert_eq!(pending["personnel_changes"][0]["to"], "leader");
    assert_eq!(pending["personnel_changes"][1]["to"], "member");
    let decision = json!({"action":"confirm","operation_id":pending["operation_id"],
        "version":pending["version"],"approve":true});
    let (a, b) = tokio::join!(c.secretary(decision.clone()), c.secretary(decision));
    let result = a.unwrap();
    assert_eq!(result, b.unwrap());
    result
}

#[tokio::test]
async fn secretary_snapshot_intake_binds_plain_tree_team_goal_and_receipt() {
    let ws = TempWorkspace::new("intake");
    let source = ws.repo_dir("app");
    fs::write(source.join(".env"), "excluded").unwrap();
    let d = start(&ws);
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let p = configure(&c, &source, None).await;
    assert!(p["excluded"].as_array().unwrap().contains(&json!(".env")));
    let (one, two) = tokio::join!(c.secretary(send("take")), c.secretary(send("take")));
    let pending = one.unwrap();
    assert_eq!(pending, two.unwrap());
    assert!(c.list_projects().await.unwrap().is_empty());
    let receipt = approve_team(&c, pending).await;
    assert_eq!(receipt["status"], "done", "{receipt}");
    let steps = receipt["steps"].as_array().unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|s| s["action"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["import", "team", "create"]
    );
    let b = c.work("app", json!({"action":"list"})).await.unwrap();
    assert_eq!(b["automatic"], false);
    assert_eq!(b["seats"].as_object().unwrap().len(), 2);
    assert_eq!(b["leader"], "73001");
    assert_eq!(b["orders"].as_array().unwrap().len(), 1);
    let goal = &b["orders"][0];
    assert_eq!(goal["outcome"], "o1");
    assert_eq!(goal["id"], receipt["order_id"]);
    assert_eq!(goal["write_paths"], json!(["tests", "src/login"]));
    let base = c
        .work("app", json!({"action":"version.get","revision":1}))
        .await
        .unwrap();
    assert_eq!(base["root"], p["root"]);
    assert_eq!(steps[0]["receipt"]["import_id"], base["snapshot_id"]);
    assert_eq!(steps[0]["receipt"]["digest"], p["digest"]);
    assert_eq!(
        steps[2]["receipt"]["intake"],
        json!({"revision":1,"snapshot_id":base["snapshot_id"],"write_paths":goal["write_paths"]})
    );
    assert!(!source.join(".git").exists());
    assert_eq!(fs::read_to_string(source.join(".env")).unwrap(), "excluded");
    assert!(!receipt.to_string().contains(source.to_str().unwrap()));
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM secretary_snapshot_goals WHERE uid=? AND order_id=? AND op=?",
            rusqlite::params![
                b["instance"].as_str(),
                receipt["order_id"].as_str(),
                receipt["operation_id"].as_str()
            ],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    drop(db);
    drop(d);
    fs::write(source.join("README.md"), "external owner edit").unwrap();
    let _restart = start(&ws);
    assert_eq!(c.secretary(send("take")).await.unwrap(), receipt);
    let next = c.secretary(send("second")).await.unwrap();
    assert_eq!(next["steps"].as_array().unwrap().len(), 1);
    assert_eq!(
        next["steps"][0]["receipt"]["intake"],
        steps[2]["receipt"]["intake"]
    );
    assert_eq!(
        fs::read_to_string(source.join("README.md")).unwrap(),
        "external owner edit"
    );
    assert!(!source.join(".git").exists());
}

#[tokio::test]
async fn secretary_snapshot_intake_stops_on_changed_input_and_revocation() {
    let ws = TempWorkspace::new("stale");
    let _d = start(&ws);
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let source = ws.repo_dir("app");
    let p = configure(&c, &source, None).await;
    fs::write(source.join("README.md"), "unexpected").unwrap();
    let paused = approve_team(&c, c.secretary(send("stale")).await.unwrap()).await;
    assert_eq!(paused["status"], "waiting", "{paused}");
    assert!(paused["steps"].as_array().unwrap().is_empty());
    assert!(c.list_projects().await.unwrap().is_empty());
    assert!(!source.join(".git").exists());
    fs::write(source.join("README.md"), "# app\n").unwrap();
    assert_eq!(
        c.snapshots(inputs("app", &source, None)).await.unwrap()["digest"],
        p["digest"]
    );
    c.secretary(json!({"action":"configure","version":1,"policy":{}}))
        .await
        .unwrap();
    assert!(c.secretary(send("stale")).await.is_err());
    assert!(c.list_projects().await.unwrap().is_empty());
}

#[tokio::test]
async fn secretary_snapshot_intake_reads_a_pinned_commit_without_touching_the_checkout() {
    let ws = TempWorkspace::new("pinned");
    let _d = start(&ws);
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let source = ws.repo_dir("app");
    git(&source, &["init", "-q", "-b", "develop"]);
    git(&source, &["add", "README.md"]);
    git(&source, &["commit", "-qm", "initial"]);
    let commit = git(&source, &["rev-parse", "HEAD"]);
    let p = configure(&c, &source, Some(&commit)).await;
    git(&source, &["checkout", "-qb", "user-topic"]);
    fs::write(source.join("README.md"), "changed").unwrap();
    git(&source, &["commit", "-qam", "next"]);
    fs::write(source.join("README.md"), "unsaved content").unwrap();
    let before = git(&source, &["show-ref"]);
    let result = approve_team(&c, c.secretary(send("goal")).await.unwrap()).await;
    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(
        c.work("app", json!({"action":"version.get","revision":1}))
            .await
            .unwrap()["root"],
        p["root"]
    );
    assert_eq!(git(&source, &["show-ref"]), before);
    assert_eq!(git(&source, &["branch", "--show-current"]), "user-topic");
    assert_eq!(
        fs::read_to_string(source.join("README.md")).unwrap(),
        "unsaved content"
    );
}

#[tokio::test]
async fn secretary_snapshot_intake_rejects_expanded_paths_and_wrong_preview_identity() {
    let ws = TempWorkspace::new("paths");
    let _d = start(&ws);
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let path = ws.repo_dir("app");
    let (p, req) = approved(&c, inputs("app", &path, None), "direct").await;
    let policy = json!({"roots":{"app":path},"snapshots":{"app":{"digest":p["digest"],"write_paths":["tests"]}},"allow":["create"]});
    for (k, v) in [
        ("write_paths", json!(["../forbidden"])),
        ("write_paths", json!([".git"])),
        ("digest", json!("unknown")),
        ("commit", json!("HEAD")),
        ("automatic", json!(true)),
    ] {
        let mut bad = policy.clone();
        bad["snapshots"]["app"][k] = v;
        assert!(c
            .secretary(json!({"action":"configure","version":0,"policy":bad}))
            .await
            .is_err());
    }
    let mut bad = policy.clone();
    bad["roots"] = json!({});
    assert!(c
        .secretary(json!({"action":"configure","version":0,"policy":bad}))
        .await
        .is_err());
    let direct = c.snapshots(req).await.unwrap();
    let mut wrong = policy.clone();
    wrong["snapshots"]["app"]["digest"] = json!("b".repeat(64));
    assert!(c
        .secretary(json!({"action":"configure","version":0,"policy":wrong}))
        .await
        .is_err());
    let configured = c
        .secretary(json!({"action":"configure","version":0,"policy":policy}))
        .await
        .unwrap();
    assert_eq!(configured["bound_instances"]["app"], direct["uid"]);
    c.secretary(json!({"action":"access","version":1,"project":"app","instance":direct["uid"],"enabled":false})).await.unwrap();
    let status=c.secretary(json!({"action":"access","version":2,"project":"app","instance":direct["uid"],"enabled":true})).await.unwrap();
    assert!(status["policy"]["snapshots"]["app"].is_null());
}

#[tokio::test]
async fn secretary_snapshot_intake_resumes_after_publication_or_a_rolled_back_goal() {
    for (name, event, steps) in [
        ("published", "UPDATE OF bindings ON secretary_service", 0),
        ("goal", "INSERT ON secretary_snapshot_goals", 2),
        ("legacy", "INSERT ON secretary_snapshot_goals", 2),
    ] {
        let ws = TempWorkspace::new(name);
        let d = start(&ws);
        let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
        let source = ws.repo_dir("app");
        let preview = configure(&c, &source, None).await;
        let file = ws.state_dir().join("mailbox.sqlite3");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch(&format!(
            "CREATE TRIGGER interrupt BEFORE {event} BEGIN SELECT RAISE(ABORT,'interrupted'); END;"
        ))
            .unwrap();
        let partial = approve_team(&c, c.secretary(send(name)).await.unwrap()).await;
        assert_eq!(partial["status"], "waiting", "{partial}");
        assert_eq!(partial["steps"].as_array().unwrap().len(), steps);
        let b = c.work("app", json!({"action":"list"})).await.unwrap();
        assert!(b["orders"].as_array().unwrap().is_empty());
        let first = c
            .work("app", json!({"action":"version.get","revision":1}))
            .await
            .unwrap();
        assert_eq!(first["root"], preview["root"]);
        drop(d);
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute("DROP TRIGGER interrupt", [])
            .unwrap();
        let legacy = json!({"action":"send","project":"app","request_id":name,"text":send(name)["text"],"use_host":false});
        if name == "legacy" {
            // The previous local wire format used the same saved plan.
            rusqlite::Connection::open(&file)
                .unwrap()
                .execute(
                    "UPDATE secretary_requests SET input=? WHERE request_id=?",
                    rusqlite::params![legacy.to_string(), name],
                )
                .unwrap();
        }
        fs::rename(&source, ws.root.join("moved")).unwrap();
        let _restart = start(&ws);
        let request = if name == "legacy" {
            assert_eq!(c.secretary(legacy.clone()).await.unwrap(), partial);
            let mut preview = legacy.clone();
            preview["action"] = json!("preview");
            preview.as_object_mut().unwrap().remove("use_host");
            assert_eq!(c.secretary(preview).await.unwrap(), partial);
            assert_eq!(
                c.work("app", json!({"action":"list"})).await.unwrap()["orders"],
                json!([])
            );
            json!({"action":"resume","request_id":name,"operation_id":partial["operation_id"]})
        } else {
            send(name)
        };
        let result = c.secretary(request.clone()).await.unwrap();
        assert_eq!(result["status"], "done", "{result}");
        assert_eq!(result["operation_id"], partial["operation_id"]);
        assert_eq!(
            &result["steps"].as_array().unwrap()[..steps],
            partial["steps"].as_array().unwrap()
        );
        assert_eq!(
            result["steps"][0]["receipt"]["import_id"],
            first["snapshot_id"]
        );
        assert_eq!(
            result["steps"][2]["receipt"]["intake"]["snapshot_id"],
            first["snapshot_id"]
        );
        assert_eq!(result, c.secretary(request).await.unwrap());
        if name == "legacy" {
            assert_eq!(result, c.secretary(legacy).await.unwrap());
        }
        let b = c.work("app", json!({"action":"list"})).await.unwrap();
        assert_eq!(b["orders"].as_array().unwrap().len(), 1);
        assert!(!source.exists());
    }
}

#[tokio::test]
async fn secretary_snapshot_intake_never_adopts_an_identical_out_of_band_import() {
    let ws = TempWorkspace::new("external");
    let _d = start(&ws);
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let source = ws.repo_dir("app");
    let p = configure(&c, &source, None).await;
    fs::write(source.join("README.md"), "unapproved").unwrap();
    let paused = approve_team(&c, c.secretary(send("original")).await.unwrap()).await;
    assert_eq!(paused["status"], "waiting");
    fs::write(source.join("README.md"), "# app\n").unwrap();
    let (preview, mut req) = approved(&c, inputs("app", &source, None), "other").await;
    assert_eq!(preview["digest"], p["digest"]);
    let mut forged = req.clone();
    forged["request_id"] = json!(format!(
        "internal:secretary:{}",
        paused["next"]["id"].as_str().unwrap()
    ));
    assert!(c.snapshots(forged).await.is_err());
    let direct = c.snapshots(req.clone()).await.unwrap();
    req["request_id"] = json!("alias");
    assert_eq!(c.snapshots(req).await.unwrap(), direct);
    let again = c.secretary(send("original")).await.unwrap();
    assert_eq!(again["status"], "waiting", "{again}");
    assert!(again["steps"].as_array().unwrap().is_empty());
    assert!(c.secretary(send("other")).await.is_err());
    let b = c.work("app", json!({"action":"list"})).await.unwrap();
    assert!(b["leader"].is_null());
    assert!(b["orders"].as_array().unwrap().is_empty());
    let config = c.secretary(json!({"action":"status"})).await.unwrap();
    assert!(config["bound_instances"]["app"].is_null());
}

#[tokio::test]
async fn secretary_snapshot_intake_preserves_the_original_receipt_across_an_offline_restore() {
    let ws = TempWorkspace::new("intake-backup");
    let d = start(&ws);
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    configure(&c, &ws.repo_dir("app"), None).await;
    let receipt = approve_team(&c, c.secretary(send("restore")).await.unwrap()).await;
    assert_eq!(receipt["status"], "done");
    drop(d);
    let doctor = |args: &[&str]| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_mpa"))
            .current_dir(&ws.root)
            .env("HOME", &ws.root)
            .env("AGENT_CHANNEL_STATE_DIR", ws.state_dir())
            .env("AGENT_MEMORY_DIR", ws.memory_dir())
            .env("MPA_DATA_DIR", ws.data_dir())
            .env_remove("MPA_ADMIN_HTTP")
            .env_remove("AGENT_MEMORY_ADMIN_ENDPOINT")
            .arg("doctor")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let backup = doctor(&["--backup", "bundle"]);
    assert_eq!(
        backup["records"]["mailbox.sqlite3"]["secretary_snapshot_goals"],
        1
    );
    let restored = doctor(&[
        "--restore",
        "bundle",
        "--into",
        "target",
        "--digest",
        backup["sha256"].as_str().unwrap(),
    ]);
    assert_eq!(restored["phase"], "isolated");
    assert_eq!(restored["audit"]["counts"]["secretary_snapshot_goals"], 1);
    let db = rusqlite::Connection::open_with_flags(
        ws.root.join("target/copy/state/mailbox.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (text, snap, paths): (String, String, String) = db
        .query_row(
            "SELECT json_extract(r.input,'$.text'),s.snapshot_id,s.write_paths
         FROM secretary_requests r JOIN secretary_snapshot_goals s USING(op)
         WHERE s.op=? AND s.uid=? AND s.order_id=? AND s.revision=1",
            rusqlite::params![
                receipt["operation_id"].as_str(),
                receipt["instance"].as_str(),
                receipt["order_id"].as_str()
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(text, send("restore")["text"]);
    assert_eq!(snap, receipt["steps"][0]["receipt"]["import_id"]);
    assert_eq!(
        serde_json::from_str::<Value>(&paths).unwrap(),
        json!(["tests", "src/login"])
    );
}

#[tokio::test]
async fn secretary_followup_intake_replays_without_delivery_or_schedule_authority() {
    let ws = TempWorkspace::new("followup");
    let d = start(&ws);
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let source = ws.repo_dir("app");
    configure(&c, &source, None).await;
    let mut policy = c.secretary(json!({"action":"status"})).await.unwrap()["policy"].clone();
    for zone in ["Asia/Shanghai", "UTC+99:00", "UTC-08:65"] {
        policy["timezone"] = json!(zone);
        assert!(c
            .secretary(json!({"action":"configure","version":1,"policy":policy}))
            .await
            .is_err());
    }
    policy["timezone"] = json!("UTC-03:30");
    let cfg = c
        .secretary(json!({"action":"configure","version":1,"policy":policy}))
        .await
        .unwrap();
    assert!(cfg["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("secretary.followups.v1")));
    assert!(cfg["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("delivery.plan.v1")));
    let remote = AdminClient::connect_http(&d.http_url, Some(d.token.clone())).unwrap();
    assert!(remote
        .work("app", json!({"action":"delivery.plan"}))
        .await
        .unwrap_err()
        .contains("delivery_plan_local_only"));
    let req = json!({"action":"delegate","project":"app","request_id":"roadmap","expected_policy_version":2,"operation":{"kind":"create","work_kind":"change","takeover":true,"follow_up":{"archive":true,"pull_request_base":"develop","next_morning":true}},"text":"o1"});
    let mut bypass = req.clone();
    bypass["follow_up"] = json!({"deliveries":[{"method":"archive","destination":"override"}]});
    assert!(c.secretary(bypass).await.is_err());
    let (x, y) = tokio::join!(c.secretary(req.clone()), c.secretary(req.clone()));
    let pending = x.unwrap();
    assert_eq!(pending, y.unwrap());
    let result = approve_team(&c, pending).await;
    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(result["steps"].as_array().unwrap().len(), 3);
    let next = &result["follow_up"];
    assert_eq!(next["deliveries"][1]["merge"], false);
    assert_eq!(next["timezone"], "UTC-03:30");
    assert_eq!(next["due_ms"].as_i64().unwrap() % 86400000, 45000000);
    let b = c.work("app", json!({"action":"list"})).await.unwrap();
    assert_eq!(b["automatic"], false);
    assert_eq!(b["deliveries"], json!([]));
    assert_eq!(b["orders"][0]["delivery_requests"], next["deliveries"]);
    assert_eq!(b["orders"][0]["outcome"], "o1");
    assert!(!source.join(".git").exists());
    drop(d);
    let _restart = start(&ws);
    assert_eq!(c.secretary(req).await.unwrap(), result);
    let items = c
        .secretary(json!({"action":"matters","project":"app"}))
        .await
        .unwrap();
    assert_eq!(items["matters"].as_array().unwrap().len(), 1);
    assert_eq!(items["matters"][0]["due_ms"], next["due_ms"]);
    assert_eq!(items["matters"][0]["order_id"], result["order_id"]);
}

#[tokio::test]
async fn workbench_retires_session_interpretation_before_host_dispatch() {
    let ws = TempWorkspace::new("interpret-retired");
    let _daemon = start(&ws);
    let client = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let status = client.secretary(json!({"action":"status"})).await.unwrap();
    assert!(!status["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("secretary.interpret.v1")));
    let err=client.secretary(json!({"action":"draft","step":"interpret","permit":"utterance_only","request_id":"retired","text":"x"})).await.unwrap_err();
    assert!(err.contains("use_project_assistant_v2"), "{err}");
}
