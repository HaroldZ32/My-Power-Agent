use super::*;

#[test]
fn writer_66_upgrade_is_atomic_and_never_converts_an_existing_arrangement() {
    let f = arrangement_writer::with_arrangement();
    let open = || Connection::open(&f.mailbox).unwrap();
    previous_writer(&open(), 65);
    open()
        .execute_batch(
            "CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format
         WHEN new.min_writer=66 BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    let before = f.report("storage-check");
    assert_eq!(before["databases"][0]["min_writer"], 65);
    assert!(!f.run("storage-migrate").status.success());
    assert_eq!(f.report("storage-check")["databases"][0]["min_writer"], 65);
    assert!(!open()
        .prepare(
            "SELECT 1 FROM sqlite_schema WHERE name IN ('version_evidence','publication_adoptions',
          'version_operations','invalidate_link_evidence','invalidate_knowledge_adoptions')"
        )
        .unwrap()
        .exists([])
        .unwrap());
    open().execute("DROP TRIGGER stop", []).unwrap();
    for _ in 0..2 {
        let report = f.report("storage-migrate");
        assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
        assert_eq!(report["counts"], before["counts"]);
        assert_eq!(report["counts"]["arrangement_revisions"], 1);
        for table in [
            "version_evidence",
            "publication_adoptions",
            "version_operations",
        ] {
            assert_eq!(report["counts"][table], 0);
        }
    }
}

// The original provider and relationship are gone. The remaining records
// explain why access ended, without keeping a copy of the publication.
pub(super) fn with_evidence() -> Fixture {
    let f = arrangement_writer::with_arrangement();
    Connection::open(&f.mailbox).unwrap().execute_batch(r#"
        PRAGMA foreign_keys=ON;
        BEGIN;
        INSERT INTO version_evidence VALUES('g','link','former','app-instance','supported','delivery',2,
            '["digest"]',lower(hex(zeroblob(32))),NULL,NULL,NULL,20,90,'relation_revoked');
        INSERT INTO publication_adoptions VALUES('a','link','former','app-instance','supported','receipt',
            NULL,NULL,'g','order',1,lower(hex(zeroblob(32))),'["digest"]',lower(hex(zeroblob(32))),30,90,'relation_revoked');
        INSERT INTO version_operations VALUES('former','q1','relation.version.publish',lower(hex(zeroblob(32))),'g',20);
        INSERT INTO version_operations VALUES('app-instance','q2','relation.adoption.bind',lower(hex(zeroblob(32))),'a',30);
        COMMIT;"#).unwrap();
    f
}

#[test]
fn writer_66_rejects_missing_invalidation_or_receipts_before_writing() {
    for change in [
        "UPDATE mpa_format SET min_writer=65",
        "DROP TRIGGER invalidate_link_evidence",
        "DROP TRIGGER invalidate_knowledge_adoptions",
        "DROP INDEX publication_grant",
        "DELETE FROM version_operations WHERE object_id='a'",
        "UPDATE publication_adoptions SET grant_id='other'",
        "UPDATE publication_adoptions SET invalid=NULL",
        "UPDATE version_operations SET uid='replacement' WHERE object_id='g'",
        "CREATE TRIGGER drift AFTER INSERT ON version_evidence BEGIN SELECT 1; END",
    ] {
        let f = with_evidence();
        Connection::open(&f.mailbox)
            .unwrap()
            .execute_batch(&format!("PRAGMA foreign_keys=OFF; {change}"))
            .unwrap();
        let before = f.snapshot();
        assert!(!f.run("storage-check").status.success(), "{change}");
        assert!(
            agent_channel::store::Store::open(&f.mailbox, 16, Default::default()).is_err(),
            "{change}"
        );
        assert_eq!(before, f.snapshot(), "{change}");
    }
}
