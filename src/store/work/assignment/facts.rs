//! Read permanent evidence and current authority separately. No read path
//! invokes the consumer or writes a cached workflow state.
use super::*;

pub(super) struct Record {
    pub id: String,
    pub revision: i64,
    pub operation: String,
    pub audience: String,
    pub uid: Option<String>,
    pub project: Option<String>,
    pub creation: Option<String>,
    pub created: Option<creation::Receipt>,
    pub goal: String,
    pub intent: Intent,
    pub constraints: Value,
    pub sources: Vec<SourceRef>,
    pub reviews: Vec<Value>,
    pub authority: Value,
    pub ceiling: Value,
    pub needs_appointment: bool,
    pub withdrawn: bool,
    pub paused: bool,
    pub order: Option<String>,
    pub dispatch: Option<String>,
}

pub(super) fn load(db: &Connection, id: &str) -> Result<Record> {
    let raw=db.query_row(
        "SELECT a.id,a.revision,a.operation_id,a.audience,a.bound_uid,r.project,a.creation_operation,
          r.goal,r.intent,r.constraints_json,r.sources,r.review_refs,r.authority,a.authority,
          a.needs_appointment,a.withdrawn_ms IS NOT NULL,r.paused,o.order_id,
          (SELECT t.state FROM dispatch_actions x JOIN dispatch_attempts t USING(action,operation,attempt)
             WHERE x.source=a.source_id AND x.slot=a.item-1
             ORDER BY CASE t.state WHEN 'unknown' THEN 0 WHEN 'sent' THEN 1
                 WHEN 'reserved' THEN 2 WHEN 'completed' THEN 3 ELSE 4 END,x.action LIMIT 1)
         FROM assignments a JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=a.revision
         LEFT JOIN order_dispatch o ON o.source=a.source_id AND o.slot=a.item-1 WHERE a.id=?",
        [id],|r|Ok(Record{
            id:r.get(0)?,revision:r.get(1)?,operation:r.get(2)?,audience:r.get(3)?,uid:r.get(4)?,
            project:r.get(5)?,creation:r.get(6)?,created:None,goal:r.get(7)?,
            intent:serde_json::from_value(json!(r.get::<_,String>(8)?)).map_err(json_error)?,
            constraints:stored_json(r.get(9)?)?,
            sources:serde_json::from_str(&r.get::<_,String>(10)?).map_err(json_error)?,
            reviews:serde_json::from_str(&r.get::<_,String>(11)?).map_err(json_error)?,
            authority:stored_json(r.get(12)?)?,ceiling:stored_json(r.get(13)?)?,
            needs_appointment:r.get(14)?,withdrawn:r.get(15)?,paused:r.get(16)?,order:r.get(17)?,dispatch:r.get(18)?
        })).optional()?;
    let mut r = raw.ok_or_else(|| Error::NotFound("assignment_not_found".into()))?;
    r.created = creation::inspect(db, &r)?;
    // This is a receipt-scoped brief. Reconstruct the reference only from
    // its native creation proof and the original organizational mandate.
    if r.creation.is_some() {
        r.authority["project"] = Value::Null;
        if r.bound_creation() && r.ceiling["office"]["future_projects"] == true {
            r.authority["project"] = json!({"project":r.project,"project_ref":r.uid,
                "manager":r.ceiling["office"]["agent"],"manager_epoch":r.ceiling["office"]["epoch"]});
        }
    }
    Ok(r)
}

fn json_error(e: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
}

