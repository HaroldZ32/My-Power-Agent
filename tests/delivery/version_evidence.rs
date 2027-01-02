//! Exercise real snapshot, approval and delivery records through the local
//! control plane. The standard work protocol fixture never uses a live model.
use super::*;

fn caller(p: &TestProject, request: &Value) -> Value {
    p.cli(
        MPA_PROJECT_BIN,
        &["work", "--name", "caller", &request.to_string()],
    )
}

fn unavailable(p: &TestProject, request: &Value) {
    let out = run_cli(
        MPA_PROJECT_BIN,
        &p.ws.state_dir(),
        &p.ws.memory_dir(),
        &p.ws.data_dir(),
        &["work", "--name", "caller", &request.to_string()],
        Some(&p.path),
    );
    assert!(!out.status.success(), "{request}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("publication_unavailable"), "{request}: {err}");
}

fn setup_caller(p: &TestProject) -> (Value, Value) {
    let mut import =
        json!({"action":"preview_import","project":"caller","location":p.ws.repo_dir("caller")});
    import["digest"] =
        p.cli(MPA_PROJECT_BIN, &["snapshots", &import.to_string()])["digest"].clone();
    import["action"] = json!("import");
    import["request_id"] = json!("import-consumer");
    p.cli(MPA_PROJECT_BIN, &["snapshots", &import.to_string()]);
    let write = |mut req: Value| {
        let version = caller(p, &json!({"action":"list"}))["version"].clone();
        req["request_id"] = json!(format!("caller-{version}"));
        req["version"] = version;
        caller(p, &req)
    };
    for id in ["64", "65"] {
        p.cli(
            MPA_AGENT_BIN,
            &["--json", "spawn", "--name", id, "--id", id],
        );
        write(json!({"action":"join","agent":id,"harness":"codex"}));
    }
    write(json!({"action":"leader","agent":"64"}));
    let link = write(
        json!({"action":"relation.grant","provider":"snap","module":"login","applies_to":"v2",
        "permissions":["development","receipt"],"expires_ms":4102444800000_i64}),
    );
    write(
        json!({"action":"create","scope":"independent","outcome":"integration","acceptance":"checked",
            "dispatch_intent":"execute"}),
    );
    let b = caller(p, &json!({"action":"list"}));
    let o = &b["orders"][0];
    (
        link["id"].clone(),
        json!({"expected_instance":b["instance"],"version":b["version"],
        "order_id":o["id"],"order_version":o["version"],"owner":o["owner"]}),
    )
}

fn evidence_daemon(p: &TestProject) -> DaemonGuard {
    // Keep the receiver at a stable, eligible step. A project stop would
    // make the step ineligible. A running scheduler could claim it.
    let ws = &p.ws;
    let home = ws.root.join("home");
    DaemonGuard::spawn_with_env(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&p.path),
        &[
            ("MPA_HOST_MODE", "off"),
            ("HOME", home.to_str().unwrap()),
            ("CODEX_HOME", home.to_str().unwrap()),
            ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
            ("MPA_PUBLICATION_PREVIEW", "on"),
            ("MPA_VERSION_EVIDENCE", "on"),
        ],
    )
}

