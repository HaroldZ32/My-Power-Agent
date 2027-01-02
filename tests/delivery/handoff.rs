use super::*;

// The fixture plays an installed dependency. The test member computes both
// observations from the bytes it loads, without reading them from the offer.
const CALLER: &str = r#"    if info["project_name"]=="caller":
        if info["is_leader"]:
            children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
            if children:return wait()
            return wait(dict(create("release",approval=True),owner="65"),
                        dict(create("regression",hold=True),owner="65"))
        import hashlib,tarfile,io
        assert job["verifying"]["environment"]=="staging"
        data=Path(__file__).parent.parent.joinpath("installed.tar").read_bytes()
        with tarfile.open(fileobj=io.BytesIO(data)) as pkg:
            version=pkg.extractfile("version").read().decode()
            ok=pkg.extractfile("src/a").read()==b"a"
        return dict(action="submit",evidence="loaded the installed archive and replayed login",
                    observed=dict(version=version,digest=hashlib.sha256(data).hexdigest(),passed=ok))
"#;

struct Caller<'a>(&'a TestProject);
impl Caller<'_> {
    fn read(&self, r: Value) -> Value {
        self.0.cli(
            MPA_PROJECT_BIN,
            &["work", "--name", "caller", &r.to_string()],
        )
    }
    fn board(&self) -> Value {
        self.read(json!({"action":"list"}))
    }
    fn request(&self, mut r: Value) -> Value {
        let v = self.board()["version"].clone();
        r["request_id"] = json!(format!("caller-{v}"));
        r["version"] = v;
        r
    }
    fn write(&self, r: Value) -> Value {
        self.read(self.request(r))
    }
    fn reject(&self, r: Value, reason: &str) {
        let p = self.0;
        let r = self.request(r);
        let out = run_cli(
            MPA_PROJECT_BIN,
            &p.ws.state_dir(),
            &p.ws.memory_dir(),
            &p.ws.data_dir(),
            &["work", "--name", "caller", &r.to_string()],
            Some(&p.path),
        );
        assert!(!out.status.success(), "unexpected success for {r}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(reason), "{err} for {r}");
    }
    fn run(&self) -> Value {
        self.write(json!({"action":"automatic","on":true}));
        let start = Instant::now();
        loop {
            let b = self.board();
            assert!(
                start.elapsed() < Duration::from_secs(60)
                    && !b["orders"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|o| o["state"] == "FAILED"),
                "{b}"
            );
            if b["orders"][0]["state"] == "WAITING"
                && matches!(
                    b["orders"][2]["state"].as_str(),
                    Some("LOCKED" | "SUBMITTED")
                )
            {
                self.write(json!({"action":"automatic","on":false}));
                return self.board();
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }
    fn setup(&self) -> Value {
        let p = self.0;
        let mut import = json!({"action":"preview_import","project":"caller","location":p.ws.repo_dir("caller")});
        let digest = p.cli(MPA_PROJECT_BIN, &["snapshots", &import.to_string()])["digest"].clone();
        import["action"] = json!("import");
        import["request_id"] = json!("import-caller");
        import["digest"] = digest;
        p.cli(MPA_PROJECT_BIN, &["snapshots", &import.to_string()]);
        for id in ["64", "65"] {
            p.cli(
                MPA_AGENT_BIN,
                &["--json", "spawn", "--name", id, "--id", id],
            );
            self.write(json!({"action":"join","agent":id,"harness":"codex"}));
        }
        self.write(json!({"action":"leader","agent":"64"}));
        self.write(
            json!({"action":"create","scope":"login","outcome":"ship","acceptance":"tested"}),
        );
        let link = self.write(
            json!({"action":"relation.grant","provider":"snap","module":"login","applies_to":"v1",
            "permissions":["report","receipt"],"expires_ms":4102444800000_i64}),
        );
        let locked = self.run()["orders"][1]["id"].clone();
        self.write(json!({"action":"issue.report","relation":link["id"],"category":"schema",
            "reproduce":"login","expected":"int","actual":"string","impact":"integration","blocked":[locked]}))
    }
}

pub(super) fn issue(v: &Value, op: &str) -> Value {
    json!({"action":format!("issue.{op}"),"id":v["id"],"round":v["round"],"serial":v["serial"]})
}

pub(super) fn refuse(p: &TestProject, r: &Value) {
    let mut r = r.clone();
    r["request_id"] = json!("reject");
    r["version"] = p.board()["version"].clone();
    reject(p, &r)
}

pub(super) fn repair() -> (TestProject, DaemonGuard, Value, Value) {
    let mut p = TestProject::new();
    p.ws.root = p.ws.root.canonicalize().unwrap();
    fs::write(p.source.join("version"), "v2").unwrap();
    let announce = r#"    if job["outcome"]=="handoff":
        context=json.loads(r["params"]["input"][0]["text"].splitlines()[-1])
        issue=context["knowledge"]["issues"][0]
        receipt=next(item for item in context["deliveries"] if item["order_id"]==issue["repair"] and item["state"]=="SUCCEEDED")
        assert "destination" not in receipt and "authorization" not in receipt
        return wait(dict(action="issue.deliver",id=issue["id"],serial=issue["serial"],round=issue["round"],
                         delivery_id=receipt["id"],tests="login replayed"))
"#;
    p.assignment(&format!("{CALLER}{announce}{VERIFY}"));
    let stub = p.ws.root.join("stub-bin/codex");
    let script = fs::read_to_string(&stub).unwrap().replace(
        r#"info["project_name"]=="snap""#,
        r#"info["project_name"] in ("snap","caller")"#,
    );
    fs::write(stub, script).unwrap();
    let daemon = p.start();
    p.setup("a");
    p.join("63");
    let caller = Caller(&p);
    let reported = caller.setup();
    let mut bind = issue(&reported, "bind");
    bind["goal"] = p.board()["orders"][0]["id"].clone();
    let fixing = p.write(bind);
    p.write(json!({"action":"automatic","on":true}));
    submitted(&p, 0);
    p.write(json!({"action":"automatic","on":false}));
    let v = p.work(approve(&p.board(), 0));
    (p, daemon, v, fixing)
}

#[test]
fn receipt_publishes_a_version_but_only_reviewed_loaded_bytes_unlock_one_issue() {
    let (p, mut daemon, v, fixing) = repair();
    let caller = Caller(&p);
    let path = p.ws.root.join("private-destination.tar");
    let order = create(&p, &v, "archive", &path);
    let mut offer = issue(&fixing, "deliver");
    offer["tests"] = json!("login replayed");
    offer["delivery_id"] = order["id"].clone();
    refuse(&p, &offer);
    let queued = p.write(authorization(&p, &order));
    refuse(&p, &offer);
    let done = p.work(request(&queued, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    let digest = &done["receipt"]["digest"];
    assert_ne!(digest, &v["root"]);
    for (key, value) in [
        ("delivery_id", json!("D-absent")),
        ("receipt", done["receipt"].clone()),
        ("digest", v["root"].clone()),
        ("revision", json!(1)),
        ("release", json!("v1")),
        ("snapshot_id", json!("wrong")),
    ] {
        let mut wrong = offer.clone();
        wrong[key] = value;
        refuse(&p, &wrong);
    }
    let db = p.db();
    let op = order["operation_id"].as_str().unwrap();
    db.execute(
        "UPDATE delivery_steps SET state='UNCERTAIN' WHERE operation_id=?",
        [op],
    )
    .unwrap();
    refuse(&p, &offer);
    db.execute(
        "UPDATE delivery_steps SET state='SUCCEEDED' WHERE operation_id=?",
        [op],
    )
    .unwrap();
    drop(db);
    offer["request_id"] = json!("publish-once");
    offer["version"] = p.board()["version"].clone();
    let announced = p.work(offer.clone());
    assert_eq!(announced["state"], "AWAITING_VERSION");
    assert_eq!(announced["release"]["digest"], *digest);
    assert_eq!(announced["release"]["version"], "v2");
    assert_eq!(announced["release"]["revision"], 2);
    assert_eq!(announced["release"]["snapshot_id"], v["snapshot_id"]);
    assert_eq!(announced["release"]["method"], "archive");
    daemon.stop();
    let _daemon = p.start();
    assert_eq!(p.work(offer), announced);
    let audit = caller
        .read(json!({"action":"issue.history","id":fixing["id"]}))
        .to_string();
    for private in [
        "private-destination",
        op,
        order["id"].as_str().unwrap(),
        "implementers",
        "acceptance",
    ] {
        assert!(!audit.contains(private), "{audit}");
    }
    let locked = caller.board();
    assert_eq!(locked["orders"][1]["blockers"].as_array().unwrap().len(), 2);
    let check = &locked["orders"][2]["id"];
    caller.write(json!({"action":"release","id":check}));
    let mut verify = issue(&announced, "verify");
    verify["order"] = check.clone();
    verify["environment"] = json!("staging");
    verify["digest"] = digest.clone();
    verify["release"] = json!("v1");
    caller.reject(verify.clone(), "wrong_release");
    verify["release"] = json!("v2");
    let verifying = caller.write(verify);
    let mut resolve = issue(&verifying, "resolve");
    resolve["note"] = json!("reviewed the loaded bytes");
    caller.reject(resolve.clone(), "independent_review_required");
    let installed = p.ws.root.join("installed.tar");
    let bytes = fs::read(&path).unwrap();
    let mut wrong_package = bytes.clone();
    wrong_package.extend_from_slice(&[0; 512]);
    fs::write(&installed, wrong_package).unwrap();
    assert_ne!(caller.run()["orders"][2]["observed"]["digest"], *digest);
    let accept = json!({"action":"accept","id":check,"note":"read the evidence"});
    caller.reject(accept.clone(), "verification_mismatch");
    caller.write(json!({"action":"rework","id":check,"note":"load the correct package"}));
    fs::write(&installed, bytes).unwrap();
    let result = caller.run();
    assert_eq!(result["orders"][2]["observed"]["digest"], *digest);
    caller.reject(resolve.clone(), "independent_review_required");
    caller.write(accept);
    let db = p.db();
    let run = result["orders"][2]["delivery_run"].as_str().unwrap();
    db.execute(
        "UPDATE work_runs SET result=json_set(result,'$.observed.digest','wrong') WHERE id=?",
        [run],
    )
    .unwrap();
    caller.reject(resolve.clone(), "verification_mismatch");
    db.execute(
        "UPDATE work_runs SET result=json_set(result,'$.observed.digest',?) WHERE id=?",
        [digest.as_str().unwrap(), run],
    )
    .unwrap();
    db.execute(
        "UPDATE delivery_steps SET receipt=NULL WHERE operation_id=?",
        [op],
    )
    .unwrap();
    caller.reject(resolve.clone(), "delivery_evidence_mismatch");
    db.execute(
        "UPDATE delivery_steps SET receipt=? WHERE operation_id=?",
        [done["receipt"].to_string().as_str(), op],
    )
    .unwrap();
    drop(db);
    assert_eq!(caller.write(resolve)["state"], "RESOLVED");
    assert_eq!(caller.board()["orders"][1]["blockers"], json!(["approval"]));
    assert_eq!(p.board()["orders"][0]["state"], "ACCEPTED");
}

#[test]
fn only_a_revision_approved_for_the_bound_repair_can_supply_the_offer() {
    let (p, mut daemon, v, fixing) = repair();
    let mut offer = issue(&fixing, "deliver");
    offer["tests"] = json!("regression");
    p.write(json!({"action":"create","outcome":"b","scope":"other","write_paths":["src"],"acceptance":"verified"}));
    p.write(json!({"action":"automatic","on":true}));
    submitted(&p, 3);
    p.write(json!({"action":"automatic","on":false}));
    let other = p.work(approve(&p.board(), 3));
    let dir = p.ws.root.join("other");
    for method in ["svn", "hg", "mercurial"] {
        refuse(
            &p,
            &json!({"action":"delivery.create","expected_instance":other["uid"],"revision":other["revision"],
            "snapshot_id":other["snapshot_id"],"method":method,"destination":dir,"acceptance":"unsupported"}),
        );
    }
    assert!(!dir.exists());
    let wrong = create(&p, &other, "directory", &dir);
    let q = p.write(authorization(&p, &wrong));
    let third = p.work(request(&q, "execute"));
    assert_eq!(third["state"], "SUCCEEDED");
    offer["delivery_id"] = q["id"].clone();
    refuse(&p, &offer);
    let restored = p.write(
        json!({"action":"version.restore","revision":3,"target_revision":2,
        "expected_instance":v["uid"],"snapshot_id":v["snapshot_id"],"note":"restore previous fix"}),
    );
    let correct = create(&p, &restored, "directory", &p.ws.root.join("restored"));
    let q = p.write(authorization(&p, &correct));
    let fourth = p.work(request(&q, "execute"));
    assert_eq!(fourth["state"], "SUCCEEDED");
    offer["delivery_id"] = q["id"].clone();
    let release = p.write(offer);
    assert_eq!(release["release"]["version"], "v4");
    assert_eq!(release["release"]["digest"], v["root"]);
    assert_eq!(release["release"]["snapshot_id"], v["snapshot_id"]);
    // Both are independently verifiable versions, even though only one
    // belongs to this issue. Reuse the actual receipts on a fresh daemon.
    daemon.stop();
    super::version_evidence::parallel_support(&p, &third["receipt"], &fourth["receipt"]);
}

#[test]
fn leader_matches_a_receipt_to_the_repair_and_the_executor_cannot_verify_it() {
    let (p, _daemon, v, fixing) = repair();
    let caller = Caller(&p);
    p.write(json!({"action":"join","agent":"65","harness":"codex"}));
    let dir = p.ws.root.join("offered");
    let o=p.write(json!({"action":"delivery.create","expected_instance":v["uid"],"revision":v["revision"],
        "snapshot_id":v["snapshot_id"],"method":"directory","destination":dir,"acceptance":"installed","executor":"65"}));
    let q = p.write(authorization(&p, &o));
    assert_eq!(p.work(request(&q, "execute"))["state"], "SUCCEEDED");
    p.write(json!({"action":"create","scope":"handoff","outcome":"handoff","acceptance":"release announced"}));
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| matches!(b["orders"][3]["state"].as_str(), Some("FAILED" | "WAITING")));
    assert_eq!(
        b["orders"][3]["state"], "WAITING",
        "{}",
        b["orders"][3]["note"]
    );
    let pending = caller.board()["issues"][0].clone();
    assert_eq!(pending["id"], fixing["id"]);
    assert_eq!(pending["state"], "AWAITING_VERSION");
    let order = caller.board()["orders"][2]["id"].clone();
    caller.write(json!({"action":"release","id":order}));
    let mut verify = issue(&pending, "verify");
    verify["release"] = json!("v2");
    verify["environment"] = json!("staging");
    verify["order"] = order.clone();
    verify["digest"] = v["root"].clone();
    caller.reject(verify.clone(), "independent_test_required");
    p.cli(
        MPA_AGENT_BIN,
        &["--json", "spawn", "--name", "66", "--id", "66"],
    );
    caller.write(json!({"action":"join","agent":"66","harness":"codex"}));
    caller.write(json!({"action":"reassign","id":order,"owner":"66"}));
    let verification = caller.write(verify);
    assert_eq!(verification["state"], "VERIFYING");
    caller.write(json!({"action":"relation.revoke","id":pending["relation"]}));
    let manual = caller.board();
    assert_eq!(manual["issues"][0]["state"], "MANUAL");
    assert_eq!(
        manual["orders"][2]["blockers"],
        json!(["verification_requires_coordination"])
    );
    assert!(!manual.to_string().contains(v["root"].as_str().unwrap()));
    caller.reject(
        json!({"action":"issue.history","id":pending["id"]}),
        "relation_not_authorized",
    );
}
