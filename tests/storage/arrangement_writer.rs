use super::*;

#[test]
fn writer_65_empty_upgrade_is_atomic_and_preserves_existing_slots_and_limits() {
    let f = dispatch_writer::with_assignments();
    let open = || Connection::open(&f.mailbox).unwrap();
    previous_writer(&open(), 64);
    open()
        .execute_batch(
            "INSERT INTO work_retry_limits VALUES('app-instance','root','CNY',200,1,'scope',10);
         CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format
         WHEN new.min_writer=65 BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    let before = f.report("storage-check");
    assert_eq!(before["databases"][0]["min_writer"], 64);
    assert!(!f.run("storage-migrate").status.success());
    assert_eq!(f.report("storage-check")["databases"][0]["min_writer"], 64);
    assert!(!open()
        .prepare("SELECT 1 FROM sqlite_schema WHERE name GLOB 'arrangement_*'")
        .unwrap()
        .exists([])
        .unwrap());
    open().execute("DROP TRIGGER stop", []).unwrap();
    for _ in 0..2 {
        let after = f.report("storage-migrate");
        assert_eq!(after["databases"][0]["min_writer"], CURRENT_WRITER);
        assert_eq!(after["counts"], before["counts"]);
        assert_eq!(after["counts"]["work_retry_limits"], 1);
        assert_eq!(after["counts"]["arrangement_revisions"], 0);
        assert_eq!(after["counts"]["arrangement_members"], 0);
    }
}

pub(super) fn with_arrangement() -> Fixture {
    let f = dispatch_writer::with_assignments();
    Connection::open(&f.mailbox)
        .unwrap()
        .execute_batch(
            r#"
        PRAGMA foreign_keys=ON;
        BEGIN;
        UPDATE assignments SET bound_uid='app-instance';
        UPDATE assignment_revisions SET project='app',project_uid='app-instance';
        INSERT INTO arrangement_revisions VALUES(
            'aa',1,'0','local','a','req',lower(hex(zeroblob(32))),'p',NULL,
            '[{"inputs":["aa","ab"],"verifier_ref":"ab"}]',7);
        INSERT INTO arrangement_members
            (anchor_id,revision,position,assignment_id,assignment_revision,operation_id,uid,required,deliverable,owner,owner_vacant) VALUES
            ('aa',1,1,'aa',1,'op5','app-instance',1,'x','{"agent":"801","appointment":"term"}',0),
            ('aa',1,2,'ab',1,'op6','app-instance',0,'y',NULL,1);
        COMMIT;
    "#,
        )
        .unwrap();
    f
}

#[test]
fn writer_65_refuses_partial_or_unbound_arrangements_before_migration() {
    let f = with_arrangement();
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=ON; BEGIN; DELETE FROM arrangement_members WHERE assignment_id='aa'",
    )
    .unwrap();
    assert!(db.execute_batch("COMMIT").is_err());
    db.execute_batch("ROLLBACK").unwrap();
    assert!(db
        .execute(
            "UPDATE arrangement_members SET owner_vacant=1 WHERE assignment_id='aa'",
            []
        )
        .is_err());
    assert!(db
        .execute(
            "UPDATE arrangement_members SET required=0 WHERE assignment_id='aa'",
            []
        )
        .is_err());
    drop(db);
    f.report("storage-check");
    for change in [
        "UPDATE mpa_format SET min_writer=64",
        "DROP INDEX arrangement_assignment",
        "CREATE TRIGGER drift AFTER INSERT ON arrangement_members BEGIN SELECT 1; END",
        "DELETE FROM arrangement_members WHERE assignment_id='aa'",
        "UPDATE arrangement_revisions SET audience='other'",
        "UPDATE arrangement_members SET operation_id='op5' WHERE assignment_id='ab'",
        "UPDATE arrangement_members SET uid='new-instance'",
        "UPDATE arrangement_members SET assignment_revision=2",
        "UPDATE arrangement_members SET revision=2; UPDATE arrangement_revisions SET revision=2",
        "UPDATE arrangement_revisions SET joint_checks=json_set(joint_checks,'$[0].inputs[0]','ab')",
        "UPDATE arrangement_revisions SET joint_checks=json_set(joint_checks,'$[0].verifier_ref','outside')",
        "UPDATE arrangement_revisions SET joint_checks=json_set(joint_checks,'$[0].extra',1)",
        "UPDATE arrangement_revisions SET joint_checks=json_insert(joint_checks,'$[#]',
            json_object('inputs',json_array('ab','aa'),'verifier_ref','aa'))",
    ] {
        let broken = with_arrangement();
        Connection::open(&broken.mailbox).unwrap()
            .execute_batch(&format!("PRAGMA foreign_keys=OFF; {change}")).unwrap();
        let before = broken.snapshot();
        assert!(!broken.run("storage-check").status.success(), "{change}");
        assert!(agent_channel::store::Store::open(&broken.mailbox,16,Default::default()).is_err(), "{change}");
        assert_eq!(before, broken.snapshot(), "{change}");
    }
}
