//! Durable mailbox-side event processing. The broadcast bus only signals
//! availability. The cursor and its notifications commit together.
use super::continuity::message;
use super::*;

const DAY: i64 = 86_400_000;
const PAGE: i64 = 64;

pub(super) fn offset(zone: &str) -> Result<i64> {
    if zone == "UTC" {
        return Ok(0);
    }
    let Some(s) = zone.strip_prefix("UTC") else {
        return invalid("invalid_timezone");
    };
    if s.len() != 6
        || !s.is_ascii()
        || !matches!(&s[..1], "+" | "-")
        || &s[3..4] != ":"
        || !s[1..3]
            .bytes()
            .chain(s[4..].bytes())
            .all(|b| b.is_ascii_digit())
    {
        return invalid("invalid_timezone");
    }
    let h = s[1..3].parse::<i64>().unwrap();
    let m = s[4..].parse::<i64>().unwrap();
    if h > 14 || m >= 60 || h == 14 && m > 0 {
        return invalid("invalid_timezone");
    }
    Ok((h * 60 + m) * 60_000 * if s.starts_with('-') { -1 } else { 1 })
}

fn next_daily(now: i64, minute: i64, zone: &str) -> Result<i64> {
    let local = now + offset(zone)?;
    let delta = (minute * 60_000 - local.rem_euclid(DAY)).rem_euclid(DAY);
    Ok(now + if delta == 0 { DAY } else { delta })
}

pub(super) fn latest(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT max(seq,coalesce((SELECT max(seq) FROM secretary_events),0))
        FROM secretary_cursor WHERE slot=1",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn subscribe(tx: &Transaction<'_>, req: &Value, uid: &str, now: i64) -> Result<Value> {
    let kind = field(req, "kind")?;
    if !matches!(kind, "blocked" | "accepted" | "failed" | "daily") {
        return invalid("invalid_subscription");
    }
    let enabled = flag(req, "enabled")?;
    let minute = req["minute"].as_i64().unwrap_or(540);
    if !(0..1440).contains(&minute) {
        return invalid("invalid_digest_time");
    }
    let zone = req["timezone"].as_str().unwrap_or("UTC");
    offset(zone)?;
    let next = if enabled && kind == "daily" {
        Some(next_daily(now, minute, zone)?)
    } else {
        None
    };
    // Reaffirming a live alert must not skip events still queued for tick().
    // A newly enabled alert starts at the current high-water mark.
    tx.execute("INSERT INTO secretary_subscriptions(uid,kind,enabled,after_seq,next_ms,minute,timezone)
        VALUES(?,?,?,?,?,?,?) ON CONFLICT(uid,kind) DO UPDATE SET enabled=excluded.enabled,
        after_seq=CASE WHEN secretary_subscriptions.enabled AND excluded.enabled AND excluded.kind!='daily'
            THEN secretary_subscriptions.after_seq ELSE excluded.after_seq END,
        next_ms=excluded.next_ms,minute=excluded.minute,timezone=excluded.timezone",
        params![uid,kind,enabled,latest(tx)?,next,minute,zone])?;
    Ok(json!({"kind":kind,"enabled":enabled,"next_ms":next,"timezone":zone,"minute":minute}))
}

