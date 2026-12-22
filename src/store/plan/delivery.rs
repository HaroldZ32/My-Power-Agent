//! A dispatch pins a resident appointment. Only that member can attach the
//! single immutable delivery for review on this revision.
use super::*;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "plan_deliveries")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE plan_deliveries(
            submission INTEGER PRIMARY KEY REFERENCES submissions(id) ON DELETE CASCADE,
            order_id INTEGER NOT NULL, revision INTEGER NOT NULL, owner TEXT NOT NULL,
            identity TEXT NOT NULL, hired_ms INTEGER NOT NULL, retired INTEGER NOT NULL DEFAULT 0,
            request_id TEXT, delivery TEXT, UNIQUE(order_id,revision),
            FOREIGN KEY(order_id,revision) REFERENCES work_order_versions(order_id,revision) ON DELETE CASCADE);
         CREATE INDEX active_plan_delivery ON plan_deliveries(owner) WHERE retired=0;
         CREATE TRIGGER plan_member_left AFTER DELETE ON project_members BEGIN
            UPDATE plan_deliveries SET retired=1 WHERE owner=old.agent_id AND retired=0;
         END;
         CREATE TRIGGER plan_member_changed AFTER UPDATE ON project_members
            WHEN old.project_name!=new.project_name OR old.is_leader!=new.is_leader
                OR old.hired_ms!=new.hired_ms OR old.agent_id!=new.agent_id BEGIN
            UPDATE plan_deliveries SET retired=1 WHERE owner=old.agent_id AND retired=0;
         END;"
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::PLAN_DELIVERY_WRITER],
    )?;
    tx.commit()
}

pub(in crate::store) fn bind(
    db: &Connection,
    project: &str,
    dispatch: i64,
    assignment: &Value,
) -> Result<()> {
    let task = &assignment["task"];
    let n = db.execute(
        "INSERT INTO plan_deliveries(submission,order_id,revision,owner,identity,hired_ms)
        SELECT ?1,w.id,v.revision,m.agent_id,p.identity,m.hired_ms
        FROM work_orders w JOIN work_order_versions v ON w.id=v.order_id
        JOIN project_members m ON m.project_name=w.project_name
        JOIN person_profiles p ON p.agent=m.agent_id
        WHERE w.project_name=?2 AND w.task_id=?3 AND v.revision=?4 AND v.task_json=?5
          AND m.agent_id=?6 AND m.is_leader=0",
        params![
            dispatch,
            project,
            task["id"].as_str(),
            assignment["revision"].as_i64(),
            task.to_string(),
            task["owner"].as_str()
        ],
    )?;
    if n != 1 {
        return conflict("stale_plan_assignment");
    }
    Ok(())
}

pub(in crate::store) enum Status {
    Legacy,
    Stale,
    Awaiting,
    Submitted(Value),
}

pub(in crate::store) fn status(db: &Connection, dispatch: i64) -> Result<Status> {
    let row: Option<(bool,Option<String>)>=db.query_row(
        "SELECT d.retired=0 AND EXISTS(SELECT 1 FROM project_members m
          JOIN person_profiles p ON p.agent=m.agent_id JOIN work_orders w ON w.project_name=m.project_name
          WHERE w.id=d.order_id AND m.agent_id=d.owner AND m.is_leader=0
            AND p.identity=d.identity AND m.hired_ms=d.hired_ms),d.delivery
          FROM plan_deliveries d WHERE d.submission=?",
        [dispatch],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    Ok(match row {
        None => Status::Legacy,
        Some((false, _)) => Status::Stale,
        Some((true, None)) => Status::Awaiting,
        Some((true, Some(body))) => Status::Submitted(
            serde_json::from_str(&body)
                .map_err(|_| Error::Request("invalid_plan_delivery".into()))?,
        ),
    })
}

pub(super) fn submit(
    db: &mut Connection,
    project: &ProjectRecord,
    task: &Task,
    dispatch: i64,
    req: &Value,
) -> Result<EventOutcome> {
    let request = name(req.get("request_id"), "invalid_request_id")?;
    if req["submission_id"] != dispatch {
        return conflict("stale_plan_assignment");
    }
    let proof = req["evidence"]
        .as_str()
        .filter(|s| single_line(s))
        .ok_or_else(|| Error::Request("invalid_delivery_evidence".into()))?;
    let tx = db.transaction()?;
    match status(&tx, dispatch)? {
        Status::Legacy => return conflict("confirm_plan_assignment"),
        Status::Stale => return conflict("stale_plan_assignment"),
        Status::Submitted(earlier) => {
            if earlier["request_id"] != request {
                return conflict("task_already_submitted");
            }
            if earlier["evidence"] != proof {
                return conflict("request_id_conflict");
            }
            return Ok((earlier, None, vec![]));
        }
        Status::Awaiting => {}
    }
    let result = json!({"delivery_id":format!("PD-{}",mint_random_hex(12)?),
        "task_id":task.id,"revision":req["revision"],"owner":task.owner,
        "submission_id":dispatch,"request_id":request,"evidence":proof,"created_ms":now_ms()});
    let n = tx.execute(
        "UPDATE plan_deliveries SET request_id=?,delivery=?
        WHERE submission=? AND retired=0 AND delivery IS NULL",
        params![request, result.to_string(), dispatch],
    )?;
    if n != 1 {
        return conflict("stale_plan_assignment");
    }
    tx.commit()?;
    Ok((
        result,
        None,
        vec![StoreEvent {
            project_name: project.name.clone(),
            agent_id: project.leader_id.clone(),
            kind: "work_inbox".into(),
            payload: json!({"plan":true}),
        }],
    ))
}
