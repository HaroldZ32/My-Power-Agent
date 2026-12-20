use super::*;

fn inputs(name: &str, source: &Path, commit: Option<&str>) -> Value {
    json!({"project":name,"action":"preview_import","location":source,"commit":commit})
}

async fn approved(c: &AdminClient, mut req: Value, key: &str) -> (Value, Value) {
    let preview = c.snapshots(req.clone()).await.unwrap();
    assert_eq!(preview["issues"], json!([]), "{preview}");
    assert!(preview["digest"].is_string());
    req["action"] = json!("import");
    req["digest"] = preview["digest"].clone();
    req["request_id"] = json!(key);
    (preview, req)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Example",
            "-c",
            "user.email=fixture@mpa.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[tokio::test]
async fn import_plain_and_empty_directories_binds_preview_without_creating_git() {
    let ws = TempWorkspace::new("bases");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let d = start();
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let source = ws.root.join("plain");
    fs::create_dir(&source).unwrap();
    let (empty, request) = approved(&c, inputs("empty", &source, None), "empty-1").await;
    assert_eq!(empty["paths"], json!([]));
    assert!(c.list_projects().await.unwrap().is_empty());
    let (one, two) = tokio::join!(c.snapshots(request.clone()), c.snapshots(request.clone()));
    let receipt = one.unwrap();
    assert_eq!(two.unwrap(), receipt);
    assert_eq!(fs::read_dir(&source).unwrap().count(), 0);
    assert_eq!(receipt["snapshot"]["root"], empty["root"]);
    assert!(c
        .get_project("empty")
        .await
        .unwrap()
        .hub_git_path
        .is_empty());
    assert!(!ws.data_dir().join("workspaces/empty").exists());
    assert_eq!(
        c.work("empty", json!({"action":"list"})).await.unwrap()["enabled"],
        true
    );
    let source = ws.repo_dir("plain2");
    fs::write(source.join(".env"), "fixture").unwrap();
    let (p, stale) = approved(&c, inputs("files", &source, None), "directory").await;
    assert_eq!(p["excluded"], json!([".env"]));
    fs::write(source.join("new"), b"new").unwrap();
    assert!(c.snapshots(stale).await.is_err());
    assert!(c.get_project("files").await.is_err());
    let (_, fresh) = approved(&c, inputs("files", &source, None), "directory").await;
    let created = c.snapshots(fresh.clone()).await.unwrap();
    let mut second = fresh.clone();
    second["request_id"] = json!("duplicate");
    assert_eq!(c.snapshots(second.clone()).await.unwrap(), created);
    let id = &created["snapshot"]["id"];
    assert!(!source.join(".git").exists());
    assert!(c
        .snapshots(inputs("state", &ws.state_dir(), None))
        .await
        .is_err());
    assert!(c
        .snapshots(inputs("data", &ws.data_dir(), None))
        .await
        .is_err());
    assert!(c
        .snapshots(inputs("ancestor", &ws.root, None))
        .await
        .is_err());
    fs::rename(&source, ws.root.join("away")).unwrap();
    drop(d);
    let _d = start();
    assert_eq!(c.snapshots(request).await.unwrap(), receipt);
    assert_eq!(c.snapshots(fresh.clone()).await.unwrap(), created);
    let out = c
        .snapshots(json!({"project":"files","action":"restore","id":id,"request_id":"read"}))
        .await
        .unwrap();
    let restored = Path::new(out["path"].as_str().unwrap());
    assert_eq!(fs::read(restored.join("new")).unwrap(), b"new");
    assert!(!restored.join(".env").exists());
    assert!(c
        .snapshots(json!({"project":"files","action":"release","id":id}))
        .await
        .is_ok());
    let rows = c
        .snapshots(json!({"project":"files","action":"list"}))
        .await
        .unwrap();
    assert_eq!(rows["items"][0]["pins"][0][0], "baseline");
    let other = ws.data_dir().join("workspaces/files");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("unrelated"), "keep").unwrap();
    c.delete_project("files", true).await.unwrap();
    assert_eq!(fs::read(other.join("unrelated")).unwrap(), b"keep");
    fs::rename(other, ws.data_dir().join("moved")).unwrap();
    fs::rename(ws.root.join("away"), &source).unwrap();
    // All acknowledged keys remain bound to the deleted UID. A duplicate
    // receipt must never create a replacement in a later invocation.
    assert!(c.snapshots(second).await.is_err());
    assert!(c.snapshots(fresh).await.is_err());
    assert!(c.get_project("files").await.is_err());
}

