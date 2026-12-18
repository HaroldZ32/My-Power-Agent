use super::*;
use rusqlite::Connection;

const HOST: &str = r#"#!/usr/bin/env python3
import sys,json,os,subprocess,traceback
from pathlib import Path
def emit(**kw):
    print(json.dumps(kw),flush=True)
def call(op,**args):
    p=subprocess.run([os.environ["AGENT_CHANNEL_BIN"],"call",json.dumps(dict(op=op,**args))],capture_output=True,timeout=8)
    return json.loads(p.stdout)
def create(scope,**kw):
    return dict(action="create",scope=scope,outcome="check "+scope,owner="62",acceptance="checked",**kw)
def wait(*actions):
    return dict(actions=actions,action="wait",note="pending")
def assignment():
    assert os.environ["MPA_SNAPSHOT_RUN"]=="1"
    info=call("project_info")
    job=info["order"]
    assert call("whoami")["agent_id"]==job["owner"]
    assert "branch_name" not in info and info["project_name"]=="snap"
    assert not Path(".git").exists() and Path(info["workspace_path"]).samefile(".")
    assert call("mpa_git_sync",action="push")["error"]=="run_operation_denied"
    assert call("project_snapshot",action="source",id="0"*32)["error"]=="snapshot_not_in_run"
    assert call("project_snapshot",action="gc")["ok"]==False
    snap=info["snapshot"]
    assert call("project_snapshot",action="history")["items"][0]["id"]==snap["input"]
    assert "path" not in str(call("project_snapshot",action="source")["items"][0])
    changed=call("project_snapshot",action="diff")["paths"]
    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        assert not snap["write_paths"]
        if job["outcome"]=="once": return dict(action="submit",evidence="done")
        if job["outcome"]=="secret":
            Path(".env").write_text("fixture")
            return dict(action="submit",evidence="not captured")
        if job["outcome"]=="overgrant": return wait(create("bad",write_paths=["src2"]))
        if not children: return wait(create("src",write_paths=["src"]))
        child=children[-1]
        if child["state"]=="FAILED":return wait()
        if child["state"]=="WAITING":
            return wait(dict(action="answer",id=child["id"],note="continue"))
        if child["result"]=="first":
            return wait(dict(action="rework",id=child["id"],note="repair"))
        accept=dict(action="accept",id=child["id"],note="checked")
        if child["scope"]=="src":
            return wait(accept,create("check",depends_on=[child["id"]]))
        assert child["result"]=="read-only"
        return wait(accept,create("unauthorized",write_paths=["src"]))
    if job["scope"]=="src":
        p=Path("src/data")
        if not job["note"]:
            assert not changed and p.read_text()=="old" and p.stat().st_nlink==1
            p.write_text("draft")
            Path("src/deleted").unlink()
            return dict(action="wait",note="continue?")
        if job["note"]=="continue":
            assert p.read_text()=="draft" and not Path("src/deleted").exists()
            p.write_text("first")
            return dict(action="submit",evidence="first")
        assert job["note"]=="repair" and p.read_text()=="first"
        p.write_text("second")
        p.chmod(0o700)
        Path("src/new").write_text("created")
        Path("target").mkdir()
        Path("target/output").write_text("build")
        return dict(action="submit",evidence="second",project_handoff=dict(progress="written",remaining="review",verify="tests"))
    if job["scope"]=="check":
        assert not snap["write_paths"] and snap["dependencies"][0]["snapshot_id"]==snap["input"]
        assert set(changed)=={"src/data","src/deleted","src/new"}
        assert Path("src/data").read_text()=="second" and os.access("src/data",os.X_OK)
        assert not Path("target").exists()
        return dict(action="submit",evidence="read-only")
    assert job["scope"]=="unauthorized"
    Path("src2").write_text("keep me")
    return dict(action="submit",evidence="forbidden")
for line in sys.stdin:
    r=json.loads(line)
    if "id" not in r:continue
    method=r.get("method")
    if method=="thread/start":emit(id=r["id"],result={"thread":{"id":"thread"}})
    elif method=="turn/start":
        try: result=assignment()
        except Exception:
            result=dict(error=traceback.format_exc())
        emit(id=r["id"],result={"turn":{"id":"t","status":"inProgress"}})
        msg={"threadId":"thread","turn":{"id":"t","status":"inProgress"}}
        emit(method="turn/started",params=msg)
        emit(method="item/agentMessage/delta",params={"threadId":"thread","turnId":"t","delta":json.dumps(result)})
        msg["turn"]["status"]="completed"
        emit(method="turn/completed",params=msg)
    else:emit(id=r["id"],result={"userAgent":"fixture"})
