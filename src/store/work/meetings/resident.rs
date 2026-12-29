//! A notice is a reference to one live, frozen seat. Fetching a notice never
//! advances attendance. Only a validated submission consumes it.
use super::*;

const KIND: &str = "resident_meeting";

pub(super) fn appointment(db: &Connection, uid: &str, actor: &str) -> Result<String> {
    db.query_row(
        "SELECT p.identity,m.hired_ms,m.is_leader FROM project_members m
        JOIN project_instances i ON i.project=m.project_name
        JOIN person_profiles p ON p.agent=m.agent_id WHERE i.uid=? AND m.agent_id=?",
        params![uid, actor],
        |row| {
            Ok(sha256_hex(
                &json!([
                    uid,
                    actor,
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?
                ])
                .to_string(),
            ))
        },
    )
    .optional()?
    .ok_or_else(|| Error::Conflict("stale_resident_appointment".into()))
}

impl Meeting {
    fn resident_stage(&self, c: &Cell) -> Option<&'static str> {
        match self.phase {
            Preparing if c.ready.is_none() => Some("ready"),
            Exchange if c.ready.is_some() && c.opinion.is_none() => Some("opinion"),
            Review if self.draft.is_some() && self.chair() == c.agent => Some("review"),
            _ => None,
        }
    }
    fn live(&self, db: &Connection, b: &Board) -> Result<bool> {
        Ok(self.resident
            && !self.terminal()
            && self.stopped.is_none()
            && !self.expired()
            && b.dispatch.meeting(b, &self.goal, self.targets.keys())
            && self.targets_match(b)
            && self.valid_authority(db, b)?)
    }
    fn notice(&self, stage: &str) -> String {
        json!([self.id, self.round, stage]).to_string()
    }
}