pub(super) fn subscriptions(db: &Connection, req: &Value) -> Result<Value> {
    let uid = knowledge::uid(db, field(req, "project")?)?;
    let mut stmt = db.prepare(
        "SELECT kind,enabled,after_seq,notified_seq,next_ms,minute,timezone,last_ms
        FROM secretary_subscriptions WHERE uid=? ORDER BY kind",
    )?;
    let rows = stmt
        .query_map([uid], |r| {
            Ok(json!({
                "kind":r.get::<_,String>(0)?,"enabled":r.get::<_,bool>(1)?,
                "after_seq":r.get::<_,i64>(2)?,"notified_seq":r.get::<_,Option<i64>>(3)?,
                "next_ms":r.get::<_,Option<i64>>(4)?,"minute":r.get::<_,i64>(5)?,
                "timezone":r.get::<_,String>(6)?,"last_ms":r.get::<_,Option<i64>>(7)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"subscriptions":rows}))
}

pub(super) fn state(status: &str) -> (&'static str, &'static str) {
    match status {
        "WAITING" => ("waiting_user", "等待答复或解除阻塞"),
        "SUBMITTED" => ("review", "检查证据并验收"),
        "FAILED" => ("review", "检查失败原因"),
        "ACCEPTED" => ("done", "已验收"),
        "CANCELLED" => ("cancelled", "工单已撤销"),
        _ => ("waiting_member", "等待成员汇报"),
    }
}

pub(in crate::store::work) fn board_changes(
    db: &Connection,
    project: &str,
    board: &Board,
) -> Result<()> {
    if board.orders.is_empty() {
        return Ok(());
    }
    let uid = knowledge::uid(db, project)?;
    let interested: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM secretary_matters
        WHERE uid=?1 AND state NOT IN ('done','cancelled')) OR EXISTS(SELECT 1 FROM
        secretary_subscriptions WHERE uid=?1 AND enabled AND kind!='daily')",
        [&uid],
        |r| r.get(0),
    )?;
    let retain = briefing::enabled(db, &uid)?;
    let results = personal::reports::interested(db, &uid, board)?;
    if !interested && !retain && !results {
        return Ok(());
    }
    let prior: Option<String> = db
        .query_row(
            "SELECT body FROM work_boards WHERE project=?",
            [project],
            |r| r.get(0),
        )
        .optional()?;
    let previous = prior.map(decode::<Board>).transpose()?.unwrap_or_default();
    if results {
        personal::reports::changes(db, &uid, &previous, board)?;
    }
    let before: BTreeMap<_, _> = previous.orders.iter().map(|o| (&o.id, o)).collect();
    for o in &board.orders {
        let old = before.get(&o.id);
        let same = old.is_some_and(|v| {
            v.state == o.state && v.owner == o.owner && v.hold == o.hold && v.approval == o.approval
        });
        if retain && (!same || old.is_none_or(|v| v.version != o.version)) {
            briefing::order(db, &uid, o, board.version)?;
        }
        if !interested || same {
            continue;
        }
        let kind = match o.state.as_str() {
            "FAILED" => "failed",
            "ACCEPTED" => "accepted",
            "SUBMITTED" => "submitted",
            "WAITING" => "blocked",
            _ if o.hold || o.approval => "blocked",
            _ => "order",
        };
        let body = json!({"order_id":o.id,"version":o.version,"owner":o.owner,
            "state":o.state,"outcome":o.outcome,"note":o.note});
        db.execute(
            "INSERT INTO secretary_events(uid,project,kind,body) VALUES(?,?,?,?)",
            params![uid, project, kind, body.to_string()],
        )?;
    }
    Ok(())
}

