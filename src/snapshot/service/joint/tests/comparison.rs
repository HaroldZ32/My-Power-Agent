use super::*;

mod member;

struct Archives {
    dir: tempfile::TempDir,
    records: Vec<Snapshot>,
    inputs: Vec<Value>,
    plans: Vec<Value>,
    expires: i64,
}

impl Archives {
    fn reply(&self, cmd: Ledger, reads: usize) -> Value {
        let i = reads / 2;
        let record = &self.records[i];
        assert_eq!(cmd.project, self.plans[i]["read"]["project"]);
        match cmd.op {
            Op::Scope if reads.is_multiple_of(2) => {
                json!({"uid":record.uid, "path":self.dir.path().join(&cmd.project)})
            }
            Op::Record(id)
                if !reads.is_multiple_of(2) && id == record.id && cmd.uid == record.uid =>
            {
                json!(record)
            }
            _ => panic!("unexpected archive access"),
        }
    }
}

// The mailbox tests exercise the real authorization transaction separately.
// Here only its replies are served in-process. Both archives, the projection
// worker and all reads of the captured files use the production path.
async fn fixture() -> (
    ControlPlaneHandle,
    tokio::sync::mpsc::Receiver<WorkerJob>,
    Archives,
) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let state = home.join("state");
    crate::memory::config::ensure_private_dir(&state).unwrap();
    let paths = ManagedPaths::resolve(&state, Some(&home.join("data")));
    let snapshots = paths.data_root.join("snapshots");
    fs::create_dir_all(&paths.data_root).unwrap();
    private(&snapshots).unwrap();
    let mut records = Vec::new();
    let mut inputs = Vec::new();
    let mut plans = Vec::new();
    let expires = now_ms() + 60_000;
    for (i, project) in ["first", "second"].into_iter().enumerate() {
        let source = home.join(project);
        fs::create_dir(&source).unwrap();
        let visible = json!({"id":17+i});
        let data = json!({"id":visible["id"], "hidden":101+i});
        fs::write(source.join("amount.json"), data.to_string()).unwrap();
        let archive = tree::scan(&source, home).unwrap().archive;
        let mut p = plan(&archive.root().unwrap());
        p.project = project.into();
        p.uid = format!("{:032x}", i + 1);
        p.snapshot_id = format!("{:032x}", i + 3);
        p.expires_ms = expires;
        let record = snapshot(&p);
        let repo = BareGit::open(&snapshots, &p.uid, true).await.unwrap();
        repo.store(&record, archive).await.unwrap();
        fs::write(source.join("amount.json"), b"replaced").unwrap();
        let value = tree::digest(visible.to_string().as_bytes());
        let manifest = serde_json::to_vec(&(material::FORMAT, &p.selections, [value])).unwrap();
        let digest = tree::digest(&manifest);
        inputs.push(
            json!({"assignment_ref":project,"selections":p.selections,"expected_digest":digest}),
        );
        plans.push(json!({"assignment_ref":project,"read":p,"expected_digest":digest}));
        records.push(record);
    }
    let memory =
        MemoryService::open(&state, Some(home.join("memory")), Default::default()).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel::<WorkerJob>(4);
    let cp = ControlPlaneHandle::new(
        state,
        tx,
        Default::default(),
        Default::default(),
        EventBus::new(32),
        memory,
        std::sync::Arc::new(OrchestratorState::new(paths)),
    );
    (
        cp,
        rx,
        Archives {
            dir,
            records,
            inputs,
            plans,
            expires,
        },
    )
}

#[tokio::test]
async fn joint_comparison_checks_both_archives_before_reporting_an_observation() {
    let (cp, mut rx, archives) = fixture().await;
    let inputs = &archives.inputs;
    for variant in 0..4 {
        let mut req = json!({"action":"relation.joint.compare","authorization_digest":"e".repeat(64),
            "expires_ms":archives.expires,"inputs":inputs});
        let mut group = json!({"authorization_digest":req["authorization_digest"],
            "expires_ms":archives.expires,"plans":archives.plans});
        if variant == 1 {
            req["inputs"][1]["expected_digest"] = json!("0".repeat(64));
            group["plans"][1]["expected_digest"] = req["inputs"][1]["expected_digest"].clone();
        } else if variant == 3 {
            group["plans"].as_array_mut().unwrap().swap(0, 1);
        }
        let comparison = cp.compare_material("review", &req);
        tokio::pin!(comparison);
        let (mut checks, mut reads) = (0, 0);
        let result = loop {
            tokio::select! {
                result = &mut comparison => break result,
                Some(job) = rx.recv() => {
                    let WorkerOp::Control(ControlCommand::Work(cmd)) = job.kind else {panic!()};
                    let response = match cmd {
                        WorkCommand::JointAuthorization{project,request} => {
                            assert_eq!(project, "review");
                            assert_eq!(request, req);
                            checks+=1;
                            if variant==2 && checks==6 {
                                // The earlier provider changed after the final archive was read.
                                group["plans"][0]["read"]["order_version"] = json!(9);
                            }
                            group.clone()
                        }
                        WorkCommand::Snapshot(cmd) => {
                            let response = archives.reply(*cmd, reads);
                            reads+=1;
                            response
                        }
                        _=>panic!("unexpected work command")
                    };
                    assert!(job.response.send(WorkerReply::Control(Ok(response))).is_ok());
                }
            }
        };
        if variant == 3 {
            assert_eq!((checks, reads), (1, 0));
            assert!(result.is_err());
            continue;
        }
        assert_eq!((checks, reads), (6, 4));
        if variant == 2 {
            assert!(result.is_err());
            continue;
        }
        let mut expected = Vec::new();
        for (i, input) in inputs.iter().enumerate() {
            expected.push(
                json!({"assignment_ref":input["assignment_ref"],"order_version":8,
                "matches": i==0 || variant==0,"observed_digest":input["expected_digest"]}),
            );
        }
        // Strict allowlist also rules out hidden columns, paths and file content.
        assert_eq!(
            result.unwrap(),
            json!({"state":"observed","format":material::FORMAT,
            "authorization_digest":req["authorization_digest"],"expires_ms":archives.expires,
            "matches":variant==0,"inputs":expected,"reviewed":false,"accepted":false})
        );
    }
}
