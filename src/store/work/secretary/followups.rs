//! Delivery requests belong to the goal. A reminder uses the same revision
//! and due time as its matter. Neither one is a grant to write externally.
use super::*;

pub(super) const CHILD_WAIT: (&str, &str) = ("waiting_member", "等待成员汇报");

pub(super) fn linked_child_wait(tx: &Transaction<'_>, scope: &Value, body: &Value) -> Result<bool> {
    let project = field(scope, "project")?;
    let uid = field(scope, "instance")?;
    let id = field(body, "order_id")?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM secretary_matters m JOIN project_instances i ON i.uid=m.uid
         WHERE m.uid=? AND i.project=? AND m.order_id=? AND m.state NOT IN ('done','cancelled'))",
        params![uid, project, id],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    let Some(p) = Store::query_project(tx, project)? else {
        return Ok(false);
    };
    let board = Board::load(tx, &p)?;
    Ok(board
        .orders
        .iter()
        .any(|o| o.id == id && body["version"] == o.version && waiting_on_children(&board, o)))
}

pub(super) fn waiting_on_children(board: &Board, root: &Order) -> bool {
    root.state == "WAITING"
        && root.parent.is_none()
        && !root.hold
        && !root.approval
        && root.reconciliation.is_none()
        && root.meeting_waits.is_empty()
        && root.staffing_waits.is_empty()
        && root.scope_request["status"] != "pending"
        && root.reportable_question().is_none()
        && board.orders.iter().any(|o| {
            o.parent.as_ref() == Some(&root.id)
                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
        })
}

// Repair only the automatic follow-up state. A user's own next step,
// delivery history, deadline and notification cursor are all independent.
pub(in crate::store::work) fn restore_waits(
    tx: &Transaction<'_>,
    project: &str,
    uid: &str,
    board: &mut Board,
) -> Result<()> {
    board.restore_question_intent(tx, project)?;
    for root in board
        .orders
        .iter()
        .filter(|o| waiting_on_children(board, o))
    {
        tx.execute(
            "UPDATE secretary_matters AS m SET state=?,next_action=?,waiting_for=nullif(?,'')
             WHERE m.uid=? AND m.project=? AND m.order_id=? AND m.state='waiting_user'
             AND m.next_action=? AND coalesce(m.waiting_for,'0')='0'
             AND EXISTS(SELECT 1 FROM secretary_messages s WHERE s.seq=m.source_seq
                AND s.body->>'waiting_for' IS NULL AND s.body->>'next' IS NULL)",
            params![
                CHILD_WAIT.0,
                CHILD_WAIT.1,
                root.owner,
                uid,
                project,
                root.id,
                events::state("WAITING").1
            ],
        )?;
    }
    Ok(())
}

