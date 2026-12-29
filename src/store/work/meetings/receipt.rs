//! One immutable decision, with independently refreshed order status. Only
//! the explicit excerpt crosses into engineering context in archive::close.
use super::*;

pub(super) struct Status {
    activity: secretary::Activity,
    maintenance: bool,
    migrating: bool,
}

impl Status {
    pub(super) fn load(db: &Connection, project: &str, b: &Board) -> Result<Self> {
        Ok(Self {
            activity: secretary::Activity::current(db, project, b)?,
            maintenance: crate::storage::maintenance::blocked(db)?,
            migrating: migration_pending(db, project)?,
        })
    }
}

impl Meeting {
    pub(super) fn return_receipt(
        &self,
        db: &Connection,
        b: &Board,
        p: &ProjectRecord,
    ) -> Result<Value> {
        let status = Status::load(db, &self.project, b)?;
        self.receipt(db, b, p, &status, false)
    }

    pub(super) fn receipt(
        &self,
        db: &Connection,
        b: &Board,
        p: &ProjectRecord,
        status: &Status,
        compact: bool,
    ) -> Result<Value> {
        let mut targets = Vec::new();
        for (id, input) in &self.targets {
            if compact && *id != self.goal {
                continue;
            }
            let Some(o) = b.orders.iter().find(|o| o.id == *id) else {
                targets.push(json!({"id":id,"phase":"unavailable","claimable":false}));
                continue;
            };
            let mut blockers = if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                || (o.state == "SUBMITTED" && o.meeting_waits.is_empty())
            {
                vec![]
            } else {
                b.blockers(o, p)
            };
            if o.state == "READY" {
                if status.maintenance {
                    blockers.push("maintenance".into());
                }
                if status.migrating {
                    blockers.push("migration_paused".into());
                }
            }
            let (phase, next) = status.activity.phase(b, o, &mut blockers);
            let remaining = if compact {
                blockers.len().saturating_sub(4)
            } else {
                0
            };
            if compact {
                blockers.truncate(4);
            }
            targets.push(
                json!({"id":id,"more_blockers":remaining,"requirement_revision":input["revision"],"owner":o.owner,
                "released":self.minutes.is_some() && !o.meeting_waits.contains(&self.id),
                "waiting_on_meeting":o.meeting_waits.contains(&self.id),
                "phase":phase,"claimable":next=="claim","next":next,"blockers":blockers}),
            );
        }
        let mut receipt = json!({"instance":self.instance,"meeting_id":self.id,"goal":self.goal,
            "phase":self.phase,"round":self.round,"minutes":self.minutes,"targets":targets,"affected":self.targets.len()});
        if let Some(revision) = self.minutes {
            let (raw,seq):(String,i64)=db.query_row(
                "SELECT m.excerpt,e.seq FROM meeting_minutes m JOIN meeting_events e
                 ON e.uid=m.uid AND e.meeting=m.meeting AND e.kind='archived'
                 WHERE m.uid=? AND m.meeting=? AND m.revision=? AND json_extract(e.body,'$.revision')=m.revision",
                params![self.instance,self.id,revision], |r|Ok((r.get(0)?,r.get(1)?)))?;
            let excerpt: Value = decode(raw)?;
            for k in ["decided_by", "conclusion", "conditions", "selection"] {
                receipt[k] = excerpt[k].clone();
            }
            receipt["source"] = json!(seq);
            if let Some(answer) = &self.question.decision {
                receipt["decision_source"] = answer["source"].clone();
            }
        } else {
            receipt["pending"] = json!({"question_id":self.question.question_id,"revision":self.question.revision,
                "question":self.question.text,"impact":self.question.impact,"next":self.next_step(),
                "decision":self.question.decision.as_ref().map(|a|&a["selection"]),
                "redirect":self.redirect,"reason":self.cancelled_for.as_ref().or(self.stopped.as_ref())});
        }
        Ok(receipt)
    }
}
