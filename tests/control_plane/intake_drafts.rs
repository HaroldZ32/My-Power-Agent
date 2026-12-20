use super::*;

fn start(ws: &TempWorkspace) -> HttpDaemonProcess {
    HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir())
}

fn client(ws: &TempWorkspace) -> AdminClient {
    AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE))
}

fn step(view: &Value, name: &str, key: &str) -> Value {
    json!({"action":"intake","step":name,"draft_id":view["draft_id"],"revision":view["revision"],"request_id":key})
}

fn import(view: &Value, key: &str) -> Value {
    let mut r = step(view, "approve", key);
    r["review_id"] = view["review_id"].clone();
    r
}

async fn get(c: &AdminClient, view: &Value) -> Value {
    c.secretary(json!({"action":"intake","step":"get","draft_id":view["draft_id"]}))
        .await
        .unwrap()
}

#[tokio::test]
async fn intake_missing_fields_private_review_and_import_receipt_survive_restart() {
    let ws = TempWorkspace::new("draft");
    let source = ws.repo_dir("plain");
    fs::write(source.join(".env"), "excluded-content").unwrap();
    let daemon = start(&ws);
    let c = client(&ws);
    let first = json!({"action":"intake","step":"start","request_id":"first","project":"plain",
        "text":"接入 plain，补登录","goal":"补登录"});
    let draft = c.secretary(first.clone()).await.unwrap();
    assert_eq!(draft["next"], "location");
    assert_eq!(draft["revision"], 1);
    assert_eq!(c.secretary(first.clone()).await.unwrap(), draft);
    let mut different = first.clone();
    different["goal"] = json!("另一件事");
    assert!(c.secretary(different).await.is_err());
    let mut update = step(&draft, "edit", "second");
    update["location"] = json!(source);
    update["write_paths"] = json!(["tests", "src"]);
    let v = c.secretary(update.clone()).await.unwrap();
    assert_eq!(v["status"], "review", "{v}");
    assert_eq!(v["source"]["paths"], json!(["README.md"]));
    assert!(v["source"]["excluded"]
        .as_array()
        .unwrap()
        .contains(&json!(".env")));
    assert!(!v.to_string().contains("excluded-content"));
    assert_eq!(v["write_paths"], json!(["src", "tests"]));
    assert_eq!(v["goal"], "补登录");
    assert!(v["review_id"].is_string());
    assert!(c.list_projects().await.unwrap().is_empty());
    assert!(!source.join(".git").exists());
    assert!(c.secretary(step(&draft, "cancel", "stale")).await.is_err());
    fs::write(source.join("README.md"), "another").unwrap();
    assert_eq!(c.secretary(update).await.unwrap(), v);
    assert!(c.secretary(import(&v, "changed")).await.is_err());
    let fresh = c.secretary(step(&v, "edit", "refresh")).await.unwrap();
    assert_ne!(fresh["review_id"], v["review_id"]);
    let request = import(&fresh, "approved");
    let (one, two) = tokio::join!(c.secretary(request.clone()), c.secretary(request.clone()));
    let done = one.unwrap();
    assert_eq!(done, two.unwrap());
    let board = c.work("plain", json!({"action":"list"})).await.unwrap();
    assert_eq!(board["instance"], done["instance"]);
    assert_eq!(board["automatic"], false);
    assert_eq!(board["orders"], json!([]));
    assert_eq!(done["next"], "team");
    assert_eq!(done["steps"].as_array().unwrap().len(), 1);
    assert_eq!(done["steps"][0]["action"], "import");
    assert_eq!(done["steps"][0]["digest"], fresh["source"]["digest"]);
    assert!(!source.join(".git").exists());
    drop(daemon);
    fs::rename(&source, ws.root.join("moved")).unwrap();
    let _daemon = start(&ws);
    let c = client(&ws);
    assert_eq!(get(&c, &done).await, done);
    assert_eq!(c.secretary(request).await.unwrap(), done);
    let cancelled = c.secretary(step(&done, "cancel", "stop")).await.unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["steps"], done["steps"]);
    assert_eq!(c.list_projects().await.unwrap().len(), 1);
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM secretary_messages WHERE body LIKE '%接入 plain%' OR body LIKE '%/repos/%'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
}

