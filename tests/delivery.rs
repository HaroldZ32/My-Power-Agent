use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

include!("fixtures/daemon.rs");
include!("fixtures/snapshot_project.rs");
include!("fixtures/verified.rs");

fn ready() -> (TestProject, DaemonGuard, Value) {
    ready_with(|_| {})
}

fn ready_with(setup: impl FnOnce(&Path)) -> (TestProject, DaemonGuard, Value) {
    verified_with(setup, VERIFY)
}

fn verified_with(setup: impl FnOnce(&Path), script: &str) -> (TestProject, DaemonGuard, Value) {
    let mut p = TestProject::new();
    // macOS can give us TMPDIR under the /var symlink. A delivery parent
    // must be explicitly selected by its physical path.
    p.ws.root = p.ws.root.canonicalize().unwrap();
    p.source = p.source.canonicalize().unwrap();
    setup(&p.source);
    p.assignment(script);
    let daemon = p.start();
    p.setup("a");
    p.join("63");
    p.write(json!({"action":"automatic","on":true}));
    submitted(&p, 0);
    p.write(json!({"action":"automatic","on":false}));
    let receipt = p.work(approve(&p.board(), 0));
    (p, daemon, receipt)
}

fn create(p: &TestProject, v: &Value, method: &str, dest: &Path) -> Value {
    p.write(json!({"action":"delivery.create","expected_instance":v["uid"],"revision":v["revision"],
        "snapshot_id":v["snapshot_id"],"method":method,"destination":dest,"acceptance":"source export","executor":"62"}))
}
fn request(order: &Value, op: &str) -> Value {
    json!({"action":format!("delivery.{op}"),"expected_instance":order["uid"],
        "id":order["id"],"serial":order["serial"],"operation_id":order["operation_id"]})
}
fn authorization(p: &TestProject, order: &Value) -> Value {
    let preview = p.work(request(order, "preview"));
    let mut r = request(order, "authorize");
    r["digest"] = preview["digest"].clone();
    r["actions"] = order["actions"].clone();
    r["expires_ms"] = json!(4102444800000_i64);
    r
}

#[test]
fn dual_delivery_uses_the_original_approval_after_head_moves_and_never_overwrites() {
    let (p, mut daemon, v) = ready_with(|src| {
        fs::write(src.join(".env"), "excluded").unwrap();
        fs::create_dir(src.join("target")).unwrap();
        fs::write(src.join("target/unused"), "ignored").unwrap();
        fs::create_dir(src.join(".git")).unwrap();
    });
    let dir = p.ws.root.join("export");
    let tar = p.ws.root.join("sample.tar");
    let a = create(&p, &v, "directory", &dir);
    let b = create(&p, &v, "archive", &tar);
    assert_eq!(a["state"], "WAITING_APPROVAL");
    assert_eq!(a["source"]["snapshot_id"], v["snapshot_id"]);
    assert_ne!(a["operation_id"], b["operation_id"]);
    assert_eq!(a["leader"], "61");
    assert_eq!(a["executor"], "62");
    let auth = authorization(&p, &a);
    let first = p.write(auth);
    let second = p.write(authorization(&p, &b));
    assert!(!dir.exists() && !tar.exists());
    let base = p.work(json!({"action":"version.get","revision":1}));
    p.write(json!({"action":"version.restore","target_revision":1,"revision":2,"snapshot_id":base["snapshot_id"],
        "expected_instance":v["uid"],"note":"use older release"}));
    let execute = request(&first, "execute");
    let finished = p.work(execute.clone());
    assert_eq!(finished["state"], "SUCCEEDED", "{finished}");
    assert_eq!(finished["receipt"]["root"], v["root"]);
    assert_eq!(finished["receipt"]["revision"], 2);
    assert_eq!(fs::read_to_string(dir.join("src/a")).unwrap(), "a");
    assert!(
        !dir.join(".git").exists() && !dir.join(".env").exists() && !dir.join("target").exists()
    );
    assert_eq!(p.work(request(&finished, "verify"))["matches"], true);
    fs::write(&tar, "other").unwrap();
    let failed = p.work(request(&second, "execute"));
    assert_eq!(failed["state"], "FAILED", "{failed}");
    assert_eq!(fs::read_to_string(&tar).unwrap(), "other");
    assert_eq!(p.work(execute.clone())["receipt"], finished["receipt"]);
    fs::remove_file(&tar).unwrap();
    let retry = p.write(request(&failed, "retry"));
    let result = p.work(request(&retry, "execute"));
    assert_eq!(result["state"], "SUCCEEDED", "{result}");
    assert_eq!(result["operation_id"], b["operation_id"]);
    assert_eq!(result["attempt"], 2);
    assert_eq!(p.work(request(&result, "verify"))["matches"], true);
    assert!(Command::new("python3").args(["-c","import sys,tarfile; t=tarfile.open(sys.argv[1]); assert t.extractfile('src/a').read()==b'a'; assert '.env' not in t.getnames()"]).arg(&tar).status().unwrap().success());
    daemon.stop();
    let _daemon = p.start();
    assert_eq!(p.work(execute)["receipt"], finished["receipt"]);
    fs::write(dir.join("src/a"), "edited").unwrap();
    assert_eq!(p.work(request(&finished, "verify"))["matches"], false);
    assert_eq!(fs::read_to_string(dir.join("src/a")).unwrap(), "edited");
    assert_eq!(p.board()["orders"][0]["state"], "ACCEPTED");
    assert_eq!(p.board()["project_version"]["revision"], 3);
}

