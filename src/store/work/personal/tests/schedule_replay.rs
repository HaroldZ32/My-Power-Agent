use super::*;

fn ready_head() -> (Store, ProjectRecord, Board) {
    let mut s = store();
    team(&mut s, "alpha");
    let p = Store::query_project(&s.db, "alpha").unwrap().unwrap();
    let mut b = Board::load(&s.db, &p).unwrap();
    let mut req = json!({
        "scope":mint_random_hex(8).unwrap(), "outcome":mint_random_hex(8).unwrap(),
        "acceptance":mint_random_hex(8).unwrap(), "dispatch_intent":"execute"
    });
    let id = b.create("0", &req).unwrap();
    req["depends_on"] = json!([id]);
    b.create("0", &req).unwrap();
    (s, p, b)
}

fn record_head(history: &mut replay::History, db: &Connection, p: &ProjectRecord, b: &Board) {
    let uid = knowledge::uid(db, &p.name).unwrap();
    let mut sample = replay::Sample::new();
    let head = &b.orders[0];
    sample.head(db, &uid, p, b, head, (0, 0));
    history.record(sample, &p.name, &head.id, &mint_random_hex(16).unwrap());
}

#[test]
fn schedule_replay_counts_only_direct_waits_including_fresh_snapshots() {
    let (s, mut p, mut b) = ready_head();
    let waits = |p: &ProjectRecord, b: &Board| {
        let mut history = replay::History::default();
        record_head(&mut history, &s.db, p, b);
        history.page(&s.db).unwrap()["turns"][0]["heads"][0]["waits"].clone()
    };
    assert_eq!(waits(&p, &b), 1);
    let baseline = crate::snapshot::Snapshot {
        id: mint_random_hex(12).unwrap(),
        uid: knowledge::uid(&s.db, &p.name).unwrap(),
        root: mint_random_hex(32).unwrap(),
        format: crate::snapshot::FORMAT.into(),
        parents: vec![],
        purpose: "baseline".into(),
        source: Default::default(),
        created_ms: 10,
    };
    s.db.execute(
        "INSERT INTO snapshot_operations VALUES(?1,?2,?1,'{}',?3,'writing',10)",
        params![baseline.id, baseline.uid, json!(baseline).to_string()],
    )
    .unwrap();
    snapshots::publish(&s.db, &baseline.uid, &baseline.id, false).unwrap();
    p.snapshot_id = Some(baseline.id.clone());
    runs::hydrate(&s.db, &p.name, &baseline.id, &mut b).unwrap();
    assert_eq!(b.blockers(&b.orders[1], &p).len(), 2);
    assert_eq!(waits(&p, &b), 1);
    b.orders[1].approval = true;
    assert_eq!(waits(&p, &b), 0);
    b.orders[1].approval = false;
    b.orders[1].snapshot_blockers = vec!["missing_snapshot:other".into()];
    assert_eq!(waits(&p, &b), 0);
}

#[test]
fn schedule_replay_retains_only_the_contiguous_suffix_after_clock_rollback() {
    let (s, p, b) = ready_head();
    let mut history = replay::History::default();
    for at in [10, 30, 20, 20, 25] {
        crate::store::test_clock::at(at, || record_head(&mut history, &s.db, &p, &b));
    }
    let page = history.page(&s.db).unwrap();
    assert_eq!(page["omitted"], 2);
    let times: Vec<_> = page["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|turn| turn["at_ms"].as_i64().unwrap())
        .collect();
    assert_eq!(times, [20, 20, 25]);
}

#[test]
fn schedule_replay_records_only_committed_queue_heads_for_local_operator() {
    let mut s = store();
    team(&mut s, "alpha");
    let read = json!({"action":"coordination.replay"});
    s.schedule_replay = None;
    assert!(s.director(&read, None, None).is_err());
    s.schedule_replay = Some(Default::default());
    assert!(s.director(&read, None, Some("device")).is_err());
    assert!(s.director(&read, Some(json!({})), None).is_err());
    let mut ids = vec![];
    let opaque = mint_random_hex(16).unwrap();
    for intent in ["hold", "execute", "execute"] {
        let board = s
            .work_request("alpha", "0", &json!({"action":"list"}))
            .unwrap()
            .value;
        let r = s.work_request("alpha","0",&json!({"action":"create","scope":opaque,
            "outcome":mint_random_hex(16).unwrap(),"acceptance":mint_random_hex(8).unwrap(),
            "dispatch_intent":intent,"version":board["version"],"request_id":mint_random_hex(16).unwrap()}))
            .unwrap().value;
        ids.push(r["id"].clone());
    }
    let probe = s
        .next_work(Some(crate::store::work::Schedule {
            deferred: &[],
            reserved: None,
            git_input: None,
        }))
        .unwrap()
        .value;
    assert_eq!(probe["probe_git"]["order"], ids[1]);
    s.db.execute_batch(
        "CREATE TEMP TRIGGER no_commit BEFORE INSERT ON work_runs
        BEGIN SELECT raise(ABORT,'rollback'); END",
    )
    .unwrap();
    assert!(s.next_work(None).is_err());
    s.db.execute_batch("DROP TRIGGER no_commit").unwrap();
    assert_eq!(
        s.director(&read, None, None).unwrap().value["turns"],
        json!([])
    );
    let work = s.next_work(None).unwrap().value;
    assert_eq!(work["order_id"], ids[1]);
    // The other ready order has the same busy owner.
    assert!(s.next_work(None).unwrap().value.is_null());
    let changes = s.db.total_changes();
    let page = s.director(&read, None, None).unwrap().value;
    assert_eq!(page, s.director(&read, None, None).unwrap().value);
    assert_eq!(changes, s.db.total_changes());
    assert_eq!(page["turns"].as_array().unwrap().len(), 1);
    let turn = &page["turns"][0];
    assert_eq!(turn["heads"].as_array().unwrap().len(), 1);
    let head = &turn["heads"][0];
    assert_eq!(head["order"], ids[1]);
    assert_eq!(head["owner"], work["owner"]);
    assert_eq!(head["key"], turn["actual"]);
    assert_eq!(head["preflight"], true);
    let run = field(&work, "run").unwrap();
    assert_eq!(
        turn["attempt"],
        &sha256_hex(&format!("order_attempt:{run}"))[..32]
    );
    assert!(!page.to_string().contains(&opaque));
    assert!(!page.to_string().contains(run));
}
