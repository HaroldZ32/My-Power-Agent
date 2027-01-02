//! The channel authenticates a local composer turn, never a proposed source.
//! A transport retry may use another call id. An edit has its own human turn
//! and immutable receipt, but keeps the original root operation forever.
use super::*;
use facts::Record;

pub(in crate::store::work) struct Input<'a> {
    pub turn: &'a Value,
    pub live: &'a Value,
    pub call: &'a str,
    pub source: Option<&'a str>,
    pub arrangements_enabled: bool,
}

// Hydration already checks the decided leaf and the original authenticated
// composer. Only a plain question can clarify intake. A plan edit, seat
// selection or dispatch-specific question belongs to its existing operation.
pub(in crate::store::work) fn can_intake(db: &Connection, t: &Value) -> Result<bool> {
    if !supported(&t["assignment_capability"]) || t["staffing_resume"].is_object() {
        return Ok(false);
    }
    if t["resume_id"].is_null() {
        return Ok(t["parent_turn"].is_null() && t["source"] == "local_human_composer");
    }
    if t["runner"] != "host" || t["trigger_kind"] != "leaf" || !t["operation_id"].is_null() {
        return Ok(false);
    }
    Ok(db.prepare("SELECT 1 FROM chat_requests q
        JOIN chat_requests root ON root.id=q.body->>'root_question_id' AND root.identity=q.identity
            AND root.turn=q.turn AND root.session=q.session AND root.kind='question'
            AND root.body->>'root_question_id'=root.id AND root.body->>'operation_id' IS NULL
        JOIN chat_calls c ON c.id=q.call_id AND c.session=q.session AND c.turn=q.body->>'call_turn'
        WHERE q.turn=?1 AND q.session=?2 AND q.identity=?3 AND root.id=?4 AND q.id=?5
         AND q.receipt->>'resume_id'=?6 AND q.kind='question' AND c.tool='chat_question'
         AND q.state='answered' AND q.decision->>'decision'='answer' AND q.body->>'operation_id' IS NULL
         AND NOT EXISTS (SELECT 1 FROM dispatch_call_items WHERE question_id=root.id)
         AND NOT EXISTS (SELECT 1 FROM chat_requests WHERE turn=q.turn AND body->>'call_turn'=?6)")?
        .exists(params![field(t,"parent_turn")?,field(t,"session")?,field(&t["to"],"identity")?,
            field(t,"root_question_id")?,field(t,"resume_decision_id")?,field(t,"request_id")?])?)
}

pub(in crate::store::work) fn consumed_answer(db: &Connection, t: &Value) -> Result<bool> {
    if t["resume_id"].is_null() || t["assignment_capability"].is_null() {
        return Ok(false);
    }
    Ok(db
        .prepare(
            "SELECT 1 FROM assignment_revisions WHERE turn=? AND authority->>'$.answer.root'=?",
        )?
        .exists(params![
            field(t, "parent_turn")?,
            field(t, "root_question_id")?
        ])?)
}

fn reject() -> Error {
    Error::Request("invalid_assignment_arguments".into())
}
fn fields(value: &Value, keys: &[&str]) -> Result<()> {
    models::check_fields(value, keys)
        .map_err(|_| Error::Request("invalid_assignment_fields".into()))
}

fn intent(value: &Value) -> Result<Intent> {
    if !value.is_string() {
        return invalid("invalid_assignment_intent");
    }
    serde_json::from_value(value.clone())
        .map_err(|_| Error::Request("invalid_assignment_intent".into()))
}

fn check_limits(limits: &Value) -> Result<action::Create> {
    fields(
        limits,
        &[
            "restrictions",
            "work_kind",
            "review",
            "route",
            "meeting_when",
            "reserve_decision",
            "delivery",
            "write_scope",
            "require_independent",
            "no_reply",
            "assignee_ref",
            "override_manager",
            "override_source",
            "after",
        ],
    )
    .map_err(|_| Error::Request("invalid_assignment_constraints".into()))?;
    let mut check = limits.clone();
    if check
        .as_object_mut()
        .unwrap()
        .remove("restrictions")
        .is_some()
    {
        field(limits, "restrictions")
            .map_err(|_| Error::Request("invalid_assignment_constraints".into()))?;
    }
    check["action"] = json!("create");
    check["outcome"] = json!("_");
    check["pending"] = json!("unbound");
    check
        .as_object_mut()
        .unwrap()
        .entry("work_kind")
        .or_insert(json!("read_only"));
    action::assignment_item(check)
}

// Validate the complete execution request, never a partial edit against a
// guessed work kind. An empty restriction cannot stand for either permission
// to edit the entire project or a request to turn a change into read-only work.
fn validate_input(db: &Connection, r: &Record) -> Result<()> {
    if r.intent != Intent::Execute || !r.constraints["work_kind"].is_string() {
        return Ok(());
    }
    let spec = check_limits(&r.constraints)?;
    spec.write_scope.validate(spec.work_kind)?;
    if let Some(extra) = r.constraints["restrictions"].as_str() {
        if r.goal.len() + 1 + extra.len() > 4096 {
            return invalid("assignment_outcome_too_long");
        }
    }
    // A structurally valid scope may still have no overlap with the ceiling
    // of an already appointed team. Never widen that ceiling to make it fit.
    if spec.work_kind == action::WorkKind::ReadOnly {
        return Ok(());
    }
    let project = &r.authority["project"];
    if let (false, Some(name), Some(grant)) = (
        r.needs_appointment,
        project["project"].as_str(),
        project["inbound"].as_array(),
    ) {
        let inbound: Vec<String> = grant
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(reject))
            .collect::<Result<_>>()?;
        let current = crate::store::work::planning::project_paths(db, name)?;
        spec.effective_scope(action::WriteLimits {
            inbound: &inbound,
            current: current.as_deref().unwrap_or(&inbound),
            parent: None,
            plan: None,
        })?;
    } else {
        spec.write_scope.check_possible_change()?;
    }
    Ok(())
}

