//! Project creation starts without a project UID. Use only canonical local
//! source directories, a disposable state and the public administrative CLI.
use super::*;

impl Fixture {
    fn import(&self, name: &str, source: &Path, key: &str, snapshot: bool) -> Value {
        let mut args = vec![
            "new",
            "--name",
            name,
            "--location",
            source.to_str().unwrap(),
            "--request-id",
            key,
        ];
        if snapshot {
            args.push("--snapshot");
        }
        self.ok(&args)
    }
    fn clone_source(&self, name: &str) -> PathBuf {
        git(&self.root, &["clone", self.origin.to_str().unwrap(), name]);
        self.root.join(name)
    }
    fn database(&self) -> Connection {
        Connection::open(self.root.join("state/mailbox.sqlite3")).unwrap()
    }
}

#[test]
fn same_resolved_source_replays_across_processes_and_cannot_bind_a_new_incarnation() {
    let mut f = Fixture::new();
    let source = f.clone_source("first");
    let alias = f.root.join("alias");
    std::os::unix::fs::symlink(&source, &alias).unwrap();
    let (a, b) = std::thread::scope(|s| {
        let other = s.spawn(|| f.import("one", &alias, "take-over", false));
        (
            f.import("one", &source, "take-over", false),
            other.join().unwrap(),
        )
    });
    assert_eq!(a, b);
    assert_eq!(a["state"], "created");
    assert_eq!(
        a["project"]["location"],
        source.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        a["receipt"]["source_commit"],
        git(&source, &["rev-parse", "HEAD"])
    );
    assert!(a["operation_id"].is_string() && a["project_uid"].is_string());
    assert_eq!(a["receipt"]["project_uid"], a["project_uid"]);
    fs::write(source.join("uncommitted"), "do not snapshot").unwrap();
    f.stop();
    f.start();
    assert_eq!(a, f.import("one", &source, "take-over", false));
    f.error(
        &[
            "new",
            "--name",
            "another",
            "--location",
            "alias",
            "--request-id",
            "take-over",
        ],
        "request_id_conflict",
    );
    f.error(
        &[
            "new",
            "--name",
            "one",
            "--location",
            "first",
            "--request-id",
            "take-over",
            "--snapshot",
        ],
        "request_id_conflict",
    );
    let second = f.import("other", &f.clone_source("second"), "take-over", false);
    assert_ne!(a["operation_id"], second["operation_id"]);
    assert_ne!(a["project_uid"], second["project_uid"]);
    assert!(!git(&source, &["status", "--porcelain"]).is_empty());
    f.ok(&["delete", "--name", "one"]);
    let new = f.import("one", &f.clone_source("third"), "new-instance", false);
    assert_ne!(a["project_uid"], new["project_uid"]);
    f.error(
        &[
            "new",
            "--name",
            "one",
            "--location",
            "alias",
            "--request-id",
            "take-over",
        ],
        "stale_project_instance",
    );
}

#[test]
fn lost_project_insert_reuses_the_published_hub_without_a_second_snapshot() {
    let mut f = Fixture::new();
    let src = f.clone_source("snapshot");
    fs::write(src.join("result"), "first").unwrap();
    let db = f.database();
    db.execute_batch(
        "CREATE TRIGGER interrupt_import BEFORE INSERT ON projects WHEN NEW.name='app'
         BEGIN SELECT RAISE(ABORT,'simulated_insert_loss'); END;",
    )
    .unwrap();
    let args = [
        "new",
        "--name",
        "app",
        "--location",
        "snapshot",
        "--request-id",
        "first",
        "--snapshot",
    ];
    let out = f.cli(&args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && err.contains("simulated_insert_loss")
            && err.contains("--snapshot may stage"),
        "{err}"
    );
    let original = git(&src, &["rev-parse", "HEAD"]);
    let hub = f.root.join("data/workspaces/app/hub.git");
    assert_eq!(git(&hub, &["rev-parse", "HEAD"]), original);
    assert_eq!(git(&hub, &["remote"]), "");
    assert_eq!(git(&hub, &["show", "HEAD:result"]), "first");
    db.execute_batch("DROP TRIGGER interrupt_import").unwrap();
    drop(db);
    f.stop();
    fs::write(src.join("result"), "later").unwrap();
    f.start();
    f.error(
        &[
            "new",
            "--name",
            "app",
            "--location",
            "snapshot",
            "--snapshot",
        ],
        "project_import_in_flight",
    );
    f.error(
        &[
            "new",
            "--name",
            "app",
            "--location",
            "snapshot",
            "--snapshot",
            "--request-id",
            "second",
        ],
        "project_import_in_flight",
    );
    let saved = f.ok(&args);
    assert_eq!(saved["receipt"]["source_commit"], original);
    assert_eq!(git(&src, &["rev-parse", "HEAD"]), original);
    assert_eq!(git(&src, &["rev-list", "--count", "HEAD"]), "2");
    assert_eq!(fs::read_to_string(src.join("result")).unwrap(), "later");
    assert_eq!(f.ok(&args), saved);
}