"#;

struct TestProject {
    ws: TempWorkspace,
    path: std::ffi::OsString,
    source: PathBuf,
}

impl TestProject {
    fn new() -> Self {
        let ws = TempWorkspace::new("snap");
        let path = create_stub_harness_bin_dir(&ws.root, &["codex"]);
        fs::write(ws.root.join("stub-bin/codex"), HOST).unwrap();
        fs::create_dir(ws.root.join("home")).unwrap();
        let source = ws.repo_dir("snap");
        fs::create_dir(source.join("src")).unwrap();
        fs::write(source.join("src/data"), "old").unwrap();
        fs::write(source.join("src/deleted"), "keep").unwrap();
        Self { ws, path, source }
    }
    fn start(&self) -> DaemonGuard {
        let ws = &self.ws;
        let home = ws.root.join("home");
        DaemonGuard::spawn_with_env(
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            Some(&self.path),
            &[
                ("MPA_HOST_MODE", "on"),
                (
                    "MPA_CODEX_BIN",
                    ws.root.join("stub-bin/codex").to_str().unwrap(),
                ),
                ("CODEX_HOME", home.to_str().unwrap()),
                ("HOME", home.to_str().unwrap()),
                ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
            ],
        )
    }
    fn cli(&self, bin: &str, args: &[&str]) -> Value {
        let ws = &self.ws;
        let out = run_cli(
            bin,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            args,
            Some(&self.path),
        );
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn work(&self, r: Value) -> Value {
        self.cli(MPA_PROJECT_BIN, &["work", "--name", "snap", &r.to_string()])
    }
    fn board(&self) -> Value {
        self.work(json!({"action":"list"}))
    }
    fn write(&self, mut r: Value) -> Value {
        r["version"] = self.board()["version"].clone();
        r["request_id"] = json!(format!("request-{}", r["version"]));
        self.work(r)
    }
    fn init(&self, outcome: &str) {
        self.setup(outcome);
        self.write(json!({"action":"automatic","on":true}));
    }
    fn setup(&self, outcome: &str) {
        let mut r = json!({"action":"preview_import","project":"snap","location":self.source});
        let p = self.cli(MPA_PROJECT_BIN, &["snapshots", &r.to_string()]);
        r["action"] = json!("import");
        r["digest"] = p["digest"].clone();
        r["request_id"] = json!("import-1");
        self.cli(MPA_PROJECT_BIN, &["snapshots", &r.to_string()]);
        for id in ["61", "62"] {
            self.cli(
                MPA_AGENT_BIN,
                &["--json", "spawn", "--name", id, "--id", id],
            );
            self.write(json!({"action":"join","agent":id,"harness":"codex"}));
        }
        self.write(json!({"action":"leader","agent":"61"}));
        self.write(json!({"action":"create","outcome":outcome,"scope":"source","write_paths":["src"],"acceptance":"verified"}));
    }
    fn db(&self) -> Connection {
        Connection::open(self.ws.state_dir().join("mailbox.sqlite3")).unwrap()
    }
    fn until(&self, check: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            let board = self.board();
            if check(&board) {
                return board;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "{board}");
            std::thread::sleep(Duration::from_millis(80));
        }
    }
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

impl TestProject {
    fn assignment(&self, script: &str) {
        let (start, _) = HOST.split_once("    if info[\"is_leader\"]:").unwrap();
        let end = HOST.rfind("for line in sys.stdin:").unwrap();
        fs::write(
            self.ws.root.join("stub-bin/codex"),
            format!("{start}{script}\n{}", &HOST[end..]),
        )
        .unwrap();
    }
    fn join(&self, id: &str) {
        self.cli(
            MPA_AGENT_BIN,
            &["--json", "spawn", "--name", id, "--id", id],
        );
        self.write(json!({"action":"join","agent":id,"harness":"codex"}));
    }
}

#[path = "conflicts.rs"]
mod conflicts;
