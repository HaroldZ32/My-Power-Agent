//! Exercise the Leader's own claim and inspection of a finished member Run.
//! Only the host observations and digest comparisons use fixture data.
use super::*;

mod lifecycle;

const LEADER_MODEL: &str = "fixture/reviewer";

struct Review {
    store: Store,
    context: Context,
    grant: Value,
    member_run: String,
    run: String,
    observation: Value,
}

fn delivered(authorize_leader: bool, matches: bool) -> Result<(Review, impl Drop)> {
    deliver(authorize_leader, matches, Start::Waiting)
}

#[derive(PartialEq)]
enum Start {
    Waiting,
    Running,
    Unsent,
}

fn deliver(authorize_leader: bool, matches: bool, start: Start) -> Result<(Review, impl Drop)> {
    let (mut s, c, mut request, manager) = setup_with_leader(Some(LEADER_MODEL))?;
    let (project, mut board) = active(&s.db, &c.uid)?;
    let root = &board.orders[board.index(&c.root_id)?];
    let child = &board.orders[board.index(&c.step_id)?];
    assert_eq!(root.state, "WAITING");
    assert!(root.run.is_none() && root.read_only);
    assert_eq!(child.state, "READY");
    assert!(child.read_only && child.integration_check.is_none() && child.write_paths.is_empty());
    if authorize_leader {
        request["review_by_leader"] = json!(true);
    }
    let prior = if start == Start::Running {
        board.wake_parent(&c.root_id);
        board.save(&s.db, &project.name)?;
        let job = s.work_control(WorkCommand::Next)?.value;
        assert_eq!(job["order_id"], c.root_id);
        assert!(job["snapshot"]["reviews"].get(&c.step_id).is_none());
        Some(job)
    } else {
        None
    };
    let (member_run, grant, mut packet) = begin(&mut s, &c, &request)?;
    if !matches {
        packet["observed_digests"][1] = json!(mint_random_hex(32)?);
    }
    let observation = access(&mut s, &member_run, &c.member.id, Some(packet))?;
    assert_eq!(observation["matches"], matches);
    assert_eq!(
        observation["checks"],
        json!([{"index":0,"matches":true},{"index":1,"matches":matches}])
    );
    let reply = json!({"action":"submit","evidence":mint_random_hex(16)?,
        "passed":matches,"verification_ref":observation["verification_ref"]});
    let seal = workspace_seal(&mut s, &c, &member_run, &reply)?;
    let observed = json!({"seal":sha256_hex(&seal.to_string()),"changed":0});
    let confirm = confirmation(&mut s, &c.member.id, &member_run, &reply, &observed)?;
    assert_eq!(
        interact(&mut s, &c, &member_run, confirm, &observed)?["status"],
        "accepted"
    );
    let text = field(&reply, "evidence")?.to_owned();
    let output = capture(&mut s, &c, &member_run, reply, seal)?;
    let done = s
        .work_control(WorkCommand::Finish {
            run: member_run.clone(),
        })?
        .value;
    assert_eq!(done["state"], "SUBMITTED", "{done}");
    assert_eq!(done["snapshot_id"], output);
    let job = if let Some(job) = prior {
        let (_, board) = active(&s.db, &c.uid)?;
        let root = &board.orders[board.index(&c.root_id)?];
        assert!(root.pending);
        assert_eq!(root.version, c.root_version + 3);
        job
    } else {
        let job = s.work_control(WorkCommand::Next)?.value;
        assert_eq!(job["snapshot"]["reviews"][&c.step_id]["run"], member_run);
        job
    };
    assert_eq!(job["project"], "review");
    assert_eq!(job["owner"], c.leader.id);
    assert_eq!(job["order_id"], c.root_id);
    // One increment for the child's wake and one for the Leader's claim.
    assert_eq!(job["order"]["version"], c.root_version + 2);
    assert!(!job.to_string().contains(&text));
    assert!(!job
        .to_string()
        .contains(field(&observation, "verification_ref")?));
    assert!(job.get("joint_review").is_none());
    let mut review = Review {
        store: s,
        context: c,
        grant,
        member_run,
        run: field(&job, "run")?.into(),
        observation,
    };
    assert!(review.open(true, None).is_err());
    if start != Start::Unsent {
        prepare_run(
            &mut review.store,
            &review.context,
            &review.run,
            LEADER_MODEL,
        )?;
    }
    review.check_state(false)?;
    Ok((review, manager))
}

impl Review {
    fn check_state(&self, accepted: bool) -> Result<()> {
        let (_, board) = active(&self.store.db, &self.context.uid)?;
        let child = &board.orders[board.index(&self.context.step_id)?];
        assert_eq!(child.state, if accepted { "ACCEPTED" } else { "SUBMITTED" });
        let (delivery, recorded): (Value, bool) = self.store.db.query_row(
            "SELECT delivery, review IS NOT NULL FROM joint_member_grants WHERE run=? AND id=?",
            params![self.member_run, field(&self.grant, "permit_id")?],
            |r| Ok((stored_json(r.get(0)?)?, r.get(1)?)),
        )?;
        assert_eq!(delivery["run"], self.member_run);
        assert_eq!(delivery["output"], json!(child.snapshot_id));
        assert_eq!(delivery["matches"], self.observation["matches"]);
        assert_eq!(
            delivery["verification_ref"],
            self.observation["verification_ref"]
        );
        assert_eq!(recorded, accepted);
        Ok(())
    }