fn consume(
    tx: &Transaction<'_>,
    scope: &Value,
    kind: &str,
    mut body: Value,
    now: i64,
) -> Result<()> {
    let seq = scope["event_id"].as_i64().unwrap();
    let uid = field(scope, "instance")?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_instances WHERE uid=?)",
        [uid],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    body["event_id"] = json!(seq);
    let mut kind = kind;
    if kind == "report" {
        let payload:Option<(String,Option<String>)>=tx.query_row(
            "SELECT s.payload,q.id FROM submissions s LEFT JOIN human_questions q ON q.submission_id=s.id WHERE s.id=?",
            [body["submission_id"].as_i64()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((text, qid)) = payload else {
            return Ok(());
        };
        body["text"] = json!(text);
        if let Some(q) = qid {
            body["question_id"] = json!(q);
            kind = "blocked";
        }
        // A report may prompt a check. Its text never decides or executes anything.
        tx.execute("UPDATE secretary_matters SET state='review',next_action='核对成员汇报',updated_ms=?
            WHERE uid=? AND waiting_for=? AND order_id IS NULL AND id NOT GLOB 'IQ-*' AND state='waiting_member' AND since_event<?",
            params![now,uid,body["sender"].as_str(),seq])?;
        message(tx, scope, "project", "report", &body, now)?;
    } else {
        // Old events did not record who was expected to respond. Keep the
        // subscription payload intact and resolve only its linked matter.
        let child_wait = kind == "blocked"
            && body["state"] == "WAITING"
            && followups::linked_child_wait(tx, scope, &body)?;
        let (state, next) = if child_wait {
            followups::CHILD_WAIT
        } else if kind == "blocked" {
            state("WAITING")
        } else {
            state(field(&body, "state")?)
        };
        let who = match state {
            "waiting_user" => Some("0"),
            "waiting_member" => body["owner"].as_str(),
            _ => None,
        };
        if state == "done" {
            followups::accepted(tx, uid, field(&body, "order_id")?, seq, now)?;
        }
        tx.execute(
            "UPDATE secretary_matters AS m SET state=?,next_action=?,waiting_for=?,updated_ms=?
            WHERE uid=? AND order_id=? AND state NOT IN ('done','cancelled') AND since_event<?
            AND (NOT ? OR EXISTS(SELECT 1 FROM secretary_messages s WHERE s.seq=m.source_seq
                AND s.body->>'waiting_for' IS NULL AND s.body->>'next' IS NULL))",
            params![
                state,
                next,
                who,
                now,
                uid,
                field(&body, "order_id")?,
                seq,
                child_wait
            ],
        )?;
    }
    if tx.execute(
        "UPDATE secretary_subscriptions SET notified_seq=?1,last_ms=?2
        WHERE uid=?3 AND kind=?4 AND enabled AND after_seq<?1 AND coalesce(notified_seq,0)<?1",
        params![seq, now, uid, kind],
    )? == 1
    {
        body["summary"] = json!(match kind {
            "accepted" => "工单已验收",
            "failed" => "工单失败，等待核对",
            _ => "项目有阻塞或请示",
        });
        message(tx, scope, "secretary", kind, &body, now)?;
    }
    Ok(())
}

fn reminders(tx: &Transaction<'_>, now: i64) -> Result<()> {
    let mut stmt=tx.prepare("SELECT id,revision,project,uid,goal,due_ms,timezone,source_seq,next_action
        FROM secretary_matters WHERE due_ms<=? AND reminded IS NULL AND state NOT IN ('done','cancelled')
        ORDER BY due_ms,id LIMIT ?")?;
    let rows = stmt
        .query_map(params![now, PAGE], |r| {
            Ok(json!({
                "matter_id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?,
                "project":r.get::<_,Option<String>>(2)?,"instance":r.get::<_,Option<String>>(3)?,
                "goal":r.get::<_,String>(4)?,"due_ms":r.get::<_,i64>(5)?,
                "timezone":r.get::<_,String>(6)?,"source_message_id":r.get::<_,i64>(7)?,
                "next":r.get::<_,String>(8)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for mut row in rows {
        if tx.execute(
            "UPDATE secretary_matters SET reminded=revision
            WHERE id=? AND revision=? AND reminded IS NULL",
            params![field(&row, "matter_id")?, row["revision"].as_i64()],
        )? == 1
        {
            row["summary"] = json!(format!("提醒你{}", field(&row, "goal")?));
            followups::report(tx, &mut row, now)?;
            message(tx, &row, "secretary", "reminder", &row, now)?;
        }
    }
    Ok(())
}

fn digest(tx: &Transaction<'_>, now: i64) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT s.uid,i.project,s.next_ms,s.minute,s.timezone FROM
         secretary_subscriptions s JOIN project_instances i ON i.uid=s.uid
         WHERE s.kind='daily' AND s.enabled AND s.next_ms<=? ORDER BY s.next_ms LIMIT ?",
    )?;
    let rows = stmt
        .query_map(params![now, PAGE], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (uid, project, due, minute, zone) in rows {
        let Some(p) = Store::query_project(tx, &project)? else {
            continue;
        };
        let board = Board::load(tx, &p)?;
        let mut counts = BTreeMap::<String, usize>::new();
        for o in &board.orders {
            *counts.entry(o.state.clone()).or_default() += 1;
        }
        let scope = json!({"instance":uid,"project":project});
        let summary = format!(
            "{project} 共 {} 张工单，已验收 {} 张，失败 {} 张，待答复 {} 张。",
            board.orders.len(),
            counts.get("ACCEPTED").unwrap_or(&0),
            counts.get("FAILED").unwrap_or(&0),
            counts.get("WAITING").unwrap_or(&0)
        );
        let msg = json!({"summary":summary,"counts":counts,"scheduled_ms":due,"timezone":zone,"version":board.version});
        let sent = message(tx, &scope, "secretary", "daily", &msg, now)?;
        tx.execute("UPDATE secretary_subscriptions SET next_ms=?,last_ms=?,notified_seq=? WHERE uid=? AND kind='daily'",
            params![next_daily(now,minute,&zone)?,now,sent,uid])?;
    }
    Ok(())
}

pub(super) fn tick(tx: &Transaction<'_>, now: i64) -> Result<Value> {
    briefing::collect(tx)?;
    let before = tx.query_row("SELECT seq FROM secretary_cursor WHERE slot=1", [], |r| {
        r.get::<_, i64>(0)
    })?;
    let mut stmt = tx.prepare(
        "SELECT seq,uid,project,kind,body FROM secretary_events
                             WHERE seq>? ORDER BY seq LIMIT ?",
    )?;
    let rows=stmt.query_map(params![before,PAGE],|r|Ok((
        json!({"event_id":r.get::<_,i64>(0)?,"instance":r.get::<_,String>(1)?,"project":r.get::<_,String>(2)?}),
        r.get::<_,String>(3)?,stored_json(r.get(4)?)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut cursor = before;
    let mut refresh = false;
    for (scope, kind, body) in rows {
        if kind == "order_result_changed" {
            refresh = true;
        } else {
            consume(tx, &scope, &kind, body, now)?;
        }
        cursor = scope["event_id"].as_i64().unwrap();
    }
    if cursor != before {
        tx.execute("UPDATE secretary_cursor SET seq=? WHERE slot=1", [cursor])?;
        tx.execute("DELETE FROM secretary_events WHERE seq<=?", [cursor])?;
    }
    // Catch up before calculating deadlines. An acceptance may have happened
    // while the daemon was down or while an earlier batch was being processed.
    if latest(tx)? > cursor {
        return Ok(json!({"next_ms":now,"cursor":cursor,"reports":refresh}));
    }
    tx.execute("UPDATE secretary_matters SET state='review',next_action='项目实例已移除，请核对',due_ms=NULL,
            waiting_for=NULL,updated_ms=? WHERE uid IS NOT NULL AND state NOT IN ('done','cancelled')
            AND next_action!='项目实例已移除，请核对' AND NOT EXISTS(SELECT 1 FROM project_instances i WHERE i.uid=secretary_matters.uid)",[now])?;
    inquiries::reconcile(tx, now)?;
    reminders(tx, now)?;
    digest(tx, now)?;
    let next:Option<i64>=tx.query_row("SELECT min(due) FROM (
        SELECT min(due_ms) AS due FROM secretary_matters WHERE reminded IS NULL AND state NOT IN ('done','cancelled')
        UNION ALL SELECT min(next_ms) FROM secretary_subscriptions WHERE enabled)",[],|r|r.get(0))?;
    Ok(json!({"next_ms":next,"cursor":cursor,"reports":refresh}))
}
