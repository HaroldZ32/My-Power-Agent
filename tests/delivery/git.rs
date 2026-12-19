use super::*;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=Test", "-c", "user.email=test@mpa.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .into()
}

fn fixture(format: &str) -> (TestProject, DaemonGuard, Value, PathBuf, String) {
    let (p, d, v) = ready_with(|src| {
        git(
            src,
            &[
                "init",
                "--template=",
                "-b",
                "develop",
                &format!("--object-format={format}"),
            ],
        );
        fs::write(src.join("空 格"), "utf8").unwrap();
        fs::write(src.join(".env"), "excluded-on-import").unwrap();
        fs::write(src.join(".gitattributes"), "src/a export-ignore\n").unwrap();
        std::os::unix::fs::symlink("src/deleted", src.join("link")).unwrap();
        git(src, &["add", "-A"]);
        git(src, &["commit", "-m", "original"]);
    });
    let bare = p.ws.root.join("example.git");
    git(
        &p.ws.root,
        &[
            "clone",
            "--bare",
            "--no-local",
            p.source.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let old = git(&bare, &["rev-parse", "HEAD"]);
    (p, d, v, bare, old)
}

const TARGET: &str = "refs/heads/delivery/approved-v2";
fn spec(p: &TestProject, v: &Value, repo: &Path, old: &str) -> Value {
    let version = p.work(json!({"action":"version.get","revision":1}));
    json!({"action":"delivery.create","expected_instance":v["uid"],"method":"git",
        "revision":v["revision"],"snapshot_id":v["snapshot_id"],"acceptance":"review branch",
        "destination":{"repository":repo,"base_ref":"refs/heads/develop","target_ref":TARGET},
        "baseline":{"revision":1,"snapshot_id":version["snapshot_id"],"commit":old}})
}

#[test]
fn isolated_git_publication_uses_the_exact_tree_and_updates_only_one_new_branch() {
    for format in ["sha1", "sha256"] {
        let (p, _d, v, bare, old) = fixture(format);
        git(&p.source, &["switch", "-c", "unrelated"]);
        fs::write(p.source.join("src/data"), "local change").unwrap();
        git(&p.source, &["add", "src/data"]);
        let index = fs::read(p.source.join(".git/index")).unwrap();
        let order = p.write(spec(&p, &v, &bare, &old));
        assert_eq!(order["actions"], json!(["create_branch"]));
        let preview = p.work(request(&order, "preview"));
        assert_eq!(preview["plan"]["changed_paths"], json!(["src/a"]));
        let changes = p.work(request(&order, "changes"));
        assert_eq!(changes["changes_sha256"], preview["plan"]["changes_sha256"]);
        assert_eq!(changes["items"][0]["before"], Value::Null);
        assert_eq!(changes["items"][0]["after"][0], "f");
        assert_eq!(preview["plan"]["base_commit"], old);
        let queued = p.write(authorization(&p, &order));
        assert_eq!(
            git(&bare, &["branch", "--list", "--format=%(refname)"]),
            "refs/heads/develop"
        );
        let done = p.work(request(&queued, "execute"));
        assert_eq!(done["state"], "SUCCEEDED", "{done}");
        let head = git(&bare, &["rev-parse", TARGET]);
        assert_eq!(done["receipt"]["commit"], head);
        assert_eq!(preview["plan"]["commit"], head);
        assert_eq!(done["receipt"]["target_ref"], TARGET);
        assert_eq!(done["receipt"]["base_commit"], old);
        assert_eq!(git(&bare, &["rev-parse", &format!("{head}^")]), old);
        assert_eq!(git(&bare, &["rev-parse", "HEAD"]), old);
        assert_eq!(git(&bare, &["diff", "--name-only", &old, &head]), "src/a");
        assert_eq!(git(&bare, &["show", &format!("{head}:src/a")]), "a");
        assert_eq!(
            git(&bare, &["show", &format!("{head}:.env")]),
            "excluded-on-import"
        );
        assert_eq!(git(&bare, &["show", &format!("{head}:src/data")]), "old");
        assert_eq!(git(&p.source, &["branch", "--show-current"]), "unrelated");
        assert_eq!(fs::read(p.source.join(".git/index")).unwrap(), index);
        assert_eq!(
            fs::read_to_string(p.source.join("src/data")).unwrap(),
            "local change"
        );
        assert_eq!(p.work(request(&done, "verify"))["matches"], true);
        assert_eq!(
            p.work(request(&queued, "execute"))["receipt"],
            done["receipt"]
        );
        let steps = p.work(request(&order, "steps"));
        assert_eq!(steps["items"][0]["action"], "create_branch");
        assert_eq!(steps["items"][0]["operation_id"], order["operation_id"]);
        assert_eq!(steps["items"][0]["state"], "SUCCEEDED");
        let bases = p.work(json!({"action":"delivery.baselines"}));
        assert_eq!(bases["items"].as_array().unwrap().len(), 2);
        assert_eq!(bases["items"][0]["commit"], old);
        assert_eq!(bases["items"][1]["commit"], head);
        assert_eq!(bases["items"][1]["snapshot_id"], v["snapshot_id"]);
        let other = p.write(spec(&p, &v, &bare, &old));
        reject(&p, &request(&other, "preview"));
    }
}

#[test]
fn git_lost_reply_is_reconciled_without_another_branch_creation() {
    let (p, mut daemon, v, bare, old) = fixture("sha1");
    let order = p.write(spec(&p, &v, &bare, &old));
    let queued = p.write(authorization(&p, &order));
    let db = p.db();
    db.execute_batch(
        "CREATE TRIGGER lost_git BEFORE UPDATE ON delivery_orders
        WHEN new.state='SUCCEEDED' BEGIN SELECT RAISE(ABORT,'lost reply'); END;",
    )
    .unwrap();
    reject(&p, &request(&queued, "execute"));
    daemon.stop();
    let oid = git(&bare, &["rev-parse", TARGET]);
    db.execute("DROP TRIGGER lost_git", []).unwrap();
    let _d = p.start();
    let done = p.work(request(&order, "reconcile"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(done["receipt"]["reconciled"], true);
    assert_eq!(done["receipt"]["commit"], oid);
    assert_eq!(p.work(request(&queued, "execute"))["state"], "SUCCEEDED");
    assert_eq!(
        git(&bare, &["reflog", "show", "--format=%gs", TARGET]),
        format!("mpa:{}", order["operation_id"].as_str().unwrap())
    );
    git(&bare, &["update-ref", "-d", TARGET]);
    git(
        &bare,
        &[
            "update-ref",
            "--create-reflog",
            "-m",
            "manual",
            TARGET,
            &oid,
        ],
    );
    assert_eq!(p.work(request(&order, "verify"))["matches"], false);
    assert_eq!(p.work(request(&order, "get"))["receipt"], done["receipt"]);
}

#[test]
fn git_drift_after_review_cannot_publish_or_silently_refresh_the_baseline() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let order = p.write(spec(&p, &v, &bare, &old));
    let queued = p.write(authorization(&p, &order));
    let next = git(
        &bare,
        &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "advanced"],
    );
    git(&bare, &["update-ref", "refs/heads/develop", &next, &old]);
    let paused = p.work(request(&queued, "execute"));
    assert_eq!(paused["state"], "DRIFTED", "{paused}");
    assert_eq!(paused["observed_commit"], next);
    assert_eq!(paused["baseline"]["commit"], old);
    let mut retry = request(&paused, "retry");
    retry["version"] = p.board()["version"].clone();
    retry["request_id"] = json!("retry-drift");
    reject(&p, &retry);
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]), next);
    assert_eq!(p.board()["orders"][0]["state"], "ACCEPTED");
}