// Preserve a durable registration from an older writer, but do not describe
// it as waiting on a manager who could never receive it. Only call for
// otherwise eligible items with no ticket, root or pending review.
pub(super) fn input_blocker(db: &Connection, r: &Record) -> Option<&'static str> {
    let error = validate_input(db, r).err()?;
    match error.code() {
        "missing_write_scope"
        | "conflicting_write_scope"
        | "read_only_goal_has_writes"
        | "invalid_write_paths"
        | "empty_write_scope"
        | "invalid_write_scope" => Some("invalid_write_scope"),
        "assignment_outcome_too_long" => Some("assignment_outcome_too_long"),
        _ => None,
    }
}

// A new handoff to an existing team must be well formed before it can
// reserve an item or open a review. The live grant is checked separately at
// reservation and again at issue. Never rewrite a requested route or person.
fn check_manager_handoff(r: &Record) -> Result<()> {
    let project = &r.authority["project"];
    if r.authority["capability"] != CAPABILITY
        || r.intent != Intent::Execute
        || r.paused
        || r.needs_appointment
        || !project["manager"].is_string()
        || r.constraints.get("override_manager").is_some()
        || r.constraints.get("override_source").is_some()
    {
        return Ok(());
    }
    if r.constraints["route"] == "leader" {
        return invalid("assignment_route_requires_override");
    }
    if !r.constraints["work_kind"].is_string() {
        return invalid("assignment_work_kind_required");
    }
    if let Some(reference) = r.constraints.get("assignee_ref") {
        if !project["candidates"]
            .as_array()
            .is_some_and(|people| people.iter().any(|p| p["assignee_ref"] == *reference))
        {
            return invalid("invalid_assignment_assignee_ref");
        }
    }
    Ok(())
}

fn patch(r: &mut Record, delta: &Value) -> Result<()> {
    if delta.get("goal").is_some() {
        r.goal = field(delta, "goal")?.to_owned();
    }
    if let Some(value) = delta.get("intent") {
        r.intent = intent(value)?;
    }
    if let Some(v) = delta.get("paused") {
        r.paused = v.as_bool().ok_or_else(reject)?;
    }
    if let Some(limits) = delta.get("constraints") {
        check_limits(limits)?;
        for (k, v) in limits.as_object().unwrap() {
            r.constraints[k] = v.clone();
        }
        check_limits(&r.constraints)?;
    }
    Ok(())
}

