//! An assignment reserves the same sealed slot as an ordinary dispatch.
//! Revisions may replace an ineffective manager attempt, never its source,
//! operation, project, prior evidence or an uncertain/issued result.
use super::*;

impl Item<'_> {
    pub(in crate::store) fn retire_assignment(
        &self,
        db: &Connection,
        id: &str,
        revision: i64,
        operation: &str,
    ) -> Result<()> {
        writing(db)?;
        let Some(current) = self.lookup(db, Action::Manager)? else {
            return conflict("assignment_reconcile_required");
        };
        if current.operation != operation
            || current.state == "unknown"
            || self.lookup(db, Action::Root)?.is_some()
        {
            return conflict("assignment_reconcile_required");
        }
        if current.state == "cancelled" {
            return Ok(());
        }
        // A manager can recommend only. Even a recorded recommendation
        // has no effect until the local root transaction commits.
        if db.execute("UPDATE dispatch_attempts AS t SET state='cancelled',updated_ms=?1
            WHERE t.action='manager' AND t.operation=?2 AND t.attempt=?3
             AND t.state IN ('reserved','unsent','sent','completed')
             AND EXISTS (SELECT 1 FROM dispatch_actions a JOIN dispatch_items i USING(uid,source,slot)
               WHERE a.action=t.action AND a.attempt=t.attempt AND a.operation=t.operation
                 AND i.uid=?4 AND i.source=?5 AND i.slot=?6 AND i.evidence=t.operation
                 AND i.constraints_json->>'dispatch_protocol'=3
                 AND i.constraints_json->>'assignment_ref'=?7 AND i.constraints_json->>'assignment_revision'=?8
                 AND NOT EXISTS (SELECT 1 FROM order_dispatch WHERE source=i.source AND slot=i.slot))",
            params![now_ms(),operation,current.attempt,self.uid,self.source,sql_number(self.slot)?,id,revision])?!=1 {
            return conflict("assignment_reconcile_required");
        }
        Ok(())
    }

    pub(in crate::store) fn reserve_assignment(
        &self,
        db: &Connection,
        op: &str,
        limits: &Value,
        attempt: &str,
    ) -> Result<bool> {
        if attempt.is_empty() {
            return conflict("unbound_dispatch_item");
        }
        self.prepare_assignment(db, op, limits, Some(attempt))
    }

    pub(in crate::store) fn bind_assignment_direct(
        &self,
        db: &Connection,
        op: &str,
        limits: &Value,
    ) -> Result<()> {
        if limits["assignment_direct_format"] != crate::secretary::ASSIGNMENT_DIRECT_FORMAT
            || !limits["manager"].is_null()
            || limits["reviewed"] != true
            || !limits["direct_approval"]["id"].is_string()
            || !self.prepare_assignment(db, op, limits, None)?
        {
            return conflict("unbound_dispatch_item");
        }
        Ok(())
    }
    fn prepare_assignment(
        &self,
        db: &Connection,
        op: &str,
        limits: &Value,
        attempt: Option<&str>,
    ) -> Result<bool> {
        writing(db)?;
        let slot = sql_number(self.slot)?;
        let id = limits["assignment_ref"].as_str();
        let revision = limits["assignment_revision"].as_i64();
        if limits["dispatch_protocol"]!=3 || limits["project_ref"]!=self.uid ||
           limits["create"]["item"].as_i64()!=slot.checked_add(1) ||
           !db.prepare("SELECT 1 FROM assignments a JOIN dispatch_call_items m ON m.assignment_ref=a.id
             JOIN dispatch_sources s ON s.id=m.source_id AND s.sealed=1 AND s.issuer='0' AND s.device='local'
             WHERE a.id=?1 AND a.revision=?2 AND a.withdrawn_ms IS NULL AND a.operation_id=?3 AND a.bound_uid=?4
               AND a.source_id=?5 AND a.item=?6+1 AND m.protocol=3 AND m.op_kind='root' AND m.source_id=a.source_id
               AND m.item=a.item AND m.operation_id=a.operation_id AND m.api_ref IS NULL AND m.call_id IS NULL
               AND m.question_id IS NULL AND s.request=a.origin_turn AND s.audience=a.audience
               AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=a.source_id AND o.slot=?6)
               AND NOT EXISTS(SELECT 1 FROM dispatch_actions d WHERE d.action='root' AND d.source=a.source_id AND d.slot=?6)")?
            .exists(params![id,revision,op,self.uid,self.source,slot])? {
            return conflict("unbound_dispatch_item");
        }
        let prior = self.lookup(db, Action::Manager)?;
        if let Some(record) = &prior {
            if record.operation != op {
                return conflict("dispatch_item_changed");
            }
            if record.state != "cancelled" {
                return Ok(false);
            }
        }
        let old=db.query_row("SELECT constraints_json FROM dispatch_items WHERE uid=? AND source=? AND slot=? AND evidence=?
                AND constraints_json->>'dispatch_protocol'=3 AND constraints_json->>'assignment_ref'=?",
                params![self.uid,self.source,slot,op,id],|r|r.get::<_,String>(0)).optional()?;
        if let Some(old) = old {
            let raw: Value = serde_json::from_str(&old)
                .map_err(|_| Error::Conflict("dispatch_item_changed".into()))?;
            if raw["assignment_revision"]
                .as_i64()
                .is_none_or(|v| Some(v) >= revision)
            {
                return Ok(false);
            }
            // An ineffective direct item has no host. Its signed effect remains
            // in the original review. Preserve a retired manager's advice once.
            if raw["direct_approval"].is_object() {
                if !db.prepare("SELECT 1 FROM chat_requests WHERE id=?1 AND state='done'
                    AND body->>'operation_id'=?2 AND body->>'review_id'=?3 AND decision->>'review_id'=?3
                    AND body->>'assignment_ref'=?4 AND body->>'assignment_revision'=?5")?
                    .exists(params![raw["direct_approval"]["id"].as_str(),op,raw["direct_approval"]["review_id"].as_str(),id,raw["assignment_revision"].as_i64()])?{
                    return conflict("stale_dispatch_attempt")
                }
            } else {
                let record = prior
                    .as_ref()
                    .ok_or_else(|| Error::Conflict("stale_dispatch_attempt".into()))?;
                if db.execute("UPDATE dispatch_attempts SET receipt=json_object('prior_constraints',json(?1),'advice',json(receipt)),updated_ms=?2
                WHERE action='manager' AND operation=?3 AND attempt=?4 AND state='cancelled'",
                params![old,now_ms(),op,record.attempt])?!=1{return conflict("stale_dispatch_attempt")}
            }
            if db.execute("UPDATE dispatch_items SET constraints_json=? WHERE uid=? AND source=? AND slot=? AND evidence=? AND constraints_json=?",
                 params![limits.to_string(),self.uid,self.source,slot,op,old])?!=1{return conflict("stale_dispatch_attempt")}
        } else {
            if prior.is_some() {
                return conflict("stale_dispatch_attempt");
            }
            db.execute("INSERT INTO dispatch_items(uid,source,slot,evidence,constraints_json) VALUES(?,?,?,?,?)",
                params![self.uid,self.source,slot,op,limits.to_string()])?;
        }
        let Some(attempt) = attempt else {
            return Ok(true);
        };
        if let Some(record) = prior {
            insert_attempt(db, Action::Manager, op, attempt)?;
            if db.execute("UPDATE dispatch_actions SET attempt=? WHERE action='manager' AND operation=? AND attempt=?",
                params![attempt,op,record.attempt])?!=1{return conflict("stale_dispatch_attempt")}
        } else if self.reserve(db, Action::Manager, op, attempt)?.is_some() {
            return conflict("stale_dispatch_attempt");
        }
        Ok(true)
    }
}
