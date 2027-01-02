use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

async fn capture(c: &AdminClient, key: &str, parents: Vec<&str>) -> Value {
    let p = c
        .snapshots(json!({"project":"app","action":"preview"}))
        .await
        .unwrap();
    assert_eq!(p["issues"], json!([]));
    c.snapshots(json!({"project":"app","uid":p["uid"],"action":"capture","expected_root":p["root"],"request_id":key,"parents":parents})).await.unwrap()
}

#[tokio::test]
async fn snapshots_round_trip_retry_scope_merge_and_retain() {
    let ws = TempWorkspace::new("snap");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let d = start();
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("app");
    c.create_project("app", &root, false).await.unwrap();
    c.create_project("other", &ws.repo_dir("other"), false)
        .await
        .unwrap();
    let http = AdminClient::connect_http(&d.http_url, Some(d.token.clone())).unwrap();
    let preview = json!({"project":"app","action":"preview"});
    assert!(http.snapshots(preview.clone()).await.is_err());
    fs::create_dir(root.join("empty")).unwrap();
    fs::write(root.join("工具"), [0, 0xff]).unwrap();
    fs::set_permissions(root.join("工具"), fs::Permissions::from_mode(0o700)).unwrap();
    symlink("工具", root.join("alias")).unwrap();
    fs::write(root.join(".env"), "fixture").unwrap();
    fs::write(root.join("private.pem"), "fixture").unwrap();
    let p = c.snapshots(preview).await.unwrap();
    for path in [".git", ".env", "private.pem"] {
        assert!(
            p["excluded"].as_array().unwrap().contains(&json!(path)),
            "{p}"
        );
    }
    let uid = &p["uid"];
    let base = capture(&c, "same", vec![]).await;
    let id = base["id"].as_str().unwrap();
    let same = capture(&c, "another", vec![]).await;
    assert_ne!(base["id"], same["id"]);
    assert_eq!(base["root"], same["root"]);
    assert_eq!(base["format"], "mpa-tree-v1-sha256");
    let check = json!({"project":"app","action":"verify","id":id});
    assert_eq!(
        c.snapshots(check.clone()).await.unwrap()["root"],
        base["root"]
    );
    assert!(c
        .snapshots(json!({"project":"other","action":"verify","id":id}))
        .await
        .is_err());
    assert!(c
        .snapshots(json!({"project":"app","action":"publish","id":id}))
        .await
        .is_err());
    fs::write(root.join("README.md"), "left").unwrap();
    let retry = json!({"project":"app","uid":uid,"action":"capture","expected_root":base["root"],"request_id":"same"});
    assert_eq!(c.snapshots(retry.clone()).await.unwrap(), base);
    let mut stale = retry.clone();
    stale["request_id"] = json!("fresh");
    assert!(c.snapshots(stale).await.is_err());
    let left = capture(&c, "left", vec![id]).await;
    let mut different = retry.clone();
    different["expected_root"] = left["root"].clone();
    assert!(c.snapshots(different).await.is_err());
    fs::write(root.join("README.md"), "# app\n").unwrap();
    fs::write(root.join("new"), "right").unwrap();
    let right = capture(&c, "right", vec![id]).await;
    let merge = json!({"project":"app","uid":uid,"action":"merge","base":id,"left":left["id"],"right":right["id"],"request_id":"merge"});
    let both = c.snapshots(merge.clone()).await.unwrap();
    assert_eq!(both["parents"], json!([left["id"], right["id"]]));
    let diff = c
        .snapshots(json!({"project":"app","action":"diff","from":id,"to":both["id"]}))
        .await
        .unwrap();
    assert_eq!(diff["changes"], json!(["README.md", "new"]));
    let restore = json!({"project":"app","action":"restore","id":both["id"],"request_id":"read"});
    let mut bound = restore.clone();
    bound["expected"] = json!({"instance":uid,"root":both["root"]});
    for field in ["instance", "root"] {
        let mut changed = bound.clone();
        changed["expected"][field] = Value::String("stale".into());
        assert!(c.snapshots(changed).await.is_err());
    }
    let restored = c.snapshots(restore.clone()).await.unwrap();
    assert_eq!(c.snapshots(bound).await.unwrap(), restored);
    let dest = Path::new(restored["path"].as_str().unwrap());
    assert!(dest.join("empty").is_dir());
    assert_eq!(fs::read(dest.join("工具")).unwrap(), [0, 0xff]);
    assert_ne!(fs::metadata(dest.join("工具")).unwrap().mode() & 0o111, 0);
    assert_eq!(
        fs::read_link(dest.join("alias")).unwrap(),
        Path::new("工具")
    );
    assert_eq!(fs::read(dest.join("README.md")).unwrap(), b"left");
    assert_eq!(fs::read(dest.join("new")).unwrap(), b"right");
    assert!(!dest.join(".env").exists());
    assert_eq!(c.snapshots(restore.clone()).await.unwrap(), restored);
    fs::write(dest.join("new"), "local").unwrap();
    assert!(c.snapshots(restore).await.is_err());
    assert_eq!(fs::read(dest.join("new")).unwrap(), b"local");
    fs::write(root.join("README.md"), "also changed").unwrap();
    let conflict = capture(&c, "overlap", vec![id]).await;
    let mut overlap = merge.clone();
    overlap["request_id"] = json!("conflict");
    overlap["right"] = conflict["id"].clone();
    assert_eq!(
        c.snapshots(overlap).await.unwrap()["conflicts"],
        json!(["README.md"])
    );
    let release = json!({"project":"app","action":"release","id":same["id"]});
    c.snapshots(release).await.unwrap();
    let gc = json!({"project":"app","action":"preview_gc"});
    assert_eq!(c.snapshots(gc.clone()).await.unwrap()["ids"], json!([]));
    drop(d);
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    // Model elapsed retention without exposing a clock override in the API.
    db.execute("UPDATE snapshot_operations SET updated_ms=1", [])
        .unwrap();
    drop(db);
    let _daemon = start();
    let plan = c.snapshots(gc.clone()).await.unwrap();
    assert_eq!(plan["ids"], json!([same["id"]]));
    c.snapshots(json!({"project":"app","action":"retain","id":same["id"]}))
        .await
        .unwrap();
    assert!(c
        .snapshots(json!({"project":"app","action":"gc","uid":uid,"token":plan["token"]}))
        .await
        .is_err());
    assert_eq!(c.snapshots(check).await.unwrap()["root"], base["root"]);
    assert_eq!(c.snapshots(merge).await.unwrap(), both);
    assert_eq!(c.snapshots(retry).await.unwrap(), base);
}