#[test]
fn git_rejects_ad_hoc_permissions_ambiguous_refs_and_symbolic_targets() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let mut bad = spec(&p, &v, &bare, &old);
    bad["version"] = p.board()["version"].clone();
    bad["request_id"] = json!("bad");
    for t in [
        "refs/heads/develop",
        "refs/tags/new",
        "short",
        "refs/heads/name\ncreate bad",
        "refs/heads/bad.lock",
        "refs/heads/a..b",
    ] {
        let mut r = bad.clone();
        r["destination"]["target_ref"] = json!(t);
        reject(&p, &r);
    }
    for actions in [
        json!(["push"]),
        json!(["create_branch", "merge"]),
        json!(["deploy"]),
    ] {
        let mut r = bad.clone();
        r["actions"] = actions;
        reject(&p, &r);
    }
    let mut r = bad.clone();
    r["baseline"]["snapshot_id"] = v["snapshot_id"].clone();
    reject(&p, &r);
    let order = p.write(spec(&p, &v, &bare, &old));
    let queued = p.write(authorization(&p, &order));
    git(&bare, &["symbolic-ref", TARGET, "refs/heads/other"]);
    let done = p.work(request(&queued, "execute"));
    assert_eq!(done["state"], "FAILED", "{done}");
    assert_eq!(git(&bare, &["symbolic-ref", TARGET]), "refs/heads/other");
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]), old);
}