    fn revoke(&mut self) -> Result<()> {
        let operation = revoke(&self.context, &self.grant);
        assert_eq!(local(&mut self.store, &operation)?["state"], "revoked");
        Ok(())
    }

    fn open(&mut self, direct: bool, opened: Option<Value>) -> Result<Value> {
        Ok(self
            .store
            .work_control(WorkCommand::InspectCandidate {
                run: self.run.clone(),
                actor: self.context.leader.id.clone(),
                order: Some(self.context.step_id.clone()),
                direct,
                opened,
            })?
            .value)
    }

    fn inspect(&mut self) -> Result<Value> {
        let before = self.open(true, None)?;
        assert!(before.get("review_ref").is_none());
        let opened = self.open(true, Some(before.clone()))?;
        let expected = json!({"matches":self.observation["matches"],
            "checks":self.observation["checks"]});
        assert_eq!(before["joint_review"], expected);
        assert_eq!(opened["joint_review"], expected);
        assert!(opened["evidence"].is_null());
        assert!(opened.get("joint_digest").is_none());
        assert!(!opened
            .to_string()
            .contains(field(&self.observation, "verification_ref")?));
        assert!(opened.get("_joint_open").is_none());
        assert!(tree::is_hex(field(&opened, "review_ref")?, 32));
        assert_eq!(self.open(true, Some(before))?, opened);
        Ok(opened["review_ref"].clone())
    }

    fn acceptance(&self) -> Result<Value> {
        Ok(
            json!({"action":"wait","note":mint_random_hex(16)?,"actions":[
                {"action":"accept","id":self.context.step_id,"note":mint_random_hex(16)?}
            ]}),
        )
    }

    fn seal(&mut self, reply: &Value) -> Result<Value> {
        workspace_seal(&mut self.store, &self.context, &self.run, reply)
    }

    fn preview(&mut self, reply: &Value) -> Result<Value> {
        let observed = json!({"seal":sha256_hex(&self.seal(reply)?.to_string()),"changed":0});
        confirmation(
            &mut self.store,
            &self.context.leader.id,
            &self.run,
            reply,
            &observed,
        )
    }

    fn confirm(&mut self, request: Value) -> Result<Value> {
        let seal = self.seal(&request["result"])?;
        let observed = json!({"seal":sha256_hex(&seal.to_string()),"changed":0});
        interact_as(
            &mut self.store,
            &self.context.leader.id,
            &self.run,
            request,
            &observed,
        )
    }

    fn stage(&mut self, reply: Value) -> Result<()> {
        let seal = self.seal(&reply)?;
        capture(&mut self.store, &self.context, &self.run, reply, seal)?;
        self.check_state(false)
    }

    fn finish(&mut self) -> Result<Value> {
        Ok(self
            .store
            .work_control(WorkCommand::Finish {
                run: self.run.clone(),
            })?
            .value)
    }
}

#[test]
fn joint_leader_review_requires_separate_approval_and_a_pinned_leader() -> Result<()> {
    let _enabled = testing();
    {
        let (mut s, _, mut request, _manager) = setup()?;
        assert!(local(&mut s, &request).is_ok());
        request["review_by_leader"] = json!(true);
        assert!(local(&mut s, &request).is_err());
    }
    let (mut s, c, request, _manager) = setup_with_leader(Some(LEADER_MODEL))?;
    let member = local(&mut s, &request)?;
    assert!(member.get("review_scope").is_none());
    let mut both = request.clone();
    for invalid in [Value::Null, json!(false), json!(1)] {
        both["review_by_leader"] = invalid;
        assert!(local(&mut s, &both).is_err());
    }
    both["review_by_leader"] = json!(true);
    let preview = local(&mut s, &both)?;
    assert_eq!(preview["review_by_leader"], true);
    assert_eq!(preview["runtime"]["model"], MODEL);
    assert_eq!(preview["review_scope"]["leader"], c.leader.id);
    assert_eq!(preview["review_scope"]["runtime"]["model"], LEADER_MODEL);
    assert_eq!(
        preview["review_scope"]["disclosure"],
        json!(["index", "matches"])
    );
    for key in APPROVALS {
        assert_ne!(preview[key], member[key]);
        let mut mixed = grant_request(&both, &preview);
        mixed[key] = member[key].clone();
        assert!(local(&mut s, &mixed).is_err(), "{key}");
    }
    assert!(local(&mut s, &grant_request(&request, &preview)).is_err());
    assert!(local(&mut s, &grant_request(&both, &member)).is_err());
    let (mut review, _guard) = delivered(false, true)?;
    assert!(review.open(true, None).is_err());
    let reply = review.acceptance()?;
    assert!(review.preview(&reply).is_err());
    review.check_state(false)
}

