//! A participant raises a question on their own work. Only the holder of
//! the parent assignment admits the agenda and freezes its participants.
use super::*;

pub(super) fn revision_rounds() -> bool {
    std::env::var("MPA_MEETING_REVISION_ROUNDS").as_deref() == Ok("on")
}

pub(in crate::store::work) fn migrate(db: &mut Connection) -> rusqlite::Result<()> {
    // The previous deadline was calculated from round_seconds. Preserve the
    // original clock and counts in the audit log, never turn them into a
    // deadline supplied by the user. Keep all holds, votes and invitations.
    // An old invitation alone proves neither user intent nor a chair's
    // request. Even a technical discussion without a manager invited the
    // user at open. A later explicit request can reuse that invitation.
    let tx = db.transaction()?;
    tx.execute_batch(
        "UPDATE meeting_policy SET body=json_remove(body,'$.max_calls','$.max_rounds','$.timeout_seconds','$.round_seconds')
          WHERE json_type(body,'$.max_calls') IS NOT NULL OR json_type(body,'$.max_rounds') IS NOT NULL
             OR json_type(body,'$.timeout_seconds') IS NOT NULL OR json_type(body,'$.round_seconds') IS NOT NULL;
         INSERT INTO meeting_events(uid,meeting,round,actor,kind,body,created_ms)
          SELECT uid,id,body->>'round','system','legacy_policy',
              json_object('policy',body->'policy','deadline_ms',body->'deadline_ms','calls',body->'calls','stopped',body->'stopped'),
              updated_ms FROM requirement_meetings
          WHERE phase NOT IN ('CLOSED','CANCELLED') AND json_type(body,'$.calls') IS NOT NULL;
         UPDATE requirement_meetings AS m SET body=json_set(body,'$.question.legacy_review',json('true'))
          WHERE phase NOT IN ('CLOSED','CANCELLED') AND json_type(body,'$.calls') IS NOT NULL
            AND body->>'$.question.required'=1 AND body->>'$.question.invitation' IS NOT NULL
            AND body->>'$.question.decision' IS NULL
            AND NOT EXISTS (SELECT 1 FROM meeting_events e WHERE e.uid=m.uid AND e.meeting=m.id
              AND (e.kind IN ('amended','defer','decision')
                OR (e.kind='opinion' AND e.body->>'$.opinion.reserved'=1)
                OR (e.kind='review' AND (e.body->>'$.review.action'='ask'
                                         OR e.body->>'$.review.kind'='goal_change'))));
         UPDATE requirement_meetings SET due_ms=body->>'$.manager.expires_ms',
          body=json_set(json_remove(body,'$.policy.max_calls','$.policy.max_rounds','$.policy.timeout_seconds',
              '$.policy.round_seconds','$.calls','$.manager.technical','$.deadline_ms'),
              '$.user_deadline_ms',NULL,'$.stopped',
              CASE WHEN body->>'stopped' IN ('round_timeout','call_limit','discussion_limit')
                    THEN 'legacy_review' ELSE body->>'stopped' END)
          WHERE phase NOT IN ('CLOSED','CANCELLED') AND json_type(body,'$.calls') IS NOT NULL;",
    )?;
    tx.commit()
}

pub(super) fn propose(
    b: &mut Board,
    actor: &str,
    order: &str,
    run: &str,
    reply: &Value,
) -> Result<()> {
    let i = b.index(order)?;
    let root = b.orders[i]
        .parent
        .clone()
        .ok_or_else(|| Error::Request("meeting_proposal_requires_child".into()))?;
    if b.orders[i].owner != actor || b.leader(actor) || !b.seats.contains_key(actor) {
        return invalid("meeting_proposal_requires_member");
    }
    check_fields(
        reply,
        &[
            "action",
            "topic",
            "question",
            "impact",
            "options",
            "snapshot_id",
            "artifact_id",
            "_changed_paths",
        ],
    )?;
    let topic = label(reply, "topic", 512)?;
    let text = label(reply, "question", 2048)?;
    let impact = label(reply, "impact", 1536)?;
    let options = questions::options(reply)?;
    let child = &mut b.orders[i];
    child.meeting_proposal = Some(
        json!({"proposal_id":run,"author":actor,"order":order,"topic":topic,
        "question":text,"impact":impact,"options":options,"requirement":requirement(child)["revision"]}),
    );
    child.pending = false;
    child.state = "WAITING".into();
    // The question itself stays in the protected proposal. Paired
    // clients with ordinary board access must not see meeting material.
    child.note = "Review the member's meeting proposal.".into();
    child.version += 1;
    b.wake_parent(&root);
    Ok(())
}

pub(super) fn from_proposal(b: &Board, root: &str, spec: &mut Value) -> Result<Option<String>> {
    let Some(value) = spec.get("proposal_id") else {
        return Ok(None);
    };
    let id = value
        .as_str()
        .ok_or_else(|| Error::Request("invalid_meeting_proposal".into()))?
        .to_owned();
    let (child, proposal) = b
        .orders
        .iter()
        .find_map(|o| {
            let p = o.meeting_proposal.as_ref()?;
            (o.parent.as_deref() == Some(root)
                && o.state == "WAITING"
                && p["author"] == o.owner
                && p["proposal_id"] == id
                && p["requirement"] == requirement(o)["revision"])
                .then_some((o, p))
        })
        .ok_or_else(|| Error::Conflict("stale_meeting_proposal".into()))?;
    for key in ["topic", "question", "impact", "options"] {
        if spec.get(key).is_some_and(|v| v != &proposal[key]) {
            return conflict("meeting_proposal_changed");
        }
        spec[key] = proposal[key].clone();
    }
    for (key, agent) in [("affected", &child.id), ("participants", &child.owner)] {
        if key == "participants" && spec.get(key).is_none() {
            continue;
        }
        let mut names = roster::names(spec, key)?;
        names.insert(agent.clone());
        spec[key] = json!(names);
    }
    Ok(Some(id))
}

