use super::*;

#[test]
fn writer_67_upgrade_is_atomic_and_keeps_previous_adoptions_optional() {
    let f = evidence_writer::with_evidence();
    let open = || Connection::open(&f.mailbox).unwrap();
    previous_writer(&open(), 66);
    open()
        .execute_batch(
            "CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format
        WHEN new.min_writer=67 BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    let before = f.report("storage-check");
    assert_eq!(before["databases"][0]["min_writer"], 66);
    assert!(!f.run("storage-migrate").status.success());
    assert_eq!(f.report("storage-check")["databases"][0]["min_writer"], 66);
    open().execute("DROP TRIGGER stop", []).unwrap();
    for _ in 0..2 {
        let after = f.report("storage-migrate");
        assert_eq!(after["databases"][0]["min_writer"], CURRENT_WRITER);
        assert_eq!(after["counts"], before["counts"]);
        assert_eq!(after["dispatch_inventory"], before["dispatch_inventory"]);
        assert!(!open()
            .prepare(
                "SELECT 1 FROM work_boards WHERE json_type(body,'$.required_inputs') IS NOT NULL"
            )
            .unwrap()
            .exists([])
            .unwrap());
    }
}

// The publisher no longer exists. Restoring an invalid reference must keep
// the local step blocked, without requiring access to the removed project.
pub(super) fn with_withdrawn_input() -> Fixture {
    let f = Fixture::new();
    f.report("storage-migrate");
    Connection::open(&f.mailbox)
        .unwrap()
        .execute_batch(
            r#"
        PRAGMA foreign_keys=ON;
        BEGIN;
        INSERT INTO publication_adoptions VALUES('PA-x','old-link','former','app-instance',
            'knowledge','contract','original',1,NULL,'WO-1',1,lower(hex(zeroblob(32))),
            '["title"]',lower(hex(zeroblob(32))),30,90,'relation_revoked');
        INSERT INTO version_operations VALUES('app-instance','op-x','relation.adoption.bind',
            lower(hex(zeroblob(32))),'PA-x',30);
        INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
            VALUES('app','0','req-x','{"action":"relation.input.set","order_id":"WO-1"}',
            '{"recorded":true,"version":5,"order_id":"WO-1","required":true}',40);
        UPDATE work_boards SET body=json_set(body,'$.required_inputs',json_object('WO-1',
            json_object('id','PA-x','receipt','req-x','step',lower(hex(zeroblob(32))),
            'proof',lower(hex(zeroblob(32))),'expires_ms',90))) WHERE project='app';
        INSERT INTO run_environments(run,claim) VALUES('R-1',
            json_object('instance','app-instance','required_input_pin',lower(hex(zeroblob(32)))));
        COMMIT;"#,
        )
        .unwrap();
    f
}

#[test]
fn writer_67_rejects_downgraded_or_partial_required_input_state_before_writing() {
    for change in [
        "UPDATE mpa_format SET min_writer=66",
        "DROP TRIGGER invalidate_replaced_export",
        "DROP TRIGGER invalidate_removed_export",
        "UPDATE work_boards SET body=json_remove(body,'$.required_inputs')",
        "UPDATE work_boards SET body=json_set(body,'$.required_inputs.WO-1.receipt','previous')",
        "DELETE FROM work_log WHERE request_id='req-x'",
        "UPDATE publication_adoptions SET order_id='unrelated'",
        "DELETE FROM run_environments WHERE run='R-1'",
        "UPDATE run_environments SET claim=json_remove(claim,'$.required_input_pin')",
        "UPDATE run_environments SET claim=json_set(claim,'$.required_input_pin','unrelated')",
    ] {
        let f = with_withdrawn_input();
        f.report("storage-check");
        Connection::open(&f.mailbox)
            .unwrap()
            .execute_batch(change)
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