#[tokio::test]
async fn bare_source_requires_a_commit_and_is_excluded_from_parent_imports() {
    let ws = TempWorkspace::new("bare-import");
    let _d = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let source = ws.repo_dir("origin");
    git(&source, &["init", "-q"]);
    git(&source, &["add", "."]);
    git(&source, &["commit", "-qm", "start"]);
    let full = git(&source, &["rev-parse", "HEAD"]);
    let parent = ws.repo_dir("plain");
    let bare = parent.join("mirror");
    git(
        &parent,
        &[
            "clone",
            "--bare",
            "--no-local",
            source.to_str().unwrap(),
            "mirror",
        ],
    );
    let (p, _) = approved(&c, inputs("plain", &parent, None), "read").await;
    assert_eq!(p["excluded"], json!(["mirror"]));
    assert_eq!(p["paths"], json!(["README.md"]));
    for path in [bare.clone(), bare.join("objects"), source.join(".git/refs")] {
        assert!(c.snapshots(inputs("denied", &path, None)).await.is_err());
    }
    let (p, req) = approved(&c, inputs("mirror", &bare, Some(&full)), "one").await;
    assert_eq!(p["paths"], json!(["README.md"]));
    let saved = c.snapshots(req).await.unwrap();
    assert_eq!(saved["snapshot"]["root"], p["root"]);
    assert!(c
        .snapshots(json!({"project":"mirror","action":"preview"}))
        .await
        .is_err());
}

#[tokio::test]
async fn explicit_commit_skips_dirty_files_and_cannot_execute_checkout_filters() {
    let ws = TempWorkspace::new("commit");
    let _d = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("demo");
    git(&root, &["init", "-q"]);
    fs::write(root.join("credentials.json"), "test data").unwrap();
    fs::write(root.join("exec"), [0, 1, 255]).unwrap();
    std::os::unix::fs::symlink("exec", root.join("alias")).unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "v1"]);
    let v1 = git(&root, &["rev-parse", "HEAD"]);
    fs::write(root.join("README.md"), "second").unwrap();
    git(&root, &["commit", "-qam", "v2"]);
    let v2 = git(&root, &["rev-parse", "HEAD"]);
    fs::write(root.join("README.md"), "third").unwrap();
    fs::write(root.join("untracked"), b"dirty").unwrap();
    fs::write(root.join(".git/info/attributes"), "* filter=unsafe\n").unwrap();
    git(
        &root,
        &["config", "filter.unsafe.clean", "touch filter-ran; cat"],
    );
    git(
        &root,
        &["config", "filter.unsafe.smudge", "touch filter-ran; cat"],
    );
    let index = fs::read(root.join(".git/index")).unwrap();
    for version in ["HEAD", "--help", "HEAD~1", &"0".repeat(40)] {
        assert!(c
            .snapshots(inputs("demo", &root, Some(version)))
            .await
            .is_err());
    }
    let (p, req) = approved(&c, inputs("demo", &root, Some(&v1)), "from-git").await;
    assert_eq!(p["source"]["version"], v1);
    assert_eq!(p["working_changes"], json!(["README.md", "untracked"]));
    assert!(p["excluded"]
        .as_array()
        .unwrap()
        .contains(&json!("credentials.json")));
    let a = c.snapshots(req.clone()).await.unwrap();
    assert_eq!(a, c.snapshots(req.clone()).await.unwrap());
    let mut duplicate = req.clone();
    duplicate["request_id"] = json!("another");
    assert_eq!(
        c.snapshots(duplicate).await.unwrap()["snapshot"]["id"],
        a["snapshot"]["id"]
    );
    let mut changed = req.clone();
    changed["commit"] = json!(v2);
    assert!(c.snapshots(changed).await.is_err());
    let out=c.snapshots(json!({"action":"restore","project":"demo","id":a["snapshot"]["id"],"request_id":"inspect"})).await.unwrap();
    let dest = Path::new(out["path"].as_str().unwrap());
    assert_eq!(fs::read(dest.join("README.md")).unwrap(), b"# demo\n");
    assert_eq!(fs::read(dest.join("alias")).unwrap(), [0, 1, 255]);
    assert!(!dest.join("credentials.json").exists() && !dest.join("untracked").exists());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), v2);
    assert_eq!(fs::read(root.join("README.md")).unwrap(), b"third");
    assert!(!root.join("filter-ran").exists() && !root.join(".git/filter-ran").exists());
}

