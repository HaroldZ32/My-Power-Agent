use super::*;
use crate::store::{self, mint_random_hex};

struct Member {
    cp: ControlPlaneHandle,
    rx: tokio::sync::mpsc::Receiver<WorkerJob>,
    archives: Archives,
}

impl Member {
    async fn new() -> (Self, Value) {
        let (cp, rx, archives) = fixture().await;
        let mut plans = archives.plans.clone();
        for binding in &mut plans {
            binding["assignment_ref"] = json!(mint_random_hex(16).unwrap());
        }
        let permit = json!({
            "permit_id":mint_random_hex(16).unwrap(),
            "authorization_digest":plans[0]["read"]["authorization_digest"],
            "expires_ms":archives.expires,"plans":plans
        });
        (Self { cp, rx, archives }, permit)
    }

    // Assert the full sequence, including both sides of each archive
    // access. A local owner command or a partial submission is a failure.
    async fn compare(
        &mut self,
        mut reply: impl FnMut(usize, Option<Value>) -> store::Result<Value>,
    ) -> (Result<Value>, usize, usize) {
        let run = mint_random_hex(16).unwrap();
        let compare = self.cp.compare_joint_member(&run, "8129");
        tokio::pin!(compare);
        let (mut calls, mut reads) = (0, 0);
        loop {
            tokio::select! {
                result = &mut compare => return (result, calls, reads),
                Some(job) = self.rx.recv() => {
                    let WorkerOp::Control(ControlCommand::Work(cmd)) = job.kind else { panic!() };
                    let result = match cmd {
                        WorkCommand::JointMember {run: id, actor, observed} => {
                            assert_eq!(id, run);
                            assert_eq!(actor, "8129");
                            assert_eq!(reads, [0,0,2,2,4,4,4][calls]);
                            calls += 1;
                            assert_eq!(observed.is_some(), calls == 7);
                            reply(calls, observed)
                        }
                        WorkCommand::Snapshot(cmd) => {
                            assert_eq!(calls, [2,2,4,4][reads]);
                            let response = self.archives.reply(*cmd, reads);
                            reads += 1;
                            Ok(response)
                        }
                        _ => panic!("unexpected member operation"),
                    };
                    assert!(job.response.send(WorkerReply::Control(result)).is_ok());
                }
            }
        }
    }
}

fn receipt(matches: bool) -> Value {
    json!({"state":"observed","matches":matches,
        "checks":[{"index":0,"matches":matches},{"index":1,"matches":true}],
        "verification_ref":mint_random_hex(16).unwrap(),"reviewed":false,"accepted":false})
}

fn denied(result: Result<Value>) {
    assert_eq!(
        result.unwrap_err().to_string(),
        "snapshot_material_unavailable"
    );
}

#[tokio::test]
async fn joint_member_submits_only_ordered_observations_and_returns_the_exact_receipt() {
    let (mut member, mut group) = Member::new().await;
    let submitted = json!({"permit_id":group["permit_id"],
        "authorization_digest":group["authorization_digest"],
        "observed_digests":[group["plans"][0]["expected_digest"],group["plans"][1]["expected_digest"]]});
    for matches in [true, false] {
        if !matches {
            group["plans"][0]["expected_digest"] = json!(mint_random_hex(32).unwrap());
        }
        let expected = receipt(matches);
        let (result, calls, reads) = member
            .compare(|_, observation| {
                if let Some(value) = observation {
                    assert_eq!(value, submitted);
                    Ok(expected.clone())
                } else {
                    Ok(group.clone())
                }
            })
            .await;
        assert_eq!((calls, reads), (7, 4));
        assert_eq!(result.unwrap(), expected);
    }
}

#[tokio::test]
async fn joint_member_rejects_unbound_or_noncanonical_plans_before_any_archive_access() {
    let (mut member, group) = Member::new().await;
    let second = &group["plans"][1];
    for fault in 0..15 {
        let mut bad = group.clone();
        match fault {
            0 => {
                bad.as_object_mut().unwrap().remove("permit_id");
            }
            1 => bad["permit_id"] = json!("F".repeat(32)),
            2 => bad["inputs"] = json!([]),
            3 => bad["plans"] = json!([second]),
            4 => bad["plans"][0]["assignment_ref"] = second["assignment_ref"].clone(),
            5 => bad["plans"][0]["read"] = second["read"].clone(),
            6 => bad["plans"][0]["expected_digest"] = json!("a".repeat(63)),
            7 => bad["plans"][0]["read"]["authorization_digest"] = json!("0".repeat(64)),
            8 => bad["plans"][0]["read"]["expires_ms"] = json!(member.archives.expires - 1),
            9 => bad["plans"][1]["read"]["selections"][0]["path"] = json!("../amount.json"),
            10 => bad["plans"][1]["read"]["source"] = json!(true),
            11 => {
                bad["plans"][1] = json!([
                    second["assignment_ref"],
                    second["expected_digest"],
                    second["read"]
                ])
            }
            12 => bad["plans"][1]["assignment_ref"] = json!(""),
            _ => {
                let expires = if fault == 13 {
                    now_ms()
                } else {
                    now_ms() + 1_800_000
                };
                bad["expires_ms"] = json!(expires);
                for plan in bad["plans"].as_array_mut().unwrap() {
                    plan["read"]["expires_ms"] = json!(expires);
                }
            }
        }
        let (result, calls, reads) = member.compare(|_, _| Ok(bad.clone())).await;
        assert_eq!((calls, reads), (1, 0), "{fault}");
        denied(result);
    }
}

#[tokio::test]
async fn joint_member_rechecks_siblings_permit_and_order_until_the_last_mailbox_cut() {
    let (mut member, group) = Member::new().await;
    for at in 2..=6 {
        let mut changed = group.clone();
        match at {
            2 => changed["permit_id"] = json!(mint_random_hex(16).unwrap()),
            3 => changed["plans"][1]["read"]["order_version"] = json!(9),
            4 => changed["plans"][0]["read"]["revision"] = json!(3),
            5 => changed["plans"].as_array_mut().unwrap().swap(0, 1),
            _ => changed["plans"][0]["expected_digest"] = json!(mint_random_hex(32).unwrap()),
        }
        let (result, calls, _) = member
            .compare(|n, _| {
                Ok(if n == at {
                    changed.clone()
                } else {
                    group.clone()
                })
            })
            .await;
        assert_eq!(calls, at);
        denied(result);
    }
    // An unavailable second provider must not disclose the first result.
    member.archives.records[1].root = mint_random_hex(32).unwrap();
    let (result, calls, reads) = member.compare(|_, _| Ok(group.clone())).await;
    assert_eq!((calls, reads), (4, 4));
    denied(result);
}

#[tokio::test]
async fn joint_member_rejects_revocation_and_overbroad_or_inconsistent_receipts() {
    let (mut member, group) = Member::new().await;
    for fault in 0..6 {
        let (result, calls, reads) = member
            .compare(|_, observation| {
                let Some(packet) = observation else {
                    return Ok(group.clone());
                };
                let mut value = receipt(true);
                match fault {
                    0 => return Err(store::Error::Conflict(packet.to_string())),
                    1 => value["checks"][0]["extra"] = packet,
                    2 => value["accepted"] = json!(true),
                    3 => value["verification_ref"] = packet["authorization_digest"].clone(),
                    4 => value["checks"].as_array_mut().unwrap().swap(0, 1),
                    _ => value = receipt(false),
                }
                Ok(value)
            })
            .await;
        assert_eq!((calls, reads), (7, 4));
        denied(result);
    }
}
