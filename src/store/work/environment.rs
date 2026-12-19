//! The claim records immutable inputs. The scheduler, host adapter and
//! authenticated tool server fill separate, write-once observations. A
//! previously stored model reply is never a source for these fields.
use super::*;
use crate::orchestrator::{environment::RunUpdate, HarnessKind};

pub(in crate::store) fn initialize_environments(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "run_environments")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE run_environments(
            run TEXT PRIMARY KEY REFERENCES work_runs(id) ON DELETE CASCADE,
            claim TEXT NOT NULL,host TEXT,session TEXT,mcp_protocol TEXT);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::ENVIRONMENT_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn claim(db: &Connection, p: &ProjectRecord, job: &Value) -> Result<()> {
    let snapshot = &job["snapshot"];
    let deps: Vec<_> = job["dependencies"].as_array().into_iter().flatten().map(|d|
        json!({"id":d["id"],"version":d["version"],"commit":d["commit"],"snapshot_id":d["snapshot_id"]})
    ).collect();
    let seat = &job["seat"];
    let claim = json!({
        "instance":knowledge::uid(db,&p.name)?,"order_version":job["order"]["version"],
        "acceptance":job["order"]["acceptance"],"dependencies":deps,
        "baseline":snapshot["baseline"],"input":snapshot["input"],"revision":snapshot["revision"],
        "mpa_version":env!("CARGO_PKG_VERSION"),"writer":database::MAILBOX_WRITER,
        "harness":seat["harness"],"requested_model":seat["model"].as_str().and_then(crate::orchestrator::environment::model)
    });
    db.execute(
        "INSERT INTO run_environments(run,claim) VALUES(?,?)",
        params![field(job, "run")?, claim.to_string()],
    )?;
    Ok(())
}

pub(super) fn observe(db: &Connection, run: &str, update: RunUpdate) -> Result<ControlOutcome> {
    let (column, value) = match update {
        RunUpdate::Host(info) => ("host", json!(info).to_string()),
        RunUpdate::Session(info) => ("session", json!(info).to_string()),
        RunUpdate::Mcp(version) => {
            if !crate::orchestrator::environment::MCP_VERSIONS.contains(&version.as_str()) {
                return invalid("unknown_mcp_protocol");
            }
            ("mcp_protocol", version)
        }
    };
    let n=db.execute(&format!(
        "UPDATE run_environments SET {column}=? WHERE run=? AND {column} IS NULL
         AND EXISTS(SELECT 1 FROM work_runs w JOIN projects p ON p.name=w.project
            WHERE w.id=run_environments.run AND w.ended_ms IS NULL AND w.result IS NULL AND p.status IN ('active','paused'))"
    ), params![value,run])?;
    if n != 1 {
        return conflict("stale_run_observation");
    }
    Ok(ControlOutcome::plain(json!({})))
}

pub(super) fn history(db: &Connection, p: &ProjectRecord, req: &Value) -> Result<Value> {
    let uid = knowledge::uid(db, &p.name)?;
    if req.get("expected_instance").is_some() && req["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let after = match req.get("after") {
        None => 0,
        Some(n) => n
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| Error::Request("invalid_cursor".into()))?,
    };
    let filter = |key| req.get(key).map(|_| field(req, key)).transpose();
    let mut st=db.prepare(
        "SELECT w.rowid,w.id,w.owner,w.order_id,w.started_ms,w.ended_ms,e.claim,e.host,e.session,e.mcp_protocol
         FROM work_runs w LEFT JOIN run_environments e ON e.run=w.id
         WHERE w.project=?1 AND w.rowid>?2 AND (?3 IS NULL OR w.id=?3)
           AND (?4 IS NULL OR w.order_id=?4) ORDER BY w.rowid LIMIT 8"
    )?;
    let items = st
        .query_map(
            params![p.name, after, filter("run")?, filter("order_id")?],
            |row| {
                let record = |i| {
                    row.get::<_, Option<String>>(i)?
                        .map(stored_json)
                        .transpose()
                };
                Ok(
                    json!({"seq":row.get::<_,i64>(0)?,"run":row.get::<_,String>(1)?,
            "owner":row.get::<_,String>(2)?,"order_id":row.get::<_,String>(3)?,
            "started_ms":row.get::<_,i64>(4)?,"ended_ms":row.get::<_,Option<i64>>(5)?,
            "claim":record(6)?,"host":record(7)?,"session":record(8)?,
            "mcp_protocol":row.get::<_,Option<String>>(9)?}),
                )
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"items":items,"instance":uid}))
}

impl Board {
    pub(super) fn set_runtime(&mut self, p: &ProjectRecord, req: &Value) -> Result<Value> {
        if !self.enabled || !matches!(p.status.as_str(), "active" | "paused") {
            return conflict("requires_work_project");
        }
        if req.as_object().is_none_or(|m| {
            m.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "action"
                        | "agent"
                        | "harness"
                        | "model"
                        | "expected_instance"
                        | "request_id"
                        | "version"
                )
            })
        }) {
            return invalid("invalid_runtime_setting");
        }
        let agent = field(req, "agent")?;
        if !self.seats.contains_key(agent) {
            return invalid("agent_not_in_project");
        }
        let harness = HarnessKind::parse(field(req, "harness")?).map_err(Error::Request)?;
        let model = match req.get("model") {
            Some(Value::Null) => None,
            Some(Value::String(name)) => Some(
                crate::orchestrator::environment::model(name)
                    .ok_or_else(|| Error::Request("invalid_model".into()))?,
            ),
            _ => return invalid("invalid_model"),
        };
        let seat = Seat {
            harness: harness.as_str().into(),
            model,
        };
        let active = self
            .orders
            .iter()
            .find(|o| o.owner == agent && o.run.is_some())
            .and_then(|o| o.run.clone());
        if active.is_some() {
            self.pending_runtimes.insert(agent.into(), seat.clone());
        } else {
            self.seats.insert(agent.into(), seat.clone());
        }
        Ok(json!({"agent":agent,"after_run":active,"runtime":seat}))
    }
}
