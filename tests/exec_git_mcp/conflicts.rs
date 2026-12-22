use super::*;

const COLLIDE: &str = r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            return wait(create("first",write_paths=["src/data","src/deleted","src/bin","src/left"]),
                dict(create("second",write_paths=["src/data","src/deleted","src/bin","src/right"]),owner="63"))
        review=[dict(action="accept",id=o["id"],note="reviewed") for o in children if o["state"]=="SUBMITTED"]
        group=job.get("integration")
        if group and group["state"]=="ready":
            assert snap["input"]==group["snapshot_id"]
            assert Path("src/data").read_text()=="together"
            assert Path("src/bin").read_bytes()==bytes([0,3])
            assert not Path("src/deleted").exists()
            assert Path("src/left").read_text()=="first" and Path("src/right").read_text()=="second"
            return dict(action="submit",integration_id=group["id"],evidence="retested")
        if group:
            assert group["state"]=="conflict"
            return wait(*review)
        if all(o["state"] in ("ACCEPTED","SUBMITTED") for o in children):
            return dict(wait(*review),integrate=dict(orders=[o["id"] for o in children]))
        return wait(*review)
    if job.get("resolution"):
        info=job["resolution"]
        assert info["step"]==1 and info["input"]==snap["input"]
        assert info["left"]["snapshot_id"]!=info["right"]["snapshot_id"]
        assert info["left"]["order_id"]!=info["right"]["order_id"]
        assert sorted(snap["write_paths"])==["src/bin","src/data","src/deleted"]
        assert Path("src/left").exists() and Path("src/right").exists()
        assert not call("project_snapshot",action="conflict",path="src/left")["ok"]
        assert not call("project_snapshot",action="conflict",path="../src/bin")["ok"]
        data=call("project_snapshot",action="conflict",path="src/data")
        assert [data[k]["text"] for k in ["base","left","right"]]==["old","first","second"]
        assert call("project_snapshot",action="conflict",path="src/deleted")["left"]["kind"]=="absent"
        assert call("project_snapshot",action="conflict",path="src/bin")["right"]["hex"]=="0002"
        Path("src/data").write_text("together")
        Path("src/bin").write_bytes(bytes([0,3]))
        Path("src/deleted").unlink(missing_ok=True)
        return dict(action="submit",evidence="resolved and checked")
    assert not call("project_snapshot",action="conflict",path="src/data")["ok"]
    first=job["scope"]=="first"
    Path("src/data").write_text(job["scope"])
    Path("src/bin").write_bytes(bytes([0,1 if first else 2]))
    if first:Path("src/deleted").unlink()
    else:Path("src/deleted").write_text("modified")
    Path("src","left" if first else "right").write_text(job["scope"])
    return dict(action="submit",evidence="independent")"#;

fn start(p: &TestProject, script: &str) -> DaemonGuard {
    p.assignment(script);
    fs::write(p.source.join("src/bin"), [0u8, 0]).unwrap();
    let daemon = p.start();
    p.setup("integrate");
    p.join("63");
    p.write(json!({"action":"automatic","on":true}));
    daemon
}

#[test]
fn snapshot_conflict_can_replace_an_obstructing_file_or_link_with_a_right_subtree() {
    let p = TestProject::new();
    for name in ["pkg", "alias"] {
        fs::create_dir_all(p.source.join("src").join(name).join("inner")).unwrap();
    }
    fs::write(p.source.join("src/pkg/inner/data"), "old").unwrap();
    let script = r#"    pkg=Path("src/pkg")
    alias=Path("src/alias")
    changed="src/pkg/inner/data"
    added="src/alias/inner/new"
    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            return wait(create("replace",write_paths=["src/pkg","src/alias"]),
                dict(create("edit",write_paths=[changed,added]),owner="63"))
        review=[dict(action="accept",id=o["id"],note="reviewed") for o in children if o["state"]=="SUBMITTED"]
        group=job.get("integration")
        if group and group["state"]=="ready":
            assert not alias.is_symlink() and Path(added).read_text()=="new"
            assert Path(changed).read_text()=="edited" and Path("src/data").read_text()=="old"
            return dict(action="submit",integration_id=group["id"],evidence="retested")
        if not group and all(o["state"] in ("SUBMITTED","ACCEPTED") for o in children):
            return dict(wait(*review),integrate=dict(orders=[o["id"] for o in children]))
        return wait(*review)
    if job["scope"]=="replace":
        import shutil
        for entry in (pkg,alias):shutil.rmtree(entry)
        pkg.write_text("file")
        alias.symlink_to("data")
    elif job.get("resolution"):
        assert pkg.is_file() and alias.is_symlink()
        assert call("project_snapshot",action="conflict",path=str(pkg))["left"]["text"]=="file"
        assert call("project_snapshot",action="conflict",path=str(alias))["left"]["kind"]=="link"
        assert not call("project_snapshot",action="conflict",path="src/data")["ok"]
        for parent in (pkg,alias):
            parent.unlink()
            (parent/"inner").mkdir(parents=True)
        for path in (changed,added):
            v=call("project_snapshot",action="conflict",path=path)
            Path(path).write_text(v["right"]["text"])
    else:
        Path(changed).write_text("edited")
        Path(added).write_text("new")
    return dict(action="submit",evidence="verified")"#;
    let _daemon = start(&p, script);
    let b = p.until(|b| {
        b["orders"][0]["state"] == "SUBMITTED"
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED" || o["integration"]["state"] == "failed")
    });
    let resolver = &b["orders"][3];
    assert_eq!(resolver["state"], "ACCEPTED", "{resolver}");
    assert_eq!(b["orders"][0]["state"], "SUBMITTED");
    let expected = json!([
        "src/alias",
        "src/alias/inner/new",
        "src/pkg",
        "src/pkg/inner/data"
    ]);
    assert_eq!(resolver["write_paths"], expected);
    assert_eq!(resolver["resolution"]["paths"], expected);
}