impl Meeting {
    pub(super) fn expired(&self) -> bool {
        self.deadline_ms.is_some_and(|t| t <= now_ms())
    }

    pub(super) fn chair(&self) -> &str {
        if self.coordination {
            if let Some(m) = &self.manager {
                return &m.agent;
            }
        }
        &self.leader
    }

    pub(super) fn chair_role(&self) -> &'static str {
        if self.coordination {
            "manager"
        } else {
            "leader"
        }
    }

    // An explicit local amendment replaces the question and invalidates the
    // prior decision. Deferrals and chair edits can also bump the revision,
    // so the counter alone is insufficient. Advancing the round consumes the
    // amendment atomically, even across a restart or a manual next round.
    pub(super) fn round_amendment(&self, db: &Connection) -> Result<Option<i64>> {
        if self.inputs.is_empty() || self.question.revision <= 1 {
            return Ok(None);
        }
        let source = db
            .query_row(
                "SELECT seq FROM meeting_events
                 WHERE uid=? AND meeting=? AND round=? AND actor='0' AND kind='amended'
                   AND body->>'$.question.question_id'=? AND body->>'$.question.revision'=?
                 ORDER BY seq DESC LIMIT 1",
                params![
                    self.instance,
                    self.id,
                    self.round,
                    self.question.question_id,
                    self.question.revision
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(source.filter(|seq| self.inputs.contains(seq)))
    }

    // Discard envelope changes (cell IDs, call sequence numbers, lexical
    // whitespace and round counters). An A -> B -> A observation is stale.
    pub(super) fn legacy_new_material(&self, db: &Connection, record: bool) -> Result<bool> {
        let mut facts = BTreeSet::new();
        for v in self.opinions(db)? {
            let opinion = &v["body"]["opinion"];
            for key in ["fact", "basis", "assumption", "position"] {
                if let Some(value) = opinion[key].as_str() {
                    facts.insert(sha256_hex(
                        &json!([v["actor"], key, normalize(value)]).to_string(),
                    ));
                }
            }
        }
        for v in self.evidence(db, &self.inputs)? {
            let text = v["body"]["message"]["text"].as_str().map(normalize);
            let change = text.unwrap_or_else(|| v["body"].to_string());
            facts.insert(sha256_hex(&change));
        }
        let prior: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM json_each(?3) n WHERE NOT EXISTS(
            SELECT 1 FROM meeting_events e,json_each(e.body,'$.digests') d
            WHERE e.uid=?1 AND e.meeting=?2 AND e.kind='material' AND d.value=n.value))",
            params![self.instance, self.id, json!(facts).to_string()],
            |r| r.get(0),
        )?;
        if prior && record {
            self.event(db, "system", "material", &json!({"digests":facts}))?;
        }
        Ok(prior)
    }

    // An authenticated user can always request another meeting. Only an
    // unmodified, already resolved Leader agenda is eligible for reuse.
    pub(super) fn reuse(&self, db: &Connection, b: &mut Board) -> Result<bool> {
        let i = b.index(&self.goal)?;
        if b.orders[i].meeting_first {
            return Ok(false);
        }
        let mut st=db.prepare("SELECT body FROM requirement_meetings WHERE uid=? AND goal=? AND phase='CLOSED' ORDER BY updated_ms DESC")?;
        let mut rows = st.query([&self.instance, &self.goal])?;
        while let Some(row) = rows.next()? {
            let old: Meeting = decode(row.get(0)?)?;
            if self.coordination != old.coordination
                || self.targets != old.targets
                || normalize(&self.topic) != normalize(&old.topic)
                || normalize(&self.question.text) != normalize(&old.question.text)
                || self.question.options != old.question.options
                || normalize(&self.question.impact) != normalize(&old.question.impact)
            {
                continue;
            }
            let Some(index) = b.orders[i].decisions.iter().position(|v| {
                v["meeting_id"] == old.id
                    && v["minutes"] == json!(old.minutes)
                    && (!self.reserved || v["decided_by"] == "0")
            }) else {
                continue;
            };
            let note = format!(
                "Use existing decision {}. Bring new material before reopening.",
                index + 1
            );
            if b.orders[i].note == note {
                // The prior decision was already returned to this Leader.
                // Leave it with the owner for new evidence. A retry loop is
                // neither a new invitation nor a failed engineering delivery.
                old.event(
                    db,
                    &self.leader,
                    "owner_review",
                    &json!({"proposal":self.proposal,"minutes":old.minutes}),
                )?;
                let root = &mut b.orders[i];
                root.state = "WAITING".into();
                root.meeting_review = Some(old.id.clone());
                root.pending = false;
                root.version += 1;
                return Ok(true);
            }
            old.event(
                db,
                &self.leader,
                "reused",
                &json!({"proposal":self.proposal,"minutes":old.minutes}),
            )?;
            let root = &mut b.orders[i];
            root.state = "READY".into();
            root.pending = false;
            root.note = note;
            root.version += 1;
            self.admit_child(b);
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn admit_child(&self, b: &mut Board) {
        if let Some(id) = &self.proposal {
            if let Some(o) = b.orders.iter_mut().find(|o| {
                o.parent.as_deref() == Some(&self.goal)
                    && o.meeting_proposal
                        .as_ref()
                        .is_some_and(|p| p["proposal_id"] == *id)
            }) {
                o.state = "READY".into();
                o.note.clear();
                o.meeting_proposal = None;
                o.question_id = None;
                o.version += 1;
            }
        }
    }
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