#[test]
fn crash_after_initial_commit_reconciles_by_operation_marker() {
    let mut f = Fixture::new();
    let src = f.root.join("plain");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("first"), "included").unwrap();
    let db = f.database();
    db.execute_batch(
        "CREATE TRIGGER interrupt_ready BEFORE UPDATE OF state ON project_imports
      WHEN NEW.state='ready' BEGIN SELECT RAISE(ABORT,'lost_source_receipt'); END;",
    )
    .unwrap();
    f.error(
        &[
            "new",
            "--name",
            "plain",
            "--location",
            "plain",
            "--request-id",
            "init",
        ],
        "lost_source_receipt",
    );
    db.execute_batch("DROP TRIGGER interrupt_ready").unwrap();
    drop(db);
    f.stop();
    let commit = git(&src, &["rev-parse", "HEAD"]);
    fs::write(src.join("second"), "later").unwrap();
    f.start();
    let op = f.import("plain", &src, "init", false);
    assert_eq!(op["receipt"]["source_commit"], commit);
    assert_eq!(git(&src, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(&src, &["status", "--porcelain"]), "?? second");
    assert_eq!(
        git(
            Path::new(op["project"]["hub_git_path"].as_str().unwrap()),
            &["ls-tree", "--name-only", "HEAD"]
        ),
        "first"
    );
}

#[test]
fn ambiguous_snapshot_is_listed_and_never_repeated_against_later_edits() {
    let mut f = Fixture::new();
    let src = f.clone_source("ambiguous");
    fs::write(src.join("file"), "reviewed").unwrap();
    let db = f.database();
    db.execute_batch(
        "CREATE TRIGGER interrupt_capture BEFORE UPDATE OF state ON project_imports
      WHEN NEW.state='ready' BEGIN SELECT RAISE(ABORT,'injected_capture_loss'); END;",
    )
    .unwrap();
    let args = [
        "new",
        "--name",
        "ambiguous",
        "--location",
        "ambiguous",
        "--request-id",
        "recover-me",
        "--snapshot",
    ];
    f.error(&args, "injected_capture_loss");
    db.execute_batch("DROP TRIGGER interrupt_capture").unwrap();
    drop(db);
    f.stop();
    git(
        &src,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "unrelated intervening work",
        ],
    );
    let before = git(&src, &["rev-parse", "HEAD"]);
    fs::write(src.join("second"), "must stay untracked").unwrap();
    f.start();
    f.error(&args, "project_import_needs_reconciliation");
    assert_eq!(before, git(&src, &["rev-parse", "HEAD"]));
    assert_eq!(git(&src, &["status", "--porcelain"]), "?? second");
    assert!(!f.root.join("data/workspaces/ambiguous/hub.git").exists());
    let unresolved = f.ok(&["imports"]);
    let items = unresolved["imports"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["request_id"], "recover-me");
    assert_eq!(items[0]["state"], "initializing");
    assert_eq!(items[0]["snapshot"], true);
    assert!(items[0]["operation_id"].is_string());
}