pub(in crate::store) fn initialize_followups(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "secretary_followups")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE secretary_followups(
            op TEXT PRIMARY KEY REFERENCES secretary_requests(op),uid TEXT NOT NULL,
            order_id TEXT NOT NULL,deliveries TEXT NOT NULL,UNIQUE(uid,order_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::FOLLOWUP_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn matter(tx: &Transaction<'_>, plan: &mut Value, time: i64) -> Result<Value> {
    let text = plan["pending"]
        .as_array()
        .and_then(|steps| steps.last())
        .and_then(|s| s["outcome"].as_str())
        .ok_or_else(|| Error::Request("missing_goal".into()))?;
    let mut input = json!({"text":text});
    if let Some(zone) = plan["follow_up"]["timezone"].as_str() {
        let offset = events::offset(zone)?;
        let due = tomorrow(time, offset);
        let date: String = tx.query_row(
            "SELECT strftime('%Y-%m-%d %H:%M',? / 1000,'unixepoch')",
            [due + offset],
            |r| r.get(0),
        )?;
        input["due_ms"] = json!(due);
        input["timezone"] = json!(zone);
        let label = format!("{date} {zone}");
        plan["follow_up"]["due_ms"] = json!(due);
        plan["follow_up"]["local_time"] = json!(label);
    }
    Ok(input)
}

fn tomorrow(now: i64, offset: i64) -> i64 {
    const DAY: i64 = 86_400_000;
    let midnight = (now + offset).div_euclid(DAY) * DAY - offset;
    midnight + DAY + 9 * 3_600_000
}

pub(super) fn record(tx: &Transaction<'_>, plan: &Value, outcome: &Value) -> Result<()> {
    tx.execute(
        "INSERT INTO secretary_followups VALUES(?,?,?,?)",
        params![
            field(plan, "operation_id")?,
            field(plan, "instance")?,
            field(outcome, "id")?,
            plan["follow_up"]["deliveries"].to_string()
        ],
    )?;
    Ok(())
}

pub(super) fn summary(f: &Value) -> String {
    let mut notes = String::new();
    for request in f["deliveries"].as_array().into_iter().flatten() {
        if request["method"] == "archive" {
            notes.push_str("已登记源码包需求。");
        } else if let Some(base) = request["base_ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("refs/heads/"))
        {
            notes.push_str(&format!("已登记向 {base} 提 PR 的需求，不合并。"));
        }
    }
    if !notes.is_empty() {
        notes.push_str("正式版本获批后还需分别核对交付目标和授权。");
    }
    if let Some(date) = f["local_time"].as_str() {
        notes.push_str(&format!("将于 {date} 汇报进度。"));
    }
    notes
}

pub(in crate::store::work) fn annotate(db: &Connection, uid: &str, view: &mut Value) -> Result<()> {
    let mut q = db.prepare(
        "SELECT order_id,deliveries FROM secretary_followups WHERE uid=? AND deliveries!='[]'",
    )?;
    let requests = q
        .query_map([uid], |r| {
            Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    for order in view["orders"].as_array_mut().into_iter().flatten() {
        if let Some(data) = order["id"].as_str().and_then(|id| requests.get(id)) {
            order["delivery_requests"] = data.clone();
        }
    }
    Ok(())
}

pub(in crate::store::work) fn brief(
    db: &Connection,
    uid: &str,
    id: &str,
    order: &mut Value,
) -> Result<()> {
    if let Some(requests)=db.query_row(
        "SELECT deliveries FROM secretary_followups WHERE uid=? AND order_id=? AND deliveries!='[]'",
        params![uid,id],|r|stored_json(r.get(0)?)).optional()?{
        order["delivery_requests"]=requests;
    }
    Ok(())
}

// A completed development order can still have open work for the user.
// Consume this event once, leaving the ordinary order transition unchanged.
pub(super) fn accepted(
    tx: &Transaction<'_>,
    uid: &str,
    order: &str,
    seq: i64,
    now: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE secretary_matters AS m SET state='review',waiting_for=NULL,
            next_action=CASE WHEN f.deliveries!='[]' THEN '核对正式版本和待交付目标' ELSE '按期汇报验收结果' END,
            updated_ms=?1,since_event=?2
         FROM secretary_followups f
         WHERE m.uid=?3 AND m.order_id=?4 AND m.op=f.op AND m.since_event<?2
           AND m.state NOT IN ('done','cancelled')
           AND (f.deliveries!='[]' OR (m.due_ms IS NOT NULL AND m.reminded IS NULL))",
        params![now,seq,uid,order])?;
    Ok(())
}

pub(super) fn report(tx: &Transaction<'_>, row: &mut Value, now: i64) -> Result<()> {
    let Some((id, delivery)) = tx
        .query_row(
            "SELECT f.order_id,f.deliveries!='[]' FROM secretary_followups f
         JOIN secretary_matters m ON m.op=f.op AND m.uid=f.uid AND m.order_id=f.order_id
         WHERE m.id=? AND m.uid=?",
            params![field(row, "matter_id")?, row["instance"].as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?
    else {
        return Ok(());
    };
    let uid = field(row, "instance")?;
    let project = field(row, "project")?;
    let Some(p) = Store::query_project(tx, project)? else {
        return Ok(());
    };
    if knowledge::uid(tx, project)? != uid {
        return Ok(());
    }
    let board = Board::load(tx, &p)?;
    let Some(o) = board.orders.iter().find(|o| o.id == id) else {
        return Ok(());
    };
    let state = if o.state == "READY" && !board.blockers(o, &p).is_empty() {
        "LOCKED"
    } else {
        o.state.as_str()
    };
    let label = match state {
        "ACCEPTED" => "已验收",
        "SUBMITTED" => "已提交，等待验收",
        "RUNNING" => "执行中",
        "WAITING" if waiting_on_children(&board, o) => CHILD_WAIT.1,
        "WAITING" => "等待答复",
        "FAILED" => "执行失败",
        "LOCKED" => "等待解除阻塞",
        "READY" => "已就绪",
        _ => state,
    };
    let children = board
        .orders
        .iter()
        .filter(|c| c.parent.as_ref() == Some(&id));
    let total = children.clone().count();
    let accepted = children.filter(|c| c.state == "ACCEPTED").count();
    let mut status = json!({"order_id":id,"state":state,"version":o.version,"owner":o.owner,
        "children":total,"accepted_children":accepted});
    let mut summary = format!("{project} 的「{}」{label}。", field(row, "goal")?);
    if total > 0 {
        summary.push_str(&format!("子单已验收 {accepted}/{total}。"));
    }
    if p.snapshot_id.is_some() {
        let head = promotion::head(tx, uid)?;
        status["project_revision"] = head["revision"].clone();
        status["project_snapshot_id"] = head["snapshot_id"].clone();
        summary.push_str(&format!("项目当前正式版本为 v{}。", head["revision"]));
        if let Some(g) = &o.integration {
            status["promoted_revision"] = g["promoted_revision"].clone();
            status["verification_run"] = g["verification"]["run"].clone();
        }
    }
    if state == "ACCEPTED" && !delivery {
        tx.execute(
            "UPDATE secretary_matters SET state='done',next_action='已汇报验收结果',updated_ms=?
            WHERE id=? AND revision=? AND state='review'",
            params![now, field(row, "matter_id")?, row["revision"].as_i64()],
        )?;
        row["next"] = json!("已汇报验收结果");
    } else {
        summary.push_str(&format!("下一步，{}。", field(row, "next")?));
    }
    row["summary"] = json!(summary);
    row["progress"] = status;
    Ok(())
}

#[test]
fn morning_uses_the_next_local_calendar_day_even_before_nine() {
    let hour = 3_600_000;
    assert_eq!(tomorrow(0, 8 * hour), 25 * hour);
    assert_eq!(tomorrow(16 * hour - 1, 8 * hour), 25 * hour);
    assert_eq!(tomorrow(16 * hour, 8 * hour), 49 * hour);
    assert_eq!(tomorrow(0, -7 * hour / 2), 25 * hour / 2);
    assert_eq!(tomorrow(9 * hour, 0), 33 * hour);
}
