use super::*;

#[test]
fn writer_68_upgrade_is_atomic_and_leaves_previous_inputs_unchanged() {
    let f = required_input_writer::with_withdrawn_input();
    let open = || Connection::open(&f.mailbox).unwrap();
    previous_writer(&open(), 67);
    open()
        .execute_batch(
            "CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format
             WHEN new.min_writer=68 BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    let before = f.report("storage-check");
    assert_eq!(before["databases"][0]["min_writer"], 67);
    assert!(!f.run("storage-migrate").status.success());
    assert_eq!(f.report("storage-check")["databases"][0]["min_writer"], 67);
    assert!(!open()
        .prepare("SELECT 1 FROM sqlite_schema WHERE name IN ('joint_member_grants','joint_member_active')")
        .unwrap()
        .exists([])
        .unwrap());
    open().execute("DROP TRIGGER stop", []).unwrap();
    for _ in 0..2 {
        let after = f.report("storage-migrate");
        assert_eq!(after["databases"][0]["min_writer"], CURRENT_WRITER);
        assert_eq!(after["counts"], before["counts"]);
        assert_eq!(after["dispatch_inventory"], before["dispatch_inventory"]);
        assert_eq!(after["counts"]["joint_member_grants"], 0);
        assert!(open()
            .prepare("SELECT 1 FROM work_boards WHERE body->>'$.required_inputs.WO-1.id'='PA-x'")
            .unwrap()
            .exists([])
            .unwrap());
    }
}

fn insert(db: &Connection, id: &str, digest: &str) -> rusqlite::Result<usize> {
    db.execute(
        "INSERT INTO joint_member_grants
           (id,consumer,step,step_version,authorization_digest,request,created_ms,expires_ms)
         VALUES(?,'app-instance','WO-1',1,?,'{}',10,90)",
        [id.repeat(32), digest.repeat(64)],
    )
}

pub(super) fn with_grants() -> Fixture {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms)
             VALUES('joint-run','app','801','WO-1',11,12);",
    )
    .unwrap();
    insert(&db, "1", "a").unwrap();
    db.execute_batch(
        r#"UPDATE joint_member_grants SET run='joint-run',observation='{"fixture":1}',
               delivery='{}',review='{"fixture":2}',revoked_ms=30;"#,
    )
    .unwrap();
    insert(&db, "2", "b").unwrap();
    f
}

#[test]
fn writer_68_rejects_replay_and_out_of_order_receipts() {
    let f = with_grants();
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    assert!(insert(&db, "3", "c").is_err());
    for change in [
        "id='short'",
        "authorization_digest=upper(authorization_digest)",
        "step=''",
        "step_version=0",
        "step_version=0.5",
        "expires_ms=created_ms",
        "revoked_ms='unknown'",
        "request='null'",
        "request='[]'",
        "request='{'",
        "request='{}'||char(0)||'[]'",
        "run='unknown'",
        "run='joint-run'",
        "observation='{}'",
        "run='R-1',observation='false'",
        "run='R-1',observation='{}'||char(0)||'[]'",
        "run='R-1',delivery='{}'",
        "run='R-1',observation='{}',delivery='[]'",
        "run='R-1',observation='{}',review='{}'",
        "run='R-1',observation='{}',delivery='{}',review='null'",
    ] {
        let sql = format!("UPDATE joint_member_grants SET {change} WHERE revoked_ms IS NULL");
        assert!(db.execute(&sql, []).is_err(), "{change}");
    }
    db.execute(
        "UPDATE joint_member_grants SET revoked_ms=40 WHERE revoked_ms IS NULL",
        [],
    )
    .unwrap();
    assert!(insert(&db, "3", "a").is_err());
    insert(&db, "3", "c").unwrap();
    db.execute("DELETE FROM work_runs WHERE id='joint-run'", [])
        .unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM joint_member_grants", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    db.execute("DELETE FROM project_instances WHERE uid='app-instance'", [])
        .unwrap();
    assert!(!db
        .prepare("SELECT 1 FROM joint_member_grants")
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn writer_68_rejects_partial_or_misbound_grants_before_writing() {
    for change in [
        "UPDATE mpa_format SET min_writer=67",
        "DROP TABLE joint_member_grants",
        "DROP INDEX joint_member_active",
        "DROP INDEX joint_member_active; CREATE INDEX joint_member_active ON joint_member_grants(step)",
        "CREATE TRIGGER drift AFTER UPDATE ON joint_member_grants BEGIN SELECT 1; END",
        "UPDATE joint_member_grants SET consumer='missing'",
        "UPDATE joint_member_grants SET run='missing' WHERE run IS NOT NULL",
        "UPDATE joint_member_grants SET step='unrelated' WHERE run IS NOT NULL",
        "UPDATE joint_member_grants SET observation=NULL WHERE delivery IS NOT NULL",
        "UPDATE joint_member_grants SET delivery=NULL WHERE review IS NOT NULL",
        "UPDATE joint_member_grants SET observation='{}' WHERE run IS NULL",
        "UPDATE joint_member_grants SET request='{}'||char(0)||'[]'",
        "UPDATE joint_member_grants SET step_version=0",
        "UPDATE joint_member_grants SET review='[]' WHERE run IS NOT NULL",
    ] {
        let f = with_grants();
        Connection::open(&f.mailbox)
            .unwrap()
            .execute_batch(&format!("PRAGMA foreign_keys=OFF; PRAGMA ignore_check_constraints=ON; {change}"))
            .unwrap();
        let before = f.snapshot();
        assert!(!f.run("storage-check").status.success(), "{change}");
        assert!(
            agent_channel::store::Store::open(&f.mailbox, 16, Default::default()).is_err(),
            "{change}"
        );
        assert_eq!(f.snapshot(), before, "{change}");
    }
}