#[test]
fn unowned_hub_and_nested_sources_are_refused_before_initialization() {
    let f = Fixture::new();
    let parent = f.clone_source("parent");
    let child = parent.join("child");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("edit"), "local").unwrap();
    let head = git(&parent, &["rev-parse", "HEAD"]);
    f.error(
        &[
            "new",
            "--name",
            "inner",
            "--location",
            "parent/child",
            "--request-id",
            "inner",
            "--snapshot",
        ],
        "project_import_requires_repository_root",
    );
    assert!(!child.join(".git").exists());
    let preexisting = f.root.join("data/workspaces/taken/hub.git");
    fs::create_dir_all(&preexisting).unwrap();
    git(&preexisting, &["init", "--bare"]);
    f.error(
        &[
            "new",
            "--name",
            "taken",
            "--location",
            "parent",
            "--request-id",
            "taken",
            "--snapshot",
        ],
        "unclaimed_project_hub",
    );
    assert_eq!(head, git(&parent, &["rev-parse", "HEAD"]));
    assert_eq!(git(&parent, &["status", "--porcelain"]), "?? child/");
}

#[test]
fn imported_repository_cannot_be_swapped_inside_the_same_source_directory() {
    let f = Fixture::new();
    let src = f.clone_source("swap");
    let replacement = f.clone_source("other-copy");
    let db = f.database();
    db.execute_batch(
        "CREATE TRIGGER interrupt_insert BEFORE INSERT ON projects WHEN NEW.name='swap'
       BEGIN SELECT RAISE(ABORT,'injected_insert_loss'); END;",
    )
    .unwrap();
    let args = [
        "new",
        "--name",
        "swap",
        "--location",
        "swap",
        "--request-id",
        "immutable",
    ];
    f.error(&args, "injected_insert_loss");
    db.execute_batch("DROP TRIGGER interrupt_insert").unwrap();
    drop(db);
    fs::rename(src.join(".git"), f.root.join("old-git")).unwrap();
    fs::rename(replacement.join(".git"), src.join(".git")).unwrap();
    f.error(&args, "project_import_source_changed");
    fs::rename(src.join(".git"), replacement.join(".git")).unwrap();
    fs::rename(f.root.join("old-git"), src.join(".git")).unwrap();
    assert_eq!(f.ok(&args)["state"], "created");
}

#[test]
fn import_respects_configured_excludes_without_enabling_global_hooks() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let plain = f.root.join("plain");
    fs::create_dir(&plain).unwrap();
    let existing = f.clone_source("existing");
    fs::write(f.root.join("private patterns"), ".env\n").unwrap();
    let hooks = f.root.join("hooks");
    fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    fs::write(&hook, "#!/bin/sh\ntouch hook-ran\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        f.root.join(".gitconfig"),
        "[core]\nexcludesFile = \"~/private patterns\"\nhooksPath = ~/hooks\n",
    )
    .unwrap();
    for (name, path, snapshot) in [("plain", &plain, false), ("existing", &existing, true)] {
        fs::write(path.join(".env"), "fixture only").unwrap();
        fs::write(path.join("included"), "intended change").unwrap();
        let receipt = f.import(name, path, name, snapshot);
        assert!(!path.join("hook-ran").exists());
        let hub = Path::new(receipt["project"]["hub_git_path"].as_str().unwrap());
        for repo in [path.as_path(), hub] {
            let files = git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
            assert!(files.lines().any(|file| file == "included"));
            assert!(!files.lines().any(|file| file == ".env"), "{name}: {files}");
        }
        assert_eq!(
            fs::read_to_string(path.join(".env")).unwrap(),
            "fixture only"
        );
    }
}

#[test]
fn import_respects_default_global_ignore_for_status_and_snapshot() {
    let f = Fixture::new();
    let path = f.clone_source("clean");
    let config = f.root.join(".config/git");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("ignore"), "local-only\n").unwrap();
    fs::write(path.join("local-only"), "fixture only").unwrap();
    let old = git(&path, &["rev-parse", "HEAD"]);
    let receipt = f.import("clean", &path, "ignore-clean", false);
    assert_eq!(receipt["receipt"]["source_commit"], old);
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), old);
    let snapshot = f.clone_source("snapshot-ignore");
    fs::write(snapshot.join("local-only"), "fixture only").unwrap();
    fs::write(snapshot.join("base"), "changed").unwrap();
    let imported = f.import("edited", &snapshot, "ignore-snapshot", true);
    let hub = Path::new(imported["project"]["hub_git_path"].as_str().unwrap());
    for repo in [snapshot.as_path(), hub] {
        assert_eq!(git(repo, &["ls-tree", "-r", "--name-only", "HEAD"]), "base");
        assert_eq!(git(repo, &["show", "HEAD:base"]), "changed");
    }
}