#[test]
fn destination_identity_and_permission_changes_fence_old_approvals() {
    let (p, _daemon, v) = ready();
    let parent = p.ws.root.join("target-dir");
    fs::create_dir(&parent).unwrap();
    let path = parent.join("new");
    let order = create(&p, &v, "directory", &path);
    let mut auth = authorization(&p, &order);
    auth["actions"] = json!(["restore", "push"]);
    auth["version"] = p.board()["version"].clone();
    auth["request_id"] = json!("escalate");
    reject(&p, &auth);
    let approved = p.write(authorization(&p, &order));
    let previous = p.ws.root.join("old");
    fs::rename(&parent, &previous).unwrap();
    fs::create_dir(&parent).unwrap();
    let failed = p.work(request(&approved, "execute"));
    assert_eq!(failed["state"], "FAILED", "{failed}");
    assert!(!path.exists() && !previous.join("new").exists());
    let mut change = request(&failed, "reassign");
    change["executor"] = json!("63");
    let changed = p.write(change);
    assert_eq!(changed["state"], "WAITING_APPROVAL");
    assert_eq!(changed["executor"], "63");
    assert_eq!(changed["original_leader"], "61");
    let next = p.write(authorization(&p, &changed));
    let revoked = p.write(request(&next, "revoke"));
    assert_eq!(revoked["state"], "REVOKED");
    assert_ne!(p.work(request(&next, "execute"))["state"], "SUCCEEDED");
    assert!(!path.exists());
}

#[test]
fn revising_a_delivery_keeps_the_reassigned_executor_but_not_the_grant() {
    let (p, _daemon, v) = ready();
    let source = p.ws.root.join("first");
    let tar = p.ws.root.join("second.tar");
    let order = create(&p, &v, "directory", &source);
    let mut change = request(&order, "reassign");
    change["executor"] = json!("63");
    let changed = p.write(change);
    let authorized = p.write(authorization(&p, &changed));
    let revoked = p.write(request(&authorized, "revoke"));
    let revise = |previous: &Value, path: &Path| {
        let mut r = request(previous, "revise");
        r["revision"] = v["revision"].clone();
        r["snapshot_id"] = v["snapshot_id"].clone();
        r["acceptance"] = previous["acceptance"].clone();
        r["method"] = json!("archive");
        r["destination"] = json!(path);
        r
    };
    let updated = p.write(revise(&revoked, &tar));
    assert_eq!(updated["previous"], revoked["id"]);
    assert_ne!(updated["operation_id"], revoked["operation_id"]);
    assert_eq!(updated["leader"], "61");
    assert_eq!(updated["executor"], "63");
    assert_eq!(updated["state"], "WAITING_APPROVAL");
    assert_eq!(updated["attempt"], 0);
    assert!(updated["authorization"].is_null());
    assert_eq!(p.work(request(&revoked, "get"))["state"], "CANCELLED");

    let mut explicit = revise(&updated, &p.ws.root.join("third.tar"));
    explicit["executor"] = json!("62");
    let third = p.write(explicit);
    assert_eq!(third["executor"], "62");
    assert_eq!(third["state"], "WAITING_APPROVAL");
    assert!(!source.exists() && !tar.exists() && !p.ws.root.join("third.tar").exists());
}

#[test]
fn lost_receipt_reconciles_only_matching_publications() {
    let (p, mut daemon, v) = ready();
    let dest = p.ws.root.join("release.tar");
    let order = create(&p, &v, "archive", &dest);
    let approved = p.write(authorization(&p, &order));
    let db = p.db();
    db.execute_batch(
        "CREATE TRIGGER lose_receipt BEFORE UPDATE ON delivery_orders
        WHEN new.state='SUCCEEDED' BEGIN SELECT RAISE(ABORT,'receipt lost'); END;",
    )
    .unwrap();
    reject(&p, &request(&approved, "execute"));
    assert!(dest.is_file());
    let inode = std::os::unix::fs::MetadataExt::ino(&dest.metadata().unwrap());
    p.write(json!({"action":"automatic","on":true}));
    daemon.stop();
    db.execute("DROP TRIGGER lose_receipt", []).unwrap();
    let mut daemon = p.start();
    // No reconcile or execute request. The startup observer must recover
    // the receipt itself without minting another execution attempt.
    p.until(|_| p.work(request(&order, "get"))["state"] == "SUCCEEDED");
    let done = p.work(request(&order, "get"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(done["receipt"]["reconciled"], true);
    assert_eq!(done["attempt"], 1);
    assert_eq!(done["operation_id"], order["operation_id"]);
    daemon.stop();
    let _daemon = p.start();
    assert_eq!(p.work(request(&order, "reconcile")), done);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM delivery_events WHERE event='reconciled' AND id=?",
            [order["id"].as_str().unwrap()],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&dest.metadata().unwrap()),
        inode
    );
    assert_eq!(
        p.work(request(&approved, "execute"))["receipt"],
        done["receipt"]
    );
}

