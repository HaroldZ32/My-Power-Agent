use super::*;

fn manager(db: &Connection, uid: &str, project: &str) -> Result<Option<Appointment>> {
    let m = director::appointment(db)?;
    let policy = &m["policy"];
    let until = policy["expires_ms"].as_i64();
    let Some(agent) = m["agent"].as_str().filter(|_| {
        director::authority::in_term(policy, now_ms())
            && policy["projects"][project] == uid
            && policy["level"].as_i64().is_some_and(|level| level > 0)
    }) else {
        return Ok(None);
    };
    Ok(Some(Appointment {
        agent: agent.into(),
        epoch: m["epoch"].as_i64().unwrap(),
        expires_ms: until,
    }))
}

fn assignment(db: &Connection, uid: &str, b: &Board, id: &str) -> Result<String> {
    if !b.enabled {
        return resident::appointment(db, uid, id);
    }
    Ok(b.appointments
        .get(id)
        .cloned()
        .unwrap_or_else(|| sha256_hex(&format!("legacy:{uid}:{id}"))))
}

pub(super) fn names(r: &Value, key: &str) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    if let Some(v) = r.get(key) {
        let rows = v
            .as_array()
            .ok_or_else(|| Error::Request("invalid_meeting_list".into()))?;
        for id in rows {
            if !ids.insert(name(Some(id), "invalid_participant")?.to_owned()) {
                return invalid("duplicate_meeting_entry");
            }
        }
    }
    Ok(ids)
}

fn can_discuss(order: &Order, goal: &str) -> bool {
    !matches!(order.state.as_str(), "ACCEPTED" | "CANCELLED")
        && (order.state != "SUBMITTED" || order.id == goal && order.meeting_after)
}

