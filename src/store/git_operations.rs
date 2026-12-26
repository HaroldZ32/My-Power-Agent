//! Single-use human authorization for an exact Git operation. This ledger is
//! deliberately separate from the matching rules for legacy branch grants:
//! a Leader cannot consume, issue, or broaden one through MCP.
use super::*;
use crate::orchestrator::git::delivery::{Binding, Intent};

#[derive(Debug, Clone)]
pub enum GitCommand {
    CheckDeletion,
    InFlight,
    Lookup {
        request_id: String,
        intent: Intent,
    },
    Prepare {
        request_id: String,
        binding: Box<Binding>,
    },
    Get(String),
    Approve {
        id: String,
        digest: String,
    },
    Revoke(String),
    Reserve(String),
    Issue {
        id: String,
        candidate: String,
    },
    Complete(String),
    Failed {
        id: String,
        reason: String,
    },
}

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS git_operations(
        id TEXT PRIMARY KEY, uid TEXT NOT NULL, actor TEXT NOT NULL,
        request_id TEXT NOT NULL, request_hash TEXT NOT NULL,
        repository TEXT NOT NULL, target_ref TEXT NOT NULL,
        binding TEXT NOT NULL, digest TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('pending','approved','reserved','issued','applied','revoked','failed')),
        created_ms INTEGER NOT NULL, approved_ms INTEGER, reserved_ms INTEGER, issued_ms INTEGER,
        used_ms INTEGER, revoked_ms INTEGER, candidate TEXT, receipt TEXT,
        UNIQUE(uid,actor,request_id)
    );
    CREATE UNIQUE INDEX IF NOT EXISTS git_write_in_flight
      ON git_operations(repository,target_ref) WHERE state IN ('reserved','issued');
    ")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::GIT_WRITER],
    )?;
    tx.commit()
}

fn read(db: &Connection, uid: &str, id: &str) -> Result<Value> {
    let op:Value=db.query_row("SELECT state,request_id,binding,digest,created_ms,approved_ms,reserved_ms,issued_ms,
        used_ms,revoked_ms,candidate,receipt FROM git_operations WHERE uid=? AND actor='0' AND id=?",
        params![uid,id],|r|{
            let state:String=r.get(0)?;
            let binding=stored_json(r.get(2)?)?;
            let receipt:Option<String>=r.get(11)?;
            Ok(json!({
                "operation_id":id,"project_uid":uid,"actor":"0","state":state,
                "request_id":r.get::<_,String>(1)?,"binding":binding,
                "digest":r.get::<_,String>(3)?,"created_ms":r.get::<_,i64>(4)?,
                "approved_ms":r.get::<_,Option<i64>>(5)?,"reserved_ms":r.get::<_,Option<i64>>(6)?,
                "issued_ms":r.get::<_,Option<i64>>(7)?,"used_ms":r.get::<_,Option<i64>>(8)?,
                "revoked_ms":r.get::<_,Option<i64>>(9)?,"candidate":r.get::<_,Option<String>>(10)?,
                "receipt":receipt.map(stored_json).transpose()?,
                "needs_reconciliation":state=="issued"
            }))
        }).optional()?.ok_or_else(||Error::NotFound("git_operation_not_found".into()))?;
    if op["digest"] != sha256_hex(&op["binding"].to_string()) || op["binding"]["project_uid"] != uid
    {
        return conflict("git_invalid_binding");
    }
    Ok(op)
}

fn lookup(db: &Connection, uid: &str, request: &str, intent: &Intent) -> Result<Option<Value>> {
    validate_request_id(request)?;
    let prior: Option<(String, String)> = db
        .query_row(
            "SELECT id,request_hash FROM git_operations WHERE uid=? AND actor='0' AND request_id=?",
            params![uid, request],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, hash)) = prior else {
        return Ok(None);
    };
    check_request_match(&hash, &sha256_hex(&json!(intent).to_string()))?;
    read(db, uid, &id).map(Some)
}

pub(in crate::store) fn check_deletion(db: &Connection, project: &str) -> Result<()> {
    if work::migration_pending(db, project)? {
        return conflict("migration_paused");
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM git_operations g JOIN project_instances i ON g.uid=i.uid
        WHERE i.project=? AND g.state IN ('reserved','issued'))",
        [project],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("git_target_in_flight");
    }
    Ok(())
}