#[tokio::test]
async fn snapshots_recover_only_durable_objects_and_resume_collection() {
    let ws = TempWorkspace::new("snap-recovery");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let d = start();
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("app");
    c.create_project("app", &root, false).await.unwrap();
    let p = c
        .snapshots(json!({"project":"app","action":"preview"}))
        .await
        .unwrap();
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute_batch("CREATE TRIGGER stop_publish BEFORE INSERT ON snapshots BEGIN SELECT RAISE(ABORT,'test power loss'); END;").unwrap();
    let req = json!({"project":"app","uid":p["uid"],"action":"capture","expected_root":p["root"],"request_id":"pending"});
    assert!(c.snapshots(req.clone()).await.is_err());
    drop(d);
    let id: String = db
        .query_row(
            "SELECT id FROM snapshot_operations WHERE state='writing'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM snapshots", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(count(), 0);
    fs::write(root.join("README.md"), "different").unwrap();
    db.execute("DROP TRIGGER stop_publish", []).unwrap();
    let d = start();
    assert_eq!(count(), 1);
    assert_eq!(c.snapshots(req.clone()).await.unwrap()["id"], id);
    let kept = capture(&c, "keep", vec![]).await;
    c.snapshots(json!({"project":"app","action":"release","id":id}))
        .await
        .unwrap();
    drop(d);
    db.execute("UPDATE snapshot_operations SET updated_ms=1", [])
        .unwrap();
    db.execute_batch("CREATE TRIGGER stop_collection BEFORE UPDATE ON snapshot_operations WHEN new.state='collected' BEGIN SELECT RAISE(ABORT,'test power loss'); END;").unwrap();
    let d = start();
    let plan = c
        .snapshots(json!({"project":"app","action":"preview_gc"}))
        .await
        .unwrap();
    assert_eq!(plan["ids"], json!([id]));
    let execute = json!({"project":"app","uid":p["uid"],"action":"gc","token":plan["token"]});
    assert!(c.snapshots(execute).await.is_err());
    drop(d);
    db.execute("DROP TRIGGER stop_collection", []).unwrap();
    let _d = start();
    assert_eq!(
        db.query_row(
            "SELECT state FROM snapshot_operations WHERE id=?",
            [&id],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "collected"
    );
    assert!(c.snapshots(req).await.is_err());
    assert_eq!(
        c.snapshots(json!({"project":"app","action":"verify","id":kept["id"]}))
            .await
            .unwrap()["root"],
        kept["root"]
    );
}

#[tokio::test]
async fn snapshots_missing_objects_broken_private_store_and_reused_name_fail_closed() {
    let ws = TempWorkspace::new("snap-missing");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let d = start();
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let source = ws.repo_dir("app");
    c.create_project("app", &source, false).await.unwrap();
    let base = capture(&c, "safe", vec![]).await;
    let check = json!({"project":"app","action":"verify","id":base["id"]});
    let git = ws
        .data_dir()
        .join("snapshots")
        .join(format!("{}.git", base["uid"].as_str().unwrap()));
    assert_eq!(git.metadata().unwrap().mode() & 0o077, 0);
    let config = git.join("config");
    let saved = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!("{saved}\n[remote \"bad\"]\nurl=file:///unavailable\n"),
    )
    .unwrap();
    assert!(c.snapshots(check.clone()).await.is_err());
    fs::write(config, saved).unwrap();
    let info = git.join("objects/info/alternates");
    fs::write(&info, "/unavailable\n").unwrap();
    assert!(c.snapshots(check.clone()).await.is_err());
    fs::remove_file(info).unwrap();
    c.snapshots(check.clone()).await.unwrap();
    drop(d);
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    db.execute("DELETE FROM snapshot_pins", []).unwrap();
    db.execute("DELETE FROM snapshot_mappings", []).unwrap();
    db.execute("DELETE FROM snapshots", []).unwrap();
    db.execute("UPDATE snapshot_operations SET state='writing'", [])
        .unwrap();
    let refs = git.join("refs/mpa/snapshots");
    fs::rename(refs.join(base["id"].as_str().unwrap()), git.join("lost")).unwrap();
    let _d = start();
    let listed = c
        .snapshots(json!({"project":"app","action":"list"}))
        .await
        .unwrap();
    assert_eq!(listed["items"][0]["state"], "quarantined");
    assert!(c.snapshots(check.clone()).await.is_err());
    let stale = json!({"project":"app","uid":base["uid"],"action":"capture","request_id":"safe","expected_root":base["root"]});
    let recovered = c.snapshots(stale.clone()).await.unwrap();
    assert_eq!(recovered, base);
    fs::rename(git.join("objects"), git.join("missing")).unwrap();
    assert!(c.snapshots(check.clone()).await.is_err());
    assert!(c
        .snapshots(
            json!({"project":"app","action":"restore","request_id":"broken","id":base["id"]})
        )
        .await
        .is_err());
    fs::rename(git.join("missing"), git.join("objects")).unwrap();
    c.delete_project("app", true).await.unwrap();
    c.create_project("app", &ws.repo_dir("new"), false)
        .await
        .unwrap();
    assert!(c.snapshots(stale).await.is_err());
    assert!(c.snapshots(check).await.is_err());
    let listed = c
        .snapshots(json!({"project":"app","action":"list"}))
        .await
        .unwrap();
    assert_ne!(listed["uid"], base["uid"]);
    assert_eq!(listed["items"], json!([]));
}

#[tokio::test]
async fn concurrent_snapshot_replays_share_verified_bytes_and_never_overwrite_a_view() {
    let ws = TempWorkspace::new("snap-race");
    let _d = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("app");
    c.create_project("app", &root, false).await.unwrap();
    for i in 0..160 {
        fs::write(root.join(i.to_string()), i.to_string()).unwrap();
    }
    let p = c
        .snapshots(json!({"action":"preview","project":"app"}))
        .await
        .unwrap();
    let request = json!({"action":"capture","request_id":"same","project":"app","uid":p["uid"],"expected_root":p["root"]});
    let captures = futures_util::future::try_join_all((0..6).map(|_| c.snapshots(request.clone())))
        .await
        .unwrap();
    assert!(captures.iter().all(|v| v == &captures[0]));
    let read =
        json!({"action":"restore","id":captures[0]["id"],"request_id":"one-view","project":"app"});
    let receipts = futures_util::future::try_join_all((0..10).map(|_| c.snapshots(read.clone())))
        .await
        .unwrap();
    assert!(receipts.iter().all(|v| v == &receipts[0]));
    let path = Path::new(receipts[0]["path"].as_str().unwrap());
    fs::write(path.join("extra"), "unrelated").unwrap();
    assert!(c.snapshots(read).await.is_err());
    assert_eq!(fs::read(path.join("extra")).unwrap(), b"unrelated");
}