impl Input<'_> {
    fn origin_turn(&self) -> Result<&str> {
        field(
            self.turn,
            if self.turn["resume_id"].is_string() {
                "parent_turn"
            } else {
                "request_id"
            },
        )
    }

    fn sources(&self, delta: &Value) -> Result<Vec<SourceRef>> {
        let turn = self.origin_turn()?;
        let node = field(self.turn, "origin_node")?;
        let count = self.turn["local_sources"].as_array().map_or(0, Vec::len) as u32;
        let indices = match delta.get("source_indices") {
            Some(indices) => {
                serde_json::from_value::<Vec<u32>>(indices.clone()).map_err(|_| reject())?
            }
            None if count > 0 => return invalid("select_assignment_sources"),
            None => Vec::new(),
        };
        let mut used = BTreeSet::new();
        indices
            .into_iter()
            .map(|index| {
                if index == 0 || index > count || !used.insert(index) {
                    return Err(reject());
                }
                Ok(SourceRef {
                    origin_node: node.into(),
                    kind: SourceKind::Local,
                    locator: Locator {
                        turn: turn.into(),
                        version: 1,
                        index,
                    },
                    digest: None,
                })
            })
            .collect()
    }

    fn project(&self, db: &Connection, delta: &Value, r: &mut Record) -> Result<()> {
        // A name is a typed directory key, never extracted from a goal or message.
        // Resolve against this turn first. A live lookup by name alone could bind
        // the delegation to a replacement created after the human sent the turn.
        let target = delta.get("project_name");
        let reference = delta.get("project_ref");
        if delta.get("new_project").is_some() {
            if target.is_some() || reference.is_some() || (r.uid.is_some() && r.creation.is_none())
            {
                return conflict("assignment_project_bound");
            }
            let name = field(delta, "new_project")?;
            validate_project_name(name)?;
            r.project = Some(name.to_owned());
        }
        if target.is_some() || reference.is_some() {
            if target.is_some_and(|v| !v.is_string()) || reference.is_some_and(|v| !v.is_string()) {
                return Err(reject());
            }
            let mut entries = ["project_refs", "goal_refs"]
                .into_iter()
                .flat_map(|key| self.turn[key].as_array().into_iter().flatten())
                .filter(|p| {
                    p["goal_only"] != true
                        || dispatch_capable(&self.turn["assignment_capability"])
                            && dispatch_capable(&r.authority["capability"])
                            && self.turn["business_reads"] == true
                })
                .filter(|p| match target {
                    Some(name) => p["project"] == *name,
                    None => Some(&p["project_ref"]) == reference,
                });
            let frozen = entries
                .next()
                .ok_or_else(|| Error::Conflict("assignment_project_unavailable".into()))?;
            if entries.next().is_some() || reference.is_some_and(|v| *v != frozen["project_ref"]) {
                return conflict("assignment_project_unavailable");
            }
            let id = field(frozen, "project_ref")?;
            if r.uid.as_deref().is_some_and(|old| old != id) || r.creation.is_some() {
                return conflict("assignment_project_bound");
            }
            let name = field(frozen, "project")?;
            if !self
                .live
                .as_array()
                .is_some_and(|list| list.contains(frozen))
                || (frozen["goal_only"] != true && !secretary::report_access(db, name, id)?)
            {
                return conflict("assignment_project_unavailable");
            }
            if r.uid.is_none() {
                // Freeze the very first binding. A later project selection can
                // only use an existing team if it was already verified when
                // the assignment was accepted. A new appointment never turns
                // a staffing-dependent goal into an existing-team dispatch.
                let prior = if r.revision == 1 && r.ceiling.is_null() {
                    Some(frozen.clone())
                } else {
                    db.query_row(
                        "SELECT p.value FROM assignments a
                        JOIN personal_turns t ON t.request_id=a.origin_turn
                        JOIN json_each(t.body) refs ON refs.key IN ('project_refs','goal_refs')
                        JOIN json_each(refs.value) p
                        WHERE a.id=? AND t.identity=a.audience AND p.value->>'project_ref'=?",
                        params![r.id, id],
                        |row| stored_json(row.get(0)?),
                    )
                    .optional()?
                };
                // A later one-off reference cannot convert a previously
                // privileged project into a standing grant or hide the brief.
                if frozen["goal_only"] == true
                    && prior.as_ref().is_some_and(|p| p["goal_only"] != true)
                {
                    return conflict("assignment_project_unavailable");
                }
                r.needs_appointment = prior
                    .as_ref()
                    .is_none_or(|p| !p["leader"].is_string() || !p["appointment"].is_string());
                r.authority["project"] = prior.unwrap_or_else(|| frozen.clone());
            }
            r.uid = Some(id.to_owned());
            r.project = Some(name.to_owned());
        }
        Ok(())
    }

    fn create(&self, db: &Connection, item: i64, delta: &Value) -> Result<Record> {
        fields(
            delta,
            &[
                "item",
                "project_ref",
                "project_name",
                "new_project",
                "goal",
                "intent",
                "paused",
                "constraints",
                "source_indices",
            ],
        )?;
        let source = self.source.ok_or_else(reject)?;
        if db.prepare("SELECT 1 FROM dispatch_call_items WHERE source_id=? AND op_kind='root' AND (item=? OR protocol!=3)")?
            .exists(params![source,item])?{return conflict("assignment_item_reserved")}
        let mut r = Record {
            id: mint_random_hex(16)?,
            revision: 1,
            operation: mint_random_hex(16)?,
            audience: field(&self.turn["to"], "identity")?.into(),
            uid: None,
            project: None,
            creation: None,
            created: None,
            goal: field(delta, "goal")?.into(),
            intent: intent(&delta["intent"])?,
            constraints: json!({}),
            sources: self.sources(delta)?,
            reviews: vec![],
            authority: json!({"session":self.turn["session"],"office":self.turn["assignment_office"],
                "capability":self.turn["assignment_capability"]}),
            ceiling: Value::Null,
            needs_appointment: true,
            withdrawn: false,
            paused: false,
            order: None,
            dispatch: None,
        };
        patch(&mut r, delta)?;
        self.project(db, delta, &mut r)?;
        check_manager_handoff(&r)?;
        if self.turn["assignment_direct_format"] == crate::secretary::ASSIGNMENT_DIRECT_FORMAT
            && self.turn["resume_id"].is_null()
            && self.turn["parent_turn"].is_null()
        {
            r.authority["assignment_direct_format"] = self.turn["assignment_direct_format"].clone();
        }
        if r.intent == Intent::Execute
            && r.needs_appointment
            && self.turn["appointment_consent_format"]
                == crate::secretary::APPOINTMENT_CONSENT_FORMAT
        {
            r.authority["appointment_consent_format"] =
                self.turn["appointment_consent_format"].clone();
        }
        Ok(r)
    }

    fn store(&self, db: &Connection, r: &Record, item: i64) -> Result<()> {
        let source = self.source.ok_or_else(reject)?;
        db.execute("INSERT INTO assignments(id,source_id,item,operation_id,issuer,device,audience,origin_turn,
            needs_appointment,authority,revision,bound_uid,created_ms) VALUES(?,?,?,?,'0','local',?,?,?,?,1,?,?)",
            params![r.id,source,item,r.operation,r.audience,self.origin_turn()?,
                r.needs_appointment,r.ceiling.to_string(),r.uid,now_ms()])?;
        db.execute("INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,assignment_ref)
            VALUES(?,3,'root',?,?,?)",params![source,item,r.operation,r.id])?;
        Ok(())
    }

    fn edit(&self, db: &Connection, args: &Value, withdraw: bool) -> Result<Record> {
        let id = field(args, "assignment_ref")?;
        let rev = args["expected_revision"].as_i64().ok_or_else(reject)?;
        let mut r = facts::load(db, id)?;
        if !r.visible(db, field(&self.turn["to"], "identity")?)? {
            return not_found("assignment_not_found");
        }
        if r.revision != rev || r.withdrawn {
            return conflict("assignment_revision_changed");
        }
        if r.order.is_some() {
            return Ok(r);
        }
        if db.prepare("SELECT 1 FROM dispatch_actions d JOIN assignments a ON a.source_id=d.source AND a.item=d.slot+1 WHERE a.id=? AND d.action='root'")?.exists([id])? || r.dispatch
            .as_deref()
            .is_some_and(|s| s=="unknown" || (!dispatch_capable(&r.ceiling["capability"]) && !matches!(s,"unsent"|"cancelled")))
        {
            return conflict("assignment_reconcile_required");
        }
        if !view::shown(db, self.turn, id, rev)? {
            return conflict("assignment_reference_required");
        }
        if withdraw {
            fields(args, &["item", "assignment_ref", "expected_revision"])?;
        } else {
            fields(
                args,
                &["item", "assignment_ref", "expected_revision", "changes"],
            )?;
            let delta = &args["changes"];
            fields(
                delta,
                &[
                    "project_ref",
                    "project_name",
                    "new_project",
                    "goal",
                    "intent",
                    "paused",
                    "constraints",
                    "source_indices",
                    "replace_sources",
                ],
            )?;
            if delta.as_object().unwrap().is_empty() {
                return Err(reject());
            }
            // A later turn must expressly request any manager bypass again.
            // Keeping a leader preference alone cannot transfer the prior grant.
            for k in ["override_manager", "override_source"] {
                r.constraints.as_object_mut().ok_or_else(reject)?.remove(k);
            }
            patch(&mut r, delta)?;
            self.project(db, delta, &mut r)?;
            if let Some(mode) = delta.get("replace_sources") {
                if mode.as_bool().ok_or_else(reject)? {
                    if delta.get("source_indices").is_none() {
                        return invalid("select_assignment_sources");
                    }
                    r.sources.clear();
                }
            }
            // The same human turn may also carry material for other goals.
            // An omitted field never changes this assignment's selection.
            if delta.get("source_indices").is_some() {
                for source in self.sources(delta)? {
                    if !r.sources.iter().any(|old| {
                        old.kind == source.kind
                            && old.origin_node == source.origin_node
                            && old.locator == source.locator
                    }) {
                        r.sources.push(source);
                    }
                }
            }
            r.authority["session"] = self.turn["session"].clone();
            // Revisions cannot enable an effect on a historic intake.
        }
        if r.dispatch.is_some() && dispatch_capable(&r.ceiling["capability"]) {
            issuance::retire(db, &r)?;
        }
        r.withdrawn = withdraw;
        r.revision += 1;
        Ok(r)
    }

    fn command(&self, db: &Connection, kind: &str, args: &Value) -> Result<Value> {
        let key = self.origin_turn()?;
        let item = args["item"]
            .as_i64()
            .filter(|i| *i > 0)
            .ok_or_else(|| Error::Request("invalid_assignment_item".into()))?;
        let digest = sha256_hex(&args.to_string());
        if let Some((id, op, revision, old, answer, intent, target)) = db
            .query_row(
                "SELECT a.id,a.operation_id,r.revision,r.digest,r.authority->>'$.answer.resume',r.intent,
                    CASE WHEN r.project_uid=a.bound_uid THEN r.project END FROM assignment_revisions r
             JOIN assignments a ON a.id=r.assignment_id WHERE r.turn=? AND r.kind=? AND r.item=?",
                params![key, kind, item],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,row.get::<_,Option<String>>(4)?,row.get::<_,String>(5)?,
                        row.get::<_,Option<String>>(6)?,
                    ))
                },
            )
            .optional()?
        {
            if answer.as_deref()!=self.turn["resume_id"].as_str(){return conflict("assignment_item_reserved")}
            if old != digest {
                return conflict("assignment_item_changed");
            }
            let stored=facts::load(db,&id)?;
            if !stored.visible(db, field(&self.turn["to"], "identity")?)? {
                return not_found("assignment_not_found");
            }
            let mut reply = receipt(&stored, &op, revision, item, kind, json!(intent), target.as_deref());
            if revision == stored.revision && !stored.reviews.is_empty() {
                if let Some(review) = issuance::pending_review(db, &stored)? {
                    reply["review"] = review;
                }
            }
            return Ok(reply);
        }
        if consumed_answer(db, self.turn)? {
            return conflict("resume_already_consumed");
        }
        // Only a new proposal to the appointed manager can be recorded
        // together with its exact local review. Editing or withdrawing an
        // existing assignment could already retire another live attempt.
        let disclosed = self.turn["review_required"] == true;
        if disclosed
            != self.turn["review_sources"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
            || disclosed && (kind != "create" || self.turn["assignment_capability"] != CAPABILITY)
        {
            return conflict("review_required");
        }
        let mut r = if kind == "create" {
            self.create(db, item, args)?
        } else {
            self.edit(db, args, kind == "withdraw")?
        };
        if let Some(order) = &r.order {
            return Ok(
                json!({"state":"already_issued","assignment_ref":r.id,"revision":r.revision,
                "operation_id":r.operation,"order_id":order,"item":item}),
            );
        }
        if kind != "withdraw" {
            approval::check_input(self.turn, &r)?;
            validate_input(db, &r)?;
        }
        for source in self.turn["review_sources"].as_array().into_iter().flatten() {
            if !r.reviews.contains(source) {
                r.reviews.push(source.clone());
            }
        }
        if r.sources.len() > 64 || r.constraints.to_string().len() + r.goal.len() > 8192 {
            return invalid("assignment_too_large");
        }
        // Keep the authenticated composer as the revision key. The actual
        // continuation call belongs to a different turn in chat_calls.
        let call_id = if let Some(resume) = self.turn["resume_id"].as_str() {
            r.authority["answer"] = json!({"resume":resume,"root":self.turn["root_question_id"],
                 "question":self.turn["resume_decision_id"],"call":self.call});
            None
        } else {
            if let Some(obj) = r.authority.as_object_mut() {
                obj.remove("answer");
            }
            Some(self.call)
        };
        if dispatch_capable(&r.authority["capability"]) {
            r.authority["disclosures"] = self.turn["review_sources"].clone();
        }
        if r.revision == 1 {
            r.ceiling=r.authority.clone();
            self.store(db, &r, item)?;
        } else if db.execute("UPDATE assignments SET revision=revision+1,bound_uid=?,needs_appointment=?,withdrawn_ms=?
            WHERE id=? AND revision=? AND withdrawn_ms IS NULL
             AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=assignments.source_id AND o.slot=assignments.item-1)",
            params![r.uid,r.needs_appointment,r.withdrawn.then(now_ms),r.id,r.revision-1])? != 1 {
            return conflict("assignment_revision_changed");
        }
        db.execute("INSERT INTO assignment_revisions(assignment_id,revision,kind,turn,item,call_id,digest,
            origin_node,intent,project,project_uid,goal,constraints_json,sources,review_refs,authority,manager_epoch,paused,created_ms)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![r.id,r.revision,kind,key,item,call_id,digest,field(self.turn,"origin_node")?,
                json!(r.intent).as_str(),r.project,r.uid,r.goal,r.constraints.to_string(),json!(r.sources).to_string(),
                json!(r.reviews).to_string(),r.authority.to_string(),r.authority["office"]["epoch"].as_i64(),r.paused,now_ms()])?;
        if r.revision > 1 {
            planning::revised(db, &r)?;
        }
        if !outbox::register(db, &r.id)? {
            return conflict("assignment_registration_failed");
        }
        let target = r.uid.as_ref().and(r.project.as_deref());
        let mut reply = receipt(
            &r,
            &r.operation,
            r.revision,
            item,
            kind,
            json!(r.intent),
            target,
        );
        if disclosed {
            // An unavailable route or a failed card write rolls the entire
            // tool call back, including every earlier item in this batch.
            reply["review"] = issuance::review_intake(db, &r)?;
        }
        Ok(reply)
    }
}

