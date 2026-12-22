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
        self.start_at(&self.ws.state_dir(), &self.ws.memory_dir(), &self.ws.data_dir())
    }
    fn start_at(&self, state: &Path, memory: &Path, data: &Path) -> DaemonGuard {
        let ws = &self.ws;
        let home = ws.root.join("home");
        let daemon = DaemonGuard::spawn_with_env(
            state,
            memory,
            data,
            Some(&self.path),
            &[
                ("MPA_HOST_MODE", "on"),
                ("MPA_WORK_CONCURRENCY", "2"),
                (
                    "MPA_CODEX_BIN",
                    ws.root.join("stub-bin/codex").to_str().unwrap(),
                ),
                ("CODEX_HOME", home.to_str().unwrap()),
                ("HOME", home.to_str().unwrap()),
                ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
            ],
        );
        assert!(daemon.exec_sock.exists());
        daemon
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
            self.join(id);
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
