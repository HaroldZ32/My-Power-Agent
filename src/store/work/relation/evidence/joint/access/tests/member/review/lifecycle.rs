//! Exercise the scheduler, recovery and interaction ledger on a single
//! isolated mailbox. No model or archive participates in these transitions.
use super::*;

impl Review {
    fn reclaim(&mut self) -> Result<()> {
        assert!(self.open(true, None).is_err());
        let job = self.store.work_control(WorkCommand::Next)?.value;
        assert_eq!(job["order_id"], self.context.root_id, "{job}");
        assert_eq!(job["owner"], self.context.leader.id);
        assert_ne!(job["run"], self.run);
        assert_eq!(
            job["snapshot"]["reviews"][&self.context.step_id]["run"],
            self.member_run
        );
        self.run = field(&job, "run")?.into();
        assert!(self.open(true, None).is_err());
        prepare_run(&mut self.store, &self.context, &self.run, LEADER_MODEL)
    }

    fn accept(&mut self, reference: Value) -> Result<()> {
        let mut reply = self.acceptance()?;
        reply["actions"][0]["review_ref"] = reference;
        let confirm = self.preview(&reply)?;
        assert_eq!(self.confirm(confirm)?["status"], "accepted");
        self.stage(reply)?;
        let done = self.finish()?;
        assert!(done.get("error").is_none(), "{done}");
        self.check_state(true)?;
        let recorded: String = self.store.db.query_row(
            "SELECT review->>'run' FROM joint_member_grants WHERE run=?",
            [&self.member_run],
            |row| row.get(0),
        )?;
        assert_eq!(recorded, self.run);
        Ok(())
    }
}

#[test]
fn joint_leader_review_reclaims_a_pending_wake_or_reconciled_run_without_reusing_its_open(
) -> Result<()> {
    let _enabled = testing();
    for start in [Start::Running, Start::Waiting] {
        let concurrent = start == Start::Running;
        let (mut review, _manager) = deliver(true, true, start)?;
        let first = review.open(true, None)?;
        let old = review.inspect()?;
        let mut reply = review.acceptance()?;
        reply["actions"][0]["review_ref"] = old.clone();
        let prior_confirm = review.preview(&reply)?;
        if concurrent {
            // The active Leader had no delivery at claim. Yield its
            // pending notification, leaving the child for the next Run.
            let pause = json!({"action":"wait","note":mint_random_hex(16)?});
            let confirm = review.preview(&pause)?;
            assert_eq!(review.confirm(confirm)?["status"], "accepted");
            review.stage(pause)?;
            assert_eq!(review.finish()?["state"], "READY");
        } else {
            // A sent attempt is quarantined until the original effect
            // is checked. Recovery must never create a second writer.
            review.store.work_control(WorkCommand::Recover)?;
            let done = review.finish()?;
            assert_eq!(done["state"], "WAITING", "{done}");
            assert!(review
                .store
                .work_control(WorkCommand::Next)?
                .value
                .is_null());
            let request = json!({"action":"run.reconcile","request_id":mint_random_hex(16)?,
                "version":done["version"],"expected_instance":review.context.uid,
                "id":review.context.root_id,"run":review.run,
                "no_effect":true,"note":mint_random_hex(16)?});
            assert_eq!(
                review.store.work_request("review", "0", &request)?.value["state"],
                "READY"
            );
        }
        review.check_state(false)?;
        review.reclaim()?;
        assert!(review.open(true, Some(first)).is_err());
        assert!(review.preview(&reply).is_err());
        let fresh = review.inspect()?;
        assert_ne!(fresh, old);
        assert!(review.preview(&reply).is_err());
        assert!(review.confirm(prior_confirm).is_err());
        review.accept(fresh)?;
    }
    Ok(())
}

#[test]
fn joint_leader_review_recovers_an_unsent_attempt_after_the_retry_deadline() -> Result<()> {
    let _enabled = testing();
    let (mut review, _manager) = deliver(true, true, Start::Unsent)?;
    let now = now_ms();
    test_clock::at(now, || -> Result<()> {
        review.store.work_control(WorkCommand::Recover)?;
        assert_eq!(review.finish()?["state"], "READY");
        assert!(review
            .store
            .work_control(WorkCommand::Next)?
            .value
            .is_null());
        review.check_state(false)
    })?;
    test_clock::at(now + 1_000, || {
        review.reclaim()?;
        let reference = review.inspect()?;
        review.accept(reference)
    })
}