#[tokio::test]
async fn intake_git_uses_reviewed_commit_and_reports_dirty_files_without_touching_index() {
    let ws = TempWorkspace::new("draft-git");
    let repo = ws.repo_dir("source");
    git(&repo, &["init", "-q", "-b", "develop"]);
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-qm", "initial"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("README.md"), "dirty").unwrap();
    fs::write(repo.join("pending"), "extra").unwrap();
    let index = fs::read(repo.join(".git/index")).unwrap();
    let _daemon = start(&ws);
    let c = client(&ws);
    let first = c
        .secretary(json!({"action":"intake","step":"start","request_id":"git","location":repo}))
        .await
        .unwrap();
    assert_eq!(first["next"], "project");
    let mut edit = step(&first, "edit", "name");
    edit["project"] = json!("app");
    let v = c.secretary(edit).await.unwrap();
    assert_eq!(v["source"]["commit"], head);
    assert_eq!(
        v["source"]["working_changes"],
        json!(["README.md", "pending"])
    );
    assert_eq!(v["source"]["paths"], json!(["README.md"]));
    assert_eq!(v["write_paths"], json!([]));
    fs::write(repo.join("README.md"), "even dirtier").unwrap();
    assert!(c.secretary(import(&v, "changed")).await.is_err());
    let fresh = c.secretary(step(&v, "edit", "again")).await.unwrap();
    let done = c.secretary(import(&fresh, "approved")).await.unwrap();
    assert_eq!(done["next"], "done");
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    let base = c
        .work("app", json!({"action":"version.get","revision":1}))
        .await
        .unwrap();
    assert_eq!(base["root"], v["source"]["root"]);
    assert_eq!(
        fs::read_to_string(repo.join("README.md")).unwrap(),
        "even dirtier"
    );
}

#[tokio::test]
async fn intake_creation_needs_a_current_review_and_cannot_take_an_existing_name() {
    let ws = TempWorkspace::new("draft-new");
    let dir = ws.root.join("missing");
    let _daemon = start(&ws);
    let c = client(&ws);
    let mut r =
        json!({"action":"intake","step":"start","request_id":"new","project":"app","location":dir});
    let v = c.secretary(r.clone()).await.unwrap();
    assert_eq!(v["source"]["kind"], "new");
    assert!(!dir.exists());
    let mut invalid = step(&v, "edit", "escape");
    invalid["write_paths"] = json!(["../secret"]);
    assert!(c.secretary(invalid).await.is_err());
    let mut altered = import(&v, "tamper");
    altered["review_id"] = json!("wrong");
    assert!(c.secretary(altered).await.is_err());
    let _ = c
        .secretary(json!({"action":"configure","version":0,"policy":{"allow":["create"]}}))
        .await
        .unwrap();
    assert!(c.secretary(import(&v, "stale-policy")).await.is_err());
    assert!(!dir.exists());
    let refreshed = c.secretary(step(&v, "edit", "refresh")).await.unwrap();
    r["location"] = json!(ws.root.join("other"));
    r["request_id"] = json!("compete");
    let other = c.secretary(r).await.unwrap();
    let done = c.secretary(import(&refreshed, "ok")).await.unwrap();
    assert!(dir.is_dir() && !dir.join(".git").exists());
    assert!(done["instance"].is_string());
    assert!(c.secretary(import(&other, "no")).await.is_err());
    assert!(!ws.root.join("other").exists());
    assert_eq!(c.list_projects().await.unwrap().len(), 1);
}