#[test]
fn snapshot_conflict_many_files_stay_restricted_to_individual_paths() {
    let p = TestProject::new();
    let script = COLLIDE
        .replace(r#"["src/data","src/deleted","src/bin","src/left"]"#, r#"["src"]"#)
        .replace(r#"["src/data","src/deleted","src/bin","src/right"]"#, r#"["src"]"#)
        .replace(
            r#"    first=job["scope"]=="first""#,
            "    for i in range(129): Path(f'src/file-{i}').write_text(job['scope'])\n    first=job['scope']=='first'",
        )
        .replace(
            r#"        assert sorted(snap["write_paths"])==["src/bin","src/data","src/deleted"]"#,
            "        assert set(snap['write_paths'])=={'src/bin','src/data','src/deleted'} | {f'src/file-{i}' for i in range(129)}",
        );
    let _daemon = start(&p, &script);
    let b = p.until(|b| {
        b["orders"][0]["state"] == "SUBMITTED"
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED" || o["integration"]["state"] == "failed")
    });
    assert_eq!(b["orders"][0]["state"], "SUBMITTED", "{}", b["orders"][0]);
    assert_eq!(b["orders"][3]["state"], "ACCEPTED");
}

#[test]
fn snapshot_conflict_retains_both_sides_and_resumes_after_independent_review() {
    let p = TestProject::new();
    let _daemon = start(&p, COLLIDE);
    let b = p.until(|b| {
        b["orders"][0]["state"] == "SUBMITTED"
            || (b["orders"][0]["integration"]["state"] == "conflict"
                && b["orders"].as_array().unwrap().len() < 4)
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED" || o["integration"]["state"] == "failed")
    });
    let orders = &b["orders"];
    assert_eq!(orders[0]["state"], "SUBMITTED", "{b}");
    assert_eq!(orders[0]["result"], "retested");
    assert_eq!(orders[3]["state"], "ACCEPTED");
    let group = p.work(json!({"action":"integration.get","id":orders[0]["integration"]["id"]}));
    assert_eq!(group["state"], "ready");
    assert_eq!(
        group["resolutions"][0]["snapshot_id"],
        orders[3]["snapshot_id"]
    );
    assert_eq!(group["resolutions"][0]["version"], orders[3]["version"]);
    assert_eq!(
        fs::read_to_string(p.source.join("src/data")).unwrap(),
        "old"
    );
}

const DOWNSTREAM: &str = r#"    extra=False
    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            jobs=[create("left",ref="a",write_paths=["src/data"]),
                dict(create("right",ref="b",write_paths=["src/data"]),owner="63"),
                create("both",depends_on=["a","b"],write_paths=["src/after"])]
            if extra:jobs.append(create("extra",write_paths=["src/extra"]))
            return wait(*jobs)
        review=[dict(action="accept",id=o["id"],note="checked") for o in children if o["state"]=="SUBMITTED"]
        if job.get("integration"):
            if job["integration"]["state"]=="conflict":return wait(*review)
            assert job["integration"]["state"]=="ready"
            if extra:assert Path("src/extra").read_text()=="extra"
            assert Path("src/data").read_text()=="resolved" and Path("src/after").exists()
            return dict(action="submit",integration_id=job["integration"]["id"],evidence="retested")
        if all(o["state"] in ("SUBMITTED","ACCEPTED") for o in children):
            selected=[children[2]["id"]]
            if extra:selected.insert(0,children[3]["id"])
            return dict(wait(*review),integrate=dict(orders=selected))
        return wait(*review)
    if job.get("resolution"):
        assert Path("src/extra").exists()==(job["resolution"]["target"]==job["parent"])
        Path("src/data").write_text("resolved")
    elif job["scope"]=="extra":
        Path("src/extra").write_text("extra")
    elif job["scope"]=="both":
        assert Path("src/data").read_text()=="resolved"
        Path("src/after").write_text("checked")
    else:
        Path("src/data").write_text(job["scope"])
    return dict(action="submit",evidence="checked")"#;

#[test]
fn snapshot_conflict_reuses_accepted_resolution_only_with_the_same_inputs() {
    let p = TestProject::new();
    let _daemon = start(&p, DOWNSTREAM);
    let b = p.until(|b| {
        b["orders"][0]["state"] == "SUBMITTED"
            || b["orders"].as_array().unwrap().len() > 5
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED" || o["integration"]["state"] == "failed")
    });
    let orders = &b["orders"];
    assert_eq!(orders[0]["state"], "SUBMITTED", "{b}");
    assert_eq!(orders.as_array().unwrap().len(), 5);
    assert_eq!(orders[4]["state"], "ACCEPTED");
    let dep = p.work(json!({"action":"integration.get","id":orders[3]["integration"]["id"]}));
    let goal = p.work(json!({"action":"integration.get","id":orders[0]["integration"]["id"]}));
    assert_eq!(dep["resolutions"].as_array().unwrap().len(), 1);
    assert_eq!(dep["resolutions"], goal["resolutions"]);
    assert_eq!(goal["step"], 3);
}

fn waiting(p: &TestProject) -> (DaemonGuard, Value) {
    let script=COLLIDE
        .replace("        children=", "        if job[\"outcome\"]==\"unrelated\":return dict(action=\"submit\",evidence=\"independent\")\n        children=")
        .replace("        info=job[\"resolution\"]","        if not job[\"note\"]:return wait()\n        info=job[\"resolution\"]")
        .replace("info[\"input\"]==snap[\"input\"]","info[\"input\"]==snap[\"base\"]");
    let daemon = start(p, &script);
    let b = p.until(|b| {
        b["orders"][3]["state"] == "WAITING"
            && b["orders"][0]["state"] == "WAITING"
            && b["active_runs"] == json!([])
    });
    (daemon, b)
}

#[test]
fn snapshot_conflict_waits_across_restart_and_allows_an_unrelated_goal() {
    let p = TestProject::new();
    let (mut daemon, b) = waiting(&p);
    p.write(json!({"action":"create","outcome":"unrelated","acceptance":"read","scope":"other"}));
    let other = p.until(|b| b["orders"][4]["state"] == "SUBMITTED");
    assert_eq!(b["orders"][3]["id"], other["orders"][3]["id"]);
    daemon.stop();
    let _daemon = p.start();
    p.write(json!({"action":"answer","id":b["orders"][3]["id"],"note":"resume"}));
    let done = p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
    assert_eq!(done["orders"][0]["result"], "retested");
    assert_eq!(
        done["orders"][0]["integration"]["id"],
        b["orders"][0]["integration"]["id"]
    );
    assert_eq!(done["orders"].as_array().unwrap().len(), 5);
    assert_eq!(
        p.db()
            .query_row(
                "SELECT count(*) FROM snapshot_resolutions WHERE accepted IS NOT NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn snapshot_conflict_order_has_no_write_authority_outside_conflicting_paths() {
    let p = TestProject::new();
    let script = COLLIDE.replace(
        "        Path(\"src/data\").write_text(\"together\")",
        "        Path(\"src/left\").write_text(\"overwrite\")",
    );
    let _daemon = start(&p, &script);
    let b = p.until(|b| b["orders"][3]["state"] == "FAILED");
    assert!(
        b["orders"][3]["note"]
            .as_str()
            .unwrap()
            .contains("run_path_not_authorized"),
        "{b}"
    );
    assert_eq!(b["orders"][0]["integration"]["state"], "conflict");
    assert_eq!(
        p.db()
            .query_row(
                "SELECT count(*) FROM snapshot_resolutions WHERE accepted IS NOT NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
fn snapshot_conflict_order_cannot_outlive_the_selected_assignment() {
    let p = TestProject::new();
    let (_daemon, b) = waiting(&p);
    p.write(json!({"action":"automatic","on":false}));
    p.write(json!({"action":"revise","id":b["orders"][0]["id"],"outcome":"replacement","acceptance":"new"}));
    let now = p.board();
    assert_eq!(now["orders"][3]["state"], "CANCELLED", "{now}");
    assert!(now["orders"][0]["integration"].is_null());
    let before =
        p.work(json!({"action":"integration.get","id":b["orders"][0]["integration"]["id"]}));
    assert_eq!(before["state"], "stale");
    assert_eq!(before["resolutions"], json!([]));
}

#[test]
fn snapshot_conflict_dependency_lock_requires_a_fresh_order_after_unlock() {
    let p = TestProject::new();
    let script = DOWNSTREAM
        .replace("        assert Path(\"src/extra\").exists()==", "        if not job['note']:return wait()\n        assert Path(\"src/extra\").exists()==")
        .replace("if o[\"parent\"]==job[\"id\"]", "if o['parent']==job['id'] and o['state']!='CANCELLED'");
    let _daemon = start(&p, &script);
    let b = p.until(|b| b["orders"][4]["state"] == "WAITING" && b["active_runs"] == json!([]));
    p.write(json!({"action":"automatic","on":false}));
    let link = grant_report(&p);
    let issue = p.write(json!({"action":"issue.report","relation":link["id"],"category":"schema",
        "reproduce":"login","expected":"int","actual":"string","impact":"blocked","blocked":[b["orders"][3]["id"]]}));
    let locked = p.board();
    assert_eq!(locked["orders"][3]["issues"], json!([issue["id"]]));
    assert_eq!(locked["orders"][4]["state"], "CANCELLED");
    assert!(locked["orders"][3]["integration"].is_null());
    p.write(
        json!({"action":"issue.risk","id":issue["id"],"round":issue["round"],
        "serial":issue["serial"],"note":"accepted for isolated test"}),
    );
    p.write(json!({"action":"automatic","on":true}));
    let fresh = p.until(|b| b["orders"][5]["state"] == "WAITING" && b["active_runs"] == json!([]));
    assert_ne!(
        fresh["orders"][3]["integration"]["id"],
        b["orders"][3]["integration"]["id"]
    );
    p.write(json!({"action":"answer","id":fresh["orders"][5]["id"],"note":"resume"}));
    let done =
        p.until(|b| b["orders"][0]["state"] == "SUBMITTED" || b["orders"][0]["state"] == "FAILED");
    assert_eq!(done["orders"][0]["state"], "SUBMITTED", "{done}");
}

#[test]
fn snapshot_conflict_dependency_lock_during_review_preserves_evidence_but_releases_seat() {
    let p = TestProject::new();
    p.assignment(DOWNSTREAM);
    let mut daemon = p.start();
    p.setup("integrate");
    p.join("63");
    let link = grant_report(&p);
    let db = p.db();
    db.execute_batch("CREATE TRIGGER pause_resolver BEFORE UPDATE OF ended_ms ON work_runs
        WHEN new.ended_ms IS NOT NULL AND EXISTS(SELECT 1 FROM snapshot_resolutions WHERE order_id=new.order_id)
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|_| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot_runs s JOIN work_runs w ON s.run=w.id
        JOIN snapshot_resolutions r ON r.order_id=w.order_id WHERE s.phase='captured')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    });
    p.write(json!({"action":"automatic","on":false}));
    p.write(json!({"action":"issue.report","relation":link["id"],"category":"schema",
        "reproduce":"login","expected":"int","actual":"string","impact":"blocked","blocked":[b["orders"][3]["id"]]}));
    daemon.stop();
    db.execute("DROP TRIGGER pause_resolver", []).unwrap();
    let _daemon = p.start();
    let done = p.until(|b| b["active_runs"] == json!([]));
    assert_eq!(done["orders"][4]["state"], "CANCELLED");
    assert_eq!(done["orders"][4]["note"], "superseded_conflict_order");
    assert_eq!(done["orders"][3]["issues"].as_array().unwrap().len(), 1);
    assert!(done["orders"][3]["integration"].is_null());
    // Concurrent child submissions can also invalidate a leader review.
    // Require retained proof for this specific resolver, never a different run.
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshot_runs s JOIN work_runs w ON w.id=s.run
             WHERE s.phase='retained' AND s.output IS NOT NULL AND w.order_id=?",
            [done["orders"][4]["id"].as_str().unwrap()],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshot_resolutions WHERE accepted IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn snapshot_conflict_requires_a_new_decision_when_an_earlier_step_changes_the_draft() {
    let script = DOWNSTREAM.replace("extra=False", "extra=True");
    let p = TestProject::new();
    let _daemon = start(&p, &script);
    let b = p.until(|b| {
        b["orders"][0]["state"] == "SUBMITTED"
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED" || o["integration"]["state"] == "failed")
    });
    let orders = &b["orders"];
    assert_eq!(orders[0]["state"], "SUBMITTED", "{b}");
    let dep = p.work(json!({"action":"integration.get","id":orders[3]["integration"]["id"]}));
    let goal = p.work(json!({"action":"integration.get","id":orders[0]["integration"]["id"]}));
    assert_eq!(orders.as_array().unwrap().len(), 7);
    assert_ne!(goal["resolutions"][0]["run"], dep["resolutions"][0]["run"]);
    assert_ne!(
        goal["resolutions"][0]["left_root"],
        dep["resolutions"][0]["left_root"]
    );
}
