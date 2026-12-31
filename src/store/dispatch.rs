//! Identity and crash boundaries for a single user delegation.
//!
//! The caller resolves credentials and checks live permissions before invoking
//! this module. No operation or attempt id is an authorization token. All writes
//! share the mailbox transaction. The host is called only after commit.
//! An in-memory SQLite connection implements the same contract in tests.
use super::*;
mod assignment;
mod claim;
pub use claim::{end, observe, Claim, Observation};

fn sql_number(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::Request("invalid_dispatch_number".into()))
}

fn writing(db: &Connection) -> Result<()> {
    if db.is_autocommit() {
        return conflict("dispatch_requires_transaction");
    }
    Ok(())
}

/// The device is its public, authenticated id, never a bearer secret.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub issuer: &'a str,
    pub device: &'a str,
    pub request: &'a str,
    pub audience: &'a str,
    pub session: &'a str,
    pub original: &'a str,
}

impl Source<'_> {
    pub fn record(&self, db: &Connection) -> Result<String> {
        writing(db)?;
        if [
            self.issuer,
            self.device,
            self.request,
            self.audience,
            self.session,
            self.original,
        ]
        .iter()
        .any(|v| v.trim().is_empty())
        {
            return invalid("invalid_dispatch_source");
        }
        // A random operation identifier survives replays. No hash of model
        // text, tool inputs, or board version participates in its identity.
        let id = mint_random_hex(16)?;
        let row=db.query_row(
            "INSERT INTO dispatch_sources(id,issuer,device,request,audience,session,original,created_ms)
             VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(issuer,device,request) DO NOTHING RETURNING id",
            params![id,self.issuer,self.device,self.request,self.audience,self.session,self.original,now_ms()],
            |r|r.get(0)
        ).optional()?;
        if let Some(id) = row {
            return Ok(id);
        }
        db.query_row(
            "SELECT id FROM dispatch_sources WHERE issuer=? AND device=? AND request=?
                      AND audience=? AND session=? AND original=?",
            params![
                self.issuer,
                self.device,
                self.request,
                self.audience,
                self.session,
                self.original
            ],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("dispatch_source_changed".into()))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Item<'a> {
    pub uid: &'a str,
    pub source: &'a str,
    pub slot: u64,
}

#[derive(Debug)]
pub struct FrozenItem {
    pub uid: String,
    pub slot: u64,
    pub evidence: String,
    pub constraints: Value,
}

