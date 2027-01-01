use super::*;

const COMPOSE: &str = r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            return wait(create("a",ref="a",write_paths=["src/a"]),
                create("b",ref="b",depends_on=["a"],write_paths=["src/b"]),
                dict(create("d",ref="d",depends_on=["a"],write_paths=["src/d"]),owner="63"),
                create("c",depends_on=["d","b","a"]))
        if job.get("integration"):
            group=job["integration"]
            assert group["state"]=="ready" and snap["input"]==group["snapshot_id"]
            assert set(changed)=={"src/a","src/b","src/d"}
            return dict(action="submit",integration_id=group["id"],evidence="composed")
        review=[dict(action="accept",id=o["id"],note="reviewed") for o in children if o["state"]=="SUBMITTED"]
        if all(o["state"] in ("ACCEPTED","SUBMITTED") for o in children):
            return dict(wait(*review),integrate=dict(orders=[o["id"] for o in reversed(children)]))
        return wait(*review)
    scope=job["scope"]
    if scope=="c":
        assert set(changed)=={"src/a","src/b","src/d"}
        assert len(snap["dependencies"])==3 and snap["input"]==job["integration"]["snapshot_id"]
        for name in "abd":assert Path("src",name).read_text()==name
    else:
        if scope!="a":assert changed==["src/a"]
        Path("src",scope).write_text(scope)
    return dict(action="submit",evidence=scope)"#;

fn begin(p: &TestProject) {
    p.setup("assemble");
    p.join("63");
    p.write(json!({"action":"automatic","on":true}));
}

#[test]
fn snapshot_composition_applies_a_diamond_once_and_supplies_an_explicit_input() {
    let p = TestProject::new();
    p.assignment(COMPOSE);
    let _daemon = p.start();
    begin(&p);
    let b = p.until(|b| {
        b["orders"][0]["state"] == "SUBMITTED"
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED")
    });
    let goal = &b["orders"][0];
    assert_eq!(goal["state"], "SUBMITTED", "{b}");
    let orders = b["orders"].as_array().unwrap();
    assert_eq!(orders.len(), 5);
    assert!(orders[1..].iter().all(|o| o["state"] == "ACCEPTED"));
    assert_eq!(goal["result"], "composed");
    let db = p.db();
    for (target, count) in [(&orders[4], 3), (goal, 4)] {
        let summary = &target["integration"];
        let group = p.work(json!({"action":"integration.get","id":summary["id"]}));
        let members = group["plan"]["members"].as_array().unwrap();
        assert_eq!(members.len(), count);
        assert_eq!(members[0]["order_id"], orders[1]["id"]);
        let mut seen = BTreeSet::new();
        for item in members {
            assert!(seen.insert(item["order_id"].as_str().unwrap()));
            let source = orders.iter().find(|o| o["id"] == item["order_id"]).unwrap();
            assert_eq!(source["version"], item["version"]);
            assert_eq!(source["snapshot_id"], item["snapshot_id"]);
            assert_eq!(source["snapshot_base"], item["base"]);
        }
        assert_eq!(summary["snapshot_id"], group["output"]);
        assert_eq!(group["plan"]["revision"], 1);
        let run = p.work(json!({"action":"snapshot.run","run":target["delivery_run"]}));
        assert_eq!(run["claim"]["input"], group["output"]);
    }
    assert_eq!(
        db.query_row("SELECT revision FROM snapshot_projects", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(!p.source.join("src/a").exists());
}

const SELECT_ONE: &str = r#"    if not info["is_leader"]:
        Path("src/data").write_text(job["outcome"])
        return dict(action="submit",evidence="delivered")
    children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
    if not children:
        return wait(create("one",write_paths=["src/data"]))
    child=children[0]
    if job.get("integration"):
        assert Path("src/data").read_text()==child["outcome"]
        assert snap["input"]==job["integration"]["snapshot_id"]
        return dict(action="submit",integration_id=job["integration"]["id"],evidence="integrated")
    if child["state"]!="SUBMITTED":return wait()
    accept=dict(action="accept",id=child["id"],note="verified")
    return dict(wait(accept),integrate=dict(orders=[child["id"]]))"#;

fn stop_before_advance(p: &TestProject) -> (DaemonGuard, Connection, Value) {
    p.assignment(SELECT_ONE);
    let daemon = p.start();
    let db = p.db();
    db.execute_batch(
        "CREATE TRIGGER stop_advance BEFORE UPDATE OF step ON snapshot_compositions
        WHEN new.step>old.step BEGIN SELECT RAISE(ABORT,'test interruption'); END;",
    )
    .unwrap();
    p.init("compose");
    let board = p.until(|_| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshots WHERE purpose='integration')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    });
    assert!(board["active_runs"].as_array().unwrap().is_empty());
    (daemon, db, board)
}

