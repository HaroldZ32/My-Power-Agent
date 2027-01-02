use super::*;

fn prepare(s: &mut Store) -> Value {
    team(s, "delta");
    change(s, |b| {
        create(b, None, &mint_random_hex(8).unwrap());
        let o = &mut b.orders[0];
        o.meeting_first = false;
        o.state = "SUBMITTED".into();
        o.result = Some(mint_random_hex(8).unwrap());
    })
    .unwrap();
    inbox(s)
}

fn inbox(s: &mut Store) -> Value {
    s.director(&json!({"action":"inbox","project":"delta"}), None, None)
        .unwrap()
        .value["board"]
        .clone()
}

#[test]
fn text_acceptance_preserves_blank_note_replays_and_rejects_other_targets() {
    let mut s = store();
    let view = prepare(&mut s);
    let o = &view["orders"][0];
    let review = &o["text_acceptance"];
    assert!(review["review_id"].is_string());
    let request = json!({"action":"accept","id":o["id"],"version":view["version"],
        "request_id":mint_random_hex(8).unwrap(),"expected_instance":view["instance"],
        "text_acceptance":review});
    for field in ["expected_instance", "text_acceptance", "id", "version"] {
        let mut wrong = request.clone();
        wrong.as_object_mut().unwrap().remove(field);
        assert!(s.work_request("delta", "0", &wrong).is_err());
    }
    for field in ["_device", "note"] {
        let mut wrong = request.clone();
        wrong[field] = json!(mint_random_hex(8).unwrap());
        assert!(s.work_request("delta", "0", &wrong).is_err());
    }
    let mut wrong = request.clone();
    wrong["action"] = json!("rework");
    assert!(s.work_request("delta", "0", &wrong).is_err());
    wrong = request.clone();
    wrong["text_acceptance"]["review_id"] = json!(mint_random_hex(8).unwrap());
    assert!(s.work_request("delta", "0", &wrong).is_err());
    assert!(s.work_request("delta", "8381", &request).is_err());
    let accepted = s.work_request("delta", "0", &request).unwrap().value;
    assert_eq!(accepted["id"], o["id"]);
    assert_eq!(accepted["state"], "ACCEPTED");
    assert_eq!(accepted["text_acceptance"], *review);
    assert_eq!(accepted["version"], view["version"].as_u64().unwrap() + 1);
    assert_eq!(
        accepted,
        s.work_request("delta", "0", &request).unwrap().value
    );
    let current = inbox(&mut s);
    assert_eq!(current["version"], accepted["version"]);
    assert_eq!(current["orders"][0]["note"], "");
    assert_eq!(current["orders"][0]["result"], o["result"]);
    assert!(current["orders"][0].get("text_acceptance").is_none());
}

#[test]
fn text_acceptance_does_not_replace_a_review_or_release_a_new_revision() {
    let mut s = store();
    let before = prepare(&mut s);
    let old = &before["orders"][0];
    let mut req = json!({"action":"accept","id":old["id"],"version":before["version"],
        "request_id":mint_random_hex(8).unwrap(),"expected_instance":before["instance"],
        "text_acceptance":old["text_acceptance"]});
    change(&mut s, |b| {
        let o = &mut b.orders[0];
        o.result = Some(mint_random_hex(8).unwrap());
        o.version += 1;
        o.report_version = None;
    })
    .unwrap();
    assert!(s.work_request("delta", "0", &req).is_err());
    let updated = inbox(&mut s);
    req["version"] = updated["version"].clone();
    assert!(s.work_request("delta", "0", &req).is_err());
    assert_ne!(
        updated["orders"][0]["text_acceptance"],
        old["text_acceptance"]
    );
    for kind in ["commit", "artifact", "independent", "integration", "writes"] {
        change(&mut s, |b| {
            let o = &mut b.orders[0];
            o.commit = (kind == "commit").then(|| mint_random_hex(20).unwrap());
            o.artifact_id = (kind == "artifact").then(|| mint_random_hex(8).unwrap());
            o.require_independent = kind == "independent";
            o.integration = (kind == "integration").then(|| json!({"kind":"goal"}));
            if kind == "writes" {
                o.write_paths = vec![".".into()];
            }
        })
        .unwrap();
        let view = inbox(&mut s);
        assert!(view["orders"][0].get("text_acceptance").is_none(), "{kind}");
        req["version"] = view["version"].clone();
        assert!(s.work_request("delta", "0", &req).is_err());
    }
    change(&mut s, |b| {
        let id = b.orders[0].id.clone();
        b.orders[0].state = "READY".into();
        create(b, Some(&id), &mint_random_hex(8).unwrap());
        let child = &mut b.orders[1];
        child.state = "SUBMITTED".into();
        child.result = Some(mint_random_hex(8).unwrap());
    })
    .unwrap();
    assert!(inbox(&mut s)["orders"][1].get("text_acceptance").is_none());
}

