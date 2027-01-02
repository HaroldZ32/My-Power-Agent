use super::*;
use rusqlite::Connection;

include!("../fixtures/snapshot_project.rs");

#[test]
fn agy_snapshot_work_requires_the_verified_acp_login_and_a_managed_writer() {
    let p = TestProject::new();
    let ws = &p.ws;
    let path = create_stub_harness_bin_dir(&ws.root, &["agy"]);
    let bin = ws.root.join("stub-bin/agy");
    let key = ws.root.join("private-key");
    fs::write(&key, "test-only-key\n").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let (setup, _) = HOST.split_once("for line in sys.stdin:").unwrap();
    let acp = r#"
ready=False
for line in sys.stdin:
    req=json.loads(line)
    if "id" not in req:continue
    method=req["method"]
    result={}
    if method=="initialize":result={"protocolVersion":1,"authMethods":[{"id":"gemini-api-key"}]}
    if method=="authenticate":
        assert req["params"]=={"methodId":"gemini-api-key"}
        assert os.environ["GEMINI_API_KEY"]=="test-only-key"
        ready=True
    if method=="session/new":
        assert ready
        result={"sessionId":"isolated"}
    if method=="session/prompt":
        assert ready
        update=dict(sessionUpdate="agent_message_chunk",content=dict(type="text",text=json.dumps(assignment())))
        emit(method="session/update",params=dict(sessionId="isolated",update=update))
        result=dict(stopReason="end_turn")
    emit(id=req["id"],result=result)
"#;
    fs::write(&bin, format!("{setup}{acp}")).unwrap();
    let launch = |file: &str, headless: &str| {
        DaemonGuard::spawn_with_env(
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            Some(&path),
            &[
                ("MPA_HOST_MODE", "on"),
                ("MPA_AGY_BIN", bin.to_str().unwrap()),
                ("MPA_AGY_GEMINI_KEY_FILE", file),
                ("MPA_FORCE_HEADLESS", headless),
                ("HOME", ws.root.join("home").to_str().unwrap()),
                ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
            ],
        )
    };
    let mut daemon = launch("", "0");
    p.setup("once");
    p.write(json!({"action":"join","agent":"61","harness":"agy"}));
    p.write(json!({"action":"automatic","on":true}));
    assert!(p.board()["orders"][0]["blockers"]
        .to_string()
        .contains("snapshot_harness_unverified"));
    daemon.stop();
    let mut daemon = launch(key.to_str().unwrap(), "1");
    assert_eq!(p.board()["orders"][0]["state"], "LOCKED");
    daemon.stop();
    let _daemon = launch(key.to_str().unwrap(), "0");
    assert!(!p.board()["orders"][0]["blockers"]
        .to_string()
        .contains("snapshot_harness_unverified"));
    let b =
        p.until(|b| b["orders"][0]["state"] == "SUBMITTED" || b["orders"][0]["state"] == "FAILED");
    assert_eq!(b["orders"][0]["result"], "done", "{b}");
    let run = &b["orders"][0]["delivery_run"];
    p.until(|_| p.work(json!({"action":"snapshot.run","run":run}))["phase"] == "cleaned");
    assert_eq!(
        p.db()
            .query_row("SELECT count(*) FROM snapshot_runs", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn snapshot_runs_isolate_checkpoints_rework_artifacts_and_path_violations() {
    let p = TestProject::new();
    let mut daemon = p.start();
    p.init("implement");
    let board = p.until(|b| {
        b["orders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["state"] == "FAILED")
    });
    assert_eq!(board["orders"][3]["state"], "FAILED", "{board}");
    assert!(
        board["orders"][3]["note"]
            .as_str()
            .unwrap()
            .contains("run_path_not_authorized"),
        "{board}"
    );
    daemon.stop();
    let child = &board["orders"][1];
    assert_eq!(child["state"], "ACCEPTED");
    assert_eq!(child["handover"]["snapshot_id"], child["snapshot_id"]);
    assert_eq!(board["orders"][2]["state"], "ACCEPTED");
    let db = p.db();
    let runs=db.prepare("SELECT run,phase,output FROM snapshot_runs JOIN work_runs ON run=id WHERE owner='62' ORDER BY work_runs.rowid").unwrap()
        .query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).unwrap()
        .collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(runs.len(), 5);
    let root =
        p.ws.data_dir()
            .join("snapshots/runs")
            .join(board["instance"].as_str().unwrap());
    for (run, state, output) in &runs[..4] {
        assert_eq!(state, "cleaned");
        assert!(output.is_some());
        assert!(!root.join(run).exists());
    }
    assert_ne!(runs[0].2, runs[1].2);
    assert_ne!(runs[1].2, runs[2].2);
    assert_eq!(runs[4].1, "retained");
    assert!(runs[4].2.is_none());
    assert_eq!(
        fs::read_to_string(root.join(&runs[4].0).join("src2")).unwrap(),
        "keep me"
    );
    assert_eq!(
        fs::read_to_string(p.source.join("src/data")).unwrap(),
        "old"
    );
    assert!(p.source.join("src/deleted").exists());
    for (id, kind) in [
        (child["artifact_id"].as_str().unwrap(), "artifact"),
        (runs[0].2.as_ref().unwrap(), "working"),
        (runs[2].2.as_ref().unwrap(), "candidate"),
    ] {
        assert_eq!(
            db.query_row("SELECT purpose FROM snapshots WHERE id=?", [id], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            kind
        );
    }
    assert!(!p.ws.data_dir().join("workspaces/snap").exists());
}

#[test]
fn snapshot_recovery_reconciles_before_finalizing_a_staged_reply_once() {
    let p = TestProject::new();
    let mut daemon = p.start();
    let db = p.db();
    db.execute_batch("CREATE TRIGGER stop_capture BEFORE UPDATE OF phase ON snapshot_runs WHEN new.phase='captured'
        BEGIN SELECT RAISE(ABORT,'test interruption'); END;").unwrap();
    p.init("once");
    p.until(|_| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshots WHERE purpose='candidate')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    });
    daemon.stop();
    db.execute("DROP TRIGGER stop_capture", []).unwrap();
    let run: String = db
        .query_row(
            "SELECT run FROM snapshot_runs WHERE phase='sealed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for _ in 0..2 {
        let mut daemon = p.start();
        let board = p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
        assert_eq!(board["orders"][0]["result"], "done");
        p.until(|_| p.work(json!({"action":"snapshot.run","run":run}))["phase"] == "cleaned");
        daemon.stop();
    }
    for sql in [
        "SELECT count(*) FROM snapshots WHERE purpose='candidate'",
        "SELECT count(*) FROM work_log WHERE request_id LIKE 'internal:finish-%'",
        "SELECT count(*) FROM work_runs WHERE ended_ms IS NOT NULL",
    ] {
        assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_recovery_finishes_without_capturing_a_reply_missing_owner_identity() {
    use agent_channel::admin_client::AdminClient;
    use tokio::sync::mpsc;

    let p = TestProject::new();
    let mut daemon = p.start();
    let db = p.db();
    db.execute_batch("CREATE TRIGGER stop_capture BEFORE UPDATE OF phase ON snapshot_runs WHEN new.phase='captured'
        BEGIN SELECT RAISE(ABORT,'test interruption'); END;").unwrap();
    p.init("once");
    p.until(|_| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshots WHERE purpose='candidate')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    });

    // Enable work embeddings only after the original turn has staged its reply.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, mut requests) = mpsc::unbounded_channel();
    let app = axum::Router::new().fallback(move || {
        tx.send(()).unwrap();
        async { axum::Json(json!({"data":[{"index":0,"embedding":[1,0,0,0]}]})) }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = || AdminClient::connect_unix(p.ws.state_dir().join("admin.sock"));
    let settings = serde_json::from_value(json!({
        "embedding":{"enabled":true,"base_url":url,"model":"work-only","dimensions":4},
        "consolidation":{"auto_capture":true,"work_embedding":true}
    }))
    .unwrap();
    client().update_config(&settings).await.unwrap();
    daemon.stop();
    db.execute("DROP TRIGGER stop_capture", []).unwrap();
    let (run, key): (String, String) = db
        .query_row(
            "SELECT s.run,i.memory_key FROM snapshot_runs s JOIN work_runs w ON w.id=s.run
             JOIN project_instances i ON i.project=w.project
             WHERE s.phase='sealed' AND w.ended_ms IS NULL AND w.owner='61'
               AND w.result->>'evidence'='done'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    // Simulate a legacy claim without changing the current person or seat.
    assert_eq!(
        db.execute(
            "UPDATE run_environments SET claim=json_remove(claim,'$.owner_identity')
             WHERE run=? AND claim->>'owner_identity' IS NOT NULL",
            [&run],
        )
        .unwrap(),
        1
    );
    for _ in 0..2 {
        let mut daemon = p.start();
        let cfg = client().get_config().await.unwrap();
        assert!(cfg.embedding.enabled && cfg.consolidation.work_embedding);
        assert!(cfg.consolidation.auto_capture);
        assert_eq!(cfg.embedding.base_url, url);
        let board = p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
        assert_eq!(board["orders"][0]["delivery_run"], run);
        assert_eq!(board["orders"][0]["result"], "done");
        p.until(|_| p.work(json!({"action":"snapshot.run","run":run}))["phase"] == "cleaned");
        daemon.stop();
    }
    for sql in [
        "SELECT count(*) FROM snapshots WHERE purpose='candidate'",
        "SELECT count(*) FROM work_log WHERE request_id LIKE 'internal:finish-%'",
        "SELECT count(*) FROM work_runs WHERE ended_ms IS NOT NULL",
    ] {
        assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }
    assert!(
        matches!(requests.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
        "recovery must skip embedding a reply without a verified owner"
    );
    let memory =
        p.ws.memory_dir()
            .join("work/snap")
            .join(key)
            .join("61/memory.sqlite3");
    if memory.try_exists().unwrap() {
        let store = Connection::open(memory).unwrap();
        let rows: i64 = store
            .query_row("SELECT count(*) FROM memories", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}

#[test]
fn snapshot_leader_cannot_grant_sibling_paths() {
    let p = TestProject::new();
    let _daemon = p.start();
    p.init("overgrant");
    let b = p.until(|b| b["orders"][0]["state"] == "FAILED");
    assert_eq!(b["orders"][0]["note"], "invalid_write_paths", "{b}");
    assert_eq!(b["orders"].as_array().unwrap().len(), 1);
}

#[test]
fn snapshot_missing_object_waits_for_the_pinned_input() {
    let p = TestProject::new();
    let _daemon = p.start();
    p.setup("once");
    let uid = p.board()["instance"].as_str().unwrap().to_owned();
    let private = p.ws.data_dir().join("snapshots").join(format!("{uid}.git"));
    let refs = private.join("refs/mpa/snapshots");
    let saved = private.join("interrupted");
    fs::rename(&refs, &saved).unwrap();
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| b["orders"][0]["state"] == "WAITING");
    assert_eq!(b["orders"][0]["note"], "snapshot_input_unavailable");
    fs::rename(&saved, &refs).unwrap();
    p.write(json!({"action":"answer","id":b["orders"][0]["id"],"note":"restored"}));
    let done = p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
    assert_eq!(
        done["orders"][0]["snapshot_base"],
        b["orders"][0]["snapshot_base"]
    );
}

#[test]
fn snapshot_exclusions_and_modified_recovery_workspaces_are_retained() {
    let p = TestProject::new();
    let mut daemon = p.start();
    p.init("secret");
    let b = p.until(|b| b["orders"][0]["state"] == "FAILED");
    assert!(
        b["orders"][0]["note"]
            .as_str()
            .unwrap()
            .contains("excluded_run_file"),
        "{b}"
    );
    let root =
        p.ws.data_dir()
            .join("snapshots/runs")
            .join(b["instance"].as_str().unwrap());
    let db = p.db();
    let run: String = db
        .query_row(
            "SELECT run FROM snapshot_runs WHERE phase='retained'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(root.join(run).join(".env").is_file());
    db.execute_batch("CREATE TRIGGER stop_finish BEFORE UPDATE OF ended_ms ON work_runs WHEN new.ended_ms IS NOT NULL
        BEGIN SELECT RAISE(ABORT,'test interruption'); END;").unwrap();
    p.write(json!({"action":"create","outcome":"once","scope":"read","acceptance":"read only"}));
    p.until(|_| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot_runs WHERE phase='captured')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    });
    daemon.stop();
    db.execute("DROP TRIGGER stop_finish", []).unwrap();
    let run: String = db
        .query_row(
            "SELECT run FROM snapshot_runs WHERE phase='captured'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let late = root.join(&run).join("late");
    fs::write(&late, "after seal").unwrap();
    let mut daemon = p.start();
    let done = p.until(|b| b["orders"][1]["state"] == "SUBMITTED");
    assert_eq!(done["orders"][1]["result"], "done");
    daemon.stop();
    assert_eq!(fs::read_to_string(late).unwrap(), "after seal");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshots WHERE purpose='candidate'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

fn grant_report(p: &TestProject) -> Value {
    let provider = p.ws.repo_dir("provider");
    let mut request = json!({"action":"preview_import","project":"provider","location":provider});
    let preview = p.cli(MPA_PROJECT_BIN, &["snapshots", &request.to_string()]);
    request["action"] = json!("import");
    request["request_id"] = json!("import-2");
    request["digest"] = preview["digest"].clone();
    p.cli(MPA_PROJECT_BIN, &["snapshots", &request.to_string()]);
    p.write(
        json!({"action":"relation.grant","provider":"provider","module":"login","applies_to":"v1",
        "permissions":["report","receipt","contract"],"expires_ms":4102444800000_i64}),
    )
}

#[test]
fn snapshot_issue_lock_added_while_member_runs_must_release_the_seat() {
    let p = TestProject::new();
    let mut daemon = p.start();
    p.setup("implement");
    let link = grant_report(&p);
    let db = p.db();
    // Hold the member just before Finish, with its stopped workspace captured.
    db.execute_batch("CREATE TRIGGER pause_member BEFORE UPDATE OF ended_ms ON work_runs
        WHEN new.owner='62' AND new.ended_ms IS NOT NULL BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    p.write(json!({"action":"automatic","on":true}));
    p.until(|_|db.query_row("SELECT EXISTS(SELECT 1 FROM snapshot_runs JOIN work_runs ON run=id WHERE owner='62' AND phase='captured')",[],|r|r.get::<_,bool>(0)).unwrap());
    p.write(json!({"action":"automatic","on":false}));
    let order = p.board()["orders"][1]["id"].clone();
    p.write(json!({"action":"issue.report","relation":link["id"],"category":"schema","reproduce":"login","expected":"int","actual":"string","impact":"blocked","blocked":[order]}));
    daemon.stop();
    db.execute("DROP TRIGGER pause_member", []).unwrap();
    let mut daemon = p.start();
    let b = p.until(|b| b["active_runs"] == json!([]));
    assert_eq!(b["active_runs"], json!([]), "{b}");
    assert_eq!(b["orders"][1]["state"], "FAILED");
    assert_eq!(b["orders"][1]["note"], "snapshot_order_changed");
    assert_eq!(b["orders"][1]["issues"].as_array().unwrap().len(), 1);
    daemon.stop();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshot_runs WHERE phase='retained' AND output IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[path = "composition.rs"]
mod composition;

#[path = "conflicts.rs"]
mod conflicts;

#[path = "maintenance.rs"]
mod maintenance;

#[path = "environment.rs"]
mod environment;

#[path = "work_embeddings.rs"]
mod work_embeddings;

#[tokio::test]
async fn snapshot_import_distinguishes_a_failed_ref_probe_from_a_collision() {
    use agent_channel::admin_client::AdminClient;
    let p = TestProject::new();
    let git = p.ws.root.join("stub-bin/git");
    // The Git subprocess uses the daemon's PATH. Exercise a normal match,
    // fatal exits, and a signal without modifying any actual references.
    fs::write(
        &git,
        r#"#!/bin/sh
for arg do
    case "$arg" in
        show-ref)
            echo private-probe-diagnostic >&2
            read -r status < "$0.status"
            if [ "$status" = signal ]; then kill -TERM "$$"; fi
            exit "$status" ;;
        fast-import) : > "$0.wrote" ;;
    esac
done
exit 128
"#,
    )
    .unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let _daemon = p.start();
    let c = AdminClient::connect_unix(p.ws.state_dir().join("admin.sock"));
    let mut request = json!({"action":"preview_import","project":"snap","location":p.source});
    let preview = c.snapshots(request.clone()).await.unwrap();
    request["action"] = json!("import");
    request["request_id"] = json!("same-attempt");
    request["digest"] = preview["digest"].clone();
    let mut reserved = None;
    for (status, reason) in [
        ("0", "snapshot_ref_exists"),
        ("127", "snapshot_ref_probe_failed"),
        ("128", "snapshot_ref_probe_failed"),
        ("signal", "snapshot_ref_probe_failed"),
    ] {
        fs::write(git.with_extension("status"), format!("{status}\n")).unwrap();
        let error = c.snapshots(request.clone()).await.unwrap_err();
        assert!(error.contains(reason), "{status}: {error}");
        assert!(!error.contains("private-probe-diagnostic"));
        assert!(!git.with_extension("wrote").exists());
        assert!(c.list_projects().await.unwrap().is_empty());
        let pending = c
            .snapshots(json!({"action":"pending_imports","project":"snap"}))
            .await
            .unwrap();
        let snapshot = &pending["imports"][0]["snapshot"];
        assert_eq!(snapshot["root"], preview["root"]);
        assert_eq!(reserved.get_or_insert_with(|| snapshot.clone()), snapshot);
    }
    // With real Git the ref is absent. Resume using the original reservation.
    fs::remove_file(&git).unwrap();
    let receipt = c.snapshots(request.clone()).await.unwrap();
    assert_eq!(receipt["snapshot"], reserved.unwrap());
    assert_eq!(c.snapshots(request).await.unwrap(), receipt);
    assert!(!p.source.join(".git").exists());
}

#[test]
fn snapshot_meeting_uses_short_scoped_turns_without_candidate_trees_or_project_tools() {
    let p = TestProject::new();
    let custom = r#"
    if os.environ.get("MPA_PROJECT_ROLE")=="meeting":
        assert "MPA_SNAPSHOT_RUN" not in os.environ and "MPA_WORK_RUN" not in os.environ
        assert not list(Path(".").iterdir()) and Path(".").stat().st_mode & 0o222 == 0
        who=call("whoami")
        assert who["role"]=="meeting"
        task=json.loads(r["params"]["input"][0]["text"])
        assert task["agent"]==who["agent_id"] and not any(k in task for k in ("snapshot","board","token","hub","seat"))
        for op in ("project_info","project_plan","secretary_context","project_snapshot","mpa_git_sync","memory_search","send"):
            assert call(op)["error"]=="service_operation_denied"
        if task["stage"]=="ready":return dict(action="ready")
        if task["stage"]=="opinion":return dict(action="opinion",position="A",basis="private-meeting-evidence")
        assert task["stage"]=="review"
        decision=task["question"].get("decision")
        refs=[task["opinions"][0]["seq"]]
        if not decision:
            return dict(action="ask",question="Secret duration",impact="Recovery",options=["10 minutes","30 minutes"],sources=refs)
        if decision:refs.append(decision["source"])
        return dict(action="conclude",kind="technical",conclusion="Use a counter",basis="account-scoped",
                    conditions="Test five attempts",sources=refs,decision_source=decision and decision["source"])
    job=call("project_info")["order"]
    if job.get("meeting_first"):
        return dict(action="meeting.open",topic="Login",question="Secret duration",impact="Recovery",options=["10 minutes","30 minutes"])
    assert job["decisions"][0]["selection"]=="30 minutes"
    assert "private-meeting-evidence" not in str(job)
    return dict(action="submit",evidence="Reviewed the decision")
"#;
    let (before, _) = HOST.split_once("def assignment():").unwrap();
    let tail = HOST.rfind("for line in sys.stdin:").unwrap();
    fs::write(
        p.ws.root.join("stub-bin/codex"),
        format!("{before}def assignment():\n{custom}\n{}", &HOST[tail..]),
    )
    .unwrap();
    let _daemon = p.start();
    p.setup("r1");
    p.write(json!({"action":"revise","id":p.board()["orders"][0]["id"],"outcome":"r1","acceptance":"verified","meeting_first":true}));
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| {
        b["orders"][0]["meeting_waits"].is_array() || b["orders"][0]["state"] == "FAILED"
    });
    assert_eq!(b["orders"][0]["state"], "LOCKED", "{b}");
    let mid = &b["orders"][0]["meeting_waits"][0];
    let detail = || {
        p.work(json!({"action":"meeting.get","meeting_id":mid,"expected_instance":b["instance"]}))
    };
    let t = Instant::now();
    let m = loop {
        let m = detail();
        if m["phase"] == "WAITING_USER" {
            break m;
        }
        assert!(
            m["stopped"].is_null()
                && m["cells"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|c| c["failed"].is_null())
                && t.elapsed() < Duration::from_secs(45),
            "{m}"
        );
        std::thread::sleep(Duration::from_millis(80));
    };
    let q = &m["question"];
    p.work(json!({"action":"meeting.decide","expected_instance":b["instance"],"meeting_id":mid,
        "question_id":q["question_id"],"revision":q["revision"],"request_id":"decide","choice":"B"}));
    let b = p.until(|b| {
        matches!(
            b["orders"][0]["state"].as_str(),
            Some("FAILED" | "SUBMITTED")
        )
    });
    assert_eq!(b["orders"][0]["result"], "Reviewed the decision");
    assert_eq!(detail()["phase"], "CLOSED");
    let count = |sql| p.db().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM meeting_runs"), 6);
    assert_eq!(count("SELECT count(*) FROM snapshot_runs"), 2);
    assert_eq!(
        count("SELECT count(*) FROM snapshot_runs s JOIN meeting_runs m ON m.run=s.run"),
        0
    );
    assert_eq!(count("SELECT count(*) FROM project_knowledge"), 0);
}

#[test]
fn snapshot_runtime_output_is_private_and_excluded_source_is_still_retained() {
    for mode in [
        "python",
        "python-b",
        "node",
        "unmanaged",
        "escape",
        "forbidden",
    ] {
        let p = TestProject::new();
        fs::write(p.source.join("module.py"), "VALUE = 42\n").unwrap();
        fs::write(
            p.source.join("check.py"),
            "import module\nassert module.VALUE == 42\n",
        )
        .unwrap();
        p.assignment(
            r#"    mode=job["outcome"]
    tmp=Path(os.environ["TMPDIR"])
    assert tmp.is_absolute() and Path.cwd() not in tmp.parents and tmp!=Path.cwd()
    assert tmp.stat().st_mode & 0o077 == 0
    (tmp / "temporary.txt").write_text("discard")
    if mode.startswith("python"):
        subprocess.run(["python3"]+(["-B"] if mode=="python-b" else [])+["check.py"],check=True)
        # Separate commands in this attempt can patch and rerun a private
        # check without adding it to the submitted files.
        script=tmp/"iteration.py"
        script.write_text("print(12)\n")
        def read_check():
            return subprocess.check_output(["python3","-B",str(script)])
        assert read_check()==b"12\n"
        subprocess.run(["python3","-B","-c",
            "import os,pathlib; p=pathlib.Path(os.environ['TMPDIR'])/'iteration.py'; p.write_text(p.read_text().replace('12','34'))"],check=True)
        assert read_check()==b"34\n"
        assert not Path("__pycache__").exists()
    if mode=="node":
        deps=Path(os.environ["MPA_DEPENDENCY_DIR"])/"node_modules"/"fixture"
        deps.mkdir(parents=True)
        (deps/"index.js").write_text("module.exports=42")
        subprocess.run(["node","-e","if(require('fixture')!==42)process.exit(1)"],check=True)
        Path("target").mkdir()
        Path("target/build.txt").write_text("keep")
    if mode=="unmanaged":
        Path("node_modules").mkdir()
        Path("node_modules/.env").write_text("fixture")
    if mode=="escape":Path("leak").symlink_to(tmp/"temporary.txt")
    if mode=="forbidden":Path("outside").write_text("outside scope")
    return dict(action="submit",evidence="tested")"#,
        );
        let _daemon = p.start();
        p.init(mode);
        let b = p.until(|b| {
            matches!(
                b["orders"][0]["state"].as_str(),
                Some("SUBMITTED" | "FAILED")
            )
        });
        let o = &b["orders"][0];
        if matches!(mode, "python" | "python-b" | "node") {
            assert_eq!(o["state"], "SUBMITTED", "{b}");
            let run = p.work(json!({"action":"snapshot.run","run":o["delivery_run"]}));
            assert_eq!(run["seal"]["paths"], json!([]));
            assert_eq!(o["artifact_id"].is_string(), mode == "node");
        } else {
            assert_eq!(o["state"], "FAILED", "{b}");
            assert!(
                o["note"]
                    .as_str()
                    .unwrap()
                    .contains(if mode == "forbidden" {
                        "run_path_not_authorized"
                    } else {
                        "unsupported_or_excluded_run_file"
                    }),
                "{b}"
            );
            let run = p
                .db()
                .query_row(
                    "SELECT run FROM snapshot_runs WHERE phase='retained'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap();
            let retained =
                p.ws.data_dir()
                    .join("snapshots/runs")
                    .join(b["instance"].as_str().unwrap())
                    .join(run);
            assert!(retained.exists());
        }
    }
}

#[path = "review_version.rs"]
mod review_version;