// Called inside the same write transaction as the board and at startup.
// Park paused notices instead of consuming them, so resumption wakes exactly
// the outstanding seats and preserves their reference.
pub(in crate::store::work) fn sync(
    db: &Connection,
    project: &str,
    b: &Board,
) -> Result<BTreeSet<String>> {
    let uid = knowledge::uid(db, project)?;
    let mut wakes = BTreeSet::new();
    let mut keep = BTreeSet::new();
    let active = db.query_row(
        "SELECT status='active' FROM projects WHERE name=?",
        [project],
        |r| r.get::<_, bool>(0),
    )? && !migration_pending(db, project)?;
    for id in open_ids(db, &uid)? {
        let m = Meeting::load(db, &uid, &id)?;
        if !m.resident || m.stopped.is_some() {
            continue;
        }
        let live = active && m.live(db, b)?;
        for c in &m.cells {
            let Some(stage) = m.resident_stage(c) else {
                continue;
            };
            let object = m.notice(stage);
            let inserted = dispatch::OrderEvent {
                uid: &uid,
                order_id: &m.goal,
                kind: KIND,
                object: &object,
                version: m.material as u64,
                audience: &c.appointment,
            }
            .enqueue(db)?;
            let (seq, state): (i64, String) = db.query_row(
                "SELECT seq,state FROM order_events WHERE uid=? AND order_id=? AND kind=?
                 AND object=? AND version=? AND audience=?",
                params![uid, m.goal, KIND, object, m.material, c.appointment],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            keep.insert(seq);
            let desired = if live { "pending" } else { "parked" };
            if state != desired {
                if !matches!(state.as_str(), "pending" | "parked") {
                    return conflict("resident_meeting_notice_changed");
                }
                db.execute(
                    "UPDATE order_events SET state=? WHERE seq=?",
                    params![desired, seq],
                )?;
            }
            if live && (inserted || state == "parked") {
                wakes.insert(c.agent.clone());
            }
        }
    }
    let mut st = db.prepare_cached(
        "SELECT seq FROM order_events WHERE uid=? AND kind=? AND state IN ('pending','parked')",
    )?;
    let pending = st
        .query_map(params![uid, KIND], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for seq in pending {
        if !keep.contains(&seq) {
            db.execute(
                "UPDATE order_events SET state='superseded',ack_ms=? WHERE seq=?",
                params![now_ms(), seq],
            )?;
        }
    }
    Ok(wakes)
}

pub(in crate::store::work) fn pending(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
) -> Result<Vec<i64>> {
    if b.enabled || p.status != "active" || b.dispatch.paused() || migration_pending(db, &p.name)? {
        return Ok(Vec::new());
    }
    let uid = knowledge::uid(db, &p.name)?;
    let who = appointment(db, &uid, actor)?;
    let mut st = db.prepare_cached(
        "SELECT seq, json_extract(object,'$[0]') FROM order_events
        WHERE uid=? AND kind=? AND audience=? AND state='pending' ORDER BY seq",
    )?;
    let mut rows = st.query(params![uid, KIND, who])?;
    let mut notices = Vec::new();
    while let Some(row) = rows.next()? {
        let m = Meeting::load(db, &uid, &row.get::<_, String>(1)?)?;
        if m.live(db, b)? {
            notices.push(row.get(0)?);
        }
    }
    Ok(notices)
}

pub(in crate::store::work) fn open(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    r: &Value,
) -> Result<Value> {
    check_fields(
        r,
        &[
            "action",
            "id",
            "attempt",
            "version",
            "request_id",
            "expected_instance",
            "topic",
            "question",
            "options",
            "impact",
            "participants",
            "kind",
            "affected",
            "include_manager",
            "proposal_id",
        ],
    )?;
    let id = field(r, "id")?;
    let order = &b.orders[b.index(id)?];
    let run = field(r, "attempt")?;
    if !b.leader(actor)
        || !order.owned_by(actor)
        || order.state != "RUNNING"
        || order.parent.is_some()
        || !b.blockers(order, p).is_empty()
        || b.dispatch.reason(order).is_some()
        || r["expected_instance"] != knowledge::uid(db, &p.name)?
    {
        return conflict("stale_order_attempt");
    }
    super::super::resident::verify(db, p, actor, order, r)?;
    let mut spec = r.clone();
    for k in [
        "id",
        "request_id",
        "version",
        "attempt",
        "expected_instance",
    ] {
        spec.as_object_mut().unwrap().remove(k);
    }
    leader_open(db, p, b, actor, id, run, &spec)?;
    let order = &b.orders[b.index(id)?];
    Ok(json!({"id":id,"state":order.state,"meeting_waits":order.meeting_waits}))
}

impl Store {
    pub(in crate::store) fn requirement_meeting(
        &mut self,
        actor: &str,
        request: &Value,
    ) -> Result<EventOutcome> {
        let tx = self.db.transaction()?;
        let SenderScope::ManagedProject { project_name, .. } = Self::sender_scope(&tx, actor)?
        else {
            return invalid("agent_not_in_project");
        };
        let p = Self::query_project(&tx, &project_name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let mut b = Board::load(&tx, &p)?;
        if b.enabled
            || p.status != "active"
            || !b.seats.contains_key(actor)
            || migration_pending(&tx, &project_name)?
        {
            return invalid("requires_resident_owner");
        }
        let uid = knowledge::uid(&tx, &project_name)?;
        let who = appointment(&tx, &uid, actor)?;
        let op = field(request, "op")?;
        if op == "requirement_meeting_capability" {
            return Ok((json!({"eligible":true}), None, vec![]));
        }
        let mut args = request.clone();
        for key in ["op", "agent_id", "token"] {
            args.as_object_mut().unwrap().remove(key);
        }
        let submit = op == "requirement_meeting_submit";
        if submit {
            check_fields(
                &args,
                &[
                    "notice_id",
                    "meeting_id",
                    "round",
                    "stage",
                    "material",
                    "request_id",
                    "reply",
                ],
            )?;
        } else {
            check_fields(&args, &["notice_id"])?;
        }
        let seq = integer(args.get("notice_id"), 1, i64::MAX, "invalid_notice")?;
        let (id, object, material, state): (String, String, i64, String) = tx
            .query_row(
                "SELECT json_extract(object,'$[0]'),object,version,state FROM order_events
             WHERE seq=? AND uid=? AND kind=? AND audience=?",
                params![seq, uid, KIND, who],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound("unknown_meeting_notice".into()))?;
        let mut m = Meeting::load(&tx, &uid, &id)?;
        let cell = m
            .cells
            .iter()
            .find(|c| c.agent == actor && c.appointment == who)
            .ok_or_else(|| Error::Conflict("stale_meeting_cell".into()))?;
        let digest = sha256_hex(&args.to_string());
        let seat = format!("resident:{who}");
        if submit {
            let key = field(&args, "request_id")?;
            validate_request_id(key)?;
            if let Some((hash, reply)) = tx
                .query_row(
                    "SELECT digest,reply FROM meeting_receipts
                WHERE uid=? AND actor=? AND request_id=?",
                    params![uid, seat, key],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                check_request_match(&hash, &digest)?;
                return Ok((decode(reply)?, None, vec![]));
            }
        }
        let stage = m
            .resident_stage(cell)
            .ok_or_else(|| Error::Conflict("stale_meeting_stage".into()))?;
        if !m.live(&tx, &b)?
            || state != "pending"
            || object != m.notice(stage)
            || material != m.material
        {
            return conflict("stale_meeting_notice");
        }
        if !submit {
            let mut brief = m.brief(&tx, &cell.id, stage, actor, &cell.role)?;
            brief["notice_id"] = json!(seq);
            brief["instance"] = json!(uid);
            brief["phase"] = json!(m.phase);
            brief["revision"] = json!(m.revision);
            brief["allowed_actions"] = if stage == "review" {
                json!(["conclude", "round", "ask"])
            } else {
                json!([stage])
            };
            return Ok((brief, None, vec![]));
        }
        if args["meeting_id"] != m.id
            || args["round"] != m.round
            || args["stage"] != stage
            || args["material"] != m.material
        {
            return conflict("stale_meeting_stage");
        }
        let before = b.resident_targets(&p);
        let key = field(&args, "request_id")?;
        let cell = cell.id.clone();
        let mut receipt = m.accept(
            &tx,
            &mut b,
            execution::Submission {
                owner: actor,
                cell: &cell,
                stage,
                material,
                source: json!({"request_id":key,"cell":cell,"notice_id":seq}),
            },
            &args["reply"],
        )?;
        if tx.execute(
            "UPDATE order_events SET state='acked',ack_ms=?,visible_ref=?
            WHERE seq=? AND state='pending'",
            params![now_ms(), key, seq],
        )? != 1
        {
            return conflict("stale_meeting_notice");
        }
        m.save(&tx)?;
        b.version += 1;
        b.save(&tx, &project_name)?;
        receipt["meeting_id"] = json!(m.id);
        receipt["round"] = args["round"].clone();
        receipt["stage"] = json!(stage);
        receipt["material"] = json!(material);
        receipt["notice_id"] = json!(seq);
        tx.execute(
            "INSERT INTO meeting_receipts VALUES(?,?,?,?,?)",
            params![uid, seat, key, digest, receipt.to_string()],
        )?;
        let out = b.notify(&p, before, receipt);
        tx.commit()?;
        Ok((out.value, out.wake, out.events))
    }
}