pub(super) fn execute(
    db: &mut Connection,
    project: String,
    cmd: GitCommand,
) -> Result<ControlOutcome> {
    validate_project_name(&project)?;
    let tx = db.transaction()?;
    let (uid,status):(String,String)=tx.query_row(
        "SELECT uid,status FROM project_instances JOIN projects ON project=name WHERE project=?",
        [&project],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or_else(||Error::NotFound("project_not_found".into()))?;
    if status == "aborted"
        && !matches!(
            cmd,
            GitCommand::CheckDeletion
                | GitCommand::InFlight
                | GitCommand::Get(_)
                | GitCommand::Revoke(_)
                | GitCommand::Complete(_)
                | GitCommand::Failed { .. }
        )
    {
        return conflict("project_aborted");
    }
    if matches!(
        cmd,
        GitCommand::Prepare { .. }
            | GitCommand::Approve { .. }
            | GitCommand::Reserve(_)
            | GitCommand::Issue { .. }
    ) {
        if work::migration_pending(&tx, &project)? {
            return conflict("migration_paused");
        }
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot_projects WHERE uid=?)",
            [&uid],
            |r| r.get::<_, bool>(0),
        )? {
            return conflict("snapshot_requires_version_delivery");
        }
    }
    let now = now_ms();
    let mut events = vec![];
    let id = match cmd {
        GitCommand::InFlight => {
            let mut stmt = tx.prepare(
                "SELECT id,request_id,state,target_ref FROM git_operations
                 WHERE uid=? AND actor='0' AND state IN ('reserved','issued')
                 ORDER BY created_ms,id",
            )?;
            let rows = stmt
                .query_map([&uid], |row| {
                    Ok(json!({
                        "operation_id":row.get::<_,String>(0)?,
                        "request_id":row.get::<_,String>(1)?,
                        "state":row.get::<_,String>(2)?,
                        "target_ref":row.get::<_,String>(3)?
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(ControlOutcome::plain(
                json!({"project_uid":uid,"operations":rows}),
            ));
        }
        GitCommand::CheckDeletion => {
            check_deletion(&tx, &project)?;
            return Ok(ControlOutcome::plain(Value::Null));
        }
        GitCommand::Lookup { request_id, intent } => {
            return Ok(ControlOutcome::plain(
                lookup(&tx, &uid, &request_id, &intent)?
                    .unwrap_or_else(|| json!({"project_uid":uid})),
            ));
        }
        GitCommand::Prepare {
            request_id,
            binding,
        } => {
            if binding.project_uid != uid {
                return conflict("stale_project_instance");
            }
            if let Some(prior) = lookup(&tx, &uid, &request_id, &binding.intent)? {
                return Ok(ControlOutcome::plain(prior));
            }
            let id = mint_random_hex(16)?;
            let body = json!(binding).to_string();
            let digest = sha256_hex(&body);
            tx.execute("INSERT INTO git_operations
                (id,uid,actor,request_id,request_hash,repository,target_ref,binding,digest,state,created_ms)
                VALUES(?,?,'0',?,?,?,?,?,?,'pending',?)",
                params![id,uid,request_id,sha256_hex(&json!(binding.intent).to_string()),
                    binding.repository_id,binding.intent.target_ref,body,digest,now])?;
            id
        }
        GitCommand::Get(id) => id,
        GitCommand::Approve { id, digest } => {
            let op = read(&tx, &uid, &id)?;
            if op["digest"] != digest {
                return conflict("git_approval_mismatch");
            }
            if op["state"] == "revoked" {
                return conflict("git_grant_revoked");
            }
            tx.execute("UPDATE git_operations SET state='approved',approved_ms=? WHERE id=? AND state='pending'",params![now,id])?;
            id
        }
        GitCommand::Revoke(id) => {
            let op = read(&tx, &uid, &id)?;
            if op["issued_ms"].is_number() {
                return conflict("git_write_already_issued");
            }
            tx.execute("UPDATE git_operations SET state='revoked',revoked_ms=? WHERE id=? AND state!='revoked'",params![now,id])?;
            id
        }
        GitCommand::Reserve(id) => {
            let op = read(&tx, &uid, &id)?;
            match op["state"].as_str() {
                Some("approved") => {
                    let changed=tx.execute("UPDATE OR IGNORE git_operations SET state='reserved',reserved_ms=? WHERE id=? AND state='approved'",params![now,id])?;
                    if changed != 1 {
                        return conflict("git_target_in_flight");
                    }
                }
                Some("reserved" | "issued" | "applied") => {}
                Some("revoked") => return conflict("git_grant_revoked"),
                _ => return conflict("git_grant_required"),
            }
            id
        }
        GitCommand::Issue { id, candidate } => {
            let n = tx.execute(
                "UPDATE git_operations SET state='issued',candidate=?,issued_ms=?
                WHERE id=? AND uid=? AND actor='0' AND state='reserved' AND approved_ms IS NOT NULL
                  AND revoked_ms IS NULL AND used_ms IS NULL",
                params![candidate, now, id, uid],
            )?;
            if n != 1 {
                return conflict("git_grant_not_reserved");
            }
            id
        }
        GitCommand::Failed { id, reason } => {
            // Only called for a known failure before commit was sent. An
            // interrupted or ambiguous commit must stay in the issued state.
            let receipt = json!({"operation_id":id,"error":reason,"recorded_ms":now});
            let n=tx.execute("UPDATE git_operations SET state='failed',receipt=? WHERE id=? AND uid=? AND state='issued'",
                params![receipt.to_string(),id,uid])?;
            if n != 1 {
                return conflict("git_write_not_issued");
            }
            id
        }
        GitCommand::Complete(id) => {
            let op = read(&tx, &uid, &id)?;
            if op["state"] == "issued" {
                let receipt = work::record_receipt(
                    &tx,
                    &project,
                    "git.apply",
                    op["request_id"]
                        .as_str()
                        .ok_or_else(|| Error::Conflict("git_invalid_binding".into()))?,
                    json!({"operation_id":id,"project_uid":uid,"digest":op["digest"],
                        "source_commit":op["binding"]["source_commit"],"commit":op["candidate"],
                        "target_ref":op["binding"]["target_ref"]}),
                )?;
                tx.execute(
                    "UPDATE git_operations SET state='applied',receipt=?,used_ms=? WHERE id=? AND state='issued'",
                    params![receipt.to_string(),receipt["recorded_ms"].as_i64(),id]
                )?;
                events.push(StoreEvent {
                    project_name: project,
                    kind: "git_branch_applied".into(),
                    agent_id: None,
                    payload: receipt,
                });
            } else if op["state"] != "applied" {
                return conflict("git_write_not_issued");
            }
            id
        }
    };
    let value = read(&tx, &uid, &id)?;
    tx.commit()?;
    Ok(ControlOutcome {
        value,
        wake: None,
        events,
    })
}