pub(super) fn leader(db: &Connection, uid: &str) -> Result<Option<(String, String)>> {
    Ok(db
        .query_row(
            "SELECT seat.key,j.value FROM project_instances i
        JOIN work_boards b ON b.project=i.project AND b.body->>'enabled'=1
        JOIN json_each(b.body,'$.seats') seat ON seat.key=b.body->>'leader'
        JOIN json_each(b.body,'$.appointments') j ON j.key=seat.key
        WHERE i.uid=? AND j.type='text' AND length(j.value)>0",
            [uid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

impl Record {
    pub fn visible(&self, db: &Connection, identity: &str) -> Result<bool> {
        if self.audience != identity || !supported(&self.ceiling["capability"]) {
            return Ok(false);
        }
        // The original human can still see the brief and its own receipt,
        // including an obsolete target. No project data follows from this.
        if self.creation.is_some() {
            return Ok(true);
        }
        let Some(uid) = &self.uid else {
            return Ok(true);
        };
        let Some(project) = self.project.as_deref() else {
            return Ok(false);
        };
        if !db
            .prepare("SELECT 1 FROM project_instances WHERE project=? AND uid=?")?
            .exists(params![project, uid])?
        {
            return Ok(false);
        }
        Ok(self.directory_only() || secretary::report_access(db, project, uid)?)
    }

    // A one-off goal reference lets the human see their private brief.
    // It cannot be used to read orders, results or the project directory.
    pub fn directory_only(&self) -> bool {
        dispatch_capable(&self.ceiling["capability"])
            && self.authority["project"]["goal_only"] == true
    }

    pub fn bound_creation(&self) -> bool {
        self.uid.is_some()
            && self
                .created
                .as_ref()
                .is_some_and(|p| p.verified && !p.changed && p.uid == self.uid)
    }

    pub fn facts(&self, db: &Connection) -> Result<Facts> {
        let office = director::appointment(db)?;
        let mut route = if office["agent"].is_string() {
            Route::OutsideTerm
        } else {
            Route::NoManager
        };
        let mut paused = self.paused;
        let mut appointed = None;
        let mut authorized = db
            .prepare("SELECT 1 FROM chat_sessions WHERE identity=? AND session=?")?
            .exists(params![self.audience, self.authority["session"].as_str()])?;
        let binding = if self.creation.is_some() && self.uid.is_some() && !self.bound_creation() {
            Binding::Changed
        } else if let Some(uid) = &self.uid {
            let project = self.project.as_deref().unwrap_or_default();
            let state=db.query_row("SELECT p.status,EXISTS(SELECT 1 FROM project_pauses WHERE uid=i.uid)
                FROM project_instances i JOIN projects p ON p.name=i.project WHERE i.project=? AND i.uid=?",
                params![project,uid],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?;
            if let Some((status, stopped)) = state {
                paused |= status != "active" || stopped;
                appointed = leader(db, uid)?;
                authorized &= self.bound_creation()
                    || self.directory_only()
                    || secretary::report_access(db, project, uid)?;
                if office["agent"].is_string()
                    && director::authority::permits_dispatch(
                        &office["policy"],
                        project,
                        uid,
                        now_ms(),
                    )
                {
                    route=if db.query_row("SELECT json_type(policy,'$.manager') IS 'object' FROM secretary_service WHERE slot=1",[],|r|r.get::<_,bool>(0))?{
                        Route::Manager
                    }else{Route::Offline};
                }
                Binding::Bound
            } else {
                Binding::Changed
            }
        } else if self.creation.is_some() {
            self.created
                .as_ref()
                .map_or(Binding::Requested, creation::Receipt::binding)
        } else {
            Binding::Absent
        };
        let (planning,retired)=db.query_row(
            "SELECT EXISTS(SELECT 1 FROM assignment_plans p JOIN assignment_attempts a USING(attempt_id) WHERE p.assignment_id=?1 AND p.revision=?2 AND a.receipt IS NULL AND a.revoked_ms IS NULL),
                    EXISTS(SELECT 1 FROM assignment_hosts h JOIN assignment_attempts a USING(attempt_id)
                    WHERE h.assignment_id=?1 AND h.released_ms IS NULL AND (a.revoked_ms IS NOT NULL OR a.revision!=?2))",
            params![self.id,self.revision],|r|Ok((r.get::<_,bool>(0)?,r.get::<_,bool>(1)?)))?;
        let (cards, questions) = db.query_row(
            "SELECT count(*),coalesce(sum(kind='question'),0) FROM chat_requests
            WHERE identity=?1 AND state IN ('pending','item_pending','deferred','item_deferred')
              AND body->>'assignment_ref'=?2 AND body->>'assignment_revision'=?3",
            params![self.audience, self.id, self.revision],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        let (proposal, personnel) = staffing::state(db, self)?;
        let replies = planning::questions::replies(db, self)?;
        let dispatch = matches!(self.dispatch.as_deref(), Some("reserved" | "sent"));
        let flight = if dispatch {
            InFlight::Dispatch
        } else if cards > 0
            || matches!(
                proposal,
                Some(Block::PendingApproval | Block::StaffingActive)
            )
        {
            InFlight::Approval
        } else if planning {
            InFlight::Planning
        } else {
            InFlight::None
        };
        // A later binding records its first verified project on the revision.
        // The immutable intake ceiling must still match revision one exactly.
        let original = self
            .ceiling
            .get("project")
            .unwrap_or(&self.authority["project"]);
        let changed = !self.needs_appointment
            && original["leader"].is_string()
            && appointed.as_ref().is_none_or(|(id, term)| {
                original["leader"] != *id || original["appointment"] != *term
            });
        let local = origin(db)?;
        if dispatch_capable(&self.ceiling["capability"]) {
            authorized &= db
                .prepare(
                    "SELECT 1 FROM assignment_revisions r
                JOIN personal_turns t ON t.request_id=r.turn AND t.identity=?1
                WHERE r.assignment_id=?2 AND r.revision IN (1,?3) AND r.origin_node=?4
                  AND t.body->>'reason' IS NOT 'cancelled' AND t.body->>'cancelling' IS NOT 1
                GROUP BY r.assignment_id HAVING count(*)=CASE WHEN ?3=1 THEN 1 ELSE 2 END",
                )?
                .exists(params![self.audience, self.id, self.revision, local])?;
            if self.directory_only() && (self.intent == Intent::Staff || self.needs_appointment) {
                authorized = false;
            }
        }
        Ok(Facts {
            intent: self.intent,
            root: self.order.is_some(),
            terminal: false,
            withdrawn: self.withdrawn,
            authorized,
            paused,
            unknown: proposal == Some(Block::Reconcile)
                || replies.missing
                || self.dispatch.as_deref() == Some("unknown")
                || (self.creation.is_some()
                    && self.created.as_ref().is_none_or(|p| {
                        !p.changed
                            && !p.verified
                            && matches!(p.state.as_str(), "executing" | "done")
                    })),
            question: replies.pending || questions > 0,
            question_closed: replies.closed,
            project: binding,
            needs_appointment: self.needs_appointment,
            leader: appointed.is_some(),
            execution: issuance::permitted(self, &personnel),
            decision: false,
            route,
            flight,
            conflicting: cards - questions
                + i64::from(questions > 0)
                + i64::from(dispatch)
                + i64::from(planning)
                > 1,
            retired_host: retired,
            expired: false,
            manager_changed: self.authority["office"]["epoch"] != office["epoch"]
                || self.authority["office"]["agent"] != office["agent"],
            leader_changed: changed,
            partial: false,
            review: !self.reviews.is_empty(),
            board_required: self.bound_creation()
                && !creation::board::enabled(db, self.uid.as_deref().unwrap_or_default())?,
            sources_ready: self.bound_creation()
                || self
                    .sources
                    .iter()
                    .all(|s| s.origin_node == local && s.digest.is_some()),
            staffing_done: personnel["appointments"].is_object(),
            personnel,
            proposal,
        })
    }
}