#[tokio::test]
async fn intake_recovers_publication_before_receipt_without_rereading_input() {
    let ws = TempWorkspace::new("draft-crash");
    let source = ws.repo_dir("crash");
    let daemon = start(&ws);
    let c = client(&ws);
    let file = ws.state_dir().join("mailbox.sqlite3");
    let db = rusqlite::Connection::open(&file).unwrap();
    let preview = c
        .secretary(json!({"action":"intake","step":"preview","project":"app","location":source}))
        .await
        .unwrap();
    assert!(preview["source"]["digest"].is_string());
    assert_eq!(
        db.query_row("SELECT count(*) FROM intake_drafts", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let v=c.secretary(json!({"action":"intake","step":"start","project":"app","location":source,"request_id":"first","goal":"tests"})).await.unwrap();
    assert_eq!(v["source"], preview["source"]);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE INSERT ON intake_receipts WHEN new.request_id='ok'
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    let req = import(&v, "ok");
    assert!(c.secretary(req.clone()).await.is_err());
    let uid = c.work("app", json!({"action":"list"})).await.unwrap()["instance"].clone();
    assert!(uid.is_string());
    drop(daemon);
    db.execute("DROP TRIGGER crash", []).unwrap();
    fs::rename(&source, ws.root.join("gone")).unwrap();
    let _daemon = start(&ws);
    let c = client(&ws);
    let d = get(&c, &v).await;
    assert_eq!(d["instance"], uid);
    assert_eq!(d["next"], "team");
    assert_eq!(c.secretary(req).await.unwrap(), d);
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshot_imports", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn intake_rejects_links_and_private_or_unreviewed_paths() {
    let ws = TempWorkspace::new("draft-reserved");
    let _daemon = start(&ws);
    let c = client(&ws);
    let link = ws.root.join("link");
    std::os::unix::fs::symlink(ws.repo_dir("real"), &link).unwrap();
    for path in [
        link,
        ws.state_dir().join("new"),
        ws.memory_dir(),
        ws.data_dir(),
        ws.root.clone(),
        PathBuf::from("relative"),
    ] {
        let r = json!({"action":"intake","step":"preview","project":"app","location":path});
        assert!(c.secretary(r).await.is_err(), "{}", path.display());
    }
    let source = ws.root.join("empty");
    fs::create_dir(&source).unwrap();
    let d=c.secretary(json!({"action":"intake","step":"start","project":"app","location":source,"request_id":"first"})).await.unwrap();
    assert_eq!(d["source"]["kind"], "empty");
    let mut req = import(&d, "ok");
    req["source"] = json!({"location":"/other"});
    assert!(c.secretary(req).await.is_err());
    assert!(c.list_projects().await.unwrap().is_empty());
    let _ = c.secretary(import(&d, "valid")).await.unwrap();
    assert!(!source.join(".git").exists());
}

#[tokio::test]
async fn intake_cancel_only_quarantines_its_unpublished_baseline() {
    let ws = TempWorkspace::new("draft-pending");
    let source = ws.repo_dir("data");
    let _daemon = start(&ws);
    let c = client(&ws);
    let first=c.secretary(json!({"action":"intake","step":"start","project":"app","request_id":"start","location":source})).await.unwrap();
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER interrupt BEFORE UPDATE OF state ON snapshot_imports WHEN new.state='created'
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    let approved = import(&first, "approve");
    assert!(c.secretary(approved.clone()).await.is_err());
    db.execute("DROP TRIGGER interrupt", []).unwrap();
    let pending = get(&c, &first).await;
    assert_eq!(pending["status"], "importing");
    assert!(c
        .secretary(step(&pending, "edit", "approve"))
        .await
        .is_err());
    assert!(c
        .secretary(step(&first, "cancel", "too-old"))
        .await
        .is_err());
    let stop = step(&pending, "cancel", "cancel");
    let receipt = c.secretary(stop.clone()).await.unwrap();
    assert_eq!(receipt["status"], "cancelled");
    assert_eq!(receipt, c.secretary(stop).await.unwrap());
    assert_eq!(c.secretary(approved).await.unwrap()["status"], "abandoned");
    assert!(c.list_projects().await.unwrap().is_empty());
    assert_eq!(
        db.query_row("SELECT state FROM snapshot_imports", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "cancelled"
    );
    assert_eq!(
        db.query_row("SELECT state FROM snapshot_operations", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "quarantined"
    );
}

#[tokio::test]
async fn intake_recreated_name_never_resumes_the_deleted_instance() {
    let ws = TempWorkspace::new("draft-recreate");
    let source = ws.repo_dir("initial");
    let _daemon = start(&ws);
    let c = client(&ws);
    let draft=c.secretary(json!({"action":"intake","step":"start","project":"app","location":source,"request_id":"start","goal":"tests"})).await.unwrap();
    let confirm = import(&draft, "approve");
    let d = c.secretary(confirm.clone()).await.unwrap();
    c.delete_project("app", true).await.unwrap();
    let alt = ws.repo_dir("replacement");
    let (_, other) = approved(&c, inputs("app", &alt, None), "other").await;
    let replacement = c.snapshots(other).await.unwrap();
    assert_ne!(replacement["uid"], d["instance"]);
    assert!(c.secretary(confirm).await.is_err());
    let stale = get(&c, &d).await;
    assert_eq!(stale["status"], "stale");
    assert_eq!(stale["instance"], d["instance"]);
    assert_eq!(stale["next"], "stop");
}

#[tokio::test]
async fn intake_recovers_created_directory_before_digest_and_rejects_replacement() {
    for replaced in [false, true] {
        let ws = TempWorkspace::new("mkdir-interrupt");
        let target = ws.root.join("target-dir");
        let daemon = start(&ws);
        let c = client(&ws);
        let first=c.secretary(json!({"action":"intake","step":"start","project":"app","request_id":"new","location":target})).await.unwrap();
        let req = import(&first, "approved");
        let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
        db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE ON intake_drafts WHEN json_extract(new.body,'$.created_directory')=1
            BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
        assert!(c.secretary(req.clone()).await.is_err());
        assert!(target.is_dir());
        assert!(c.list_projects().await.unwrap().is_empty());
        drop(daemon);
        db.execute("DROP TRIGGER crash", []).unwrap();
        if replaced {
            fs::rename(&target, ws.root.join("saved")).unwrap();
            fs::create_dir(&target).unwrap();
        }
        let _daemon = start(&ws);
        let c = client(&ws);
        if replaced {
            assert!(c.secretary(req).await.is_err());
            assert!(c.list_projects().await.unwrap().is_empty());
        } else {
            let done = c.secretary(req.clone()).await.unwrap();
            assert_eq!(done["status"], "imported");
            assert_eq!(done, c.secretary(req).await.unwrap());
            assert_eq!(done["created_directory"], true);
            assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
            assert!(!fs::read_dir(&ws.root).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".mpa-intake-")));
        }
    }
}