#[tokio::test]
async fn interrupted_snapshot_import_recovers_the_same_verified_baseline_atomically() {
    let ws = TempWorkspace::new("base-crash");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let d = start();
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("plain");
    let (p, req) = approved(&c, inputs("app", &root, None), "attempt").await;
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute_batch("CREATE TRIGGER power_loss BEFORE INSERT ON snapshot_projects BEGIN SELECT RAISE(ABORT,'test interruption'); END;").unwrap();
    assert!(c.snapshots(req.clone()).await.is_err());
    assert!(c.list_projects().await.unwrap().is_empty());
    let pending = c
        .snapshots(json!({"project":"app","action":"pending_imports"}))
        .await
        .unwrap();
    let reserved = &pending["imports"][0]["snapshot"];
    assert_eq!(reserved["root"], p["root"]);
    assert!(c.create_project("app", &root, false).await.is_err());
    assert!(!root.join(".git").exists());
    drop(d);
    db.execute("DROP TRIGGER power_loss", []).unwrap();
    fs::write(root.join("README.md"), "unrelated").unwrap();
    let _d = start();
    let current = c.get_project("app").await.unwrap();
    assert_eq!(current.snapshot_id.as_deref(), reserved["id"].as_str());
    let repeated = c.snapshots(req).await.unwrap();
    assert_eq!(repeated["snapshot"], *reserved);
    assert_eq!(c.list_projects().await.unwrap().len(), 1);
    assert!(c
        .snapshots(json!({"project":"app","action":"cancel_import","id":reserved["id"]}))
        .await
        .is_err());
    assert_eq!(
        c.snapshots(json!({"project":"app","action":"pending_imports"}))
            .await
            .unwrap()["imports"],
        json!([])
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshot_mappings", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn cancelled_snapshot_import_never_rebinds_and_cannot_modify_a_replacement() {
    let ws = TempWorkspace::new("base-stop");
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let d = start();
    let c = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let root = ws.repo_dir("source");
    let (_, req) = approved(&c, inputs("app", &root, None), "pending").await;
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute_batch("CREATE TRIGGER abort_import BEFORE INSERT ON projects BEGIN SELECT RAISE(ABORT,'test interruption'); END;").unwrap();
    assert!(c.snapshots(req.clone()).await.is_err());
    let pending = c
        .snapshots(json!({"project":"app","action":"pending_imports"}))
        .await
        .unwrap();
    let id = &pending["imports"][0]["snapshot"]["id"];
    let cancel = json!({"project":"app","action":"cancel_import","id":id});
    assert_eq!(
        c.snapshots(cancel.clone()).await.unwrap(),
        c.snapshots(cancel).await.unwrap()
    );
    db.execute("DROP TRIGGER abort_import", []).unwrap();
    drop(d);
    let _d = start();
    assert!(c.list_projects().await.unwrap().is_empty());
    assert!(c.snapshots(req.clone()).await.is_err());
    let (_, replacement) = approved(&c, inputs("app", &root, None), "new-id").await;
    let next = c.snapshots(replacement).await.unwrap();
    assert_ne!(next["snapshot"]["id"], *id);
    assert!(c.snapshots(req).await.is_err());
    assert!(!root.join(".git").exists());
}

#[path = "secretary_intake.rs"]
mod secretary_intake;

#[path = "intake_drafts.rs"]
mod intake_drafts;
