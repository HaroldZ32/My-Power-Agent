use super::*;

const COMPOSE: &str = r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            first=call("project_candidate",action="tree",path="src",limit=1)
            assert first["data"]["next"]==1 and "review_ref" not in first,first
            args=dict(action="tree",path="src",offset=first["data"]["next"],limit=1)
            second=call("project_candidate",version=first["version"],**args)
            assert second["data"]["next"] is None and "review_ref" not in second,second
            assert [page["data"]["items"][0]["path"] for page in (first,second)]==["src/data","src/deleted"]
            assert call("project_candidate",version=first["version"]+1,**args)["error"]=="stale_child_review"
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
            SELECT_ONE.replace("integrate=dict(", "integration=dict("),
            "misplaced_integration_field",
            "SUBMITTED",
        ),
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
        misplaced=dict(action="wait",note="pending",integration=integrate)
        bad=call("project_work",action="preview",result=misplaced)
        assert bad["error"]=="misplaced_integration_field" and "result.integrate" in bad["next"],bad
        valid=call("project_work",action="preview",result=dict(wait(*reviews),integrate=integrate))
        assert valid["status"]=="preflight",valid
        bad=call("project_work",action="confirm",result=misplaced,review_id=valid["review_id"],request_id="bad")
        assert bad["error"]=="misplaced_integration_field",bad
        assert items==children()
        return dict(wait(*reviews),integrate=integrate)
    assert job["integration"]["snapshot_id"]==snap["input"]
    result=dict(action="submit",actions=reviews,integration_id=job["integration"]["id"],evidence="verified")
    bad=call("project_work",action="preview",result=dict(result,integration=job["integration"]))
    assert bad["error"]=="misplaced_integration_field",bad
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