#[test]
fn git_preserves_binary_modes_links_and_file_directory_replacements() {
    let changes = VERIFY
        .replace("write_paths=[\"src/\"+key]", "write_paths=[\"src\"]")
        .replace(
            "    Path(\"src\",job[\"scope\"]).write_text(job[\"scope\"])",
            r#"    Path("src/deleted").unlink()
    Path("src/data").unlink()
    Path("src/data").mkdir()
    Path("src/data/运行 脚本").write_bytes(bytes([0,1,255]))
    Path("src/data/运行 脚本").chmod(0o700)
    Path("src/shortcut").symlink_to("data/运行 脚本")
    Path("src/group/old").unlink()
    Path("src/group").rmdir()
    Path("src/group").write_bytes(b"moved")"#,
        );
    let (p, _d, v) = verified_with(
        |src| {
            fs::create_dir(src.join("src/group")).unwrap();
            fs::write(src.join("src/group/old"), "old").unwrap();
            git(src, &["init", "--template=", "-b", "develop"]);
            git(src, &["add", "-A"]);
            git(src, &["commit", "-m", "original"]);
        },
        &changes,
    );
    let bare = p.ws.root.join("output.git");
    git(
        &p.ws.root,
        &[
            "clone",
            "--bare",
            "--no-local",
            p.source.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let old = git(&bare, &["rev-parse", "HEAD"]);
    let order = p.write(spec(&p, &v, &bare, &old));
    let queued = p.write(authorization(&p, &order));
    let done = p.work(request(&queued, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(
        git(&bare, &["show", &format!("{TARGET}:src/shortcut")]),
        "data/运行 脚本"
    );
    assert_eq!(
        git(&bare, &["show", &format!("{TARGET}:src/group")]),
        "moved"
    );
    let list = git(
        &bare,
        &["-c", "core.quotePath=false", "ls-tree", "-r", TARGET],
    );
    assert!(
        list.contains("100755 blob ")
            && list.contains("120000 blob ")
            && list.contains("运行 脚本")
    );
    assert!(!list.contains("src/group/old") && !list.contains("src/deleted"));
    let file = Command::new("git")
        .current_dir(&bare)
        .args(["show", &format!("{TARGET}:src/data/运行 脚本")])
        .output()
        .unwrap();
    assert_eq!(file.stdout, [0, 1, 255]);
}

#[test]
fn git_rechecks_destination_identity_and_ignores_hooks_across_technical_retry() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let d = p.write(spec(&p, &v, &bare, &old));
    let approved = p.write(authorization(&p, &d));
    let moved = p.ws.root.join("moved.git");
    fs::rename(&bare, &moved).unwrap();
    git(
        &p.ws.root,
        &[
            "clone",
            "--bare",
            "--no-local",
            moved.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let failed = p.work(request(&approved, "execute"));
    assert_eq!(failed["state"], "FAILED", "{failed}");
    for path in [&bare, &moved] {
        assert_eq!(
            git(path, &["branch", "--format=%(refname)"]),
            "refs/heads/develop"
        );
    }
    fs::rename(&bare, p.ws.root.join("substitute")).unwrap();
    fs::rename(&moved, &bare).unwrap();
    fs::create_dir_all(bare.join("hooks")).unwrap();
    let hook = bare.join("hooks/reference-transaction");
    fs::write(&hook, "#!/bin/sh\ntouch ran-hook\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    let retry = p.write(request(&failed, "retry"));
    let done = p.work(request(&retry, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(done["attempt"], 2);
    assert_eq!(
        done["receipt"]["commit"],
        approved["authorization"]["plan"]["commit"]
    );
    assert!(!bare.join("ran-hook").exists());
}

#[test]
fn git_rejects_mismatched_base_tree_and_links_in_ref_storage_before_install() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let order = p.write(spec(&p, &v, &bare, &old));
    let queued = p.write(authorization(&p, &order));
    let external = p.ws.root.join("unexpected");
    fs::create_dir(&external).unwrap();
    std::os::unix::fs::symlink(&external, bare.join("refs/heads/delivery")).unwrap();
    let failed = p.work(request(&queued, "execute"));
    assert_eq!(failed["state"], "FAILED");
    assert_eq!(fs::read_dir(&external).unwrap().count(), 0);
    fs::remove_file(bare.join("refs/heads/delivery")).unwrap();
    fs::write(p.source.join("src/data"), "new content").unwrap();
    git(&p.source, &["commit", "-am", "newer"]);
    git(&p.source, &["push", bare.to_str().unwrap(), "develop"]);
    let moved = git(&bare, &["rev-parse", "HEAD"]);
    let invented = p.write(spec(&p, &v, &bare, &moved));
    reject(&p, &request(&invented, "preview"));
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
}

#[test]
fn git_two_grants_for_the_same_ref_do_not_overwrite_each_other() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let a = p.write(spec(&p, &v, &bare, &old));
    let b = p.write(spec(&p, &v, &bare, &old));
    let first = p.write(authorization(&p, &a));
    let second = p.write(authorization(&p, &b));
    let results = std::thread::scope(|scope| {
        let one = scope.spawn(|| p.work(request(&first, "execute")));
        let two = scope.spawn(|| p.work(request(&second, "execute")));
        [one.join().unwrap(), two.join().unwrap()]
    });
    let good = results.iter().find(|d| d["state"] == "SUCCEEDED").unwrap();
    assert_eq!(results.iter().filter(|d| d["state"] == "FAILED").count(), 1);
    assert_eq!(
        git(&bare, &["rev-parse", TARGET]),
        good["receipt"]["commit"]
    );
    assert_eq!(
        git(&bare, &["reflog", "show", "--format=%gs", TARGET]),
        format!("mpa:{}", good["operation_id"].as_str().unwrap())
    );
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]), old);
}

#[test]
fn git_independent_branches_sharing_a_locked_base_can_all_publish() {
    let (p, _d, v, bare, old) = fixture("sha1");
    git(&bare, &["config", "core.filesRefLockTimeout", "0"]);
    let orders = (0..6)
        .map(|i| {
            let mut r = spec(&p, &v, &bare, &old);
            r["destination"]["target_ref"] = json!(format!("{TARGET}-{i}"));
            p.write(authorization(&p, &p.write(r)))
        })
        .collect::<Vec<_>>();
    let start = std::sync::Barrier::new(orders.len());
    std::thread::scope(|scope| {
        for q in &orders {
            scope.spawn(|| {
                start.wait();
                let done = p.work(request(q, "execute"));
                assert_eq!(done["state"], "SUCCEEDED", "{}", done["reason"]);
                let name = q["destination"]["target_ref"].as_str().unwrap();
                assert_eq!(git(&bare, &["rev-parse", name]), done["receipt"]["commit"]);
                assert_eq!(git(&bare, &["rev-parse", &format!("{name}^")]), old);
            });
        }
    });
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]), old);
}

mod drift;
mod github;