#[test]
fn joint_leader_review_rejects_changed_assignments_claims_and_missing_delivery_bases() -> Result<()>
{
    let _enabled = testing();
    let (mut review, _manager) = delivered(true, true)?;
    let (project, mut board) = active(&review.store.db, &review.context.uid)?;
    let root = board.index(&review.context.root_id)?;
    let step = board.index(&review.context.step_id)?;
    for fault in ["assignment", "version", "base"] {
        let mut changed = board.clone();
        match fault {
            "assignment" => changed.orders[root].input_baseline = Some(mint_random_hex(16)?),
            "version" => changed.orders[root].version += 1,
            _ => changed.orders[step].snapshot_base = None,
        }
        changed.save(&review.store.db, &project.name)?;
        assert!(review.open(true, None).is_err(), "{fault}");
        board.save(&review.store.db, &project.name)?;
    }
    // A new claim must name the exact delivery even when a later
    // notification has made the root pending again.
    let mut notified = board.clone();
    notified.wake_parent(&review.context.root_id);
    notified.save(&review.store.db, &project.name)?;
    assert!(review.open(true, None).is_ok());
    for table in ["snapshot_runs", "run_environments"] {
        assert_eq!(
            review.store.db.execute(
                &format!(
                    "UPDATE {table} SET claim=json_set(claim,'$.reviews',json('{{}}')) WHERE run=?"
                ),
                [&review.run],
            )?,
            1
        );
    }
    assert!(review.open(true, None).is_err());
    review.check_state(false)
}

#[test]
fn joint_leader_review_survives_a_sibling_wake_after_open_or_confirmation() -> Result<()> {
    let _enabled = testing();
    for after_confirm in [false, true] {
        let (mut review, _manager) = delivered(true, true)?;
        let reference = review.inspect()?;
        let mut reply = review.acceptance()?;
        reply["actions"][0]["review_ref"] = reference.clone();
        if after_confirm {
            let confirm = review.preview(&reply)?;
            assert_eq!(review.confirm(confirm)?["status"], "accepted");
            review.stage(reply)?;
        }
        let (project, mut board) = active(&review.store.db, &review.context.uid)?;
        let root = board.index(&review.context.root_id)?;
        let version = board.orders[root].version;
        board.wake_parent(&review.context.root_id);
        assert!(board.orders[root].pending);
        assert_eq!(board.orders[root].version, version + 1);
        board.save(&review.store.db, &project.name)?;
        if after_confirm {
            let done = review.finish()?;
            assert!(done.get("error").is_none(), "{done}");
            review.check_state(true)?;
        } else {
            assert_eq!(review.inspect()?, reference);
            review.accept(reference)?;
        }
        let accepted_at: i64 = review.store.db.query_row(
            "SELECT review->>'version' FROM joint_member_grants WHERE run=?",
            [&review.member_run],
            |row| row.get(0),
        )?;
        assert_eq!(u64::try_from(accepted_at), Ok(version + 1));
    }
    Ok(())
}

#[test]
fn joint_leader_review_rechecks_expiry_at_open_and_final_acceptance() -> Result<()> {
    let _enabled = testing();
    let (mut review, _manager) = delivered(true, true)?;
    let until = review.context.expires_ms;
    let first = review.open(true, None)?;
    test_clock::at(until, || assert!(review.open(true, Some(first)).is_err()));
    let mut reply = review.acceptance()?;
    reply["actions"][0]["review_ref"] = review.inspect()?;
    test_clock::at(until, || assert!(review.preview(&reply).is_err()));
    let confirm = review.preview(&reply)?;
    test_clock::at(until, || assert!(review.confirm(confirm.clone()).is_err()));
    assert_eq!(review.confirm(confirm)?["status"], "accepted");
    review.stage(reply)?;
    let done = test_clock::at(until, || review.finish())?;
    assert_eq!(done["error"], unavailable().code(), "{done}");
    review.check_state(false)
}

// A reportable question and its outbox event must commit together.
// Each subsequent mailbox command opens its own transaction.
fn change_parent(
    s: &mut Store,
    c: &Context,
    change: impl FnOnce(&mut Order) -> Result<()>,
) -> Result<()> {
    let tx = s.db.transaction()?;
    let (project, mut board) = active(&tx, &c.uid)?;
    let i = board.index(&c.root_id)?;
    change(&mut board.orders[i])?;
    board.save(&tx, &project.name)?;
    tx.commit()?;
    Ok(())
}

