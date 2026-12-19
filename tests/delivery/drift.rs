use super::*;

pub(super) fn advance(p: &TestProject, bare: &Path, path: &str, data: &str) -> String {
    fs::write(p.source.join(path), data).unwrap();
    git(&p.source, &["add", "--", path]);
    git(&p.source, &["commit", "-m", "upstream"]);
    git(&p.source, &["push", bare.to_str().unwrap(), "develop"]);
    git(bare, &["rev-parse", "HEAD"])
}

pub(super) fn integrate(o: &Value, v: &Value) -> Value {
    let mut r = request(o, "integrate");
    r["external_id"] = o["external"]["snapshot_id"].clone();
    r["revision"] = v["revision"].clone();
    r["snapshot_id"] = v["snapshot_id"].clone();
    r["acceptance"] = json!("keep upstream and local fixes");
    r["verifier"] = json!("63");
    r["resolver"] = json!("62");
    r["checks"] = json!("combined suite");
    r["write_paths"] = json!(["src"]);
    r
}

pub(super) fn revise(o: &Value, v: &Value) -> Value {
    let mut r = request(o, "revise");
    r["revision"] = v["revision"].clone();
    r["snapshot_id"] = v["snapshot_id"].clone();
    r["method"] = json!("git");
    r["destination"] = o["destination"].clone();
    r["acceptance"] = o["acceptance"].clone();
    r["baseline"] = json!({"delivery_id":o["id"],"snapshot_id":o["external"]["snapshot_id"],"commit":o["external"]["commit"]});
    r
}

pub(super) fn deny(p: &TestProject, mut r: Value) {
    r["version"] = p.board()["version"].clone();
    r["request_id"] = json!("rejected");
    reject(p, &r);
}

