use super::*;

fn run(p: &TestProject, args: &[&str]) -> Value {
    report(doctor(p, args).output().unwrap())
}
fn denied(p: &TestProject, args: &[&str], reason: &str) {
    let out = doctor(p, args).output().unwrap();
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && message.contains(reason),
        "{args:?} {message}"
    );
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn paused(p: &TestProject) -> Value {
    let w = &p.ws;
    let mut daemon = DaemonGuard::spawn(
        &w.state_dir(),
        &w.memory_dir(),
        &w.data_dir(),
        Some(&p.path),
    );
    p.setup("parked");
    let db = p.db();
    db.execute_batch("INSERT INTO director_devices VALUES('token','snap','old');
        INSERT INTO conversation_devices SELECT 'device','test',uid,'phone','[\"read\"]',9999999999999 FROM project_instances;
        INSERT INTO session_nonces(nonce_hash,agent_id,project_name,harness,issued_ms,expires_ms)
        VALUES ('old','61','snap','codex',1,9999999999999);
        INSERT INTO git_grants(id,project_name,scope,created_ms) VALUES('grant','snap','once',10);
        INSERT INTO git_operations(id,uid,actor,request_id,request_hash,repository,target_ref,binding,digest,state,created_ms)
        SELECT 'git',uid,'0','legacy','d','outside','refs/heads/test','{}','d','approved',10 FROM project_instances;
    ").unwrap();
    drop(db);
    let result = run(p, &["--pause"]);
    assert!(daemon.child.take().unwrap().wait().unwrap().success());
    result["maintenance"].clone()
}
fn backup(p: &TestProject) -> String {
    run(p, &["--backup", "bundle"])["sha256"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn restore(p: &TestProject, digest: &str, dir: &str) -> Value {
    run(
        p,
        &["--restore", "bundle", "--into", dir, "--digest", digest],
    )
}
fn retire<'a>(digest: &'a str, recipient: &'a str) -> [&'a str; 6] {
    ["--retire", "bundle", "--digest", digest, "--to", recipient]
}
fn activate<'a>(digest: &'a str, dir: &'a str, proof: &'a str) -> [&'a str; 8] {
    [
        "--activate",
        dir,
        "--from",
        "bundle",
        "--digest",
        digest,
        "--proof",
        proof,
    ]
}

#[test]
fn transfer_is_bound_to_one_copy_rotates_tokens_and_rejects_stale_callbacks() {
    let p = TestProject::new();
    let pause = paused(&p);
    let digest = backup(&p);
    let first = restore(&p, &digest, "one");
    let second = restore(&p, &digest, "two");
    let recipient = text(&first["recipient"]);
    let other = text(&second["recipient"]);
    assert_ne!(recipient, other);
    denied(
        &p,
        &activate(&digest, "one", &"0".repeat(128)),
        "handover_invalid_proof",
    );
    let handover = run(&p, &retire(&digest, recipient));
    assert_eq!(handover, run(&p, &retire(&digest, recipient)));
    assert_eq!(handover["phase"], "retired");
    denied(&p, &retire(&digest, other), "handover_retired");
    let proof = text(&handover["proof"]);
    let id = text(&pause["id"]);
    let secret = p.ws.state_dir().join(format!(".mpa-transfer-{id}"));
    assert_eq!(
        secret.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let key = fs::read(secret).unwrap();
    for name in ["manifest.json", "payload"] {
        assert!(!fs::read(p.ws.root.join("bundle").join(name))
            .unwrap()
            .windows(key.len())
            .any(|v| v == key));
    }
    denied(&p, &["--resume", id], "maintenance_phase_mismatch");
    denied(
        &p,
        &["--withdraw", id, "--proof", proof],
        "handover_invalid_proof",
    );
    denied(
        &p,
        &activate(&digest, "two", proof),
        "handover_invalid_proof",
    );
    assert!(StorageGuard::start(
        &p.ws.state_dir(),
        Some(&p.ws.data_dir()),
        Some(&p.ws.memory_dir()),
        true
    )
    .is_err());
    let old_token = fs::read(p.ws.state_dir().join("credentials/agent-61.json")).unwrap();
    let copy = p.ws.root.join("one/copy");
    let state = copy.join("state");
    let data = copy.join("data");
    let memory = copy.join("memory");
    let status = run(&p, &activate(&digest, "one", proof));
    assert_eq!(status["phase"], "active");
    assert_eq!(status["activation"]["agents"], 2);
    assert_eq!(status, run(&p, &activate(&digest, "one", proof)));
    denied(
        &p,
        &["--abandon", "one", "--proof", proof],
        "handover_started",
    );
    denied(
        &p,
        &["--restore", "bundle", "--into", "one", "--digest", &digest],
        "handover_started",
    );
    let path = state.join("credentials/agent-61.json");
    let bytes = fs::read(&path).unwrap();
    assert_ne!(bytes, old_token);
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let new: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(!status.to_string().contains(text(&new["token"])));
    assert!(!state.join("admin.token").exists());
    let db = Connection::open(state.join("mailbox.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT token_hash FROM agents WHERE id='61'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        agent_channel::store::sha256_hex(text(&new["token"]))
    );
    for table in [
        "director_devices",
        "conversation_devices",
        "session_nonces WHERE revoked=0",
        "git_grants WHERE revoked=0",
        "git_operations WHERE state='approved'",
        "work_runs",
        "maintenance WHERE phase!='released'",
    ] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0,
            "{table}"
        );
    }
    assert_eq!(
        db.query_row(
            "SELECT json_extract(body,'$.automatic') FROM work_boards",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    drop(db);
    let _daemon = DaemonGuard::spawn(&state, &memory, &data, Some(&p.path));
    let call = |credential: &[u8]| {
        let v: Value = serde_json::from_slice(credential).unwrap();
        let o = Command::new(AGENT_CHANNEL_BIN)
            .arg("--state-dir")
            .arg(&state)
            .args(["call", r#"{"op":"whoami"}"#])
            .env("HOME", &p.ws.root)
            .env("AGENT_CHANNEL_ID", "61")
            .env("AGENT_CHANNEL_TOKEN", text(&v["token"]))
            .output()
            .unwrap();
        String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap()
    };
    assert!(call(&old_token).contains("unauthorized"));
    assert!(call(&bytes).contains("61"));
}

#[test]
fn rollback_before_activation_requires_a_signed_permanent_abandonment() {
    let p = TestProject::new();
    let pause = paused(&p);
    let id = text(&pause["id"]);
    let digest = backup(&p);
    let copy = restore(&p, &digest, "new");
    let recipient = text(&copy["recipient"]);
    let transfer = run(&p, &retire(&digest, recipient));
    let proof = text(&transfer["proof"]);
    denied(
        &p,
        &["--withdraw", id, "--proof", &"0".repeat(128)],
        "handover_invalid_proof",
    );
    let rollback = run(&p, &["--abandon", "new", "--proof", proof]);
    assert_eq!(rollback, run(&p, &["--abandon", "new", "--proof", proof]));
    assert_eq!(rollback["phase"], "abandoned");
    denied(&p, &activate(&digest, "new", proof), "handover_abandoned");
    let returned = text(&rollback["return_proof"]);
    let paused_again = run(&p, &["--withdraw", id, "--proof", returned]);
    assert_eq!(paused_again["phase"], "paused");
    assert_eq!(
        paused_again,
        run(&p, &["--withdraw", id, "--proof", returned])
    );
    denied(&p, &retire(&digest, recipient), "handover_repause_required");
    assert_eq!(run(&p, &["--resume", id])["writable"], true);
    assert!(!p
        .ws
        .state_dir()
        .join(format!(".mpa-transfer-{id}"))
        .exists());
    let _daemon = p.start();
    assert_eq!(p.board()["automatic"], false);
    denied(&p, &activate(&digest, "new", proof), "handover_abandoned");
}

#[test]
fn stale_data_and_issued_actions_cannot_silently_cross_a_handover() {
    let p = TestProject::new();
    let pause = paused(&p);
    let digest = backup(&p);
    let copy = restore(&p, &digest, "new");
    let recipient = text(&copy["recipient"]);
    fs::write(p.ws.data_dir().join("workspaces/late-edit"), "unsaved").unwrap();
    denied(&p, &retire(&digest, recipient), "handover_source_changed");
    assert_eq!(run(&p, &["--storage"])["maintenance"], pause);
    p.db()
        .execute("UPDATE git_operations SET state='issued'", [])
        .unwrap();
    fs::rename(p.ws.root.join("bundle"), p.ws.root.join("older")).unwrap();
    let digest = backup(&p);
    let copy = restore(&p, &digest, "newer");
    denied(
        &p,
        &retire(&digest, text(&copy["recipient"])),
        "handover_reconcile",
    );
    assert_eq!(run(&p, &["--storage"])["maintenance"], pause);
}

#[test]
fn an_unconfirmed_initial_commit_must_be_checked_at_the_source() {
    let p = TestProject::new();
    let pause = paused(&p);
    p.db()
        .execute(
            "INSERT INTO project_imports
        (id,actor,location,request_id,digest,name,source_id,hub,snapshot,state,created_ms)
        VALUES('import','0','/old/source','init','hash','old','dir',?,0,'initializing',1)",
            [p.ws
                .data_dir()
                .join("workspaces/old/hub.git")
                .to_str()
                .unwrap()],
        )
        .unwrap();
    let digest = backup(&p);
    let copy = restore(&p, &digest, "new");
    assert!(copy["audit"]["pending"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["kind"] == "import" && row["state"] == "initializing"));
    denied(
        &p,
        &retire(&digest, text(&copy["recipient"])),
        "handover_reconcile",
    );
    assert_eq!(run(&p, &["--storage"])["maintenance"], pause);
}

#[test]
fn a_typo_or_a_receiver_for_another_digest_cannot_retire_the_source() {
    let p = TestProject::new();
    let pause = paused(&p);
    let digest = backup(&p);
    let r = restore(&p, &digest, "copy");
    let mut recipient = text(&r["recipient"]).to_owned();
    let last = recipient.pop().unwrap();
    recipient.push(if last == '0' { '1' } else { '0' });
    denied(
        &p,
        &retire(&digest, &recipient),
        "handover_invalid_recipient",
    );
    fs::rename(p.ws.root.join("bundle"), p.ws.root.join("earlier")).unwrap();
    fs::write(p.ws.data_dir().join("workspaces/other"), "new").unwrap();
    let digest = backup(&p);
    denied(
        &p,
        &retire(&digest, text(&r["recipient"])),
        "handover_invalid_recipient",
    );
    assert_eq!(run(&p, &["--storage"])["maintenance"], pause);
}

#[test]
fn failed_credential_commit_preserves_the_previous_fence_and_rollback() {
    let p = TestProject::new();
    let pause = paused(&p);
    p.db()
        .execute_batch(
            "CREATE TRIGGER stop_bindings BEFORE UPDATE OF phase ON maintenance
        WHEN new.phase='installing' BEGIN SELECT RAISE(ABORT,'before_credentials'); END;",
        )
        .unwrap();
    let digest = backup(&p);
    let copy = restore(&p, &digest, "new");
    let receipt = run(&p, &retire(&digest, text(&copy["recipient"])));
    let proof = text(&receipt["proof"]);
    denied(&p, &activate(&digest, "new", proof), "before_credentials");
    let state = p.ws.root.join("new/copy/state");
    assert!(state.join(".mpa-maintenance").is_file());
    assert!(!state.join("credentials").exists());
    let db = Connection::open(state.join("mailbox.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM conversation_devices", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    drop(db);
    let returned = run(&p, &["--abandon", "new", "--proof", proof]);
    let id = text(&pause["id"]);
    run(
        &p,
        &["--withdraw", id, "--proof", text(&returned["return_proof"])],
    );
    assert_eq!(run(&p, &["--resume", id])["writable"], true);
}

#[test]
fn a_damaged_snapshot_can_be_abandoned_with_intact_fences() {
    let p = TestProject::new();
    let pause = paused(&p);
    let digest = backup(&p);
    let copy = restore(&p, &digest, "new");
    let receipt = run(&p, &retire(&digest, text(&copy["recipient"])));
    let proof = text(&receipt["proof"]);
    let uid = text(&copy["audit"]["projects"]["snap"]["uid"]);
    let marker =
        p.ws.root
            .join(format!("new/copy/data/snapshots/{uid}.git/mpa-uid"));
    fs::remove_file(&marker).unwrap();
    denied(&p, &activate(&digest, "new", proof), "restore_copy_changed");
    let rollback = run(&p, &["--abandon", "new", "--proof", proof]);
    let id = text(&pause["id"]);
    run(
        &p,
        &["--withdraw", id, "--proof", text(&rollback["return_proof"])],
    );
    assert_eq!(run(&p, &["--resume", id])["writable"], true);
    fs::write(marker, uid).unwrap();
    denied(&p, &activate(&digest, "new", proof), "handover_abandoned");
}

#[test]
fn altered_proof_encoding_cannot_poison_the_return_receipt() {
    let p = TestProject::new();
    paused(&p);
    let digest = backup(&p);
    let copy = restore(&p, &digest, "new");
    let receipt = run(&p, &retire(&digest, text(&copy["recipient"])));
    let proof = text(&receipt["proof"]);
    denied(
        &p,
        &["--abandon", "new", "--proof", &proof.to_uppercase()],
        "handover_invalid_proof",
    );
    assert_eq!(
        run(&p, &["--abandon", "new", "--proof", proof])["phase"],
        "abandoned"
    );
}

#[test]
fn interrupted_release_must_recheck_credentials_and_never_sign_a_return() {
    let p = TestProject::new();
    paused(&p);
    p.db()
        .execute_batch(
            "CREATE TRIGGER stop_release BEFORE UPDATE OF phase ON maintenance
        WHEN old.phase='installing' AND new.phase='released'
        BEGIN SELECT RAISE(ABORT,'after_credentials'); END;",
        )
        .unwrap();
    let digest = backup(&p);
    let copy = restore(&p, &digest, "new");
    let receipt = run(&p, &retire(&digest, text(&copy["recipient"])));
    let proof = text(&receipt["proof"]);
    let args = activate(&digest, "new", proof);
    denied(&p, &args, "after_credentials");
    assert_eq!(run(&p, &["--restore-status", "new"])["phase"], "activating");
    let root = p.ws.root.join("new/copy");
    let state = root.join("state");
    let agent = state.join("credentials/agent-61.json");
    let key = fs::read(&agent).unwrap();
    denied(
        &p,
        &["--abandon", "new", "--proof", proof],
        "handover_started",
    );
    assert!(StorageGuard::start(
        &state,
        Some(&root.join("data")),
        Some(&root.join("memory")),
        true
    )
    .is_err());
    Connection::open(state.join("mailbox.sqlite3"))
        .unwrap()
        .execute("DROP TRIGGER stop_release", [])
        .unwrap();
    let mut changed: Value = serde_json::from_slice(&key).unwrap();
    changed["token"] = json!("0".repeat(64));
    fs::write(&agent, changed.to_string()).unwrap();
    denied(&p, &args, "handover_credentials_changed");
    let mut changed: Value = serde_json::from_slice(&key).unwrap();
    changed["stale"] = json!(true);
    fs::write(&agent, changed.to_string()).unwrap();
    denied(&p, &args, "handover_credentials_changed");
    fs::write(&agent, &key).unwrap();
    fs::write(state.join("admin.token"), "stale").unwrap();
    denied(&p, &args, "restore_unexpected_credentials");
    fs::remove_file(state.join("admin.token")).unwrap();
    let finished = run(&p, &args);
    assert_eq!(finished["phase"], "active");
    assert_eq!(fs::read(agent).unwrap(), key);
    let g = StorageGuard::start(
        &state,
        Some(&root.join("data")),
        Some(&root.join("memory")),
        true,
    )
    .unwrap();
    assert!(g.require_launch(true).is_err());
}

#[tokio::test]
async fn handover_preserves_a_submitted_snapshot_and_its_locked_dependent() {
    use agent_channel::admin_client::AdminClient;

    let p = TestProject::new();
    p.assignment(r#"
    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            return wait(create("patch",ref="fix",write_paths=["src/data"]),
                        create("verify",depends_on=["fix"]))
        patch,verify=children
        assert patch["result"]=="both cases" and patch["snapshot_id"]
        if patch["state"]=="SUBMITTED":
            assert verify["state"]=="LOCKED"
            return wait(dict(action="accept",id=patch["id"],note="reviewed"))
        assert patch["state"]=="ACCEPTED" and verify["result"]=="checked both"
        return dict(action="submit",evidence="verified",
                    actions=[dict(action="accept",id=verify["id"],note="checked")])
    if job["scope"]=="patch":
        import time
        Path("src/data").write_text("member and visitor")
        gate=Path(__file__).resolve().parents[1]/"submit"
        for _ in range(600):
            if gate.exists():break
            time.sleep(0.05)
        else:raise RuntimeError("submission not released")
        return dict(action="submit",evidence="both cases")
    assert job["scope"]=="verify" and Path("src/data").read_text()=="member and visitor"
    assert snap["input"]==snap["dependencies"][0]["snapshot_id"]
    return dict(action="submit",evidence="checked both")
"#);
    let mut source = p.start();
    p.init("transfer before review");
    // Stop new claims while the member is running so the Leader cannot
    // race the backup and approve the submission on the source.
    p.until(|b| {
        assert_ne!(b["orders"][0]["state"], "FAILED", "{b}");
        b["active_runs"][0]["owner"] == "62"
    });
    p.write(json!({"action":"automatic","on":false}));
    fs::write(p.ws.root.join("submit"), "").unwrap();
    let before = p.until(|b| b["active_runs"] == json!([]));
    let patch = &before["orders"][1];
    assert_eq!(patch["state"], "SUBMITTED", "{before}");
    assert_eq!(before["orders"][2]["state"], "LOCKED");
    let earlier = p.work(json!({"action":"run.history"}));
    assert_eq!(earlier["items"].as_array().unwrap().len(), 2);

    run(&p, &["--pause"]);
    assert!(source.child.take().unwrap().wait().unwrap().success());
    let digest = backup(&p);
    let staged = restore(&p, &digest, "new");
    let handoff = run(&p, &retire(&digest, text(&staged["recipient"])));
    let active = run(&p, &activate(&digest, "new", text(&handoff["proof"])));
    assert_eq!(active["phase"], "active");

    let copy = p.ws.root.join("new/copy");
    let state = copy.join("state");
    let _receiver = p.start_at(&state, &copy.join("memory"), &copy.join("data"));
    let client = AdminClient::connect_unix(state.join("admin.sock"));
    let work = |r| client.work("snap", r);
    let restored = work(json!({"action":"list"})).await.unwrap();
    assert_eq!(restored["instance"], before["instance"]);
    assert_eq!(restored["automatic"], false);
    assert_eq!(&restored["orders"][1], patch);
    assert_eq!(restored["orders"][2]["state"], "LOCKED");
    let switch = json!({"action":"runtime.set","agent":"61","harness":"codex","model":"fresh",
        "version":restored["version"],"expected_instance":restored["instance"],"request_id":"review-runtime"});
    let receipt = work(switch.clone()).await.unwrap();
    let ready = work(json!({"action":"list"})).await.unwrap();
    work(json!({"action":"automatic","on":true,"version":ready["version"],"request_id":"resume"}))
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    let done = loop {
        let board = work(json!({"action":"list"})).await.unwrap();
        assert!(
            board["orders"]
                .as_array()
                .unwrap()
                .iter()
                .all(|o| o["state"] != "FAILED"),
            "{board}"
        );
        if board["orders"][0]["state"] == "SUBMITTED" {
            break board;
        }
        assert!(Instant::now() < deadline, "{board}");
        tokio::time::sleep(Duration::from_millis(80)).await;
    };
    assert_eq!(work(switch).await.unwrap(), receipt);
    for i in [1, 2] {
        assert_eq!(done["orders"][i]["state"], "ACCEPTED");
    }
    assert_eq!(done["orders"][1]["delivery_run"], patch["delivery_run"]);
    let history = work(json!({"action":"run.history"})).await.unwrap();
    let runs = history["items"].as_array().unwrap();
    assert_eq!(runs.len(), 5);
    assert_eq!(&runs[..2], earlier["items"].as_array().unwrap());
    assert_eq!(runs[1]["run"], patch["delivery_run"]);
    assert_eq!(runs[2]["claim"]["requested_model"], "fresh");
    assert_eq!(runs[3]["order_id"], done["orders"][2]["id"]);
    assert_eq!(runs[3]["claim"]["input"], patch["snapshot_id"]);
    assert_eq!(runs[4]["claim"]["requested_model"], "fresh");
    println!(
        "pending {}",
        json!({
            "instance": done["instance"], "order": patch["id"], "run": patch["delivery_run"],
            "snapshot": patch["snapshot_id"], "review": runs[2]["run"],
            "dependent": runs[3]["order_id"], "input": runs[3]["claim"]["input"]
        })
    );
}