fn question(root: &mut Order) -> Result<()> {
    assert_eq!(root.state, "WAITING");
    root.note = mint_random_hex(16)?;
    root.attach_options(&json!({"options":[]}))?;
    assert!(root.reportable_question().is_some());
    Ok(())
}

#[test]
fn joint_leader_review_checks_parent_eligibility_before_grant_and_claim() -> Result<()> {
    let _enabled = testing();
    let (mut store, c, mut request, _manager) = setup_with_leader(Some(LEADER_MODEL))?;
    let ordinary = request.clone();
    request["review_by_leader"] = json!(true);
    let receipt = local(&mut store, &request)?;
    let grant = grant_request(&request, &receipt);
    let (_, board) = active(&store.db, &c.uid)?;
    let original = &board.orders[board.index(&c.root_id)?];
    for fault in ["pending", "no_run", "write", "not_read_only", "question"] {
        if fault == "question" {
            change_parent(&mut store, &c, question)?;
            assert!(local(&mut store, &ordinary).is_ok());
        } else {
            change_parent(&mut store, &c, |root| {
                match fault {
                    "pending" => root.pending = true,
                    "no_run" => root.state = "RUNNING".into(),
                    "write" => root.write_paths.push(mint_random_hex(8)?),
                    _ => root.read_only = false,
                }
                Ok(())
            })?;
        }
        assert!(local(&mut store, &request).is_err(), "{fault}");
        assert!(local(&mut store, &grant).is_err(), "{fault}");
        assert!(!store
            .db
            .prepare("SELECT 1 FROM joint_member_grants")?
            .exists([])?);
        change_parent(&mut store, &c, |root| {
            root.clone_from(original);
            Ok(())
        })?;
    }
    assert_eq!(local(&mut store, &grant)?["state"], "granted");
    change_parent(&mut store, &c, question)?;
    let run = claim(&mut store, &c, false)?;
    assert!(access(&mut store, &run, &c.member.id, None).is_err());
    assert!(!store
        .db
        .prepare("SELECT 1 FROM joint_member_grants WHERE run IS NOT NULL")?
        .exists([])?);
    Ok(())
}

#[test]
fn joint_leader_review_checks_parent_before_disclosure_and_each_submission_phase() -> Result<()> {
    let _enabled = testing();
    for phase in ["observe", "preflight", "confirm", "finish"] {
        let (mut s, c, mut request, _manager) = setup_with_leader(Some(LEADER_MODEL))?;
        request["review_by_leader"] = json!(true);
        let (run, _, packet) = begin(&mut s, &c, &request)?;
        if phase == "observe" {
            change_parent(&mut s, &c, question)?;
            assert!(access(&mut s, &run, &c.member.id, None).is_err());
            assert!(access(&mut s, &run, &c.member.id, Some(packet)).is_err());
            assert!(s
                .db
                .prepare("SELECT 1 FROM joint_member_grants WHERE run=? AND observation IS NULL")?
                .exists([&run])?);
            continue;
        }
        let observation = access(&mut s, &run, &c.member.id, Some(packet))?;
        let reply = json!({"action":"submit","evidence":mint_random_hex(16)?,
            "passed":true,"verification_ref":observation["verification_ref"]});
        let seal = workspace_seal(&mut s, &c, &run, &reply)?;
        let observed = json!({"seal":sha256_hex(&seal.to_string()),"changed":0});
        if phase == "preflight" {
            change_parent(&mut s, &c, question)?;
            let preview = json!({"action":"preview","result":reply});
            assert!(interact(&mut s, &c, &run, preview, &observed).is_err());
        } else {
            let confirm = confirmation(&mut s, &c.member.id, &run, &reply, &observed)?;
            if phase == "finish" {
                assert_eq!(
                    interact(&mut s, &c, &run, confirm, &observed)?["status"],
                    "accepted"
                );
                capture(&mut s, &c, &run, reply, seal)?;
                change_parent(&mut s, &c, question)?;
                let done = s
                    .work_control(WorkCommand::Finish { run: run.clone() })?
                    .value;
                assert_eq!(done["error"], unavailable().code(), "{done}");
                assert!(s
                    .db
                    .prepare("SELECT 1 FROM joint_member_grants WHERE run=? AND delivery IS NULL")?
                    .exists([&run])?);
                continue;
            }
            change_parent(&mut s, &c, question)?;
            assert!(interact(&mut s, &c, &run, confirm, &observed).is_err());
        }
        assert!(s
            .work_control(WorkCommand::InteractionDecision { run })?
            .value
            .is_null());
    }
    Ok(())
}
