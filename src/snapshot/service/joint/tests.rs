use super::*;
use crate::control_plane::{EventBus, WorkerJob, WorkerOp, WorkerReply};
use crate::memory::service::MemoryService;
use crate::orchestrator::{ManagedPaths, OrchestratorState};
use crate::snapshot::material::{Projection, Selection};
use crate::store::{ControlCommand, WorkCommand};
use std::{cell::Cell, fs};

mod comparison;

fn plan(root: &str) -> ReadPlan {
    ReadPlan {
        project: "provider".into(),
        uid: "a".repeat(32),
        order_id: format!("WO-{}", "b".repeat(20)),
        order_version: 8,
        revision: 2,
        integration_id: "c".repeat(32),
        integration_version: 5,
        snapshot_id: "d".repeat(32),
        root: root.into(),
        authorization_digest: "e".repeat(64),
        expires_ms: i64::MAX,
        selections: vec![Selection {
            path: "amount.json".into(),
            projection: Projection::Json {
                fields: vec!["id".into()],
            },
        }],
    }
}

fn snapshot(p: &ReadPlan) -> Snapshot {
    let parent = "f".repeat(32);
    Snapshot {
        uid: p.uid.clone(),
        id: p.snapshot_id.clone(),
        root: p.root.clone(),
        parents: vec![parent.clone()],
        purpose: "integration".into(),
        format: FORMAT.into(),
        created_ms: 1,
        source: Source {
            order_id: Some(p.order_id.clone()),
            order_version: Some(p.integration_version),
            evidence: json!({"composition":p.integration_id,"step":0,
                "member":{"snapshot_id":parent}}),
            ..Default::default()
        },
    }
}

#[test]
fn joint_material_pins_the_integration_not_the_later_submission_version() {
    let p = plan(&"1".repeat(64));
    p.validate().unwrap();
    p.check_record(&snapshot(&p)).unwrap();
    for i in 0..10 {
        let mut bad = snapshot(&p);
        match i {
            0 => bad.source.order_version = Some(p.order_version),
            1 => bad.source.order_id = None,
            2 => bad.uid = "2".repeat(32),
            3 => bad.id = "3".repeat(32),
            4 => bad.root = "4".repeat(64),
            5 => bad.source.evidence["composition"] = json!("5".repeat(32)),
            6 => bad.source.evidence["other"] = json!(true),
            7 => bad.parents.clear(),
            8 => bad.source.evidence["resolution"] = json!({"snapshot_id": "6".repeat(32)}),
            _ => bad.purpose = "candidate".into(),
        }
        assert!(p.check_record(&bad).is_err());
    }
}

#[tokio::test]
async fn joint_material_denies_invalid_grants_before_io_and_rechecks_after_projection() {
    for i in 0..4 {
        let result = checked(
            async || {
                let mut p = plan(&"1".repeat(64));
                match i {
                    0 => p.expires_ms = 0,
                    1 => p.selections[0].path = "../amount.json".into(),
                    2 => p.project = "../provider".into(),
                    _ => p.selections.clear(),
                }
                Ok(p)
            },
            async |_| panic!("invalid permission reached the snapshot store"),
        )
        .await;
        assert!(result.is_err());
    }
    for i in 0..5 {
        let projected = Cell::new(false);
        let result = checked(
            async || {
                let mut p = plan(&"1".repeat(64));
                if projected.get() {
                    match i {
                        0 => return Err(unavailable()),
                        1 => p.order_version += 1,
                        2 => p.revision += 1,
                        3 => p.authorization_digest = "2".repeat(64),
                        _ => p.selections[0].projection = Projection::Text {},
                    }
                }
                Ok(p)
            },
            async |_| {
                projected.set(true);
                Ok(Bundle {
                    format: material::FORMAT,
                    digest: "3".repeat(64),
                    files: vec![],
                })
            },
        )
        .await;
        assert!(projected.get());
        assert!(result.is_err());
    }
}

// Serve only the two immutable ledger reads. Exercise the actual daemon
// method, private Git store, tree verifier and blocking projection worker.
#[tokio::test]
async fn joint_material_reads_only_the_pinned_archive_and_discards_hidden_fields() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let state = home.join("state");
    crate::memory::config::ensure_private_dir(&state).unwrap();
    let paths = ManagedPaths::resolve(&state, Some(&home.join("data")));
    let snapshots = paths.data_root.join("snapshots");
    fs::create_dir_all(&paths.data_root).unwrap();
    private(&snapshots).unwrap();
    let source = home.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("amount.json"), br#"{"id":17,"internal":23}"#).unwrap();
    fs::write(source.join("hidden"), b"private").unwrap();
    let archive = tree::scan(&source, home).unwrap().archive;
    let root = archive.root().unwrap();
    let p = plan(&root);
    let record = snapshot(&p);
    let repo = BareGit::open(&snapshots, &p.uid, true).await.unwrap();
    repo.store(&record, archive).await.unwrap();
    fs::write(source.join("amount.json"), br#"{"id":99}"#).unwrap();

    let memory =
        MemoryService::open(&state, Some(home.join("memory")), Default::default()).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<WorkerJob>(4);
    let cp = ControlPlaneHandle::new(
        state,
        tx,
        Default::default(),
        Default::default(),
        EventBus::new(32),
        memory,
        std::sync::Arc::new(OrchestratorState::new(paths)),
    );
    let calls = Cell::new(0);
    let read = cp.joint_material(async || {
        calls.set(calls.get() + 1);
        Ok(plan(&root))
    });
    tokio::pin!(read);
    let mut reads = 0;
    let bundle = loop {
        tokio::select! {
            result = &mut read => break result.unwrap(),
            Some(job) = rx.recv() => {
                let WorkerOp::Control(ControlCommand::Work(WorkCommand::Snapshot(cmd))) = job.kind
                else { panic!("unexpected control command") };
                assert_eq!(cmd.project, p.project);
                let response = match cmd.op {
                    Op::Scope if reads == 0 => json!({"uid":p.uid,"path":source}),
                    Op::Record(id) if reads == 1 && id == p.snapshot_id && cmd.uid == p.uid => json!(record),
                    _ => panic!("unexpected snapshot operation"),
                };
                reads += 1;
                assert!(job.response.send(WorkerReply::Control(Ok(response))).is_ok());
            }
        }
    };
    assert_eq!((calls.get(), reads), (2, 2));
    assert_eq!(bundle.files.len(), 1);
    assert_eq!(bundle.files[0].content, r#"{"id":17}"#);
    assert_eq!(bundle.files[0].path, p.selections[0].path);
}