#[test]
fn joint_leader_review_requires_personal_open_and_the_exact_action_reference() -> Result<()> {
    let _enabled = testing();
    let foreign = {
        let (mut other, _manager) = delivered(true, true)?;
        other.inspect()?
    };
    let (mut review, _manager) = delivered(true, true)?;
    let mut reply = review.acceptance()?;
    // The Leader's claim already includes this exact child delivery.
    assert!(review.preview(&reply).is_err());
    assert!(review.open(false, None).is_err());
    let mut first = review.open(true, None)?;
    assert!(review.open(false, Some(first.clone())).is_err());
    first["joint_review"]["checks"][0]["matches"] = json!(false);
    assert!(review.open(true, Some(first)).is_err());
    assert!(review.preview(&reply).is_err());
    let reference = review.inspect()?;
    assert!(review.preview(&reply).is_err());
    let mut indirect = reply.clone();
    indirect["review_refs"] = json!({(review.context.step_id.clone()):reference});
    assert!(review.preview(&indirect).is_err());
    for wrong in [
        json!(mint_random_hex(16)?),
        review.observation["verification_ref"].clone(),
        foreign,
    ] {
        reply["actions"][0]["review_ref"] = wrong;
        assert!(review.preview(&reply).is_err());
    }
    reply["actions"][0]["review_ref"] = reference;
    let confirm = review.preview(&reply)?;
    let mut changed = confirm.clone();
    changed["result"]["actions"][0]
        .as_object_mut()
        .unwrap()
        .remove("review_ref");
    assert!(review.confirm(changed).is_err());
    review.check_state(false)?;
    assert_eq!(review.confirm(confirm)?["status"], "accepted");
    review.check_state(false)?;
    review.stage(reply)?;
    let done = review.finish()?;
    assert!(done.get("error").is_none(), "{done}");
    review.check_state(true)
}

#[test]
fn joint_leader_review_rechecks_revocation_through_final_acceptance() -> Result<()> {
    let _enabled = testing();
    for phase in ["open", "preview", "confirm", "finish"] {
        let (mut review, _manager) = delivered(true, true)?;
        if phase == "open" {
            let first = review.open(true, None)?;
            review.revoke()?;
            assert!(review.open(true, Some(first)).is_err());
            assert!(review.open(true, None).is_err());
            review.check_state(false)?;
            continue;
        }
        let mut reply = review.acceptance()?;
        reply["actions"][0]["review_ref"] = review.inspect()?;
        if phase == "preview" {
            review.revoke()?;
            assert!(review.preview(&reply).is_err());
            review.check_state(false)?;
            continue;
        }
        let confirm = review.preview(&reply)?;
        if phase == "confirm" {
            review.revoke()?;
            assert!(review.confirm(confirm).is_err());
        } else {
            assert_eq!(review.confirm(confirm)?["status"], "accepted");
            review.stage(reply)?;
            review.revoke()?;
            assert!(review.finish()?["error"].is_string());
        }
        review.check_state(false)?;
    }
    Ok(())
}

#[test]
fn joint_leader_review_cannot_accept_failed_checks_or_bypass_confirmation() -> Result<()> {
    let _enabled = testing();
    for case in ["unopened", "mismatch", "unconfirmed", "changed_reference"] {
        let (mut review, _manager) = delivered(true, case != "mismatch")?;
        let mut reply = review.acceptance()?;
        if case != "unopened" {
            reply["actions"][0]["review_ref"] = review.inspect()?;
        }
        if matches!(case, "unopened" | "mismatch") {
            assert!(review.preview(&reply).is_err());
        } else {
            let confirm = review.preview(&reply)?;
            if case == "changed_reference" {
                assert_eq!(review.confirm(confirm)?["status"], "accepted");
                reply["actions"][0]["review_ref"] = json!(mint_random_hex(16)?);
            }
        }
        review.stage(reply)?;
        assert!(review.finish()?["error"].is_string(), "{case}");
        review.check_state(false)?;
    }
    Ok(())
}

#[test]
fn joint_leader_review_requires_the_leaders_exact_confirmation_key() -> Result<()> {
    let _enabled = testing();
    for missing in [true, false] {
        let (mut review, _manager) = delivered(true, true)?;
        let mut reply = review.acceptance()?;
        reply["actions"][0]["review_ref"] = review.inspect()?;
        let confirm = review.preview(&reply)?;
        let mut receipt = review.confirm(confirm.clone())?;
        assert_eq!(receipt["status"], "accepted");
        assert_eq!(receipt["request_id"], confirm["request_id"]);
        review.stage(reply)?;
        if missing {
            receipt.as_object_mut().unwrap().remove("request_id");
        } else {
            receipt["request_id"] = json!(mint_random_hex(16)?);
        }
        assert_eq!(
            review.store.db.execute(
                "UPDATE work_interactions SET receipt=? WHERE run=? AND kind='confirm'",
                params![receipt.to_string(), review.run],
            )?,
            1
        );
        assert_eq!(review.finish()?["error"], unavailable().code());
        review.check_state(false)?;
    }
    Ok(())
}
