//! All source, hub and destination writes use disposable local repositories.
use rusqlite::Connection;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@local",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}

struct Fixture {
    root: PathBuf,
    origin: PathBuf,
    hub: PathBuf,
    worker: PathBuf,
    daemon: Option<Child>,
}
impl Fixture {
    fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;
        let root = std::env::temp_dir().join(format!(
            "mpa-bind-{}",
            agent_channel::store::mint_random_hex(8).unwrap()
        ));
        let origin = root.join("original repo");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&origin)
            .unwrap();
        git(&origin, &["init", "-qb", "develop"]);
        fs::write(origin.join("base"), "base\n").unwrap();
        git(&origin, &["add", "base"]);
        git(&origin, &["commit", "-m", "initial"]);
        git(&origin, &["remote", "add", "origin", "../external.git"]);
        let hub = root.join("data/workspaces/demo/hub.git");
        let worker = root.join("worker");
        let mut f = Self {
            root,
            origin,
            hub,
            worker,
            daemon: None,
        };
        f.start();
        f.create();
        git(&f.root, &["clone", f.hub.to_str().unwrap(), "worker"]);
        git(&f.worker, &["checkout", "-b", "mpa/work"]);
        f.push("A");
        f
    }
    fn create(&self) {
        self.ok(&[
            "new",
            "--name",
            "demo",
            "--location",
            self.origin.to_str().unwrap(),
        ]);
    }
    fn cmd(&self, bin: &str) -> Command {
        let mut cmd = Command::new(bin);
        cmd.env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join(".config"))
            .env_remove("GIT_CONFIG_GLOBAL")
            .env("AGENT_CHANNEL_STATE_DIR", self.root.join("state"))
            .env("AGENT_MEMORY_DIR", self.root.join("mem"))
            .env("MPA_DATA_DIR", self.root.join("data"))
            .env("MPA_HOST_MODE", "off")
            .env_remove("MPA_ADMIN_HTTP")
            .env_remove("MPA_ADMIN_SOCKET")
            .env_remove("AGENT_MEMORY_ADMIN_ENDPOINT")
            .current_dir(&self.root);
        cmd
    }
    fn start(&mut self) {
        let mut p = self
            .cmd(env!("CARGO_BIN_EXE_agent-channel"))
            .arg("serve")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(p.stderr.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.daemon = Some(p);
        assert!(line.starts_with("Listening"), "{line}");
    }
    fn stop(&mut self) {
        if let Some(mut p) = self.daemon.take() {
            unsafe {
                libc::kill(p.id() as i32, libc::SIGTERM);
            }
            p.wait().unwrap();
        }
    }
    fn push(&self, label: &str) {
        fs::write(self.worker.join("result"), label).unwrap();
        git(&self.worker, &["add", "result"]);
        git(&self.worker, &["commit", "-m", label]);
        git(&self.worker, &["push", "origin", "mpa/work"]);
    }
    fn cli(&self, args: &[&str]) -> Output {
        self.cmd(env!("CARGO_BIN_EXE_mpa_project"))
            .args(["--no-auto-launch", "--json"])
            .args(args)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> Value {
        let out = self.cli(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn error(&self, args: &[&str], code: &str) {
        let out = self.cli(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(code),
            "{args:?}: {err}"
        );
    }
    fn plan(&self, request: &str, target: &str, merge: bool) -> Value {
        let mut args = vec![
            "apply",
            "--name",
            "demo",
            "--branch",
            "mpa/work",
            "--target-ref",
            target,
            "--request-id",
            request,
        ];
        if merge {
            args.push("--merge");
        }
        self.ok(&args)
    }
    fn approve(&self, plan: &Value) {
        let res = self.ok(&[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(plan),
            "--approve",
            plan["digest"].as_str().unwrap(),
        ]);
        assert_eq!(res["state"], "approved");
    }
    fn execute(&self, plan: &Value) -> Value {
        self.ok(&[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(plan),
            "--execute",
        ])
    }
    fn reject(&self, plan: &Value, code: &str) {
        self.error(
            &[
                "apply",
                "--name",
                "demo",
                "--operation-id",
                id(plan),
                "--execute",
            ],
            code,
        );
    }
    fn refs(&self) -> String {
        git(&self.origin, &["for-each-ref"])
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn id(op: &Value) -> &str {
    op["operation_id"].as_str().unwrap()
}
const TARGET: &str = "refs/heads/delivery/demo";

#[test]
fn exact_delivery_branch_is_once_only_even_after_lost_receipt() {
    let mut f = Fixture::new();
    let plan = f.plan("req-1", TARGET, false);
    assert_eq!(plan["state"], "pending");
    assert_eq!(
        plan["binding"]["source_commit"],
        git(&f.worker, &["rev-parse", "HEAD"])
    );
    assert!(plan["binding"]["expected_old"].is_null());
    assert_eq!(plan["binding"]["target_ref"], TARGET);
    assert_eq!(f.plan("req-1", TARGET, false), plan);
    f.error(
        &[
            "apply",
            "--name",
            "demo",
            "--branch",
            "mpa/work",
            "--target-ref",
            "refs/heads/other",
            "--request-id",
            "req-1",
        ],
        "request_id_conflict",
    );
    f.reject(&plan, "git_grant_required");
    f.error(
        &[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(&plan),
            "--approve",
            "wrong",
        ],
        "git_approval_mismatch",
    );
    f.approve(&plan);
    let original = git(&f.origin, &["rev-parse", "HEAD"]);
    fs::write(f.origin.join("base"), "staged").unwrap();
    git(&f.origin, &["add", "base"]);
    fs::write(f.origin.join("base"), "unstaged").unwrap();
    fs::write(f.origin.join(".git/FETCH_HEAD"), "mine").unwrap();
    let snapshot = || {
        [
            ".git/HEAD",
            ".git/index",
            ".git/FETCH_HEAD",
            ".git/config",
            "base",
        ]
        .map(|p| fs::read(f.origin.join(p)).unwrap())
    };
    let before = snapshot();
    let receipt = f.execute(&plan);
    assert_eq!(receipt["state"], "applied");
    assert_eq!(
        receipt["receipt"]["commit"],
        plan["binding"]["source_commit"]
    );
    assert_eq!(snapshot(), before);
    assert_eq!(git(&f.origin, &["rev-parse", "HEAD"]), original);
    assert_eq!(git(&f.origin, &["show", "delivery/demo:result"]), "A");
    assert!(!f.origin.join("result").exists());
    assert_eq!(f.execute(&plan), receipt);
    let log = git(&f.origin, &["reflog", "show", TARGET]);
    assert!(log.contains(id(&plan)));
    f.stop();
    // Simulate process loss between target CAS and recording the receipt.
    let db = Connection::open(f.root.join("state/mailbox.sqlite3")).unwrap();
    db.execute(
        "UPDATE git_operations SET state='issued',receipt=NULL,used_ms=NULL WHERE id=?",
        [id(&plan)],
    )
    .unwrap();
    drop(db);
    f.start();
    let recovered = f.execute(&plan);
    assert_eq!(recovered["state"], "applied");
    assert_eq!(f.execute(&plan), recovered);
    assert_eq!(git(&f.origin, &["reflog", "show", TARGET]), log);
    git(&f.origin, &["branch", "-D", "delivery/demo"]);
    assert_eq!(f.execute(&plan), recovered);
    assert!(!f.refs().contains(TARGET));
}

#[test]
fn drift_revoke_and_project_recreation_cannot_retarget_approval() {
    let f = Fixture::new();
    let op = f.plan("one", TARGET, false);
    f.approve(&op);
    git(&f.origin, &["checkout", "-b", "unrelated"]);
    let before = f.refs();
    f.reject(&op, "git_checkout_changed");
    assert_eq!(f.refs(), before);
    git(&f.origin, &["checkout", "develop"]);
    f.push("B");
    f.reject(&op, "git_source_changed");
    assert_eq!(f.refs(), before);
    let next = f.plan("two", TARGET, false);
    f.approve(&next);
    f.ok(&[
        "apply",
        "--name",
        "demo",
        "--operation-id",
        id(&next),
        "--revoke",
    ]);
    f.reject(&next, "git_grant_revoked");
    let last = f.plan("three", TARGET, false);
    f.approve(&last);
    f.ok(&["delete", "--name", "demo"]);
    f.create();
    f.reject(&last, "git_operation_not_found");
    assert_eq!(f.refs(), before);
}

#[test]
fn new_branch_reuses_unchanged_objects_from_the_verified_checkout() {
    let f = Fixture::new();
    // Incompressible fixture large enough to distinguish a delta from a
    // duplicate of the existing history, independent of Git's pack layout.
    let mut seed = 0x12ab34cdu32;
    let binary: Vec<u8> = (0..1024 * 1024)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    fs::write(f.worker.join("large.bin"), binary).unwrap();
    git(&f.worker, &["add", "large.bin"]);
    f.push("baseline");
    git(&f.origin, &["fetch", f.hub.to_str().unwrap(), "mpa/work"]);
    git(&f.origin, &["merge", "--ff-only", "FETCH_HEAD"]);
    f.push("one small edit");

    let packed_bytes = || -> u64 {
        fs::read_dir(f.origin.join(".git/objects/pack"))
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .sum()
    };
    let before = packed_bytes();
    let op = f.plan("incremental", TARGET, false);
    f.approve(&op);
    assert_eq!(f.execute(&op)["state"], "applied");
    assert_eq!(
        git(&f.origin, &["rev-parse", &format!("{TARGET}:large.bin")]),
        git(&f.origin, &["rev-parse", "HEAD:large.bin"])
    );
    assert_eq!(
        git(&f.origin, &["show", &format!("{TARGET}:result")]),
        "one small edit"
    );
    git(&f.origin, &["fsck", "--connectivity-only", TARGET]);
    let added = packed_bytes() - before;
    assert!(added < 16 * 1024, "redundant pack wrote {added} bytes");
}

#[test]
fn incomplete_checkout_is_not_trusted_as_a_source_of_existing_objects() {
    let f = Fixture::new();
    let op = f.plan("missing", TARGET, false);
    f.approve(&op);
    let blob = git(&f.origin, &["rev-parse", "HEAD:base"]);
    let path = f
        .origin
        .join(".git/objects")
        .join(&blob[..2])
        .join(&blob[2..]);
    let before = f.refs();
    fs::rename(&path, f.root.join("lost")).unwrap();
    f.reject(&op, "git_incomplete_history");
    assert_eq!(f.refs(), before);
    assert_eq!(f.status(&op)["state"], "approved");
    fs::rename(f.root.join("lost"), &path).unwrap();
    assert_eq!(f.execute(&op)["state"], "applied");
}

#[test]
fn grafted_checkout_cannot_hide_a_missing_parent_from_delivery() {
    let f = Fixture::new();
    let parent = git(&f.origin, &["rev-parse", "HEAD"]);
    git(&f.origin, &["fetch", f.hub.to_str().unwrap(), "mpa/work"]);
    git(&f.origin, &["merge", "--ff-only", "FETCH_HEAD"]);
    f.push("next");
    let op = f.plan("grafted", TARGET, false);
    f.approve(&op);
    let before = f.refs();
    let tip = git(&f.origin, &["rev-parse", "HEAD"]);
    let grafts = f.origin.join(".git/info/grafts");
    fs::write(&grafts, format!("{tip}\n")).unwrap();
    let object = f
        .origin
        .join(".git/objects")
        .join(&parent[..2])
        .join(&parent[2..]);
    let saved = f.root.join("missing-parent");
    fs::rename(&object, &saved).unwrap();
    f.reject(&op, "git_incomplete_history");
    assert_eq!(f.refs(), before);
    assert_eq!(f.status(&op)["state"], "approved");
    assert_eq!(fs::read_to_string(&grafts).unwrap(), format!("{tip}\n"));
    fs::rename(&saved, &object).unwrap();
    assert_eq!(f.execute(&op)["state"], "applied");
    fs::remove_file(grafts).unwrap();
    git(&f.origin, &["fsck", "--connectivity-only", TARGET]);
    assert_eq!(
        git(&f.origin, &["rev-parse", &format!("{TARGET}^^")]),
        parent
    );
}

#[test]
fn divergent_checkout_does_not_supply_an_unverified_pack_exclusion() {
    let f = Fixture::new();
    git(&f.origin, &["commit", "--allow-empty", "-m", "local only"]);
    let before = git(&f.origin, &["rev-parse", "HEAD"]);
    let op = f.plan("divergent", TARGET, false);
    f.approve(&op);
    assert_eq!(f.execute(&op)["state"], "applied");
    assert_eq!(git(&f.origin, &["rev-parse", "HEAD"]), before);
    assert_eq!(git(&f.origin, &["show", "delivery/demo:result"]), "A");
    git(&f.origin, &["fsck", "--connectivity-only", TARGET]);
}

#[test]
fn merging_requires_an_unchecked_out_target_and_exact_old_commit() {
    let f = Fixture::new();
    let target = "refs/heads/integration";
    git(&f.origin, &["branch", "integration"]);
    let plan = f.plan("merge-1", target, true);
    f.approve(&plan);
    git(&f.origin, &["branch", "-f", "integration", "HEAD"]);
    git(&f.origin, &["checkout", "integration"]);
    git(&f.origin, &["commit", "--allow-empty", "-m", "advance"]);
    git(&f.origin, &["checkout", "develop"]);
    let before = f.refs();
    f.reject(&plan, "git_target_changed");
    assert_eq!(f.refs(), before);
    f.error(
        &[
            "apply",
            "--name",
            "demo",
            "--branch",
            "mpa/work",
            "--target-ref",
            "refs/heads/develop",
            "--request-id",
            "bad",
            "--merge",
        ],
        "git_target_checked_out",
    );
    let next = f.plan("merge-2", target, true);
    f.approve(&next);
    assert_eq!(f.execute(&next)["state"], "applied");
    assert_eq!(git(&f.origin, &["show", "integration:result"]), "A");
    assert_eq!(
        git(&f.origin, &["rev-parse", "integration^1"]),
        next["binding"]["expected_old"]
    );
    assert_eq!(
        git(&f.origin, &["rev-parse", "integration^2"]),
        next["binding"]["source_commit"]
    );
}

impl Fixture {
    fn status(&self, plan: &Value) -> Value {
        self.ok(&[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(plan),
            "--status",
        ])
    }
    fn revoke(&self, plan: &Value) -> Value {
        self.ok(&[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(plan),
            "--revoke",
        ])
    }
    fn interrupt(&mut self, plan: &Value, state: &str) {
        self.stop();
        let db = Connection::open(self.root.join("state/mailbox.sqlite3")).unwrap();
        let changed = db
            .execute(
                "UPDATE git_operations SET state=?1,reserved_ms=created_ms,
                issued_ms=CASE WHEN ?1='issued' THEN created_ms END,
                candidate=CASE WHEN ?1='issued' THEN json_extract(binding,'$.source_commit') END
                WHERE id=?2 AND state='approved'",
                [state, id(plan)],
            )
            .unwrap();
        assert_eq!(changed, 1);
        drop(db);
        self.start();
    }
}

#[test]
fn issued_without_proof_survives_restart_and_cannot_be_reused() {
    let mut f = Fixture::new();
    let op = f.plan("first", TARGET, false);
    let other = f.plan("second", TARGET, false);
    f.approve(&op);
    f.approve(&other);
    f.interrupt(&op, "issued");
    let outstanding = f.ok(&["apply", "--name", "demo", "--in-flight"]);
    let entries = outstanding["operations"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["operation_id"], id(&op));
    assert_eq!(entries[0]["request_id"], "first");
    let refs = f.refs();
    f.reject(&op, "git_delivery_incomplete");
    f.reject(&other, "git_target_in_flight");
    f.error(
        &["delete", "--name", "demo", "--force"],
        "git_target_in_flight",
    );
    f.error(
        &[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(&op),
            "--revoke",
        ],
        "git_write_already_issued",
    );
    assert_eq!(refs, f.refs());
    assert_eq!(f.status(&op)["needs_reconciliation"], true);

    // A human wrote exactly the same object. Its reflog cannot prove this
    // particular transaction succeeded.
    git(
        &f.origin,
        &["fetch", f.hub.to_str().unwrap(), "mpa/work:delivery/demo"],
    );
    let refs = f.refs();
    assert_eq!(f.status(&op)["state"], "issued");
    f.reject(&op, "git_delivery_incomplete");
    assert_eq!(refs, f.refs());
}

#[test]
fn reservation_survives_restart_and_revocation_wins_before_issue() {
    let mut f = Fixture::new();
    let first = f.plan("first", TARGET, false);
    let next = f.plan("next", TARGET, false);
    f.approve(&first);
    f.approve(&next);
    f.interrupt(&first, "reserved");
    assert_eq!(f.status(&first)["state"], "reserved");
    f.reject(&next, "git_target_in_flight");
    assert_eq!(f.revoke(&first)["state"], "revoked");
    f.reject(&first, "git_grant_revoked");
    f.interrupt(&next, "reserved");
    let (a, b) = std::thread::scope(|s| {
        let other = s.spawn(|| f.execute(&next));
        (f.execute(&next), other.join().unwrap())
    });
    assert_eq!(a, b);
    assert_eq!(
        git(&f.origin, &["reflog", "show", TARGET]).lines().count(),
        1
    );
    assert!(a["reserved_ms"].is_number() && a["used_ms"].is_number());
}

#[test]
fn detached_replaced_symbolic_and_linked_checkouts_are_refused() {
    let f = Fixture::new();
    let op = f.plan("one", TARGET, false);
    f.approve(&op);
    let before = f.refs();
    git(&f.origin, &["checkout", "--detach", "HEAD"]);
    f.reject(&op, "git_checkout_detached");
    git(&f.origin, &["checkout", "develop"]);
    git(&f.origin, &["symbolic-ref", TARGET, "refs/heads/develop"]);
    let with_alias = f.refs();
    f.reject(&op, "git_symbolic_branch");
    assert_eq!(f.refs(), with_alias);
    git(&f.origin, &["symbolic-ref", "--delete", TARGET]);
    assert_eq!(f.refs(), before);
    git(&f.origin, &["worktree", "add", "--detach", "../linked"]);
    f.reject(&op, "git_linked_worktrees_unsupported");
    git(&f.origin, &["worktree", "remove", "../linked"]);
    fs::rename(&f.origin, f.root.join("old")).unwrap();
    git(&f.root, &["clone", "old", "original repo"]);
    assert_eq!(
        git(&f.origin, &["rev-parse", "HEAD"]),
        op["binding"]["checkout_commit"]
    );
    let new_refs = f.refs();
    f.reject(&op, "git_repository_changed");
    assert_eq!(f.refs(), new_refs);
    assert_eq!(git(&f.root.join("old"), &["for-each-ref"]), before);
}

#[test]
fn conflict_is_isolated_and_approval_cannot_be_switched_to_create() {
    let f = Fixture::new();
    git(&f.origin, &["checkout", "-b", "integration"]);
    fs::write(f.origin.join("result"), "B").unwrap();
    git(&f.origin, &["add", "result"]);
    git(&f.origin, &["commit", "-m", "other edit"]);
    git(&f.origin, &["checkout", "develop"]);
    let op = f.plan("merge", "refs/heads/integration", true);
    f.approve(&op);
    let before = f.refs();
    let index = fs::read(f.origin.join(".git/index")).unwrap();
    f.reject(&op, "git_merge_conflict");
    assert_eq!(f.status(&op)["state"], "approved");
    assert_eq!(f.refs(), before);
    assert_eq!(fs::read(f.origin.join(".git/index")).unwrap(), index);
    for path in [".git/MERGE_HEAD", ".git/FETCH_HEAD", "result"] {
        assert!(!f.origin.join(path).exists(), "{path}");
    }
    f.error(
        &[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(&op),
            "--execute",
            "--target-ref",
            TARGET,
        ],
        "incompatible option",
    );
    f.error(
        &[
            "apply",
            "--name",
            "demo",
            "--operation-id",
            id(&op),
            "--execute",
            "--approve",
            "123",
        ],
        "incompatible option",
    );
    let create = f.plan("create", TARGET, false);
    f.reject(&create, "git_grant_required");
    f.approve(&create);
    assert_eq!(f.execute(&create)["state"], "applied");
}

#[test]
fn unsafe_refs_are_rejected_and_local_hooks_do_not_run() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let before = f.refs();
    for target in [
        "HEAD",
        "refs/tags/result",
        "refs/heads/../x",
        "refs/heads/a\ncommit",
        "refs/heads/a.lock",
    ] {
        f.error(
            &[
                "apply",
                "--name",
                "demo",
                "--request-id",
                "bad",
                "--branch",
                "mpa/work",
                "--target-ref",
                target,
            ],
            "git_invalid_target_ref",
        );
    }
    f.error(
        &[
            "apply",
            "--name",
            "demo",
            "--request-id",
            "bad",
            "--branch",
            "mpa/work",
            "--target-ref",
            "refs/heads/DEVELOP",
        ],
        "git_target_checked_out",
    );
    assert_eq!(f.refs(), before);
    let hook = f.origin.join(".git/hooks/reference-transaction");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntouch '{}'\nexit 1\n",
            f.root.join("ran-hook").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let plan = f.plan("valid", TARGET, false);
    f.approve(&plan);
    assert_eq!(f.execute(&plan)["state"], "applied");
    assert!(!f.root.join("ran-hook").exists());
}

#[test]
fn sqlite_failure_after_the_actual_ref_commit_is_reconciled_without_issuing_again() {
    let mut f = Fixture::new();
    let op = f.plan("db-interruption", TARGET, false);
    f.approve(&op);
    let db_path = f.root.join("state/mailbox.sqlite3");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER lose_receipt BEFORE UPDATE OF state ON git_operations
          WHEN NEW.state='applied' BEGIN SELECT RAISE(ABORT,'injected_receipt_loss'); END;",
    )
    .unwrap();
    f.reject(&op, "injected_receipt_loss");
    let log = git(&f.origin, &["reflog", "show", TARGET]);
    assert_eq!(log.lines().count(), 1);
    assert!(log.contains(id(&op)));
    assert_eq!(
        git(&f.origin, &["rev-parse", TARGET]),
        op["binding"]["source_commit"]
    );
    f.stop();
    let issued:bool=db.query_row(
        "SELECT state='issued' AND used_ms IS NULL AND receipt IS NULL FROM git_operations WHERE id=?",
        [id(&op)],|r|r.get(0)
    ).unwrap();
    assert!(issued);
    db.execute_batch("DROP TRIGGER lose_receipt").unwrap();
    drop(db);
    let check = f
        .cmd(env!("CARGO_BIN_EXE_agent-channel"))
        .arg("storage-check")
        .output()
        .unwrap();
    assert!(check.status.success());
    let counts = serde_json::from_slice::<Value>(&check.stdout).unwrap()["counts"].clone();
    assert_eq!(counts["git_operations"], 1);
    assert_eq!(counts["git_in_flight"], 1);
    f.start();
    let recovered = f.status(&op);
    assert_eq!(recovered["state"], "applied");
    assert_eq!(f.execute(&op), recovered);
    assert_eq!(git(&f.origin, &["reflog", "show", TARGET]), log);
}

#[test]
fn redirected_refs_and_locked_targets_fail_without_touching_another_location() {
    let f = Fixture::new();
    let plan = f.plan("redirect", TARGET, false);
    f.approve(&plan);
    let outside = f.root.join("unrelated");
    fs::create_dir(&outside).unwrap();
    let parent = f.origin.join(".git/refs/heads/delivery");
    std::os::unix::fs::symlink(&outside, &parent).unwrap();
    f.reject(&plan, "git_unsafe_repository_path");
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    fs::remove_file(&parent).unwrap();
    fs::create_dir(&parent).unwrap();
    let lock = parent.join("demo.lock");
    fs::write(&lock, b"unrelated writer").unwrap();
    let before = f.refs();
    f.reject(&plan, "git_ref_lock_failed");
    assert_eq!(fs::read(&lock).unwrap(), b"unrelated writer");
    assert_eq!(f.refs(), before);
    assert_eq!(f.status(&plan)["state"], "failed");
    fs::remove_file(lock).unwrap();
    f.reject(&plan, "git_delivery_incomplete");
    assert_eq!(f.refs(), before);
    let next = f.plan("new-approval", TARGET, false);
    f.approve(&next);
    assert_eq!(f.execute(&next)["state"], "applied");
}

#[test]
fn work_history_records_receipts_once_without_making_a_run_an_authorization() {
    let f = Fixture::new();
    git(
        &f.root,
        &["clone", f.origin.to_str().unwrap(), "history-source"],
    );
    let source = f.root.join("history-source");
    let args = [
        "new",
        "--name",
        "imported",
        "--location",
        source.to_str().unwrap(),
        "--request-id",
        "import",
    ];
    let imported = f.ok(&args);
    assert_eq!(f.ok(&args), imported);
    let import_history = f.ok(&["work", "--name", "imported", r#"{"action":"history"}"#]);
    let events = import_history["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["request"]["action"], "project.import");
    assert_eq!(events[0]["response"], imported["receipt"]);

    let board = || f.ok(&["work", "--name", "demo", r#"{"action":"list"}"#]);
    let before = board();
    let op = f.plan("ship", TARGET, false);
    let db = Connection::open(f.root.join("state/mailbox.sqlite3")).unwrap();
    let result =
        serde_json::json!({"commit":op["binding"]["source_commit"],"handoff":"private notes"})
            .to_string();
    for (id, project) in [("same-project", "demo"), ("unrelated", "imported")] {
        db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms,result,ended_ms)
            VALUES(?1,?2,'801','build',1,?3,2)",
            [id, project, &result],
        )
        .unwrap();
    }
    f.reject(&op, "git_grant_required");
    f.approve(&op);
    let history = || f.ok(&["work", "--name", "demo", r#"{"action":"history"}"#]);
    assert!(history()["events"].as_array().unwrap().is_empty());
    db.execute_batch(
        "CREATE TRIGGER interrupt_history BEFORE INSERT ON work_log
        WHEN json_extract(NEW.request,'$.action')='git.apply'
        BEGIN SELECT RAISE(ABORT,'injected_history_failure'); END;",
    )
    .unwrap();
    f.reject(&op, "injected_history_failure");
    assert!(history()["events"].as_array().unwrap().is_empty());
    db.execute_batch("DROP TRIGGER interrupt_history").unwrap();
    let recovered = f.status(&op);
    assert_eq!(recovered["state"], "applied");
    assert_eq!(f.execute(&op), recovered);
    let after = board();
    assert_eq!(before["version"], after["version"]);
    assert_eq!(before["orders"], after["orders"]);
    let hist = history();
    assert!(!hist.to_string().contains("private notes"));
    let events = hist["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["actor"], "0");
    assert_eq!(events[0]["request"]["action"], "git.apply");
    assert_eq!(events[0]["request"]["request_id"], "ship");
    assert_eq!(events[0]["response"], recovered["receipt"]);
    assert_eq!(
        events[0]["response"]["matching_runs"],
        serde_json::json!([{"run":"same-project","order_id":"build"}])
    );
    assert_eq!(
        git(&f.origin, &["reflog", "show", TARGET]).lines().count(),
        1
    );
}

#[path = "git_operations/imports.rs"]
mod imports;

#[test]
fn first_project_claims_the_workspace_directory_until_daemon_shutdown() {
    use std::os::unix::fs::DirBuilderExt;
    let mut f = Fixture::new();
    let second = f.root.join("second-state");
    fs::DirBuilder::new().mode(0o700).create(&second).unwrap();
    let mut command = f.cmd(env!("CARGO_BIN_EXE_agent-channel"));
    command
        .env("AGENT_CHANNEL_STATE_DIR", &second)
        .env("AGENT_MEMORY_DIR", f.root.join("second-memory"))
        .arg("storage-check");
    let busy = command.output().unwrap();
    assert!(
        !busy.status.success() && String::from_utf8_lossy(&busy.stderr).contains("storage_busy")
    );
    assert!(!second.join("mailbox.sqlite3").exists());
    f.stop();
    let check = command.output().unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[path = "git_operations/migration.rs"]
mod migration;