pub fn items(db: &Connection, source: &str) -> Result<Vec<FrozenItem>> {
    let mut stmt = db.prepare(
        "SELECT uid,slot,evidence,constraints_json FROM dispatch_items
                             WHERE source=? ORDER BY slot",
    )?;
    let rows = stmt.query_map([source], |r| {
        Ok(FrozenItem {
            uid: r.get(0)?,
            slot: r.get::<_, i64>(1)? as u64,
            evidence: r.get(2)?,
            constraints: stored_json(r.get(3)?)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Seal the entire list before starting any action, including a direct handoff.
pub fn seal(db: &Connection, source: &str) -> Result<()> {
    writing(db)?;
    if db.execute(
        "UPDATE dispatch_sources SET sealed=1 WHERE id=?1
                    AND EXISTS(SELECT 1 FROM dispatch_items WHERE source=?1)",
        [source],
    )? != 1
    {
        return conflict("missing_dispatch_items");
    }
    Ok(())
}

#[derive(Debug)]
pub struct Binding {
    pub uid: String,
    pub source: String,
    pub slot: u64,
}

impl Binding {
    pub fn item(&self) -> Item<'_> {
        Item {
            uid: &self.uid,
            source: &self.source,
            slot: self.slot,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Manager,
    Root,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Manager => "manager",
            Self::Root => "root",
        }
    }
}

/// This lookup also finds superseded attempts for late receipt reconciliation.
pub fn by_attempt(db: &Connection, action: Action, attempt: &str) -> Result<Option<Binding>> {
    Ok(db
        .query_row(
            "SELECT a.uid,a.source,a.slot FROM dispatch_actions a
        JOIN dispatch_attempts t USING(action,operation) WHERE t.action=? AND t.attempt=?",
            params![action.name(), attempt],
            |r| {
                Ok(Binding {
                    uid: r.get(0)?,
                    source: r.get(1)?,
                    slot: r.get::<_, i64>(2)? as u64,
                })
            },
        )
        .optional()?)
}

#[derive(Debug, PartialEq)]
pub struct Record {
    pub operation: String,
    pub state: String,
    pub receipt: Option<Value>,
    pub attempt: String,
}

impl Item<'_> {
    /// A slot is global within the original instruction. Recreating a project
    /// with the same name must never bind that slot to a new incarnation.
    pub fn freeze(&self, db: &Connection, evidence: &str, constraints: &Value) -> Result<()> {
        writing(db)?;
        if self.uid.is_empty() || evidence.trim().is_empty() || !constraints.is_object() {
            return invalid("invalid_dispatch_item");
        }
        let data = constraints.to_string();
        if db.execute(
            "INSERT INTO dispatch_items(uid,source,slot,evidence,constraints_json)
                        SELECT ?1,id,?3,?4,?5 FROM dispatch_sources
                        WHERE id=?2 AND sealed=0 AND instr(original,?4)>0
                        ON CONFLICT(source,slot) DO NOTHING",
            params![
                self.uid,
                self.source,
                sql_number(self.slot)?,
                evidence,
                data
            ],
        )? == 1
        {
            return Ok(());
        }
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM dispatch_items WHERE uid=? AND source=? AND slot=?
            AND evidence=? AND constraints_json=?)",
            params![
                self.uid,
                self.source,
                sql_number(self.slot)?,
                evidence,
                data
            ],
            |r| r.get::<_, bool>(0),
        )? {
            return conflict("dispatch_item_changed");
        }
        Ok(())
    }

    pub fn lookup(&self, db: &Connection, action: Action) -> Result<Option<Record>> {
        Ok(db
            .query_row(
                "SELECT operation,state,receipt,attempt FROM dispatch_actions
                 JOIN dispatch_attempts USING(action,operation,attempt)
                 WHERE uid=? AND source=? AND slot=? AND action=?",
                params![self.uid, self.source, sql_number(self.slot)?, action.name()],
                |r| {
                    Ok(Record {
                        operation: r.get(0)?,
                        state: r.get(1)?,
                        receipt: r
                            .get::<_, Option<String>>(2)?
                            .map(stored_json)
                            .transpose()?,
                        attempt: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// None means the caller owns the first reservation. Some is a replay,
    /// including an in-flight or uncertain operation. Never send on replay.
    pub fn reserve(
        &self,
        db: &Connection,
        action: Action,
        operation: &str,
        attempt: &str,
    ) -> Result<Option<Record>> {
        writing(db)?;
        if operation.is_empty() || attempt.is_empty() {
            return invalid("invalid_dispatch_attempt");
        }
        if let Some(record) = self.lookup(db, action)? {
            return Ok(Some(record));
        }
        if db.execute(
            "INSERT INTO dispatch_actions(uid,source,slot,action,operation,attempt)
                      SELECT uid,source,slot,?4,?5,?6 FROM dispatch_items i
                      JOIN dispatch_sources s ON s.id=i.source
                      WHERE uid=?1 AND source=?2 AND slot=?3 AND s.sealed=1
                      AND EXISTS(SELECT 1 FROM project_instances WHERE uid=?1)",
            params![
                self.uid,
                self.source,
                sql_number(self.slot)?,
                action.name(),
                operation,
                attempt
            ],
        )? != 1
        {
            return conflict("unbound_dispatch_item");
        }
        insert_attempt(db, action, operation, attempt)?;
        Ok(None)
    }

    fn current(&self, db: &Connection, action: Action, attempt: &str) -> Result<Record> {
        writing(db)?;
        self.lookup(db, action)?
            .filter(|r| r.attempt == attempt)
            .ok_or_else(|| Error::Conflict("stale_dispatch_attempt".into()))
    }

    fn transition(
        &self,
        db: &Connection,
        action: Action,
        attempt: &str,
        allowed: &[&str],
        state: &str,
    ) -> Result<()> {
        let old = self.current(db, action, attempt)?;
        if !allowed.contains(&old.state.as_str()) || db.execute(
             "UPDATE dispatch_attempts SET state=?,updated_ms=? WHERE action=? AND attempt=? AND state=?",
             params![state,now_ms(),action.name(),attempt,old.state])?!=1 {
            return conflict("dispatch_state_changed");
        }
        Ok(())
    }

    /// Call once at the last pre-launch check, committing before host I/O.
    pub fn sent(&self, db: &Connection, action: Action, attempt: &str) -> Result<()> {
        self.transition(db, action, attempt, &["reserved"], "sent")
    }

    pub fn unknown(&self, db: &Connection, action: Action, attempt: &str) -> Result<()> {
        self.transition(db, action, attempt, &["sent"], "unknown")
    }

    pub fn cancel(&self, db: &Connection, action: Action, attempt: &str) -> Result<()> {
        self.transition(
            db,
            action,
            attempt,
            &["reserved", "sent", "unknown", "unsent"],
            "cancelled",
        )
    }

    /// Only a reservation which never crossed the send fence is retryable.
    pub fn unsent(&self, db: &Connection, action: Action, attempt: &str) -> Result<()> {
        self.transition(db, action, attempt, &["reserved"], "unsent")
    }

    pub fn retry(
        &self,
        db: &Connection,
        action: Action,
        previous: &str,
        attempt: &str,
    ) -> Result<()> {
        let prior = self.current(db, action, previous)?;
        if prior.state != "unsent" || attempt.is_empty() || attempt == previous {
            return conflict("dispatch_not_retryable");
        }
        insert_attempt(db, action, &prior.operation, attempt)?;
        if db.execute(
            "UPDATE dispatch_actions SET attempt=? WHERE action=? AND operation=? AND attempt=?",
            params![attempt, action.name(), prior.operation, previous],
        )? != 1
        {
            return conflict("stale_dispatch_attempt");
        }
        Ok(())
    }

    /// Recording a late reply is deliberately separate from permission to act.
    pub fn record_reply(
        &self,
        db: &Connection,
        action: Action,
        attempt: &str,
        receipt: &Value,
    ) -> Result<()> {
        writing(db)?;
        if !receipt.is_object() {
            return invalid("invalid_dispatch_receipt");
        }
        if db.execute("UPDATE dispatch_attempts AS t SET receipt=?1,updated_ms=?2
                     WHERE action=?3 AND attempt=?4 AND state IN ('sent','unknown','completed','cancelled')
                     AND (receipt IS NULL OR receipt=?1) AND EXISTS(
                        SELECT 1 FROM dispatch_actions a WHERE a.uid=?5 AND a.source=?6 AND a.slot=?7
                        AND a.action=t.action AND a.operation=t.operation)",
                     params![receipt.to_string(),now_ms(),action.name(),attempt,self.uid,self.source,sql_number(self.slot)?])?!=1 {
            return conflict("conflicting_dispatch_receipt");
        }
        Ok(())
    }

    /// Commit the receipt and the source-to-order link in the caller's own
    /// work transaction. Root is a local write and never needs a host send.
    pub fn complete(
        &self,
        db: &Connection,
        action: Action,
        attempt: &str,
        receipt: &Value,
    ) -> Result<()> {
        writing(db)?;
        db.execute_batch("SAVEPOINT dispatch_receipt")?;
        let result = self.commit_receipt(db, action, attempt, receipt);
        if result.is_err() {
            db.execute_batch("ROLLBACK TO dispatch_receipt")?;
        }
        db.execute_batch("RELEASE dispatch_receipt")?;
        result
    }

    fn commit_receipt(
        &self,
        db: &Connection,
        action: Action,
        attempt: &str,
        receipt: &Value,
    ) -> Result<()> {
        let prior = self.current(db, action, attempt)?;
        if prior.state == "completed" && prior.receipt.as_ref() == Some(receipt) {
            return Ok(());
        }
        if !receipt.is_object() || prior.receipt.as_ref().is_some_and(|r| r != receipt) {
            return conflict("conflicting_dispatch_receipt");
        }
        let allowed: &[&str] = match action {
            Action::Manager => &["sent", "unknown"],
            Action::Root => &["reserved"],
        };
        self.transition(db, action, attempt, allowed, "completed")?;
        self.record_reply(db, action, attempt, receipt)?;
        if action == Action::Root {
            let order = receipt
                .get("goal")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::Request("missing_dispatch_goal".into()))?;
            let now = now_ms();
            if db.execute("INSERT INTO order_dispatch(uid,order_id,source,slot,intent,constraints_json,created_ms,updated_ms)
                      SELECT uid,?4,source,slot,'registered',constraints_json,?5,?5
                      FROM dispatch_items WHERE uid=?1 AND source=?2 AND slot=?3
                      ON CONFLICT(uid,order_id) DO UPDATE SET source=excluded.source,slot=excluded.slot,
                      constraints_json=excluded.constraints_json,updated_ms=excluded.updated_ms
                      WHERE order_dispatch.source IS NULL",
                      params![self.uid,self.source,sql_number(self.slot)?,order,now])?!=1 {
                return conflict("unbound_dispatch_item");
            }
        }
        Ok(())
    }
}

fn insert_attempt(db: &Connection, action: Action, operation: &str, attempt: &str) -> Result<()> {
    db.execute(
        "INSERT INTO dispatch_attempts(action,operation,attempt,state,created_ms,updated_ms)
                VALUES(?1,?2,?3,'reserved',?4,?4)",
        params![action.name(), operation, attempt, now_ms()],
    )?;
    Ok(())
}

/// Only references go into the outbox. Consumers re-check the current order,
/// audience and version before materializing a private report.
#[derive(Clone, Copy)]
pub struct OrderEvent<'a> {
    pub uid: &'a str,
    pub order_id: &'a str,
    pub kind: &'a str,
    pub object: &'a str,
    pub version: u64,
    pub audience: &'a str,
}
impl OrderEvent<'_> {
    pub fn enqueue(&self, db: &Connection) -> Result<bool> {
        writing(db)?;
        if [
            self.uid,
            self.order_id,
            self.kind,
            self.object,
            self.audience,
        ]
        .iter()
        .any(|id| id.is_empty())
        {
            return invalid("invalid_order_event");
        }
        Ok(db.execute("INSERT INTO order_events(uid,order_id,kind,object,version,audience,created_ms)
             VALUES(?,?,?,?,?,?,?) ON CONFLICT(uid,order_id,kind,object,version,audience) DO NOTHING",
             params![self.uid,self.order_id,self.kind,self.object,sql_number(self.version)?,self.audience,now_ms()])?==1)
    }
}

#[cfg(test)]
mod tests;