fn receipt(
    r: &Record,
    op: &str,
    revision: i64,
    item: i64,
    kind: &str,
    intent: Value,
    target: Option<&str>,
) -> Value {
    let state = match kind {
        "withdraw" => "withdrawn",
        "revise" => "revised",
        _ => "registered",
    };
    let mut reply = json!({"state":state,"assignment_ref":r.id,"operation_id":op,"revision":revision,"item":item});
    // A replay of a previous revision must not borrow a later revision's target.
    if let Some(name) = target.filter(|_| kind != "withdraw" && r.creation.is_none()) {
        reply["project_name"] = json!(name);
    }
    // The planning role describes this revision's policy, never a current seat or acceptance.
    if kind != "withdraw" {
        if intent == "staff" {
            reply["staffing_planner_role"] = json!("general_manager");
        }
        reply["intent"] = intent;
    }
    if r.revision == revision
        && r.ceiling["capability"] == CAPABILITY
        && r.uid.is_none()
        && r.creation.is_none()
        && !r.withdrawn
        && !r.paused
        && r.intent != Intent::Record
        && r.order.is_none()
    {
        if let Some(project) = &r.project {
            reply["next"] = json!({"tool":"chat_project","action":"create","project":project,
                "assignment_ref":r.id,"expected_revision":revision,"approval_required":true});
        } else {
            reply["blocked"] = json!(Block::ProjectRequired);
            reply["next"] = json!({"tool":"assignment_revise","assignment_ref":r.id,
                "expected_revision":revision,"clarify_if_missing":"chat_question"});
        }
    }
    reply
}