#[test]
fn startup_observation_pages_past_revoked_and_changed_directories_without_republishing() {
    let (p, mut daemon, v) = ready();
    let db = p.db();
    db.execute_batch(
        "CREATE TRIGGER lose_batch BEFORE UPDATE ON delivery_orders
         WHEN new.state='SUCCEEDED' BEGIN SELECT RAISE(ABORT,'receipt lost'); END;",
    )
    .unwrap();
    let mut uncertain = Vec::new();
    // The last row is the completion barrier for all earlier observations.
    for index in 0..=16 {
        let path = p.ws.root.join(format!("export-{index}"));
        let o = create(&p, &v, "directory", &path);
        let authorized = p.write(authorization(&p, &o));
        reject(&p, &request(&authorized, "execute"));
        assert!(path.is_dir());
        let issued = p.work(request(&o, "get"));
        assert_eq!(issued["state"], "ISSUED");
        if index == 0 {
            let revoked = p.write(request(&issued, "revoke"));
            assert!(revoked["revoked"].is_string());
        } else if index < 16 {
            fs::write(path.join("added"), index.to_string()).unwrap();
        }
        uncertain.push(issued);
    }
    p.write(json!({"action":"automatic","on":true}));
    daemon.stop();
    db.execute("DROP TRIGGER lose_batch", []).unwrap();
    let _daemon = p.start();
    let last = uncertain.pop().unwrap();
    p.until(|_| p.work(request(&last, "get"))["state"] == "SUCCEEDED");
    let done = p.work(request(&last, "get"));
    assert_eq!(done["attempt"], 1);
    assert_eq!(done["receipt"]["reconciled"], true);
    for (i, o) in uncertain.iter().enumerate() {
        let current = p.work(request(o, "get"));
        assert_eq!(current["state"], "UNCERTAIN");
        assert_eq!(current["attempt"], 1);
        assert!(current["receipt"].is_null());
        if i > 0 {
            assert_eq!(
                fs::read_to_string(p.ws.root.join(format!("export-{i}/added"))).unwrap(),
                i.to_string()
            );
        }
    }
}

#[test]
fn a_leader_can_propose_delivery_but_cannot_supply_an_approval() {
    let (p, _daemon, v) = ready();
    let dest = p.ws.root.join("proposed");
    let proposal = json!({"action":"delivery.create","method":"directory","destination":dest,
        "revision":2,"snapshot_id":v["snapshot_id"],"acceptance":"source export"});
    p.assignment(&format!(
        "    return dict(action='submit',evidence='proposed',actions=[{proposal}])"
    ));
    p.write(json!({"action":"create","scope":"release","outcome":"request delivery","acceptance":"review"}));
    p.write(json!({"action":"automatic","on":true}));
    submitted(&p, 3);
    let list = p.work(json!({"action":"delivery.list"}));
    let order = &list["items"][0];
    assert_eq!(order["requested_by"], "61");
    assert_eq!(order["state"], "WAITING_APPROVAL");
    assert!(!dest.exists());
    p.write(authorization(&p, order));
    p.until(|_| p.work(request(order, "get"))["state"] == "SUCCEEDED");
    assert!(dest.join("src/a").exists());
}

async fn enable_dispatch(p: &TestProject) -> (agent_channel::admin_client::AdminClient, Value) {
    let local =
        agent_channel::admin_client::AdminClient::connect_unix(p.ws.state_dir().join("admin.sock"));
    let uid = p.board()["instance"].clone();
    let grant = local
        .secretary(json!({"action":"access","project":"snap","version":0,
        "instance":uid,"enabled":true}))
        .await
        .unwrap();
    p.write(json!({"action":"automatic","on":true}));
    let request = json!({"action":"work.submit","project":"snap","requires":"conversation.actions.v2",
        "expected_instance":uid,"expected_policy_version":grant["version"]});
    (local, request)
}

#[tokio::test]
async fn v10_local_only_snapshot_can_be_verified_and_promoted_but_not_exported() {
    let (p, _daemon, _) = ready();
    let (local, mut request) = enable_dispatch(&p).await;
    let n = p.board()["orders"].as_array().unwrap().len();
    request["request_id"] = json!("v10-change");
    request["operation"] = json!({"kind":"create","work_kind":"change","delivery":"local_only",
        "write_scope":{"mode":"restricted","allow":["src"]},
        "outcome":"b","scope":"s","acceptance":"a","verification":"v"});
    let issued = local.conversation(request).await.unwrap();
    assert!(issued["order_id"].is_string(), "{issued}");
    let board = submitted(&p, n);
    assert_eq!(board["orders"][n]["id"], issued["order_id"]);
    let v = p.work(approve(&board, n));
    assert_eq!(v["local_only"], true, "{v}");
    let destination = p.ws.root.join("restricted");
    let err = local
        .work(
            "snap",
            json!({"action":"delivery.create","method":"directory",
        "destination":destination,"revision":v["revision"],"snapshot_id":v["snapshot_id"],
        "acceptance":"a","version":p.board()["version"],"expected_instance":v["uid"],
        "request_id":"v10-restricted"}),
        )
        .await
        .unwrap_err();
    assert!(err.contains("local_delivery_only"), "{err}");
    assert_eq!(
        p.work(json!({"action":"delivery.list"}))["items"],
        json!([])
    );
    assert!(!destination.exists());
}

