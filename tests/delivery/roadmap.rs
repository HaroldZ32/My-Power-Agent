//! The opening example in the M17–M25 roadmap. Harness replies are scripted.
//! The daemon, task tools, checkout, tests, Git transport and archive are real.
use super::*;

include!("../fixtures/previous_writer.rs");

const INTAKE: &str = "补齐登录测试";

fn secretary(p: &TestProject, r: Value) -> Value {
    p.cli(MPA_PROJECT_BIN, &["secretary", &r.to_string()])
}

fn login_project() -> TestProject {
    let mut p = TestProject::new();
    p.ws.root = p.ws.root.canonicalize().unwrap();
    p.source = p.source.canonicalize().unwrap();
    fs::write(
        p.source.join("src/login.py"),
        "def login(name):\n    return name == 'Ada'\n",
    )
    .unwrap();
    fs::write(p.source.join("src/test_login.py"), "# add tests here\n").unwrap();
    p
}

fn intake(p: &TestProject, commit: Option<&str>, text: &str, follow_up: bool) -> Value {
    for id in ["61", "62", "63"] {
        p.cli(
            MPA_AGENT_BIN,
            &["--json", "spawn", "--name", id, "--id", id],
        );
    }
    let preview = p.cli(
        MPA_PROJECT_BIN,
        &[
            "snapshots",
            &json!({"action":"preview_import",
        "project":"snap","location":p.source,"commit":commit})
            .to_string(),
        ],
    );
    let team: Vec<_> = ["61", "62", "63"]
        .iter()
        .map(|id| json!({"agent":id,"harness":"codex"}))
        .collect();
    secretary(
        p,
        json!({"action":"configure","version":0,"policy":{
            "team":team,"roots":{"snap":p.source},"timezone":"UTC+08:00",
            "allow":["import","team","create"],"secretary":{"harness":"codex"},
            "snapshots":{"snap":{"commit":commit,"digest":preview["digest"],"write_paths":["src/test_login.py"]}}
        }}),
    );
    let mut req = json!({"action":"delegate","project":"snap","request_id":"intake","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":text});
    if follow_up {
        req["operation"]["follow_up"] =
            json!({"archive":true,"pull_request_base":"develop","next_morning":true});
    }
    let pending = secretary(p, req.clone());
    assert_eq!(pending["status"], "confirm");
    assert_eq!(pending["personnel_changes"].as_array().unwrap().len(), 3);
    let receipt = secretary(
        p,
        json!({"action":"confirm","operation_id":pending["operation_id"],"version":pending["version"],"approve":true}),
    );
    assert_eq!(receipt["status"], "done", "{receipt}");
    assert_eq!(secretary(p, req), receipt);
    let b = p.board();
    assert_eq!(b["orders"].as_array().unwrap().len(), 1);
    assert_eq!(b["seats"].as_object().unwrap().len(), 3);
    assert_eq!(b["orders"][0]["id"], receipt["order_id"]);
    assert_eq!(b["orders"][0]["owner"], "61");
    assert_eq!(b["orders"][0]["planning"], true);
    assert_eq!(b["automatic"], false);
    receipt
}

