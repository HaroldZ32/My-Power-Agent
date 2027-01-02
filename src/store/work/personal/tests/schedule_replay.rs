use super::*;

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