impl Meeting {
    pub(super) fn valid_authority(&self, db: &Connection, b: &Board) -> Result<bool> {
        if self.resident == b.enabled || b.leader.as_ref() != Some(&self.leader) {
            return Ok(false);
        }
        if let Some(m) = &self.manager {
            if manager(db, &self.instance, &self.project)?.as_ref() != Some(m)
                || self.coordination && director::appointment(db)?["policy"]["level"] != 2
            {
                return Ok(false);
            }
        }
        for c in &self.cells {
            if c.role != "manager"
                && (!b.seats.contains_key(&c.agent)
                    || c.appointment != assignment(db, &self.instance, b, &c.agent)?)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(super) fn targets_match(&self, b: &Board) -> bool {
        self.targets.iter().all(|(id, prior)| {
            b.orders.iter().any(|o| {
                o.id == *id
                    && o.state != "CANCELLED"
                    && o.meeting_waits.contains(&self.id)
                    && requirement(o) == *prior
            })
        })
    }
    pub(super) fn new(
        db: &Connection,
        p: &ProjectRecord,
        b: &Board,
        actor: &str,
        r: &Value,
        previous: Option<&Meeting>,
    ) -> Result<Self> {
        if p.status != "active" || migration_pending(db, &p.name)? {
            return conflict("requires_active_work_project");
        }
        if issue::cyclic(db, p, b)? {
            return conflict("circular_wait");
        }
        let uid = knowledge::uid(db, &p.name)?;
        let policy = Policy::get(db, &uid)?;
        if !policy.enabled {
            return conflict("new_meetings_disabled");
        }
        let leader = b
            .leader
            .as_ref()
            .ok_or_else(|| Error::Conflict("missing_leader".into()))?;
        if actor != "0" && actor != leader {
            return invalid("only_leader_can_open");
        }
        let goal = field(r, "goal")?;
        let root = &b.orders[b.index(goal)?];
        if root.parent.is_some()
            || root.owner != *leader
            || root.verifying.is_some()
            || root.resolution.is_some()
            || root.integration_check.is_some()
        {
            return invalid("invalid_meeting_goal");
        }
        let mut affected = names(r, "affected")?;
        affected.insert(goal.to_owned());
        let mut targets = BTreeMap::new();
        for id in affected {
            let o = &b.orders[b.index(&id)?];
            if (id != goal && o.parent.as_deref() != Some(goal))
                || !can_discuss(o, goal)
                || o.resolution.is_some()
                || o.integration_check.is_some()
                || o.verifying.is_some()
            {
                return invalid("invalid_meeting_target");
            }
            targets.insert(id, requirement(o));
        }
        let topic = label(r, "topic", 512)?;
        let text = label(r, "question", 2048)?;
        let impact = label(r, "impact", 1536)?;
        let options = questions::options(r)?;
        let mut participants = if r.get("participants").is_none() {
            b.seats.keys().cloned().collect::<BTreeSet<_>>()
        } else {
            names(r, "participants")?
        };
        participants.insert(leader.clone());
        let kind = r.get("kind").map_or(Some("requirement"), Value::as_str);
        let coordination = kind == Some("coordination");
        if !matches!(
            kind,
            Some("technical" | "coordination" | "reserved" | "requirement")
        ) {
            return invalid("invalid_meeting_kind");
        }
        // Scope and service are consulted only when the meeting actually
        // requests this participant. A local discussion needs neither.
        let manager = if coordination || flag(r, "include_manager")? {
            if !b.enabled {
                return conflict("manager_not_resident");
            }
            let person = manager(db, &uid, &p.name)?
                .ok_or_else(|| Error::Conflict("manager_not_authorized".into()))?;
            if coordination && director::appointment(db)?["policy"]["level"] != 2 {
                return conflict("manager_not_authorized");
            }
            Some(person)
        } else {
            None
        };
        let mut cells = vec![];
        let id = format!("RM-{}", mint_random_hex(16)?);
        for agent in participants {
            if !b.seats.contains_key(&agent) {
                return invalid("agent_not_in_project");
            }
            let role = if &agent == leader { "leader" } else { "member" };
            cells.push(Cell::new(
                &id,
                1,
                &agent,
                role,
                assignment(db, &uid, b, &agent)?,
            ));
        }
        if let Some(m) = &manager {
            if cells.iter().any(|c| c.agent == m.agent) {
                return conflict("manager_requires_free_agent");
            }
            cells.push(Cell::new(
                &id,
                1,
                &m.agent,
                "manager",
                format!("epoch:{}", m.epoch),
            ));
        }
        if cells.len() < 2 {
            return invalid("invalid_meeting_roster");
        }
        if kind == Some("reserved") && actor != "0" && !root.meeting_decision {
            return invalid("requires_user");
        }
        let reserved = kind == Some("reserved") || root.meeting_decision;
        let deadline_ms = match r.get("deadline_ms") {
            Some(value) if actor == "0" => Some(
                value
                    .as_i64()
                    .filter(|t| *t > now_ms())
                    .ok_or_else(|| Error::Request("invalid_meeting_deadline".into()))?,
            ),
            Some(_) => return invalid("requires_user"),
            None => previous.and_then(|m| m.deadline_ms),
        };
        let question = Question {
            question_id: format!("Q-{}", mint_random_hex(10)?),
            revision: 1,
            text: text.clone(),
            options,
            impact,
            required: reserved,
            legacy_review: false,
            invitation: None,
            decision: None,
        };
        let now = now_ms();
        let mut display_names = BTreeMap::new();
        let mut lookup =
            db.prepare_cached("SELECT display_name FROM person_profiles WHERE agent=?")?;
        for cell in &cells {
            let display: String = lookup.query_row([&cell.agent], |r| r.get(0))?;
            display_names.insert(cell.agent.clone(), display);
        }
        Ok(Self {
            resident: !b.enabled,
            display_names,
            id,
            instance: uid,
            project: p.name.clone(),
            goal: goal.into(),
            leader: leader.clone(),
            topic,
            initiator: actor.into(),
            previous: previous.map(|m| m.id.clone()),
            targets,
            manager,
            cells,
            phase: Preparing,
            round: 1,
            focus: text,
            focus_agent: None,
            previous_sources: vec![],
            coordination,
            recovery_due: BTreeMap::new(),
            unconfirmed: BTreeSet::new(),
            proposal: None,
            deadline_ms,
            policy,
            question,
            reserved,
            material: 1,
            revision: 0,
            inputs: vec![],
            draft: None,
            review: None,
            stopped: None,
            cancelled_for: None,
            redirect: None,
            minutes: None,
            created_ms: now,
            updated_ms: now,
        })
    }

    pub(super) fn preview(
        &self,
        db: &Connection,
        b: &Board,
        installed: Option<&[&str]>,
    ) -> Result<Value> {
        let describe = |agent: &str, role: &str, result: Result<Seat>| -> Result<Value> {
            let (seat, error) = match result {
                Ok(s) => {
                    let unavailable = installed
                        .filter(|h| !h.contains(&s.harness.as_str()))
                        .map(|_| "harness_unavailable".into());
                    (Some(s), unavailable)
                }
                Err(e @ Error::Storage(_)) => return Err(e),
                Err(e) => (None, Some(e.code().to_owned())),
            };
            let catalog_revision = seat
                .as_ref()
                .and_then(|s| s.profile.as_ref())
                .map(|binding| binding.latest(db))
                .transpose()?;
            Ok(
                json!({"agent":agent,"role":role,"runtime":seat,"catalog_revision":catalog_revision,
                "unavailable":error,"restricted":true,"requires":"multiplexed_whoami"}),
            )
        };
        let mut roster = Vec::new();
        for c in &self.cells {
            if self.resident {
                roster.push(
                    json!({"agent":c.agent,"role":c.role,"appointment":c.appointment,
                    "requires":"resident_inbox","restricted":true}),
                );
                continue;
            }
            let result = if c.role == "manager" {
                roles::service_seat(db, "manager").map(|(_, s)| s)
            } else if let Some(seat) = b.seats.get(&c.agent).cloned() {
                seat.available(db).map(|_| seat)
            } else {
                Err(Error::NotFound("seat_removed".into()))
            };
            let mut entry = describe(&c.agent, &c.role, result)?;
            entry["appointment"] = json!(c.appointment);
            roster.push(entry);
        }
        let mut result = json!({"expected_instance":self.instance,"version":b.version,"goal":self.goal,"targets":self.targets,
            "leader":self.leader,"manager":self.manager,"topic":self.topic,"question":self.question.text,
            "impact":self.question.impact,"options":self.question.options,"reserved":self.reserved,
            "participants":roster,"policy":self.policy,"decision_owner":self.chair(),
            "coordination":self.coordination,"deadline_ms":self.deadline_ms});
        let missing:Vec<_>=roster.iter().filter(|v|v["unavailable"].is_string())
            .map(|v|json!({"agent":v["agent"],"role":v["role"],"unavailable":v["unavailable"],
                "action":if v["role"]=="manager" {"configure_manager_service"} else {"configure_project_seat"}}))
            .collect();
        result["can_open"] = json!(missing.is_empty());
        result["missing_runtime"] = json!(missing);
        if self.resident {
            result["summarizer"] = json!({"kind":"recorded_opinions"});
        } else {
            let summary = describe(
                &secretary_id(db)?,
                "secretary",
                roles::service_seat(db, "secretary").map(|(_, s)| s),
            )?;
            if summary["unavailable"].is_null() {
                result["summarizer"] = summary;
            }
        }
        result["preview"] = json!(sha256_hex(&result.to_string()));
        Ok(result)
    }

    // A hold or a decision changes the order revision, but it does not edit
    // the submitted snapshot. Never refresh an already stale proof. The
    // promotion transaction still independently verifies the sealed runs.
    pub(super) fn advance_target(
        &self,
        db: &Connection,
        b: &mut Board,
        index: usize,
    ) -> Result<()> {
        let order = &b.orders[index];
        let submitted = order.id == self.goal
            && order.meeting_after
            && order.state == "SUBMITTED"
            && order.integration.as_ref().is_some_and(|g| {
                g["kind"] == "goal"
                    && g["state"] == "ready"
                    && g["submission_version"] == order.version
            });
        let current = if submitted {
            match composition::check_input(db, &self.instance, b, order) {
                Ok(()) => true,
                Err(Error::Conflict(_)) => false,
                Err(err) => return Err(err),
            }
        } else {
            false
        };
        let order = &mut b.orders[index];
        order.version += 1;
        if let Some(group) = order.integration.as_mut().filter(|_| current) {
            group["submission_version"] = json!(order.version);
        }
        Ok(())
    }

    pub(super) fn open(&mut self, db: &Connection, b: &mut Board) -> Result<()> {
        if self.preview(db, b, None)?["can_open"] != true {
            return conflict("meeting_participant_unavailable");
        }
        for id in self.targets.keys() {
            let idx = b.index(id)?;
            let o = &mut b.orders[idx];
            o.meeting_waits.insert(self.id.clone());
            if self.resident && o.state == "RUNNING" {
                o.state = "READY".into();
                o.pending = false;
            }
            if o.run.is_none() {
                self.advance_target(db, b, idx)?;
            }
        }
        self.save(db)?;
        self.event(db,&self.initiator,"opened",&json!({"topic":self.topic,"targets":self.targets,"cells":self.cells,
            "manager":self.manager,"previous":self.previous,"question":self.question,"policy":self.policy,"proposal":self.proposal,"decision_owner":self.chair()}))?;
        if self.question.required {
            self.invite(db)?;
        }
        self.save(db)
    }

    pub(super) fn cancel(
        &mut self,
        db: &Connection,
        b: &mut Board,
        reason: &str,
        withdraw: bool,
    ) -> Result<()> {
        if self.terminal() {
            return conflict("meeting_closed");
        }
        self.phase = Cancelled;
        self.cancelled_for = Some(reason.into());
        self.stopped = None;
        self.question.revision += 1;
        self.material += 1;
        self.event(
            db,
            "system",
            "cancelled",
            &json!({"reason":reason,"withdrawn":withdraw}),
        )?;
        if withdraw {
            for o in &mut b.orders {
                if o.meeting_waits.remove(&self.id) {
                    o.version += 1;
                }
            }
        }
        self.retire_invitation(db, if withdraw { "cancelled" } else { "review" })?;
        self.save(db)
    }

    pub(super) fn reopen(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        b: &mut Board,
        r: &Value,
        reason: &str,
        installed: Option<&[&str]>,
    ) -> Result<Value> {
        if !self.unconfirmed.is_empty() {
            return conflict("meeting_receipt_check_required");
        }
        if self.redirect.is_some()
            || self.phase == Closed
            || self.minutes.is_some()
            || matches!(
                self.cancelled_for.as_deref(),
                Some("goal_cancelled" | "project_deleted")
            )
        {
            return conflict("meeting_closed");
        }
        let current = b.leader.as_deref().unwrap_or_default();
        let mut people = self
            .cells
            .iter()
            .filter(|c| c.role != "manager" && b.seats.contains_key(&c.agent))
            .map(|c| c.agent.clone())
            .collect::<BTreeSet<_>>();
        people.insert(current.to_owned());
        let mut spec = json!({"goal":self.goal,"topic":self.topic,"question":self.question.text,
            "options":self.question.options,"impact":self.question.impact,"participants":people,
            "include_manager": self.manager.is_some() && manager(db,&self.instance,&self.project)?.is_some(),
            "kind": if self.coordination {"coordination"}else if self.reserved {"reserved"}else {"requirement"},
            "affected":self.targets.keys().filter(|id|b.orders.iter().any(|o|&o.id==*id&&o.state!="CANCELLED")).collect::<Vec<_>>()});
        for key in [
            "topic",
            "question",
            "impact",
            "options",
            "participants",
            "kind",
            "deadline_ms",
            "include_manager",
        ] {
            if let Some(v) = r.get(key) {
                spec[key] = v.clone();
            }
        }
        let mut next = Self::new(db, p, b, "0", &spec, Some(self))?;
        if self.reserved || self.question.required {
            next.question.required = true;
            next.question.legacy_review = self.question.legacy_review
                && r["kind"] != "reserved"
                && !b.orders[b.index(&self.goal)?].meeting_decision;
            next.reserved = true;
        }
        next.proposal = self.proposal.clone();
        // Reconciliation must not retire the old invitation or change locks
        // until the replacement has an executable roster.
        if next.preview(db, b, installed)?["can_open"] != true {
            return conflict("meeting_participant_unavailable");
        }
        if reason != "reopened_by_user" {
            next.initiator = "system".into();
        }
        if !self.terminal() {
            self.cancel(db, b, reason, false)?;
        }
        for o in &mut b.orders {
            o.meeting_waits.remove(&self.id);
        }
        self.redirect = Some(next.id.clone());
        self.retire_invitation(db, "cancelled")?;
        self.event(db, "system", "replaced", &json!({"meeting_id":next.id}))?;
        self.save(db)?;
        next.open(db, b)?;
        Ok(next.card())
    }
}

impl Cell {
    fn new(meeting: &str, round: u32, agent: &str, role: &str, appointment: String) -> Self {
        Self {
            id: format!("MC-{meeting}-{round}-{agent}"),
            agent: agent.into(),
            role: role.into(),
            appointment,
            ready: None,
            opinion: None,
            failed: None,
        }
    }
}

pub(in crate::store::work) fn reconcile(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
) -> Result<bool> {
    let uid = knowledge::uid(db, &p.name)?;
    let mut changed = false;
    // Cancel-without-replacement holds still belong to the source goal.
    // Explicitly withdrawing that goal retires the unresolved matter too.
    let retired = b
        .orders
        .iter()
        .filter(|o| o.parent.is_none() && o.state == "CANCELLED")
        .flat_map(|o| o.meeting_waits.iter().cloned())
        .collect::<BTreeSet<_>>();
    for id in retired {
        let mut prior = Meeting::load(db, &uid, &id)?;
        if prior.phase == Cancelled {
            for o in &mut b.orders {
                if o.meeting_waits.remove(&id) {
                    o.version += 1;
                }
            }
            prior.event(db, "system", "withdrawn", &json!({"goal":prior.goal}))?;
            prior.cancelled_for = Some("goal_cancelled".into());
            prior.retire_invitation(db, "cancelled")?;
            prior.save(db)?;
            changed = true;
        }
    }
    for id in open_ids(db, &uid)? {
        let mut m = Meeting::load(db, &uid, &id)?;
        if matches!(p.status.as_str(), "aborted" | "deleted")
            || b.orders
                .iter()
                .any(|o| o.id == m.goal && o.state == "CANCELLED")
        {
            m.cancel(db, b, "goal_cancelled", true)?;
        } else if !m.valid_authority(db, b)? || !m.targets_match(b) {
            let reason = if !m.valid_authority(db, b)? {
                "appointment_changed"
            } else {
                "requirement_changed"
            };
            // Preserve the original hold if even a replacement roster cannot
            // be formed (one seat, paused project or meetings switched off).
            if p.status == "active"
                && b.seats.len() >= 2
                && Policy::get(db, &uid)?.enabled
                && b.orders
                    .iter()
                    .any(|o| o.id == m.goal && can_discuss(o, &m.goal))
            {
                let mut names = m
                    .cells
                    .iter()
                    .filter(|c| c.role != "manager" && b.seats.contains_key(&c.agent))
                    .map(|c| c.agent.clone())
                    .collect::<BTreeSet<_>>();
                if let Some(leader) = &b.leader {
                    names.insert(leader.clone());
                }
                if names.len() >= 2 {
                    match m.reopen(db, p, b, &json!({"participants":names}), reason, None) {
                        Ok(_) => {
                            changed = true;
                            continue;
                        }
                        Err(Error::Conflict(code))
                            if matches!(
                                code.as_str(),
                                "meeting_participant_unavailable"
                                    | "manager_not_authorized"
                                    | "meeting_receipt_check_required"
                            ) => {}
                        Err(err) => return Err(err),
                    }
                }
            }
            m.cancel(db, b, reason, false)?;
            m.unresolved(db, b)?;
        } else if (!m.question.required || m.question.legacy_review)
            && b.orders[b.index(&m.goal)?].meeting_decision
        {
            // The user can reserve the decision during an existing round,
            // even while its chair is reviewing the unchanged requirements.
            // Keep this roster and evidence. The chair must now cite a user
            // answer before closing, including for a reply already in flight.
            m.reserved = true;
            m.question.legacy_review = false;
            if m.resident {
                m.material += 1;
            }
            m.invite(db)?;
            m.save(db)?;
        } else {
            continue;
        }
        changed = true;
    }
    Ok(changed)
}

pub(in crate::store::work) fn manager_changed(db: &Connection) -> Result<Vec<StoreEvent>> {
    let mut st=db.prepare("SELECT DISTINCT i.project FROM requirement_meetings m JOIN project_instances i ON i.uid=m.uid
        WHERE m.phase NOT IN ('CANCELLED','CLOSED') AND json_type(m.body,'$.manager')='object'")?;
    let projects = st
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let mut events = Vec::new();
    for name in projects {
        let Some(p) = Store::query_project(db, &name)? else {
            continue;
        };
        let mut board = Board::load(db, &p)?;
        if reconcile(db, &p, &mut board)? {
            board.version += 1;
            board.save(db, &name)?;
            events.extend(super::notify(&name, Value::Null).events);
        }
    }
    Ok(events)
}
