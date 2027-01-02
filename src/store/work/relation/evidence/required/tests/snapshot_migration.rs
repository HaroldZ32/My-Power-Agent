use super::*;
use crate::snapshot::{Ledger, Migration, Op};

fn migration(req: &Value, cmd: Migration) -> WorkCommand {
    WorkCommand::Snapshot(Box::new(Ledger {
        project: A.into(),
        uid: field(req, "expected_instance").unwrap().into(),
        op: Op::Migration(Box::new(cmd)),
    }))
}

#[test]
fn required_input_prevents_git_cutover_only_until_released_or_closed() {
    for action in ["release", "cancel", "accept"] {
        test_clock::at(NOW, || {
            let (mut s, _, _, req) = setup();
            user(&mut s, A, req.clone());
            if action == "accept" {
                let job = run(&mut s, WorkCommand::Next);
                let id = field(&job, "run").unwrap().to_owned();
                run(
                    &mut s,
                    WorkCommand::Stage {
                        run: id.clone(),
                        result: submit(),
                    },
                );
                assert_eq!(
                    run(&mut s, WorkCommand::Finish { run: id })["state"],
                    "SUBMITTED"
                );
            }
            let pause = migration(&req, Migration::Pause(mint_random_hex(8).unwrap()));
            assert_eq!(
                s.work_control(pause.clone()).unwrap_err().code(),
                "migration_required_input_pending"
            );
            assert_eq!(
                run(&mut s, migration(&req, Migration::Status))["state"],
                "none"
            );
            assert_eq!(status(&mut s, &req)["state"], "active");
            if action == "release" {
                write(&mut s, A, release(&req));
            } else {
                write(&mut s, A, decision(&req, action));
            }
            assert_eq!(run(&mut s, pause)["state"], "paused");
        });
    }
}

#[test]
fn required_input_restored_during_cutover_blocks_activation_and_can_be_released() {
    test_clock::at(NOW, || {
        let (mut s, _, _, req) = setup();
        user(&mut s, A, req.clone());
        let uid = field(&req, "expected_instance").unwrap();
        let id = mint_random_hex(16).unwrap();
        let digest = mint_random_hex(32).unwrap();
        s.db.execute(
            "INSERT INTO snapshot_migrations(id,uid,request_id,state,enabled,automatic,created_ms,prepared)
             VALUES(?1,?2,?1,'prepared',1,1,?3,?4)",
            params![id,uid,NOW,json!({"digest":digest}).to_string()],
        ).unwrap();
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        let activate = migration(
            &req,
            Migration::Activate {
                id,
                digest,
                data: "/unused".into(),
            },
        );
        assert_eq!(
            s.work_control(activate).unwrap_err().code(),
            "migration_required_input_pending"
        );
        assert_eq!(
            run(&mut s, migration(&req, Migration::Status))["state"],
            "prepared"
        );
        write(&mut s, A, release(&req));
        assert_eq!(status(&mut s, &req)["state"], "unbound");
    });
}

#[test]
fn required_input_git_review_never_authorizes_an_already_switched_snapshot() {
    test_clock::at(NOW, || {
        let (mut s, _, _, req) = setup();
        user(&mut s, A, req.clone());
        let uid = field(&req, "expected_instance").unwrap();
        let id = mint_random_hex(16).unwrap();
        let snap = json!({"id":id,"uid":uid,"format":"mpa-tree-v1-sha256","root":"0".repeat(64),
            "parents":[],"purpose":"baseline","source":{},"created_ms":NOW});
        s.db.execute(
            "INSERT INTO snapshot_operations VALUES(?,?,'baseline','input',?,'available',?)",
            params![id, uid, snap.to_string(), NOW],
        )
        .unwrap();
        s.db.execute(
            "INSERT INTO snapshots VALUES(?,?,'mpa-tree-v1-sha256',?,'[]','baseline','{}',?)",
            params![id, uid, snap["root"].as_str(), NOW],
        )
        .unwrap();
        s.db.execute(
            "INSERT INTO snapshot_projects VALUES(?1,?2,?2,1,'/unused')",
            params![uid, id],
        )
        .unwrap();
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        let check =
            json!({"action":"relation.adoption.check","expected_instance":uid,"id":req["id"]});
        assert_eq!(
            s.work_request(A, "0", &check).unwrap_err().code(),
            "publication_unavailable"
        );
        assert!(run(&mut s, WorkCommand::Next).is_null());
        write(&mut s, A, release(&req));
        assert_eq!(status(&mut s, &req)["state"], "unbound");
    });
}