#[test]
fn snapshot_composition_recovers_an_already_published_step_exactly_once() {
    let p = TestProject::new();
    let (mut daemon, db, board) = stop_before_advance(&p);
    daemon.stop();
    db.execute("DROP TRIGGER stop_advance", []).unwrap();
    let id = &board["orders"][0]["integration"]["id"];
    for _ in 0..2 {
        let mut daemon = p.start();
        let board = p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
        assert_eq!(board["orders"][0]["integration"]["id"], *id);
        let group = p.work(json!({"action":"integration.get","id":id}));
        assert_eq!(group["state"], "ready");
        assert_eq!(group["step"], 1);
        daemon.stop();
    }
    for sql in [
        "SELECT count(*) FROM snapshots WHERE purpose='integration'",
        "SELECT count(*) FROM snapshot_compositions",
        "SELECT count(*) FROM work_runs WHERE owner='62'",
    ] {
        assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }
}

#[test]
fn snapshot_composition_freezes_selected_versions_across_restart() {
    let p = TestProject::new();
    let (mut daemon, db, board) = stop_before_advance(&p);
    p.write(json!({"action":"automatic","on":false}));
    let source = &board["orders"][1];
    let id = &board["orders"][0]["integration"]["id"];
    p.write(
        json!({"action":"revise","id":source["id"],"outcome":"replacement","acceptance":"second"}),
    );
    daemon.stop();
    db.execute("DROP TRIGGER stop_advance", []).unwrap();
    let _daemon = p.start();
    p.write(json!({"action":"automatic","on":true}));
    let board = p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
    let stale = p.work(json!({"action":"integration.get","id":id}));
    assert_eq!(stale["state"], "stale");
    assert_eq!(stale["plan"]["members"][0]["version"], source["version"]);
    let replacement =
        p.work(json!({"action":"integration.get","id":board["orders"][0]["integration"]["id"]}));
    assert_ne!(replacement["id"], *id);
    assert_ne!(
        replacement["plan"]["members"][0]["snapshot_id"],
        source["snapshot_id"]
    );
    assert_eq!(
        replacement["plan"]["members"][0]["version"],
        board["orders"][1]["version"]
    );
}