#[test]
fn a_member_cannot_invent_an_export_from_the_import_baseline() {
    let p = TestProject::new();
    p.assignment(r#"    if info["is_leader"]:return wait(create("draft"))
    return dict(action="submit",evidence="proposal",actions=[dict(action="delivery.create",revision=1,
        snapshot_id=snap["input"],method="directory",destination="/unused",acceptance="none")])"#);
    let _daemon = p.start();
    p.init("a");
    p.until(|b| b["orders"][1]["state"] == "FAILED");
    assert_eq!(
        p.work(json!({"action":"delivery.list"}))["items"],
        json!([])
    );
}

#[test]
fn retry_and_reconcile_never_take_ownership_of_an_unrelated_copy() {
    let (p, mut daemon, v) = ready();
    let path = p.ws.root.join("delivery");
    let order = create(&p, &v, "directory", &path);
    let approved = p.write(authorization(&p, &order));
    let db = p.db();
    db.execute_batch(
        "CREATE TRIGGER lose_directory BEFORE UPDATE ON delivery_orders
        WHEN new.state='SUCCEEDED' BEGIN SELECT RAISE(ABORT,'receipt lost'); END;",
    )
    .unwrap();
    reject(&p, &request(&approved, "execute"));
    // Wait for a later row on this same startup pass before checking
    // that the observer rejected the replaced directory.
    let barrier = create(&p, &v, "directory", &p.ws.root.join("barrier"));
    let granted = p.write(authorization(&p, &barrier));
    reject(&p, &request(&granted, "execute"));
    p.write(json!({"action":"automatic","on":true}));
    daemon.stop();
    db.execute("DROP TRIGGER lose_directory", []).unwrap();
    let saved = p.ws.root.join("previous");
    fs::rename(&path, &saved).unwrap();
    assert!(Command::new("python3")
        .args([
            "-c",
            "import sys,shutil; shutil.copytree(sys.argv[1],sys.argv[2])"
        ])
        .arg(&saved)
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let _daemon = p.start();
    p.until(|_| p.work(request(&barrier, "get"))["state"] == "SUCCEEDED");
    let unknown = p.work(request(&order, "reconcile"));
    assert_eq!(unknown["state"], "UNCERTAIN");
    let mut retry = request(&unknown, "retry");
    retry["request_id"] = json!("redo");
    retry["version"] = p.board()["version"].clone();
    reject(&p, &retry);
    let revoked = p.write(request(&unknown, "revoke"));
    assert_eq!(revoked["state"], "UNCERTAIN");
    fs::rename(&path, p.ws.root.join("unknown")).unwrap();
    fs::rename(&saved, &path).unwrap();
    let result = p.work(request(&order, "reconcile"));
    assert_eq!(result["state"], "SUCCEEDED");
    assert!(result["revoked"].is_string());
    assert_eq!(result["attempt"], 1);
}

#[test]
fn local_exports_deny_traversal_and_protected_or_linked_targets() {
    let (p, _daemon, v) = ready();
    for bad in [
        "../escape",
        "sub/../escape",
        "sub//escape",
        ".ssh/new",
        ".git/new",
        "a/credentials.json",
    ] {
        reject(
            &p,
            &json!({"action":"delivery.create","revision":2,"snapshot_id":v["snapshot_id"],
            "destination":p.ws.root.join(bad),"method":"directory","acceptance":"copy",
            "expected_instance":v["uid"],"request_id":"traversal","version":p.board()["version"]}),
        );
    }
    let alias = p.ws.root.join("linked");
    std::os::unix::fs::symlink(&p.ws.root, &alias).unwrap();
    for dest in [
        alias,
        p.source.clone(),
        p.ws.data_dir(),
        p.ws.state_dir(),
        p.ws.memory_dir(),
    ] {
        let path = dest.join("export");
        let order = create(&p, &v, "directory", &path);
        reject(&p, &request(&order, "preview"));
        assert!(!path.exists());
    }
}

#[test]
fn adapter_disable_and_assignment_changes_require_new_authority() {
    let (p, _daemon, v) = ready();
    let copy = p.ws.root.join("copy");
    let a = create(&p, &v, "directory", &copy);
    let b = create(&p, &v, "archive", &p.ws.root.join("backup.tar"));
    let authorized = p.write(authorization(&p, &a));
    let package = p.write(authorization(&p, &b));
    p.write(json!({"action":"delivery.adapter","expected_instance":v["uid"],"method":"directory","enabled":false}));
    assert_eq!(p.work(request(&authorized, "get"))["state"], "REVOKED");
    assert_eq!(p.work(request(&package, "execute"))["state"], "SUCCEEDED");
    p.write(json!({"action":"delivery.adapter","expected_instance":v["uid"],"method":"directory","enabled":true}));
    assert_eq!(p.work(request(&authorized, "execute"))["state"], "REVOKED");
    let new = p.write(authorization(&p, &p.work(request(&a, "get"))));
    p.write(json!({"action":"leader","agent":"63"}));
    assert_eq!(p.work(request(&new, "execute"))["state"], "REVOKED");
    let mut adopt = request(&p.work(request(&a, "get")), "reassign");
    adopt["executor"] = json!("62");
    let changed = p.write(adopt);
    assert_eq!(changed["leader"], "63");
    assert_eq!(changed["original_leader"], "61");
    let mut revision = request(&changed, "revise");
    revision["revision"] = v["revision"].clone();
    revision["snapshot_id"] = v["snapshot_id"].clone();
    revision["destination"] = json!(p.ws.root.join("revised"));
    revision["method"] = json!("directory");
    revision["acceptance"] = json!("revised output");
    let revised = p.write(revision);
    assert_eq!(revised["previous"], a["id"]);
    assert_ne!(revised["operation_id"], a["operation_id"]);
    assert_eq!(revised["state"], "WAITING_APPROVAL");
    assert_eq!(p.work(request(&a, "get"))["state"], "CANCELLED");
    assert!(!copy.exists());
}

#[test]
fn exported_manifest_and_pax_archive_are_reproducible_and_independently_readable() {
    let long = format!("目录/{}工具", "name".repeat(30));
    let (p, _daemon, v) = ready_with(|src| {
        fs::create_dir(src.join("目录")).unwrap();
        fs::create_dir(src.join("empty")).unwrap();
        fs::write(src.join(&long), [0, 1, 255]).unwrap();
        fs::set_permissions(src.join(&long), fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&long, src.join("tool")).unwrap();
        for n in 0..130 {
            fs::write(src.join(format!("input-{n}")), []).unwrap();
        }
        fs::write(
            src.join("scanner.rs"),
            "const BEGIN: &str = \"-----BEGIN \";\n// PRIVATE KEY-----",
        )
        .unwrap();
    });
    let mut digests = vec![];
    for name in ["one.tar", "two.tar"] {
        let path = p.ws.root.join(name);
        let order = create(&p, &v, "archive", &path);
        let mut page = request(&order, "manifest");
        let first = p.work(page.clone());
        assert_eq!(first["items"].as_array().unwrap().len(), 128);
        page["offset"] = first["next"].clone();
        let more = p.work(page);
        assert!(more["next"].is_null());
        let file = more["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["path"] == long)
            .unwrap();
        assert_eq!(file["kind"], "x");
        let queued = p.write(authorization(&p, &order));
        let done = p.work(request(&queued, "execute"));
        assert_eq!(done["state"], "SUCCEEDED", "{done}");
        let receipt = &done["receipt"];
        assert_eq!(
            receipt["entry_count"],
            128 + more["items"].as_array().unwrap().len()
        );
        assert_eq!(receipt["bytes"], path.metadata().unwrap().len());
        assert!(Command::new("python3")
            .args([
                "-c",
                r#"import sys, hashlib, tarfile
path, name, sha, blob = sys.argv[1:]
with open(path, "rb") as archive:
    assert hashlib.sha256(archive.read()).hexdigest()==sha
with tarfile.open(path) as t:
    assert t.getmember(name).mode==0o755 and t.getmember("empty").isdir()
    assert t.getmember("input-0").size==0
    assert t.getmember("tool").issym() and t.getmember("tool").linkname==name
    b=t.extractfile(name).read()
    assert b==bytes([0,1,255]) and hashlib.sha256(b).hexdigest()==blob"#
            ])
            .arg(&path)
            .arg(&long)
            .arg(receipt["digest"].as_str().unwrap())
            .arg(file["sha256"].as_str().unwrap())
            .status()
            .unwrap()
            .success());
        digests.push(receipt["digest"].clone());
    }
    assert_eq!(digests[0], digests[1]);
    let export = p.ws.root.join("parallel");
    let order = create(&p, &v, "directory", &export);
    let queued = p.write(authorization(&p, &order));
    let done = p.work(request(&queued, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(fs::read(export.join("tool")).unwrap(), [0, 1, 255]);
    assert!(export.join("empty").is_dir() && export.join("input-129").is_file());
    assert_eq!(p.work(request(&done, "verify"))["matches"], true);
}

#[test]
fn distinct_authorizations_are_bound_and_concurrent_retries_issue_once() {
    let (p, _daemon, v) = ready();
    let order = create(&p, &v, "directory", &p.ws.root.join("out"));
    let mut auth = authorization(&p, &order);
    auth["request_id"] = json!("one-key");
    auth["version"] = p.board()["version"].clone();
    let mut bad = auth.clone();
    bad["expires_ms"] = json!(1);
    reject(&p, &bad);
    bad = auth.clone();
    bad["operation_id"] = json!("another");
    reject(&p, &bad);
    let queued = p.work(auth.clone());
    assert_eq!(p.work(auth.clone()), queued);
    auth["expires_ms"] = json!(4102444800001_i64);
    reject(&p, &auth);
    let execute = request(&queued, "execute");
    std::thread::scope(|scope| {
        let attempts: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| p.work(execute.clone())))
            .collect();
        let results: Vec<_> = attempts
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(results.iter().all(|v| v["attempt"] == 1));
        assert!(results.iter().any(|v| v["state"] == "SUCCEEDED"));
    });
    let history = p.work(request(&order, "history"));
    let events: Vec<_> = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        events,
        ["created", "authorized", "claimed", "issued", "completed"]
    );
}

#[test]
fn private_key_header_spanning_scan_chunks_stops_every_export_before_authorization() {
    let (p, _daemon, v) = ready_with(|src| {
        let marker = ["-----BEGIN ", "OPENSSH PRIVATE KEY-----"].concat();
        fs::write(
            src.join("notes"),
            format!("{}\n{marker}\n", "a".repeat(65530)),
        )
        .unwrap();
    });
    for (method, name) in [("directory", "new"), ("archive", "copy.tar")] {
        let path = p.ws.root.join(name);
        let order = create(&p, &v, method, &path);
        reject(&p, &request(&order, "preview"));
        assert_eq!(p.work(request(&order, "get"))["state"], "WAITING_APPROVAL");
        assert!(!path.exists());
    }
}

#[test]
fn grants_bind_the_reviewed_spec_and_reject_unexpected_fields() {
    let (p, _daemon, v) = ready();
    let dest = p.ws.root.join("exact");
    let untrusted = json!({"action":"delivery.create","expected_instance":v["uid"],"revision":v["revision"],
        "snapshot_id":v["snapshot_id"],"method":"directory","destination":dest,"acceptance":"exact",
        "request_id":"unsupported","version":p.board()["version"],"push":true});
    reject(&p, &untrusted);
    let order = create(&p, &v, "directory", &dest);
    let mut auth = authorization(&p, &order);
    auth["version"] = p.board()["version"].clone();
    auth["request_id"] = json!("untrusted");
    auth["credentials"] = json!("do-not-record");
    reject(&p, &auth);
    let db = p.db();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM work_log WHERE request LIKE '%do-not-record%'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let queued = p.write(authorization(&p, &order));
    db.execute(
        "UPDATE delivery_orders SET body=json_set(body,'$.acceptance','changed') WHERE id=?",
        [queued["id"].as_str().unwrap()],
    )
    .unwrap();
    assert_eq!(p.work(request(&queued, "execute"))["state"], "REVOKED");
    assert!(!dest.exists());
}

#[path = "delivery/git.rs"]
mod git;
#[path = "delivery/submission.rs"]
mod submission;
#[path = "delivery/version_evidence.rs"]
mod version_evidence;

#[path = "delivery/handoff.rs"]
mod handoff;

#[path = "delivery/member_submit.rs"]
mod member_submit;

#[path = "delivery/cards.rs"]
mod cards;

#[path = "delivery/plan.rs"]
mod plan;

#[tokio::test]
async fn maintenance_rejects_a_delivery_whose_body_arrives_after_the_pause() {
    use agent_channel::{
        admin_client::AdminClient,
        storage::{maintenance::Roots, StorageGuard},
    };
    use std::{io::Write, net::TcpStream};
    let (p, mut daemon, v) = ready();
    let state = p.ws.state_dir();
    let roots = Roots::resolve(&state, Some(&p.ws.data_dir()), Some(&p.ws.memory_dir())).unwrap();
    let dest = p.ws.root.join("later");
    let order = p.write(authorization(&p, &create(&p, &v, "directory", &dest)));
    let body = request(&order, "execute").to_string();
    let token = fs::read_to_string(state.join("admin.token")).unwrap();
    let mut pending = BufReader::new(
        TcpStream::connect(daemon.admin_http.strip_prefix("http://").unwrap()).unwrap(),
    );
    pending
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(pending.get_mut(),"POST /api/v1/projects/snap/work HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",token.trim(),body.len()).unwrap();
    let mut line = String::new();
    pending.read_line(&mut line).unwrap();
    assert!(line.contains("100 Continue"));
    loop {
        line.clear();
        assert_ne!(pending.read_line(&mut line).unwrap(), 0);
        if line.trim().is_empty() {
            break;
        }
    }
    let id = AdminClient::connect_unix(state.join("admin.sock"))
        .pause(&roots)
        .await
        .unwrap();
    let _ = pending.get_mut().write_all(body.as_bytes());
    line.clear();
    pending.read_line(&mut line).unwrap();
    assert!(line.contains("503"), "{line}");
    drop(pending);
    assert!(daemon.child.take().unwrap().wait().unwrap().success());
    assert!(!dest.exists());
    StorageGuard::resume(&roots, &id, false).unwrap();
    let _daemon = p.start();
    assert_eq!(p.work(request(&order, "get"))["state"], "QUEUED");
    assert_eq!(p.work(request(&order, "execute"))["state"], "SUCCEEDED");
}

#[test]
fn v09_dispatch_composes_a_verified_result_without_releasing_an_export() {
    let p = TestProject::new();
    p.assignment(VERIFY);
    let _daemon = p.start();
    p.setup("seed");
    p.join("63");
    p.write(json!({"action":"create","outcome":"a","scope":"initial","write_paths":["src"],"acceptance":"proof","dispatch_intent":"execute"}));
    let ready = submitted(&p, 1);
    let v = p.work(approve(&ready, 1));
    let dest = p.ws.root.join("keep-queued");
    let waiting = create(&p, &v, "directory", &dest);
    let order = p.write(authorization(&p, &waiting));
    assert_eq!(p.work(request(&order, "get"))["state"], "QUEUED");
    let other=p.write(json!({"action":"create","outcome":"bad","scope":"unrelated","write_paths":["src"],"acceptance":"proof"}));
    let before = p.board();
    let index = before["orders"].as_array().unwrap().len();
    let selected=p.write(json!({"action":"create","outcome":"b","scope":"chosen","write_paths":["src"],"acceptance":"proof","dispatch_intent":"execute"}));
    let after = submitted(&p, index);
    assert_eq!(after["automatic"], false);
    assert_eq!(after["project_version"], before["project_version"]);
    assert_eq!(after["orders"][index]["integration"]["state"], "ready");
    assert_eq!(after["orders"][index - 1]["id"], other["id"]);
    assert_eq!(after["orders"][index - 1]["state"], "READY");
    let attempts:i64=p.db().query_row("SELECT count(*) FROM order_attempts WHERE order_id=? AND state IN ('completed','waiting')",
        [selected["id"].as_str().unwrap()],|r|r.get(0)).unwrap();
    assert!(attempts >= 3);
    assert_eq!(
        p.db()
            .query_row(
                "SELECT count(*) FROM work_runs WHERE order_id=?",
                [other["id"].as_str().unwrap()],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert!(!dest.exists());
    assert_eq!(p.work(request(&order, "get"))["state"], "QUEUED");
}

#[test]
fn snapshot_verifier_reassignment_requires_a_new_integration_before_claim() {
    let p = TestProject::new();
    let script = VERIFY.replace("verifier=\"63\"", "verifier=\"63\",independent=True");
    p.assignment(&script);
    let _daemon = p.start();
    p.setup("a");
    p.join("63");
    p.join("64");
    // Pause in the transaction that creates the verifier, before a host
    // can claim it. This preserves the exact handover race without a timer.
    p.db().execute_batch("CREATE TRIGGER stop_before_verifier AFTER UPDATE OF body ON work_boards
        WHEN NEW.project='snap' AND NEW.body->>'$.orders[2].integration_check.verifier'='63'
        BEGIN INSERT OR IGNORE INTO project_pauses SELECT uid,'0','explicit_stop',0 FROM project_instances WHERE project=NEW.project; END;").unwrap();
    p.write(json!({"action":"automatic","on":true}));
    let before = p.until(|b| b["orders"][2]["state"] == "READY" && b["stopped"] == true);
    p.db()
        .execute_batch("DROP TRIGGER stop_before_verifier")
        .unwrap();
    let check = &before["orders"][2];
    assert_eq!(check["integration_check"]["verifier"], "63");
    let preview = p.work(json!({"action":"leader.preview","agent":"63",
        "expected_instance":before["instance"]}));
    assert_eq!(preview["handover"][0]["action"], "reissue_verification");
    assert!(check["delivery_run"].is_null());
    for recipient in ["64", "62"] {
        let request = json!({"action":"reassign","id":check["id"],"owner":recipient,
            "version":before["version"],"request_id":format!("change-{recipient}")});
        let out = run_cli(
            MPA_PROJECT_BIN,
            &p.ws.state_dir(),
            &p.ws.memory_dir(),
            &p.ws.data_dir(),
            &["work", "--name", "snap", &request.to_string()],
            Some(&p.path),
        );
        assert!(
            !out.status.success(),
            "unexpected reassignment: {}",
            p.board()["orders"][2]
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("reissue_verification_required"),
            "{out:?}"
        );
        assert_eq!(p.board(), before);
    }
    assert_eq!(
        p.db()
            .query_row(
                "SELECT count(*) FROM work_runs WHERE order_id=?",
                [check["id"].as_str().unwrap()],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    // Reissue for a different non-author. Only this verifier may appear in
    // the new promotion receipt.
    p.write(json!({"action":"cancel","id":check["id"]}));
    p.assignment(&script.replace("\"63\"", "\"64\""));
    p.write(json!({"action":"automatic","on":true}));
    let ready = submitted(&p, 0);
    let receipt = p.work(approve(&ready, 0));
    assert_eq!(ready["orders"][2]["state"], "CANCELLED");
    assert_ne!(receipt["verification"]["order_id"], check["id"]);
    assert_eq!(receipt["verification"]["owner"], "64");
    assert_eq!(receipt["verification"]["independent"], true);
}

#[test]
fn independent_snapshot_check_refuses_authors_and_records_the_verified_identity() {
    let rejected = TestProject::new();
    rejected.assignment(&VERIFY.replace("verifier=\"63\"", "verifier=\"62\",independent=True"));
    let _daemon = rejected.start();
    rejected.init("a");
    let b = rejected.until(|b| b["orders"][0]["state"] == "FAILED");
    assert!(
        b["orders"][0]["note"]
            .as_str()
            .unwrap()
            .contains("independent_verification_required"),
        "{b}"
    );
    assert_eq!(b["orders"].as_array().unwrap().len(), 2);
    assert!(b["orders"][0]["integration"].is_null());

    let (p, _daemon, _) = verified_with(
        |_| {},
        &VERIFY.replace("verifier=\"63\"", "verifier=\"63\",independent=True"),
    );
    let b = p.board();
    let proof = &b["orders"][0]["integration"]["verification"];
    assert_eq!(proof["authors"], json!(["62"]));
    assert_eq!(proof["owner"], "63");
    assert!(proof["verifier_identity"].is_string());
    assert_eq!(proof["independent"], true);
}

#[tokio::test]
async fn snapshot_assignment_requires_the_verified_child_tree_before_submission() {
    let opaque = || agent_channel::store::mint_random_hex(12).unwrap();
    let mut p = TestProject::new();
    p.ws.root = p.ws.root.canonicalize().unwrap();
    p.assignment(
        r#"    path = Path("src/result")
    if job.get("integration_check"):
        assert not snap["write_paths"] and path.read_text() == job["acceptance"]
        return dict(action="submit", passed=True, evidence=path.read_text())
    token = job["outcome"]
    submit = dict(action="submit", evidence=token)
    if not info["is_leader"]:
        if snap["write_paths"]:
            path.write_text(token)
        return submit
    if not job.get("dispatch_scope"):
        return submit
    def children():
        return [o for o in call("project_plan", action="queue")["orders"] if o["parent"] == job["id"]]
    items = children()
    child = dict(action="create", owner="62", scope=token, outcome=token, acceptance=token)
    if not items:
        return dict(action="wait", note=token, actions=[dict(child, write_paths=[])])
    assert items[-1]["state"] == "SUBMITTED"
    review = dict(action="accept", id=items[-1]["id"], note=token)
    submit["actions"] = [review]
    def reject(result, error):
        reply = call("project_work", action="preview", result=result)
        assert reply.get("error") == error, reply
        assert children() == items
    if len(items) == 1:
        report = dict(orders=[items[0]["id"]], verifier="62", checks=token)
        reject(dict(action="wait", note=token, actions=[review], integrate=report),
               "snapshot_delivery_required")
        return dict(action="wait", note=token, actions=[review, dict(child, write_paths=[str(path)])])
    if not job.get("integration"):
        assert not path.exists()
        reject(submit, "snapshot_delivery_required")
        group = dict(orders=[items[-1]["id"]])
        pending = dict(action="wait", note=token, actions=[review], integrate=group)
        reject(pending, "snapshot_delivery_required")
        group.update(verifier=items[-1]["owner"], checks=token)
        return pending
    assert path.read_text() == token
    reject(submit, "integration_not_selected")
    return dict(submit, integration_id=job["integration"]["id"])"#,
    );
    let _daemon = p.start();
    p.setup(&opaque());
    let (local, mut dispatch) = enable_dispatch(&p).await;
    // The manually created root can still submit without a candidate.
    assert!(submitted(&p, 0)["orders"][0]["integration"].is_null());
    let payload = opaque();
    dispatch["request_id"] = json!(opaque());
    dispatch["operation"] = json!({"kind":"create","work_kind":"change",
        "write_scope":{"mode":"restricted","allow":["src"]},
        "outcome":payload,"scope":opaque(),"acceptance":opaque(),"verification":opaque()});
    let issued = local.conversation(dispatch).await.unwrap();
    assert!(issued["order_id"].is_string(), "{issued}");
    let board = submitted(&p, 1);
    let root = &board["orders"][1];
    assert_eq!(root["id"], issued["order_id"]);
    assert_eq!(root["integration"]["state"], "ready");
    assert_eq!(board["project_version"]["revision"], 1);
    p.write(json!({"action":"automatic","on":false}));
    let version = p.work(approve(&p.board(), 1));
    assert_eq!(version["snapshot_id"], root["integration"]["snapshot_id"]);
    assert_eq!(version["verification"]["owner"], "62");
    assert_eq!(version["verification"]["independent"], false);
    assert_eq!(version["verification"]["evidence"], payload);
    let dest = p.ws.root.join("export");
    let order = create(&p, &version, "directory", &dest);
    let approved = p.write(authorization(&p, &order));
    let done = p.work(request(&approved, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(
        fs::read_to_string(dest.join("src/result")).unwrap(),
        payload
    );
    assert!(!p.source.join("src/result").exists());
}