fn settled(p: &TestProject, ready: impl Fn(&Value) -> bool) -> Value {
    let b = p.until(|b| {
        b["orders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["state"] == "FAILED")
            || (b["active_runs"] == json!([]) && ready(b))
    });
    assert!(ready(&b), "{b}");
    b
}

// The goal and its approval predate the first delivery plan. Recreate that
// schema boundary offline, interrupt the version update, then retry twice.
fn interrupted_upgrade(p: &TestProject) {
    let run = || {
        Command::new(AGENT_CHANNEL_BIN)
            .arg("--state-dir")
            .arg(p.ws.state_dir())
            .arg("storage-migrate")
            .env("MPA_HOST_MODE", "off")
            .env("HOME", p.ws.root.join("home"))
            .env("AGENT_MEMORY_DIR", p.ws.memory_dir())
            .env("MPA_DATA_DIR", p.ws.data_dir())
            .output()
            .unwrap()
    };
    let db = p.db();
    assert_eq!(
        db.query_row("SELECT count(*) FROM delivery_plans", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    previous_writer(&db, 24);
    db.execute_batch(
        "CREATE TRIGGER interrupt BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=25
        BEGIN SELECT RAISE(ABORT,'interrupt roadmap upgrade'); END;",
    )
    .unwrap();
    drop(db);
    let stopped = run();
    assert!(!stopped.status.success());
    assert!(
        String::from_utf8_lossy(&stopped.stderr).contains("interrupt roadmap upgrade"),
        "{stopped:?}"
    );
    let db = p.db();
    assert_eq!(
        db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        24
    );
    assert!(db.prepare("SELECT * FROM delivery_plans").is_err());
    db.execute_batch("DROP TRIGGER interrupt").unwrap();
    drop(db);
    for _ in 0..2 {
        let out = run();
        assert!(out.status.success(), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
        assert_eq!(report["counts"]["delivery_plans"], 0);
    }
}

fn advance_clock(p: &TestProject, now: i64) {
    use agent_channel::store::{ControlCommand, Store, WorkCommand};
    let mut s = Store::open(
        &p.ws.state_dir().join("mailbox.sqlite3"),
        16,
        Default::default(),
    )
    .unwrap();
    s.execute_control(ControlCommand::Work(WorkCommand::Secretary {
        request: json!({"action":"tick","now_ms":now}),
    }))
    .unwrap();
}

async fn follow_up(p: &TestProject, receipt: &Value, version: &Value, device: &Value) {
    let due = receipt["follow_up"]["due_ms"].as_i64().unwrap();
    advance_clock(p, due - 1);
    assert_eq!(
        p.db()
            .query_row(
                "SELECT count(*) FROM secretary_messages WHERE kind='reminder'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    advance_clock(p, due);
    advance_clock(p, due + 86_400_000);
    let daemon = p.start();
    // Read from a device paired before both the schema upgrade and restart.
    let client = agent_channel::admin_client::AdminClient::connect_http(
        &daemon.admin_http,
        Some(device["token"].as_str().unwrap().to_owned()),
    )
    .unwrap();
    let mut cursor = 0;
    let mut events = Vec::new();
    loop {
        let page = client
            .conversation(json!({"action":"messages","project":"snap","after":cursor}))
            .await
            .unwrap();
        events.extend_from_slice(page["messages"].as_array().unwrap());
        if page["more"] != true {
            break;
        }
        let next = page["cursor"].as_i64().unwrap();
        assert!(next > cursor && events.len() < 1000);
        cursor = next;
    }
    let receipts: Vec<_> = events
        .iter()
        .filter(|m| m["kind"] == "delivery" && m["body"]["state"] == "SUCCEEDED")
        .map(|m| &m["body"])
        .collect();
    assert_eq!(receipts.len(), 2);
    for (n, method) in ["archive", "github"].iter().enumerate() {
        let r = receipts[n];
        assert_eq!(r["method"], *method);
        assert_eq!(r["order_id"], receipt["order_id"]);
        assert_eq!(r["receipt"]["snapshot_id"], version["snapshot_id"]);
        assert!(r["grant"]["approved_ms"].is_number());
        assert!(
            r["grant"]["expires_ms"].as_i64().unwrap()
                > r["grant"]["approved_ms"].as_i64().unwrap()
        );
    }
    assert!(receipts[0]["receipt"]["digest"].is_string());
    assert_eq!(receipts[1]["receipt"]["number"], 9);
    assert_eq!(
        receipts[1]["grant"]["actions"],
        json!(["create_branch", "push", "open_pr"])
    );
    assert!(events
        .iter()
        .any(|m| m["kind"] == "delivery" && m["body"]["state"] == "UNCERTAIN"));
    let notices: Vec<_> = events.iter().filter(|m| m["kind"] == "reminder").collect();
    assert_eq!(notices.len(), 1);
    let body = &notices[0]["body"];
    assert_eq!(body["matter_id"], receipt["matter_id"]);
    assert_eq!(body["progress"]["state"], "ACCEPTED");
    assert_eq!(
        body["progress"]["verification_run"],
        version["verification"]["run"]
    );
    assert_eq!(body["progress"]["project_revision"], version["revision"]);
    assert_eq!(
        body["progress"]["project_snapshot_id"],
        version["snapshot_id"]
    );
    assert_eq!(body["progress"]["accepted_children"], 4);
    assert_eq!(body["progress"]["promoted_revision"], 2);
    assert_eq!(body["progress"]["children"], 4);
    assert_eq!(body["due_ms"], due);
    assert!(events
        .iter()
        .any(|m| m["message_id"] == body["source_message_id"] && m["body"]["text"] == INTAKE));
    let status = secretary(p, json!({"action":"status"}));
    assert_eq!(status["agent_id"], receipt["agent_id"]);
    assert_eq!(status["policy"]["secretary"]["harness"], "pi");
    assert!(body["next"].is_string());
    cards::admin(p)
        .conversation(json!({"action":"unpair","project":"snap","device_id":device["device_id"]}))
        .await
        .unwrap();
    assert!(client
        .conversation(json!({"action":"messages","project":"snap","after":0}))
        .await
        .is_err());
    assert_eq!(p.board()["automatic"], false);
    println!(
        "roadmap {}",
        json!({
            "instance":version["uid"], "order":receipt["order_id"], "source":body["source_message_id"],
            "revision":version["revision"], "snapshot":version["snapshot_id"], "verification":version["verification"]["run"],
            "archive":receipts[0]["id"], "digest":receipts[0]["receipt"]["digest"],
            "github":receipts[1]["id"], "commit":receipts[1]["receipt"]["commit"],
            "pr":receipts[1]["receipt"]["number"], "reminder":notices[0]["message_id"]
        })
    );
}

fn deliver(
    p: &TestProject,
    mut daemon: DaemonGuard,
    bare: &Path,
    base: &str,
    goal: &Value,
    v: &Value,
) {
    let file = p.ws.root.join("login.tar");
    let initial = p.work(json!({"action":"version.get","revision":1}));
    let plan = json!({"action":"delivery.plan","expected_instance":v["uid"],"version":p.board()["version"],
        "request_id":"destinations","order_id":goal["order_id"],"revision":2,"snapshot_id":v["snapshot_id"],
        "targets":[{"method":"archive","destination":file},
            {"method":"github","destination":{"repository":"fixture/example","base_ref":"refs/heads/develop",
                "target_ref":TARGET,"pull_request":{"title":"Login tests"}},
              "baseline":{"revision":1,"snapshot_id":initial["snapshot_id"],"commit":base}}]});
    let request_receipt = p.work(plan.clone());
    p.write(json!({"action":"automatic","on":true}));
    let prepared = submitted(p, 5);
    p.write(json!({"action":"automatic","on":false}));
    assert_eq!(prepared["orders"][5]["id"], request_receipt["id"]);
    let ids = &prepared["orders"][5]["delivery_plan"]["delivery_ids"];
    let list = p.work(json!({"action":"delivery.list"}));
    let orders = list["items"].as_array().unwrap();
    assert_eq!(orders.len(), 2);
    for (i, o) in orders.iter().enumerate() {
        assert_eq!(o["id"], ids[i]);
        assert_eq!(o["source"]["snapshot_id"], v["snapshot_id"]);
        assert_eq!(o["source"]["order_id"], goal["order_id"]);
        assert_eq!(o["state"], "WAITING_APPROVAL");
        assert!(o.get("authorization").is_none());
    }
    assert!(!file.exists());
    let archive = p.write(authorization(p, &orders[0]));
    let saved = p.work(request(&archive, "execute"));
    assert_eq!(saved["state"], "SUCCEEDED");
    assert_eq!(saved["receipt"]["root"], v["root"]);
    assert_eq!(
        p.work(request(&orders[1], "get"))["state"],
        "WAITING_APPROVAL"
    );

    // Supply a GitHub endpoint only after the independent archive succeeds.
    let host = Host::start(p, bare);
    let queued = p.write(authorization(p, &orders[1]));
    let runs = p.work(json!({"action":"run.history"}));
    assert_eq!(host.count("push"), 0);
    host.scenario("lose-pr");
    let lost = p.work(request(&queued, "execute"));
    assert_eq!(lost["state"], "UNCERTAIN", "{lost}");
    assert_eq!(lost["step"], "open_pr");
    assert_eq!(host.count("open_pr"), 1);
    let mut child = daemon.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let daemon = p.start();
    assert_eq!(p.work(plan), request_receipt);
    assert_eq!(p.work(request(&queued, "reconcile"))["state"], "UNCERTAIN");
    host.scenario("ok");
    let done = p.work(request(&queued, "reconcile"));
    assert_eq!(done["state"], "SUCCEEDED");
    assert_eq!(done["receipt"]["pull_request"]["number"], 9);
    assert_eq!(done["receipt"]["commit"], git(bare, &["rev-parse", TARGET]));
    assert_eq!(git(bare, &["rev-parse", &format!("{TARGET}^")]), base);
    assert_eq!(
        git(bare, &["diff", "--name-only", base, TARGET]),
        "src/test_login.py"
    );
    let tests = git(bare, &["show", &format!("{TARGET}:src/test_login.py")]);
    assert!(tests.contains("test_member") && tests.contains("test_visitor"));
    let archived = Command::new("tar")
        .args(["-xOf"])
        .arg(&file)
        .arg("src/test_login.py")
        .output()
        .unwrap();
    assert!(archived.status.success(), "{archived:?}");
    assert_eq!(archived.stdout, format!("{tests}\n").as_bytes());
    for order in [saved, done] {
        assert_eq!(order["receipt"]["revision"], 2);
        assert_eq!(p.work(request(&order, "execute")), order);
        assert_eq!(p.work(request(&order, "verify"))["matches"], true);
    }
    assert_eq!(p.work(json!({"action":"run.history"})), runs);
    assert_eq!(host.count("push"), 1);
    assert_eq!(host.count("open_pr"), 1);
    drop(daemon);
}

#[tokio::test]
async fn roadmap_login_survives_replacement_conflict_upgrade_and_lost_pr_receipt() {
    let p = login_project();
    git(
        &p.source,
        &[
            "init",
            "--template=",
            "--object-format=sha1",
            "-b",
            "develop",
        ],
    );
    git(&p.source, &["add", "-A"]);
    git(&p.source, &["commit", "-m", "original"]);
    let base = git(&p.source, &["rev-parse", "HEAD"]);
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
    git(&p.source, &["checkout", "-b", "user-topic"]);
    fs::write(p.source.join("src/test_login.py"), "# personal draft\n").unwrap();
    let refs = git(&p.source, &["show-ref"]);
    p.assignment(LOGIN);
    let daemon = p.start();
    let receipt = intake(&p, Some(&base), INTAKE, true);
    let (_, device) = cards::pair(&p, &daemon, "viewer", json!(["read", "delivery_read"])).await;
    assert_eq!(
        receipt["follow_up"]["deliveries"],
        json!([
        {"method":"archive"},{"method":"github","base_ref":"refs/heads/develop","pull_request":true,"merge":false}])
    );
    p.write(json!({"action":"automatic","on":true}));
    let paused = settled(&p, |b| {
        b["orders"][1]["state"] == "ACCEPTED" && b["orders"][2]["hold"] == true
    });
    p.write(json!({"action":"automatic","on":false}));
    let second = &paused["orders"][2]["id"];
    p.join("64");
    p.write(json!({"action":"reassign","id":second,"owner":"64"}));
    p.write(json!({"action":"leave","agent":"62"}));
    p.write(json!({"action":"release","id":second}));
    let status = secretary(&p, json!({"action":"status"}));
    let switched = secretary(
        &p,
        json!({"action":"profile","version":status["version"],"role":"secretary",
        "profile":{"harness":"pi","model":"test/next"}}),
    );
    assert_eq!(switched["policy"]["secretary"]["harness"], "pi");
    drop(daemon);
    let daemon = p.start();
    p.write(json!({"action":"automatic","on":true}));
    let b = submitted(&p, 0);
    p.write(json!({"action":"automatic","on":false}));
    assert!(b["seats"].get("62").is_none());
    assert!(b["seats"].get("64").is_some());
    assert_eq!(
        b["orders"][1]["snapshot_id"],
        paused["orders"][1]["snapshot_id"]
    );
    assert_eq!(b["orders"][2]["owner"], "64");
    let g = &b["orders"][0]["integration"];
    let composition = p.work(json!({"action":"integration.get","id":g["id"]}));
    assert_eq!(composition["resolutions"].as_array().unwrap().len(), 1);
    assert_eq!(g["verification"]["owner"], "63");
    assert_eq!(g["verification"]["evidence"], "2 login tests passed");
    let approval = approve(&p.board(), 0);
    let v = p.work(approval.clone());
    assert_eq!(p.work(approval), v);
    assert_eq!(v["revision"], 2);
    assert_eq!(v["changed_paths"], json!(["src/test_login.py"]));
    drop(daemon);
    interrupted_upgrade(&p);
    let daemon = p.start();
    assert_eq!(p.work(json!({"action":"version.get","revision":2})), v);
    assert_eq!(
        secretary(&p, json!({"action":"receipt","request_id":"intake"})),
        receipt
    );
    deliver(&p, daemon, &bare, &base, &receipt, &v);
    follow_up(&p, &receipt, &v, &device).await;
    assert_eq!(git(&p.source, &["show-ref"]), refs);
    assert_eq!(git(&p.source, &["branch", "--show-current"]), "user-topic");
    assert_eq!(
        fs::read_to_string(p.source.join("src/test_login.py")).unwrap(),
        "# personal draft\n"
    );
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]), base);
}

#[test]
fn roadmap_plain_directory_rework_restore_and_export_need_no_repository() {
    let p = login_project();
    // The internal object store uses a private bare repository. Neither the
    // user's directory, any Run workspace nor the export should be a checkout.
    assert!(!p.source.join(".git").exists());
    p.assignment(LOGIN);
    let daemon = p.start();
    intake(&p, None, "补齐登录回归测试", false);
    assert!(!p.source.join(".git").exists());
    p.write(json!({"action":"automatic","on":true}));
    let b = submitted(&p, 0);
    p.write(json!({"action":"automatic","on":false}));
    let member = &b["orders"][1];
    assert_eq!(member["state"], "ACCEPTED");
    let versions: i64 = p
        .db()
        .query_row(
            "SELECT count(DISTINCT output) FROM snapshot_runs s JOIN work_runs w ON w.id=s.run
            WHERE w.order_id=? AND w.ended_ms IS NOT NULL",
            [member["id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(versions, 2);
    let v = p.work(approve(&p.board(), 0));
    let initial = p.work(json!({"action":"version.get","revision":1}));
    let restore = |revision, target: &Value| {
        p.write(json!({"action":"version.restore",
        "expected_instance":v["uid"],"revision":revision,"target_revision":target["revision"],
        "snapshot_id":target["snapshot_id"],"note":"restore for comparison"}))
    };
    let reverted = restore(2, &initial);
    assert_eq!(reverted["root"], initial["root"]);
    assert!(reverted["approved_revision"].is_null());
    drop(daemon);
    let _daemon = p.start();
    let recovered = restore(3, &v);
    assert_eq!(recovered["revision"], 4);
    assert_eq!(recovered["approved_revision"], 2);
    assert_eq!(recovered["root"], v["root"]);

    let dir = p.ws.root.join("export");
    let order = create(&p, &recovered, "directory", &dir);
    assert!(!dir.exists());
    let authorized = p.write(authorization(&p, &order));
    let exported = p.work(request(&authorized, "execute"));
    assert_eq!(exported["state"], "SUCCEEDED");
    assert_eq!(exported["receipt"]["root"], v["root"]);
    let run = Command::new("python3")
        .current_dir(&dir)
        .env_clear()
        .env("PATH", &p.path)
        .args(["-B", "-m", "unittest", "discover", "-s", "src"])
        .output()
        .unwrap();
    assert!(
        run.status.success() && String::from_utf8_lossy(&run.stderr).contains("Ran 2 tests"),
        "{run:?}"
    );
    assert_eq!(p.work(request(&exported, "verify"))["matches"], true);
    assert_eq!(
        fs::read_to_string(p.source.join("src/test_login.py")).unwrap(),
        "# add tests here\n"
    );
    assert!(!p.source.join(".git").exists() && !dir.join(".git").exists());
    println!(
        "plain {}",
        json!({
            "instance":v["uid"], "order":v["order_id"], "rework_versions":versions, "snapshot":v["snapshot_id"],
            "revision":recovered["revision"], "approved_revision":recovered["approved_revision"],
            "export":exported["id"], "root":exported["receipt"]["root"]
        })
    );
}

// Members start from the same file. A test counts only if Python actually ran it.
const LOGIN: &str = r##"    path = Path("src/test_login.py")
    header = "import unittest\nfrom login import login\n\nclass Login(unittest.TestCase):\n"
    good = "    def test_member(self): self.assertTrue(login('Ada'))\n"
    bad = "    def test_visitor(self): self.assertFalse(login('visitor'))\n"
    def verify(n):
        out = subprocess.run([sys.executable, "-B", "-m", "unittest", "discover", "-s", "src"],
            env={}, capture_output=True, text=True, timeout=10)
        assert out.returncode == 0 and f"Ran {n} test" in out.stderr, out.stderr
    if info["is_leader"]:
        if job.get("delivery_plan"):
            assert not snap["write_paths"] and snap["input"] == job["delivery_plan"]["snapshot_id"]
            assert path.read_text() == header + good + bad
            return dict(action="submit", evidence="two destinations", actions=[dict(action="delivery.propose")])
        children = [o for o in call("project_plan", action="queue")["orders"] if o["parent"] == job["id"]]
        if not children:
            assert job["planning"] and not snap["write_paths"]
            scope = {"补齐登录回归测试": "both", "补齐登录测试": "member"}[job["outcome"]]
            plan = dict(scope="login tests", acceptance="accept members and reject visitors",
                        verification="python3 -B -m unittest discover -s src", write_paths=[str(path)])
            return dict(wait(create(scope, write_paths=[str(path)])), plan=plan)
        reviews = [dict(action="accept", id=o["id"], note="reviewed") for o in children if o["state"] == "SUBMITTED"]
        if len(children) == 1 and reviews:
            child = children[0]
            if child["scope"] == "both":
                if child["result"] == "only the member case":
                    return wait(dict(action="rework", id=child["id"], note="also check the visitor"))
                return dict(wait(*reviews), integrate=dict(orders=[child["id"]], verifier="63", checks="run both login tests"))
            return wait(*reviews, create("visitor", write_paths=[str(path)], hold=True))
        group = job.get("integration")
        if group and group["state"] == "ready":
            assert snap["input"] == group["snapshot_id"]
            check = next(o for o in children if o["id"] == group["check_id"])
            if check["state"] in ("ACCEPTED", "SUBMITTED"):
                assert check["integration_check"]["passed"] and path.read_text() == header + good + bad
                return dict(action="submit", actions=reviews, integration_id=group["id"], evidence="reviewed both cases")
        if not group and len(children) == 2 and all(o["state"] in ("ACCEPTED","SUBMITTED") for o in children):
            return dict(wait(*reviews), integrate=dict(orders=[o["id"] for o in children],
                resolver="64", verifier="63", checks="run both login tests"))
        return wait(*reviews)
    if job.get("resolution"):
        assert job["owner"] == "64"
        sides = call("project_snapshot", action="conflict", path=str(path))
        assert sides["base"]["text"] == "# add tests here\n"
        assert {sides[k]["text"] for k in ("left","right")} == {header + good, header + bad}
        path.write_text(header + good + bad)
        verify(2)
        return dict(action="submit", evidence="both changes retained")
    if job.get("integration_check"):
        assert job["owner"] == "63" and not snap["write_paths"]
        assert path.read_text() == header + good + bad
        verify(2)
        return dict(action="submit", passed=True, evidence="2 login tests passed")
    if job["scope"] == "both":
        if not job["note"]:
            path.write_text(header + good)
            verify(1)
            return dict(action="submit", evidence="only the member case")
        assert job["note"] == "also check the visitor" and path.read_text() == header + good
        path.write_text(path.read_text() + bad)
        verify(2)
        return dict(action="submit", evidence="both tests after rework")
    assert path.read_text() == "# add tests here\n"
    assert (job["scope"],job["owner"]) in (("member","62"),("visitor","64"))
    path.write_text(header + (good if job["scope"] == "member" else bad))
    verify(1)
    return dict(action="submit", evidence="1 login test passed")"##;