#[test]
fn returned_single_author_snapshot_is_a_versioned_revision_input() {
    let script = r#"    case=CASE
    path=Path("src/data")
    if job["scope"]=="read-review":
        assert not snap["write_paths"]
        return dict(action="submit",evidence="checked")
    if job.get("integration_check"):
        assert path.read_text()=="v1"
        return dict(action="submit",passed=True,evidence="proof")
    if not info["is_leader"]:
        if job["scope"]=="v1": path.write_text("v1")
        else:
            if job.get("depends_on"):
                assert path.read_text()=="v1" and snap["dependencies"][0]["snapshot_id"]==snap["input"]
            else: assert path.read_text()=="old"
            path.write_text("v2")
        return dict(action="submit",evidence="proof")
    items=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
    if not items:return wait(create("v1",write_paths=["src/data"]))
    if not job.get("feedback"):
        reviews=[dict(action="accept",id=o["id"],note="ok") for o in items if o["state"]=="SUBMITTED"]
        if case=="review" and len(items)==1:
            return wait(*reviews,create("read-review",work_kind="read_only"))
        if not job.get("integration"):
            return dict(wait(*reviews),integrate=dict(orders=[items[0]["id"]],verifier="63",checks="v1"))
        if case=="notify":
            check=job["integration"]["check_id"]
            assert snap["reviews"][check]["state"]=="SUBMITTED"
            # The local user accepts the check on this invocation. Inspect
            # the exact current version after that notification.
            for _ in range(128):
                queue=call("project_plan",action="queue")["orders"]
                current=next(o for o in queue if o["id"]==check)
                if current["state"]=="ACCEPTED":break
            assert current["state"]=="ACCEPTED",current
            proof=call("project_candidate",action="evidence",order_id=check,version=current["version"])
            return dict(action="submit",review_refs={check:proof["review_ref"]},integration_id=job["integration"]["id"],evidence="v1")
        return dict(action="submit",actions=reviews,integration_id=job["integration"]["id"],evidence="v1")
    if len(items)>2+(case=="review"):return dict(action="wait",note="done",options=[])
    source=snap.get("revision_input")
    child=create("v2",write_paths=["src/data"])
    for change in (dict(depends_on=[]),dict(owner="63"),dict(write_paths=["src/deleted"])):
        preview=call("project_work",action="preview",result=wait(dict(child,**change)))
        assert preview["status"]=="preflight" and "revision_input" not in preview, preview
    result=wait(child)
    preview=call("project_work",action="preview",result=result)
    assert preview["status"]=="preflight" and preview.get("revision_input")==source,preview
    confirmations=[call("project_work",action="confirm",result=result,review_id=preview["review_id"],request_id="v2") for _ in range(2)]
    assert confirmations[0]==confirmations[1] and confirmations[0].get("revision_input")==source, confirmations
    return dict(action="wait",note="unconfirmed")"#;
    for changed in [
        "none",
        "notify",
        "review",
        "instance",
        "version",
        "submission",
    ] {
        let p = TestProject::new();
        p.assignment(&script.replace("CASE", &json!(changed).to_string()));
        let _daemon = p.start();
        begin(&p);
        if changed == "notify" {
            let active = p.until(|b| {
                failed(b)
                    || (b["orders"][0]["state"] == "RUNNING"
                        && b["orders"][2]["state"] == "SUBMITTED")
            });
            assert_eq!(
                active["orders"][0]["integration"]["check_id"], active["orders"][2]["id"],
                "{active}"
            );
            p.write(json!({"action":"accept","id":active["orders"][2]["id"],"note":agent_channel::store::mint_random_hex(12).unwrap()}));
        }
        let board = p.until(|b| b["orders"][0]["state"] == "SUBMITTED" || failed(b));
        let root = &board["orders"][0];
        let old = &board["orders"][1];
        assert_eq!(root["state"], "SUBMITTED", "{board}");
        let db = p.db();
        if changed == "notify" {
            let job = p.work(json!({"action":"snapshot.run","run":root["delivery_run"]}));
            assert_eq!(
                root["version"],
                job["claim"]["order_version"].as_u64().unwrap() + 2
            );
        }
        if changed == "review" {
            assert_eq!(board["orders"][2]["state"], "ACCEPTED");
            assert!(board["orders"][2]["integration_check"].is_null());
        }
        // Alter only the isolated historic proof to simulate a foreign run
        // or an out-of-date selection. Neither case authorizes inheritance.
        if changed == "instance" {
            assert_eq!(db.execute("UPDATE run_environments SET claim=json_set(claim,'$.instance','other') WHERE run=?",[old["delivery_run"].as_str().unwrap()]).unwrap(),1);
        } else if changed == "submission" {
            assert_eq!(db.execute("UPDATE work_captures SET final=json_set(final,'$.order_version',987) WHERE run=?", [root["delivery_run"].as_str().unwrap()]).unwrap(),1);
        } else if changed == "version" {
            assert_eq!(db.execute("UPDATE snapshot_compositions SET plan=json_set(plan,'$.members[0].version',987) WHERE id=?", [root["integration"]["id"].as_str().unwrap()]).unwrap(),1);
        }
        p.write(json!({"action":"rework","id":root["id"],"note":agent_channel::store::mint_random_hex(12).unwrap()}));
        let index = board["orders"].as_array().unwrap().len();
        let next = p.until(|b| failed(b) || b["orders"][index]["state"] == "SUBMITTED");
        let child = &next["orders"][index];
        assert_eq!(child["state"], "SUBMITTED", "{next}");
        assert_eq!(next["orders"][1]["snapshot_id"], old["snapshot_id"]);
        assert_eq!(next["orders"][1]["version"], old["version"]);
        let run = p.work(json!({"action":"snapshot.run","run":child["delivery_run"]}));
        let raw: String = db
            .query_row(
                "SELECT receipt FROM work_interactions WHERE request_id='v2' AND kind='confirm'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let receipt: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(receipt["status"], "completed");
        assert_eq!(
            receipt["revision_input"],
            receipt["outcome"]["revision_input"]
        );
        if matches!(changed, "none" | "notify" | "review") {
            assert_eq!(child["depends_on"], json!([old["id"]]));
            assert_eq!(run["claim"]["input"], old["snapshot_id"]);
            assert_eq!(receipt["revision_input"]["order_id"], old["id"]);
            assert_eq!(receipt["revision_input"]["version"], old["version"]);
        } else {
            assert_eq!(child["depends_on"], json!([]));
            assert_eq!(run["claim"]["input"], run["claim"]["baseline"]);
            assert!(receipt.get("revision_input").is_none());
        }
    }
    fn failed(board: &Value) -> bool {
        board["orders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["state"] == "FAILED")
    }
}