#[test]
fn publication_candidate_and_independently_supported_release_are_not_interchangeable() {
    let mut p = TestProject::new();
    p.ws.root = p.ws.root.canonicalize().unwrap();
    p.source = p.source.canonicalize().unwrap();
    p.assignment(VERIFY);
    let mut daemon = p.start();
    p.setup("a");
    p.join("63");
    p.write(json!({"action":"automatic","on":true}));
    submitted(&p, 0);
    daemon.stop();
    let _daemon = evidence_daemon(&p);
    let (link, step) = setup_caller(&p);
    let board = p.board();
    let order = &board["orders"][0];
    let group = &order["integration"];
    let input = &group["verification"]["root"];
    let environment = "d".repeat(64);
    let grant = json!({"action":"relation.version.publish","version":board["version"],
        "expected_instance":board["instance"],"request_id":"candidate","relation":link,
        "expires_ms":4102444700000_i64,"fields":["digest"],"source":{
            "kind":"candidate","order_id":order["id"],"order_version":order["version"],
            "snapshot_id":group["snapshot_id"],"input_digest":input,"environment":environment,
            "recipient":step}});
    for (key, bad) in [
        ("input_digest", json!("0".repeat(64))),
        ("snapshot_id", order["snapshot_id"].clone()),
        ("kind", json!("sample")),
    ] {
        let mut invalid = grant.clone();
        invalid["source"][key] = bad;
        reject(&p, &invalid);
    }
    let mut wrong_recipient = grant.clone();
    wrong_recipient["source"]["recipient"]["owner"] = json!("65");
    reject(&p, &wrong_recipient);
    let issued = p.work(grant.clone());
    assert_eq!(p.work(grant), issued);
    let mut binding = step.clone();
    binding["action"] = json!("relation.adoption.bind");
    binding["request_id"] = json!("candidate-bind");
    binding["source"] = json!({"kind":"candidate","id":issued["id"],"fields":["digest"],
        "environment":environment,"input_digest":input});
    let mut disguised = binding.clone();
    disguised["source"] = json!({"kind":"supported","id":issued["id"],"fields":["digest"]});
    unavailable(&p, &disguised);
    let held = caller(&p, &binding);
    let mut check = json!({"action":"relation.adoption.check","id":held["id"],
        "expected_instance":step["expected_instance"],"environment":environment,"input_digest":input});
    let view = caller(&p, &check);
    assert_eq!(view["entry"], json!({"digest":input}));
    assert_eq!(view["kind"], "candidate");
    assert!(view.get("approved").is_none());
    for key in ["environment", "input_digest"] {
        let mut wrong = check.clone();
        wrong[key] = json!("e".repeat(64));
        unavailable(&p, &wrong);
    }
    let promoted = p.work(approve(&board, 0));
    unavailable(&p, &check);
    let dest = p.ws.root.join("release");
    let delivery = create(&p, &promoted, "directory", &dest);
    let mut supported = json!({"action":"relation.version.publish","version":p.board()["version"],
        "expected_instance":board["instance"],"request_id":"support","relation":link,
        "expires_ms":4102444700000_i64,"fields":["digest","revision"],
        "source":{"kind":"supported","delivery_id":delivery["id"],"revision":2}});
    reject(&p, &supported);
    let authorized = p.write(authorization(&p, &delivery));
    let finished = p.work(request(&authorized, "execute"));
    assert_eq!(finished["state"], "SUCCEEDED");
    let base = p.work(json!({"action":"version.get","revision":1}));
    p.write(
        json!({"action":"version.restore","target_revision":1,"revision":2,
        "snapshot_id":base["snapshot_id"],"expected_instance":board["instance"],"note":"restore"}),
    );
    supported["version"] = p.board()["version"].clone();
    let release = p.work(supported);
    binding["request_id"] = json!("support-bind");
    binding["source"] = json!({"kind":"supported","id":release["id"],"fields":["revision"]});
    let reference = caller(&p, &binding);
    check = json!({"action":"relation.adoption.check","id":reference["id"],
        "expected_instance":step["expected_instance"]});
    assert_eq!(caller(&p, &check)["entry"], json!({"revision":2}));
    let mut status = json!({"action":"relation.adoption.status","id":reference["id"],
        "expected_instance":step["expected_instance"],"wait_ms":0});
    let registered = caller(&p, &status);
    assert_eq!(registered["state"], "recorded");
    assert!(registered.get("entry").is_none());
    p.work(
        json!({"action":"relation.version.revoke","request_id":"revoke",
        "expected_instance":board["instance"],"version":p.board()["version"],"id":release["id"]}),
    );
    assert_eq!(caller(&p, &binding), reference);
    unavailable(&p, &check);
    status["wait_ms"] = json!(300);
    let revoked = caller(&p, &status);
    assert_eq!(revoked["state"], "needs_review");
    assert_eq!(revoked["reason"], "version_revoked");
    assert_eq!(revoked["order_id"], step["order_id"]);
    for field in [
        "entry", "digest", "revision", "provider", "source", "relation",
    ] {
        assert!(revoked.get(field).is_none());
    }
}

// Invoked by the handoff fixture after delivering two distinct approved
// directories. Publishing either version must not retarget the other use.
pub(super) fn parallel_support(p: &TestProject, older: &Value, newer: &Value) {
    assert_eq!(older["revision"], 3);
    assert_eq!(newer["revision"], 4);
    assert_ne!(older["digest"], newer["digest"]);
    let _daemon = evidence_daemon(p);
    let write = |mut req: Value| {
        let board = caller(p, &json!({"action":"list"}));
        req["expected_instance"] = board["instance"].clone();
        req["version"] = board["version"].clone();
        caller(p, &req)
    };
    write(json!({"action":"automatic","on":true,"request_id":"resume-consumer"}));
    let board = caller(p, &json!({"action":"list"}));
    let root = &board["orders"][0];
    let bind = |receipt: &Value| {
        let rev = &receipt["revision"];
        let link = write(
            json!({"action":"relation.grant","provider":"snap","module":"login",
            "request_id":format!("link-{rev}"),"applies_to":format!("v{rev}"),
            "permissions":["receipt"],"expires_ms":4102444800000_i64}),
        );
        let b = p.board();
        let grant = p.work(
            json!({"action":"relation.version.publish","version":b["version"],
            "expected_instance":b["instance"],"request_id":format!("publish-{rev}"),
            "relation":link["id"],"expires_ms":4102444700000_i64,"fields":["digest","revision"],
            "source":{"kind":"supported","delivery_id":receipt["id"],"revision":rev}}),
        );
        let item = write(
            json!({"action":"relation.adoption.bind","request_id":format!("use-{rev}"),
            "order_id":root["id"],"order_version":root["version"],"owner":root["owner"],
            "source":{"kind":"supported","id":grant["id"],"fields":["digest","revision"]}}),
        );
        let check = json!({"action":"relation.adoption.check","expected_instance":board["instance"],
            "id":item["id"]});
        assert_eq!(
            caller(p, &check)["entry"],
            json!({"revision":rev,"digest":receipt["digest"]})
        );
        (grant, check)
    };
    let (old, first) = bind(older);
    let (_, second) = bind(newer);
    assert_ne!(first["id"], second["id"]);
    assert_eq!(
        caller(p, &first)["entry"],
        json!({"revision":3,"digest":older["digest"]})
    );
    let b = p.board();
    let revoke = json!({"action":"relation.version.revoke","version":b["version"],
        "expected_instance":b["instance"],"request_id":"withdraw-v3","id":old["id"]});
    assert_eq!(p.work(revoke.clone()), p.work(revoke));
    unavailable(p, &first);
    assert_eq!(
        caller(p, &second)["entry"],
        json!({"revision":4,"digest":newer["digest"]})
    );
    assert_eq!(
        caller(p, &json!({"action":"list"}))["orders"],
        board["orders"]
    );
}