#[test]
fn snapshot_composition_rejects_unaccepted_selection_and_spoofed_citation() {
    for (script, note, state) in [
        (
            SELECT_ONE.replace("wait(accept)", "wait()"),
            "integration_requires_acceptance",
            "SUBMITTED",
        ),
        (
            SELECT_ONE.replace(
                "integration_id=job[\"integration\"][\"id\"]",
                "integration_id='spoof'",
            ),
            "integration_not_selected",
            "ACCEPTED",
        ),
        (
            SELECT_ONE.replace("orders=[child[\"id\"]]", "orders=[job[\"id\"]]"),
            "wrong_parent",
            "SUBMITTED",
        ),
        (
            SELECT_ONE.replace(
                "orders=[child[\"id\"]]",
                "orders=[child[\"id\"]],snapshot_id=snap[\"input\"]",
            ),
            "invalid_integration_request",
            "SUBMITTED",
        ),
    ] {
        let p = TestProject::new();
        p.assignment(&script);
        let _daemon = p.start();
        p.init("reject");
        let b = p.until(|b| b["orders"][0]["state"] == "FAILED");
        assert_eq!(b["orders"][0]["note"], note, "{b}");
        assert_eq!(b["orders"][1]["state"], state, "{b}");
        assert_eq!(
            p.db()
                .query_row("SELECT revision FROM snapshot_projects", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
}

#[test]
fn snapshot_composition_rejects_an_unseen_resubmission_after_the_leader_stops() {
    let p = TestProject::new();
    p.assignment(SELECT_ONE);
    let mut daemon = p.start();
    let db = p.db();
    db.execute_batch("CREATE TRIGGER pause_selection BEFORE UPDATE OF ended_ms ON work_runs
        WHEN new.owner='61' AND new.ended_ms IS NOT NULL AND json_type(new.result,'$.integrate')='object'
        BEGIN SELECT RAISE(ABORT,'test interruption'); END;").unwrap();
    p.init("hold review");
    let first = p.until(|_| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs w JOIN snapshot_runs s ON w.id=s.run
      WHERE owner='61' AND phase='captured' AND json_type(result,'$.integrate')='object')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    });
    let original = &first["orders"][1];
    p.write(json!({"action":"rework","id":original["id"],"note":"try again"}));
    let second = p.until(|b| {
        b["orders"][1]["state"] == "SUBMITTED"
            && b["orders"][1]["delivery_run"] != original["delivery_run"]
    });
    p.write(json!({"action":"automatic","on":false}));
    daemon.stop();
    db.execute("DROP TRIGGER pause_selection", []).unwrap();
    let _daemon = p.start();
    let b = p.until(|b| b["active_runs"] == json!([]));
    assert_eq!(b["orders"][1]["state"], "SUBMITTED", "{b}");
    assert_eq!(
        b["orders"][1]["snapshot_id"],
        second["orders"][1]["snapshot_id"]
    );
    assert_eq!(b["orders"][0]["note"], "stale_child_review");
    assert_eq!(b["orders"][0]["state"], "READY");
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshot_compositions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn snapshot_composition_retry_uses_the_same_selection_and_private_ref() {
    let p = TestProject::new();
    let (mut daemon, db, board) = stop_before_advance(&p);
    daemon.stop();
    db.execute("DROP TRIGGER stop_advance", []).unwrap();
    let id = &board["orders"][0]["integration"]["id"];
    let uid = board["instance"].as_str().unwrap();
    let private = p.ws.data_dir().join("snapshots").join(format!("{uid}.git"));
    let refs = private.join("refs/mpa/snapshots");
    let saved = private.join("interrupted");
    fs::rename(&refs, &saved).unwrap();
    let _daemon = p.start();
    p.until(|b| b["orders"][0]["integration"]["state"] == "failed");
    let failed = p.work(json!({"action":"integration.get","id":id}));
    assert_eq!(failed["step"], 0);
    assert!(failed["detail"]["reason"].is_string());
    fs::rename(&saved, &refs).unwrap();
    p.write(json!({"action":"integration.retry","id":id}));
    p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
    let done = p.work(json!({"action":"integration.get","id":id}));
    assert_eq!(done["plan"], failed["plan"]);
    assert_eq!(done["state"], "ready");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshots WHERE purpose='integration'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn latest_handover_restores_exact_resubmitted_snapshot_without_a_private_checkpoint() {
    let p = TestProject::new();
    p.assignment(r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            return wait(create("code",write_paths=["src/data"]))
        c=children[0]
        assert c["state"]=="SUBMITTED"
        if c["result"]=="first":
            return wait(dict(action="rework",id=c["id"],note="update"))
        if c["owner"]=="62":
            return wait(dict(action="reassign",id=c["id"],owner="63"))
        return wait(dict(action="accept",id=c["id"],note="verified"))
    path=Path("src/data")
    if job["owner"]=="62":
        if not job.get("delivery_run"):
            path.write_text("first")
            return dict(action="submit",evidence="first",project_handoff=dict(progress="old",remaining="test",verify="old check"))
        path.write_text("second")
        return dict(action="submit",evidence="second",handoff="private v2")
    h=job["handover"]
    assert path.read_text()=="second" and snap["input"]==h["snapshot_id"]
    assert h["run"]==job["delivery_run"] and h["evidence"]=="second"
    assert h["previous"]["historical"] and h["previous"]["progress"]=="old"
    assert "private v2" not in str(info)
    return dict(action="submit",evidence="verified")"#);
    let _daemon = p.start();
    begin(&p);
    let b = p.until(|b| {
        b["orders"][1]["state"] == "ACCEPTED"
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED")
    });
    assert_eq!(b["orders"][1]["state"], "ACCEPTED", "{b}");
    assert_eq!(b["orders"][1]["owner"], "63");
}

#[test]
fn snapshot_composition_preserves_working_changes_when_a_dependent_order_changes_hands() {
    let p = TestProject::new();
    p.assignment(r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            return wait(create("x",ref="x"),create("y",ref="y"),
                create("both",depends_on=["x","y"],write_paths=["src/data"]))
        if children[2]["state"]=="WAITING":
            return wait(dict(action="reassign",id=children[2]["id"],owner="63"))
        review=[dict(action="accept",id=o["id"],note="verified") for o in children if o["state"]=="SUBMITTED"]
        return wait(*review)
    if job["scope"]=="both":
        path=Path("src/data")
        if job["owner"]=="62":
            path.write_text("unfinished")
            return wait()
        assert job["owner"]=="63" and path.read_text()=="unfinished"
        assert snap["input"]==job["handover"]["snapshot_id"]
        path.write_text("finished")
    return dict(action="submit",evidence="verified")"#);
    let _daemon = p.start();
    begin(&p);
    let b = p.until(|b| {
        matches!(
            b["orders"][3]["state"].as_str(),
            Some("ACCEPTED" | "FAILED")
        )
    });
    assert_eq!(b["orders"][3]["state"], "ACCEPTED", "{b}");
    assert_eq!(b["orders"][3]["owner"], "63");
    let run = p.work(json!({"action":"snapshot.run","run":b["orders"][3]["delivery_run"]}));
    assert_eq!(
        run["claim"]["base"],
        b["orders"][3]["integration"]["snapshot_id"]
    );
    assert_eq!(run["seal"]["paths"], json!(["src/data"]));
    assert_eq!(
        p.db()
            .query_row("SELECT count(*) FROM snapshot_compositions", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn snapshot_leader_previews_integration_before_the_review_run_is_captured() {
    for verify in [false, true] {
        let p = TestProject::new();
        let script = r#"    if job.get("integration_check"):
        assert os.environ["MPA_VERIFICATION_RUN"]=="1"
        assert Path("src/data").read_text()=="new"
        return dict(action="submit",passed=True,evidence="independently checked")
    assert os.environ["MPA_VERIFICATION_RUN"]=="0"
    if not info["is_leader"]:
        Path("src/data").write_text("new")
        return dict(action="submit",evidence="changed")
    def children():
        return [o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
    items=children()
    if not items:return wait(create("source-change",write_paths=["src/data"]))
    reviews=[dict(action="accept",id=o["id"],note="reviewed") for o in items if o["state"]=="SUBMITTED"]
    if not job.get("integration"):
        integrate=dict(orders=[items[0]["id"]])
        if VERIFY:integrate.update(verifier="63",independent=True,checks="read data")
        return dict(wait(*reviews),integrate=integrate)
    assert job["integration"]["snapshot_id"]==snap["input"]
    result=dict(action="submit",actions=reviews,integration_id=job["integration"]["id"],evidence="verified")
    bad=call("project_work",action="preview",result=dict(result,integration_id="stale"))
    assert bad["error"]=="integration_not_selected",bad
    preview=call("project_work",action="preview",result=result)
    if preview.get("status")!="preflight":return dict(action="wait",note="preview failed "+str(preview))
    assert items==children()
    receipt=call("project_work",action="confirm",result=result,review_id=preview["review_id"],request_id="final")
    assert receipt["status"]=="accepted",receipt
    return dict(action="wait",note="legacy reply")"#.replace("VERIFY", if verify {"True"} else {"False"});
        p.assignment(&script);
        let _daemon = p.start();
        begin(&p);
        let b = p.until(|b| {
            let goal = &b["orders"][0];
            goal["state"] == "SUBMITTED"
                || goal["note"]
                    .as_str()
                    .is_some_and(|n| n.starts_with("preview failed"))
                || b["orders"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|o| o["state"] == "FAILED")
        });
        let goal = &b["orders"][0];
        assert_eq!(goal["state"], "SUBMITTED", "{}", goal["note"]);
        assert_eq!(goal["result"], "verified");
        let run = p.work(json!({"action":"snapshot.run","run":goal["delivery_run"]}));
        assert_eq!(run["output"], goal["snapshot_id"]);
        assert_eq!(run["claim"]["input"], goal["integration"]["snapshot_id"]);
        if verify {
            assert_eq!(goal["integration"]["verification"]["independent"], true);
            assert_eq!(b["orders"][2]["state"], "ACCEPTED");
        }
    }
}