#[test]
fn text_acceptance_rechecks_the_sealed_snapshot_and_refuses_files_or_artifacts() {
    let mut s = store();
    let before = prepare(&mut s);
    let uid = field(&before, "instance").unwrap();
    let order = &before["orders"][0];
    let run = mint_random_hex(16).unwrap();
    let root = mint_random_hex(32).unwrap();
    let base = mint_random_hex(16).unwrap();
    let output = mint_random_hex(16).unwrap();
    for (id, purpose, parents) in [
        (&base, "baseline", vec![]),
        (&output, "candidate", vec![base.clone()]),
    ] {
        let snapshot = crate::snapshot::Snapshot {
            id: id.clone(),
            uid: uid.to_owned(),
            format: crate::snapshot::FORMAT.into(),
            root: root.clone(),
            parents,
            purpose: purpose.into(),
            source: Default::default(),
            created_ms: 10,
        };
        s.db.execute(
            "INSERT INTO snapshot_operations VALUES(?1,?2,?1,'{}',?3,'available',10)",
            params![id, uid, serde_json::to_string(&snapshot).unwrap()],
        )
        .unwrap();
        s.db.execute(
            "INSERT INTO snapshots(id,uid,format,root,parents,purpose,source,created_ms)
            VALUES(?,?,?,?,?,?,?,10)",
            params![
                id,
                uid,
                snapshot.format,
                root,
                json!(snapshot.parents).to_string(),
                purpose,
                serde_json::to_string(&snapshot.source).unwrap()
            ],
        )
        .unwrap();
    }
    s.db.execute(
        "INSERT INTO snapshot_projects(uid,baseline,head,revision,data)
        VALUES(?1,?2,?2,1,'{}')",
        params![uid, base],
    )
    .unwrap();
    s.db.execute(
        "INSERT INTO work_runs(id,project,order_id,owner,started_ms,ended_ms,result)
        VALUES(?,'delta',?,?,1,2,?)",
        params![
            run,
            order["id"].as_str(),
            order["owner"].as_str(),
            json!({"action":"submit","evidence":order["result"],"snapshot_id":output}).to_string()
        ],
    )
    .unwrap();
    s.db.execute(
        "INSERT INTO snapshot_runs(run,uid,claim,phase,seal,output)
        VALUES(?,?,?,'cleaned',?,?)",
        params![
            run,
            uid,
            json!({"order_id":order["id"],"input":base,"base":base}).to_string(),
            json!({"paths":[],"root":root}).to_string(),
            output
        ],
    )
    .unwrap();
    change(&mut s, |b| {
        let o = &mut b.orders[0];
        o.read_only = true;
        o.snapshot_id = Some(output.clone());
        o.snapshot_base = Some(base.clone());
        o.delivery_run = Some(run.clone());
    })
    .unwrap();
    let current = inbox(&mut s);
    let review = &current["orders"][0]["text_acceptance"];
    assert!(review["review_id"].is_string());
    let request = json!({"action":"accept","id":order["id"],"version":current["version"],
        "expected_instance":uid,"text_acceptance":review,"request_id":mint_random_hex(8).unwrap()});
    // A plan may refer to a separate approved source. Its goal is the
    // current order even when this run did not edit the snapshot.
    let op = mint_random_hex(8).unwrap();
    let source = mint_random_hex(8).unwrap();
    s.db.execute(
        "INSERT INTO secretary_requests(op,request_id,input,body,created_ms)
        VALUES(?1,?1,'{}','{}',0)",
        [&op],
    )
    .unwrap();
    s.db.execute(
        "INSERT INTO secretary_followups(op,uid,order_id,deliveries)
        VALUES(?,?,?,'[]')",
        params![op, uid, source],
    )
    .unwrap();
    s.db.execute(
        "INSERT INTO delivery_plans(uid,goal,order_id,revision,snapshot_id,requests,targets)
        VALUES(?,?,?,1,?,'[]','[]')",
        params![uid, order["id"].as_str(), source, output],
    )
    .unwrap();
    assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
    assert!(s.work_request("delta", "0", &request).is_err());
    s.db.execute(
        "DELETE FROM delivery_plans WHERE uid=? AND goal=?",
        params![uid, order["id"].as_str()],
    )
    .unwrap();
    s.db.execute(
        "UPDATE snapshot_runs SET seal=json_set(seal,'$.artifact',?) WHERE run=?",
        params![output, run],
    )
    .unwrap();
    assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
    assert!(s.work_request("delta", "0", &request).is_err());
    s.db.execute(
        "UPDATE snapshot_runs SET seal=json_remove(seal,'$.artifact') WHERE run=?",
        [&run],
    )
    .unwrap();
    assert_eq!(&inbox(&mut s)["orders"][0]["text_acceptance"], review);
    // A later run with no delta can still be based on an earlier edit.
    // An unchanged tree with a different ID remains valid.
    let changed = mint_random_hex(32).unwrap();
    s.db.execute(
        "UPDATE snapshots SET root=? WHERE id=?",
        params![changed, base],
    )
    .unwrap();
    assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
    assert!(s.work_request("delta", "0", &request).is_err());
    s.db.execute(
        "UPDATE snapshots SET root=? WHERE id=?",
        params![root, base],
    )
    .unwrap();
    let earlier = mint_random_hex(16).unwrap();
    s.db.execute(
        "INSERT INTO work_runs(id,project,order_id,owner,started_ms,ended_ms,result)
        SELECT ?,project,order_id,owner,0,1,'{}' FROM work_runs WHERE id=?",
        params![earlier, run],
    )
    .unwrap();
    s.db.execute(
        "INSERT INTO snapshot_runs(run,uid,claim,phase,seal,output,artifact)
         SELECT ?,uid,claim,phase,seal,output,output FROM snapshot_runs WHERE run=?",
        params![earlier, run],
    )
    .unwrap();
    assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
    assert!(s.work_request("delta", "0", &request).is_err());
    s.db.execute(
        "UPDATE snapshot_runs SET artifact=NULL, seal=json_set(seal,'$.paths',json(?)) WHERE run=?",
        params![json!([mint_random_hex(8).unwrap()]).to_string(), earlier],
    )
    .unwrap();
    assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
    s.db.execute(
        "UPDATE snapshot_runs SET seal=json_set(seal,'$.paths',json('[]')) WHERE run=?",
        [&earlier],
    )
    .unwrap();
    assert_eq!(&inbox(&mut s)["orders"][0]["text_acceptance"], review);
    for (paths, artifact) in [
        (json!([mint_random_hex(8).unwrap()]), None),
        (json!([]), Some(&output)),
    ] {
        s.db.execute(
            "UPDATE snapshot_runs SET seal=json_set(seal,'$.paths',json(?)),artifact=? WHERE run=?",
            params![paths.to_string(), artifact, run],
        )
        .unwrap();
        assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
        assert!(s.work_request("delta", "0", &request).is_err());
    }
    assert_eq!(board(&s.db).orders[0].state, "SUBMITTED");
    s.db.execute("UPDATE snapshot_runs SET artifact=NULL WHERE run=?", [&run])
        .unwrap();
    change(&mut s, |b| {
        let id = b.orders[0].id.clone();
        b.orders[0].state = "READY".into();
        create(b, Some(&id), &mint_random_hex(8).unwrap());
        b.orders[0].state = "SUBMITTED".into();
        let child = &mut b.orders[1];
        child.state = "ACCEPTED".into();
        child.read_only = true;
        child.snapshot_base = Some(base.clone());
        child.snapshot_id = Some(output.clone());
        child.delivery_run = Some(earlier.clone());
    })
    .unwrap();
    // A child cannot borrow an unrelated run as its proof.
    assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
    let child = board(&s.db).orders[1].id.clone();
    s.db.execute(
        "UPDATE work_runs SET order_id=? WHERE id=?",
        params![child, earlier],
    )
    .unwrap();
    s.db.execute(
        "UPDATE snapshot_runs SET claim=json_set(claim,'$.order_id',?) WHERE run=?",
        params![child, earlier],
    )
    .unwrap();
    assert!(inbox(&mut s)["orders"][0]["text_acceptance"]["review_id"].is_string());
    s.db.execute(
        "UPDATE snapshot_runs SET artifact=output WHERE run=?",
        [earlier],
    )
    .unwrap();
    assert!(inbox(&mut s)["orders"][0].get("text_acceptance").is_none());
}