pub(in crate::store::work) fn execute(
    tx: &Transaction<'_>,
    input: Input<'_>,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    if input.turn["origin_node"] != origin(tx)? {
        return conflict("assignment_source_unavailable");
    }
    let kind = match tool {
        "assignment_create" => "create",
        "assignment_revise" => "revise",
        "assignment_withdraw" => "withdraw",
        _ => return invalid("invalid_assignment_action"),
    };
    let grouped = if kind == "create" {
        coordinated::intake(tx, &input, args)?
    } else {
        None
    };
    tx.execute("INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms) VALUES(?,?,?,?,'',?,?,?)",
        params![input.call,field(input.turn,"session")?,field(input.turn,"request_id")?,tool,
            args.to_string(),json!({"state":"accepting"}).to_string(),now_ms()])?;
    if kind == "revise" {
        supplement::check_item(tx, &input, args)?;
        if args["changes"].get("request_execution").is_some() {
            return supplement::propose(tx, &input, args);
        }
    }
    if kind == "create" && args.get("items").is_some() {
        if !input.turn["resume_id"].is_null() {
            return conflict("resume_requires_bound_item");
        }
        fields(args, &["items", "arrangement"])
            .map_err(|_| Error::Request("invalid_assignment_batch".into()))?;
        let batch = args["items"]
            .as_array()
            .filter(|b| (1..=16).contains(&b.len()))
            .ok_or_else(|| Error::Request("invalid_assignment_batch".into()))?;
        let mut seen = BTreeSet::new();
        let mut replies = Vec::new();
        for entry in batch {
            if !seen.insert(entry["item"].as_i64()) {
                return invalid("duplicate_assignment_item");
            }
            replies.push(input.command(tx, kind, entry)?);
        }
        if batch.iter().any(|v| v["constraints"]["after"].is_array()) {
            approval::graph(tx, &replies[0])?;
        }
        let mut result = json!({"state":"registered","items":replies});
        if let Some(group) = grouped {
            result["arrangement"] = match group {
                coordinated::Registration::Replay(receipt) => receipt,
                coordinated::Registration::New => {
                    coordinated::save(tx, &input, input.call, &args["arrangement"], &replies)?
                }
            };
        }
        Ok(result)
    } else {
        let reply = input.command(tx, kind, args)?;
        if args["constraints"]["after"].is_array()
            || args["changes"]["constraints"]["after"].is_array()
        {
            approval::graph(tx, &reply)?;
        }
        Ok(reply)
    }
}