#[test]
fn drift_creates_a_separate_input_then_needs_new_verification_promotion_and_grant() {
    let (p, mut daemon, v, bare, old) = fixture("sha256");
    let q = p.write(authorization(&p, &p.write(spec(&p, &v, &bare, &old))));
    let tip = advance(&p, &bare, "src/upstream", "peer");
    let paused = p.work(request(&q, "execute"));
    assert_eq!(paused["state"], "DRIFTED");
    let ext = &paused["external"];
    assert_eq!(ext["commit"], tip, "{paused}");
    assert_eq!(ext["changed_paths"], json!(["src/upstream"]));
    assert_eq!(paused["baseline"]["commit"], old);
    assert_eq!(p.board()["project_version"]["revision"], 2);
    assert_eq!(p.work(request(&q, "execute")), paused);
    deny(&p, revise(&paused, &v));
    let mut bad = integrate(&paused, &v);
    bad["external_id"] = v["snapshot_id"].clone();
    deny(&p, bad);
    let mut req = integrate(&paused, &v);
    req["version"] = p.board()["version"].clone();
    req["request_id"] = json!("exact-external");
    let created = p.work(req.clone());
    daemon.stop();
    let _d = p.start();
    assert_eq!(p.work(req), created);
    assert_eq!(p.board()["orders"].as_array().unwrap().len(), 4);
    assert_eq!(p.board()["orders"][3]["id"], created["goal_id"]);
    p.write(json!({"action":"automatic","on":true}));
    let board = submitted(&p, 3);
    let check = &board["orders"][3]["integration"]["verification"];
    assert_eq!(check["owner"], "63");
    assert_ne!(check["run"], v["verification"]["run"]);
    p.write(json!({"action":"automatic","on":false}));
    let v3 = p.work(approve(&p.board(), 3));
    assert_eq!(v3["external_input"]["snapshot_id"], ext["snapshot_id"]);
    assert_eq!(v3["changed_paths"], json!(["src/upstream"]));
    assert_eq!(p.work(json!({"action":"version.get","revision":2})), v);
    let original = p.work(request(&q, "get"));
    let mut changed = revise(&original, &v3);
    changed["baseline"]["commit"] = json!(old);
    deny(&p, changed);
    let new = p.write(revise(&original, &v3));
    assert_eq!(new["previous"], q["id"]);
    assert_eq!(new["state"], "WAITING_APPROVAL");
    assert_ne!(new["operation_id"], q["operation_id"]);
    let mut stale = authorization(&p, &new);
    stale["digest"] = q["authorization"]["digest"].clone();
    deny(&p, stale);
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
    let approved = p.write(authorization(&p, &new));
    let receipt = p.work(request(&approved, "execute"));
    assert_eq!(receipt["state"], "SUCCEEDED", "{receipt}");
    assert_eq!(receipt["receipt"]["base_commit"], tip);
    assert_eq!(git(&bare, &["diff", "--name-only", &tip, TARGET]), "src/a");
    assert_eq!(
        git(&bare, &["show", &format!("{TARGET}:src/upstream")]),
        "peer"
    );
    assert_eq!(
        p.work(json!({"action":"delivery.baselines"}))["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn drift_before_authorization_requires_explicit_capture_and_exact_diff() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let o = p.write(spec(&p, &v, &bare, &old));
    reject(&p, &request(&o, "drift"));
    advance(&p, &bare, "src/upstream", "first");
    reject(&p, &request(&o, "preview"));
    let before = p.work(request(&o, "drift"));
    assert_eq!(before["plan"]["changed_paths"], json!(["src/upstream"]));
    assert_eq!(p.work(request(&o, "get"))["state"], "WAITING_APPROVAL");
    let next = advance(&p, &bare, "src/a", "right");
    let mut save = request(&o, "capture");
    save["digest"] = before["digest"].clone();
    deny(&p, save.clone());
    let after = p.work(request(&o, "drift"));
    assert_ne!(before["digest"], after["digest"]);
    assert_eq!(after["plan"]["commit"], next);
    save["digest"] = after["digest"].clone();
    save["version"] = after["version"].clone();
    save["request_id"] = json!("save");
    let captured = p.work(save.clone());
    assert_eq!(captured, p.work(save));
    assert_eq!(captured["state"], "DRIFTED");
    assert_eq!(captured["attempt"], 0);
    assert!(captured["authorization"].is_null());
    let ext = &captured["external"];
    let evidence = p.cli(
        MPA_PROJECT_BIN,
        &[
            "snapshots",
            &json!({"project":"snap","action":"verify","id":ext["snapshot_id"]}).to_string(),
        ],
    );
    assert_eq!(evidence["purpose"], "external");
    assert_eq!(evidence["parents"], json!([o["baseline"]["snapshot_id"]]));
    assert_eq!(evidence["source"]["external"]["version"], next);
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
    assert_eq!(p.board()["project_version"]["revision"], 2);
}

#[test]
fn drift_overlap_uses_resolution_order_and_preserves_other_upstream_paths() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let q = p.write(authorization(&p, &p.write(spec(&p, &v, &bare, &old))));
    advance(&p, &bare, "src/peer", "keep");
    let tip = advance(&p, &bare, "src/a", "right");
    let paused = p.work(request(&q, "execute"));
    let prepared = p.write(integrate(&paused, &v));
    let script=VERIFY.replace("resolution[\"left\"][\"outcome\"]==\"left\"","resolution[\"right\"][\"external\"][\"commit\"]==\"TIP\"").replace("TIP",&tip)
        .replace("path=\"src/data\"","path=\"src/a\"")
        .replace("sides[\"left\"][\"text\"]==\"left\"","sides[\"left\"][\"text\"]==\"a\"")
        .replace("Path(\"src/data\").write_text(\"both\")","assert snap[\"write_paths\"]==[\"src/a\"]\n        Path(\"src/a\").write_text(\"both\")")
        .replace("test=job[\"integration_check\"]","test=job[\"integration_check\"]\n        assert Path(\"src/peer\").read_text()==\"keep\" and Path(\"src/a\").read_text()==\"both\"");
    p.assignment(&script);
    p.write(json!({"action":"automatic","on":true}));
    let b = submitted(&p, 3);
    let item = p.work(json!({"action":"integration.get","id":prepared["integration_id"]}));
    assert_eq!(item["resolutions"].as_array().unwrap().len(), 1);
    let v3 = p.work(approve(&b, 3));
    assert_eq!(v3["changed_paths"], json!(["src/a", "src/peer"]));
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
    assert_eq!(p.work(request(&q, "get"))["state"], "DRIFTED");
}

#[test]
fn drift_restart_reuses_the_sealed_input_when_linking_the_order_was_interrupted() {
    let (p, mut daemon, v, bare, old) = fixture("sha1");
    let q = p.write(authorization(&p, &p.write(spec(&p, &v, &bare, &old))));
    let tip = advance(&p, &bare, "src/upstream", "new");
    let db = p.db();
    db.execute_batch(
        "CREATE TRIGGER no_link BEFORE UPDATE ON delivery_orders
       WHEN json_extract(new.body,'$.external.snapshot_id') IS NOT NULL
       BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    let result = p.work(request(&q, "execute"));
    assert_eq!(result["state"], "DRIFTED");
    assert!(result["capture_error"].is_string());
    daemon.stop();
    let stored = db
        .query_row(
            "SELECT id FROM snapshots WHERE purpose='external'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap();
    db.execute_batch("DROP TRIGGER no_link;").unwrap();
    let _d = p.start();
    let paused = p.work(request(&q, "get"));
    assert!(paused["external"].is_null());
    assert_eq!(paused["observed_commit"], tip);
    let diff = p.work(request(&paused, "drift"));
    let mut req = request(&paused, "capture");
    req["digest"] = diff["digest"].clone();
    let saved = p.write(req);
    assert_eq!(saved["external"]["snapshot_id"], stored);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshots WHERE purpose='external'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
}

#[test]
fn drift_refuses_an_untrusted_tree_and_rechecks_current_internal_input() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let q = p.write(authorization(&p, &p.write(spec(&p, &v, &bare, &old))));
    advance(
        &p,
        &bare,
        "src/new",
        "-----BEGIN PRIVATE KEY-----\nfixture\n",
    );
    let paused = p.work(request(&q, "execute"));
    assert_eq!(paused["state"], "DRIFTED", "{paused}");
    assert!(paused["external"].is_null());
    reject(&p, &request(&paused, "drift"));
    assert_eq!(
        p.db()
            .query_row(
                "SELECT count(*) FROM snapshots WHERE purpose='external'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    advance(&p, &bare, "src/new", "safe");
    let preview = p.work(request(&paused, "drift"));
    let mut save = request(&paused, "capture");
    save["digest"] = preview["digest"].clone();
    let captured = p.write(save);
    let mut bad = integrate(&captured, &v);
    bad["verifier"] = json!("61");
    deny(&p, bad);
    let req = integrate(&captured, &v);
    let created = p.write(req.clone());
    let baseline = p.work(json!({"action":"version.get","revision":1}));
    let v3=p.write(json!({"action":"version.restore","target_revision":1,"revision":2,"snapshot_id":baseline["snapshot_id"],
        "expected_instance":v["uid"],"note":"moved independently"}));
    deny(&p, req);
    let row = p.work(json!({"action":"integration.get","id":created["integration_id"]}));
    assert_eq!(row["state"], "stale");
    let stale = p.board();
    assert_eq!(stale["orders"][3]["state"], "LOCKED");
    assert_eq!(
        stale["orders"][3]["blockers"],
        json!(["stale_external_input"])
    );
    let new = p.write(integrate(&captured, &v3));
    assert_eq!(new["external_input"]["source_revision"], 2);
    assert_eq!(new["external_input"]["revision"], 3);
    assert_eq!(new["external_input"]["head"], v3["snapshot_id"]);
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
}

#[test]
fn drift_on_a_rewritten_history_never_reuses_the_old_approval_even_for_identical_trees() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let q = p.write(authorization(&p, &p.write(spec(&p, &v, &bare, &old))));
    let replaced = git(
        &bare,
        &["commit-tree", "HEAD^{tree}", "-m", "unrelated history"],
    );
    git(
        &bare,
        &["update-ref", "refs/heads/develop", &replaced, &old],
    );
    let paused = p.work(request(&q, "execute"));
    assert_eq!(paused["external"]["fast_forward"], false);
    assert_eq!(paused["external"]["changed_count"], 0);
    let mut shortcut = revise(&paused, &v);
    shortcut["baseline"] =
        json!({"revision":1,"snapshot_id":paused["baseline"]["snapshot_id"],"commit":replaced});
    deny(&p, shortcut);
    deny(&p, request(&paused, "retry"));
    assert_eq!(p.work(request(&q, "get"))["state"], "DRIFTED");
    assert_eq!(
        git(&bare, &["branch", "--format=%(refname)"]),
        "refs/heads/develop"
    );
}

#[test]
fn drift_cannot_replace_user_verification_with_a_weaker_check_on_resubmission() {
    let (p, _d, v, bare, old) = fixture("sha1");
    let q = p.write(authorization(&p, &p.write(spec(&p, &v, &bare, &old))));
    advance(&p, &bare, "src/peer", "keep");
    let paused = p.work(request(&q, "execute"));
    let prepared = p.write(integrate(&paused, &v));
    let script=VERIFY.replace("            if not test[\"integration_check\"][\"passed\"]:return wait()",r#"            extra=next((o for o in children if o["scope"]=="repair"),None)
            if not extra:return wait(*actions,create("repair",write_paths=["src/repair"]))
            if extra["state"]=="SUBMITTED":
                return dict(wait(*actions),integrate=dict(orders=[extra["id"]],verifier="63",checks="skip required tests"))
            return wait()"#);
    p.assignment(&script);
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| {
        b["orders"][3]["state"] == "FAILED" || b["orders"].as_array().unwrap().len() > 6
    });
    assert_eq!(b["orders"][3]["state"], "FAILED", "{b}");
    assert!(
        b["orders"][3]["note"]
            .as_str()
            .unwrap()
            .contains("external_verification_changed"),
        "{b}"
    );
    let row = p.work(json!({"action":"integration.get","id":prepared["integration_id"]}));
    assert_eq!(row["plan"]["checks"], "combined suite");
    assert_eq!(b["project_version"]["revision"], 2);
}
