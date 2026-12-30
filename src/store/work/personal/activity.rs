//! Activity is separate from the message history. Only local authenticated
//! controls can name these targets. A parent may own many independent resumes.
use super::*;
use crate::secretary::staffing_protocol::{Action, Activity, ActivityPhase, Control, Runner};

struct Target {
    view: Value,
    turn: Value,
}

fn version(facts: Value) -> i64 {
    // Keep the version exact in JSON clients with a 53-bit integer range.
    i64::from_str_radix(&sha256_hex(&facts.to_string())[..13], 16).unwrap()
}

fn seats(raw: &str, pins: Value) -> rusqlite::Result<Value> {
    let all = stored_json(raw.to_owned())?;
    let mut visible = Vec::new();
    for seat in all.as_array().into_iter().flatten() {
        let pinned = &pins[seat["seat_ref"].as_str().unwrap_or_default()]["runtime"];
        let runtime = if pinned.is_object() {
            pinned
        } else {
            &seat["runtime"]
        };
        visible.push(json!({"seat_ref":seat["seat_ref"],"name":seat["name"],"role":seat["role"],
            "title":seat["title"],"harness":runtime["harness"],"model":runtime["model"],"effort":runtime["effort"],
            "account_alias":runtime.get("account_alias").unwrap_or(&runtime["account"])}));
    }
    Ok(json!(visible))
}

fn draft(db: &Connection, t: &Value) -> Result<Option<Value>> {
    let Some(op) = t["operation_id"].as_str() else {
        return Ok(None);
    };
    Ok(db.query_row("SELECT draft_ref,draft_revision,phase,seats,instance,coalesce(selections->'pins','{}'),op_kind,selections->>'project' FROM staffing_drafts
        WHERE identity=? AND session=? AND parent_turn=? AND operation_id=? AND audience='human:0'
          AND (?5 IS NULL OR draft_ref=?5)
        ORDER BY draft_revision DESC LIMIT 1",params![t["to"]["identity"].as_str(),t["session"].as_str(),t["parent_turn"].as_str(),op,t["draft_ref"].as_str()],
        |r| Ok(json!({"draft_ref":r.get::<_,String>(0)?,"draft_revision":r.get::<_,i64>(1)?,
            "phase":r.get::<_,String>(2)?,"seats":seats(&r.get::<_,String>(3)?,stored_json(r.get(5)?)?)?,"instance":r.get::<_,String>(4)?,"op_kind":r.get::<_,String>(6)?,"project":r.get::<_,Option<String>>(7)?}))).optional()?)
}

fn available(db: &Connection, t: &Value, d: &Value) -> Result<bool> {
    if !matches!(
        d["phase"].as_str(),
        Some("editing" | "collecting" | "blocked")
    ) || t["resume_id"] != t["request_id"]
        || t["draft_ref"] != d["draft_ref"]
        || t["resume_card"].is_object()
        || matches!(
            t["reason"].as_str(),
            Some("resume_reconcile" | "personal_result_unknown" | "chat_session_revoked")
        )
        || t["progress"]["stage"] == "reconcile"
        || t["continuation"]["reconcile_required"] == true
    {
        return Ok(false);
    }
    let Some(op) = t["operation_id"].as_str() else {
        return Ok(false);
    };
    let parent = field(t, "parent_turn")?;
    // Reopening an approval or retrying an unaccounted external step is
    // never a side effect of resuming a draft.
    Ok(!db.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests q
          WHERE q.turn=?1 AND q.body->>'operation_id'=?2
          AND (q.state IN ('item_pending','item_deferred','pending','deferred','executing','revoked','expired','cancelled','denied','done')
           OR q.body->>'call_turn'=?3 OR (EXISTS(SELECT 1 FROM chat_plan_steps WHERE request=q.id)
                AND NOT (q.state='obsolete' AND coalesce(q.receipt->>'reconcile_required',0)=0 AND EXISTS(
                  SELECT 1 FROM personal_control_receipts c WHERE c.action_kind='repreview' AND c.card_ref=q.id
                    AND c.parent_turn=?1 AND c.identity=q.identity AND c.session=q.session AND c.draft_ref=?5)))))
        OR EXISTS(SELECT 1 FROM personal_turns p WHERE p.body->>'parent_turn'=?1
            AND p.body->>'operation_id'=?2 AND p.seq>?4)
        OR EXISTS(SELECT 1 FROM personal_host_slots WHERE request_id=?3)",
        params![parent,op,t["request_id"].as_str(),t["seq"].as_i64(),d["draft_ref"].as_str()],|r| r.get::<_,bool>(0))?)
}

fn candidates(db: &Connection, identity: &str, session: &str) -> Result<Vec<Target>> {
    // Admission is ordered by queue_seq. A completed turn may still own
    // the process slot and must remain visible ahead of later work.
    let mut read=db.prepare("SELECT seq,request_id,status,body,created_ms,updated_ms,seen_ms,digest,queue_seq,
         (SELECT phase FROM personal_host_slots h WHERE h.identity=personal_turns.identity AND h.request_id=personal_turns.request_id)
         FROM personal_turns WHERE identity=?1 AND body->>'session'=?2
          AND (status IN ('queued','generating') OR request_id IN (SELECT request_id FROM personal_host_slots WHERE identity=?1)
           OR (body->>'resume_id' IS NOT NULL AND status IN ('interrupted','done') AND
              (body->>'reason'='resume_reconcile' OR (body->>'draft_ref' IS NOT NULL AND body->>'resume_card' IS NULL) OR
               body->>'$.resume_card.request' IN (SELECT id FROM chat_requests WHERE identity=?1 AND session=?2 AND state IN ('item_pending','item_deferred')))))
         ORDER BY CASE WHEN request_id IN (SELECT request_id FROM personal_host_slots WHERE identity=?1) OR status='generating' THEN 0
                       WHEN status='queued' THEN 1 ELSE 2 END,queue_seq")?;
    let rows = read
        .query_map(params![identity, session], |r| {
            Ok((row(r)?, r.get::<_, i64>(8)?, r.get::<_, Option<String>>(9)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut targets = Vec::new();
    let mut head = None;
    for (t, seq, slot) in rows {
        let key = field(&t, "request_id")?;
        let parent = t["parent_turn"].as_str().unwrap_or(key);
        let internal = t["resume_id"].is_string();
        let d = draft(db, &t)?.unwrap_or_default();
        let mut actions = vec![];
        let phase = match slot.as_deref() {
            Some("reconcile") => ActivityPhase::Reconcile,
            Some("stopping") => ActivityPhase::Stopping,
            _ if t["status"] == "generating" && t["cancelling"] == true => ActivityPhase::Stopping,
            _ if t["status"] == "generating" => {
                if t["waiting"].is_null() && !t["result_event"].is_number() {
                    actions.push(Action::Stop);
                }
                ActivityPhase::Running
            }
            _ if t["status"] == "queued" => {
                if t["progress"]["dispatch"]["phase"] != "sent" && t["result_event"].is_null() {
                    if internal {
                        actions.push(Action::Stop);
                    } else if t["starts"].as_u64().unwrap_or_default() == 0
                        && t["source"] == "local_human_composer"
                    {
                        actions.push(Action::Withdraw);
                    }
                }
                ActivityPhase::Queued
            }
            _ if t["reason"] == "resume_reconcile" || t["progress"]["stage"] == "reconcile" => {
                ActivityPhase::Reconcile
            }
            _ if internal && available(db, &t, &d)? => {
                actions.push(Action::ResumeDraft);
                ActivityPhase::Stopped
            }
            _ if t["resume_card"].is_object() => ActivityPhase::Finished,
            _ => continue,
        };
        let reference = if let Some(id) = t["activity_ref"].as_str() {
            id.to_owned()
        } else {
            // Prior writers have no public activity reference. Allocate one
            // once, only for a current, visible execution.
            let id = mint_random_hex(16)?;
            db.execute("UPDATE personal_turns SET body=json_set(body,'$.activity_ref',?) WHERE request_id=? AND body->>'activity_ref' IS NULL",params![id,key])?;
            id
        };
        let binding = version(json!([
            reference,
            identity,
            session,
            seq,
            t["round"],
            t["starts"],
            phase,
            actions,
            t["resume_decision_id"],
            t["operation_id"],
            d["draft_revision"]
        ]));
        let view = Activity {
            activity_ref: reference.clone(),
            version: binding as u64,
            parent_turn: parent.into(),
            phase,
            since_ms: t["updated_ms"].as_i64().unwrap_or_default(),
            actions,
            runner: Some(if t["runner"] == "platform" {
                Runner::Platform
            } else {
                Runner::Host
            }),
            stage: t["progress"]["stage"].as_str().map(str::to_owned),
            draft_ref: d["draft_ref"].as_str().map(str::to_owned),
            draft_revision: d["draft_revision"].as_u64(),
            card_ref: t["resume_card"]["request"].as_str().map(str::to_owned),
            reason: if slot.as_deref() == Some("reconcile") {
                Some("host_exit_unconfirmed".into())
            } else {
                t["reason"]
                    .as_str()
                    .or(t["progress"]["blocker"].as_str())
                    .or(t["progress"]["last_write_error"].as_str())
                    .map(str::to_owned)
            },
            blocked_by: if phase == ActivityPhase::Queued {
                head.clone()
            } else {
                None
            },
        };
        if head.is_none()
            && (slot.is_some()
                || matches!(
                    phase,
                    ActivityPhase::Running | ActivityPhase::Queued | ActivityPhase::Stopping
                ))
        {
            head = Some(reference);
        }
        let mut view = json!(view);
        view["modifying"] = json!(internal && d.is_object());
        view["teardown_pending"] = json!(matches!(slot.as_deref(), Some("stopping" | "reconcile")));
        if d.is_object() {
            view["seats"] = d["seats"].clone();
        }
        if t["resume_card"].is_object() {
            view["card_state"] = t["resume_card"]["state"].clone();
        }
        targets.push(Target { view, turn: t });
    }
    let mut obsolete=db.prepare("SELECT d.parent_turn,d.draft_ref,d.draft_revision,q.id,q.created_ms,d.seats,coalesce(d.selections->'pins','{}')
        FROM staffing_drafts d JOIN chat_requests q ON q.identity=d.identity AND q.session=d.session AND q.turn=d.parent_turn
          AND q.body->>'operation_id'=d.operation_id AND q.kind='plan'
          AND q.body->>'draft_ref'=d.draft_ref AND q.body->>'draft_revision'=d.draft_revision
        WHERE d.identity=?1 AND d.session=?2 AND d.audience='human:0' AND d.phase='obsolete' AND q.state='obsolete'
        AND q.decision->>'decision'='approve' AND q.decision->>'presented_format'=d.format
        AND coalesce(q.receipt->>'reconcile_required',0)=0 AND q.expires_ms>?3
        AND NOT EXISTS(SELECT 1 FROM staffing_drafts n WHERE n.draft_ref=d.draft_ref AND n.draft_revision>d.draft_revision)
        AND NOT EXISTS(SELECT 1 FROM chat_requests n WHERE n.turn=q.turn AND n.body->>'operation_id'=d.operation_id AND n.seq>q.seq)
        AND NOT EXISTS(SELECT 1 FROM personal_turns p WHERE p.body->>'parent_turn'=q.turn AND p.body->>'operation_id'=d.operation_id
            AND p.status IN ('queued','generating','waiting'))
        ORDER BY q.seq")?;
    for item in obsolete.query_map(params![identity,session,now_ms()],|r|{
        let parent=r.get::<_,String>(0)?;let draft=r.get::<_,String>(1)?;let revision=r.get::<_,i64>(2)?;let card=r.get::<_,String>(3)?;
        let reference=sha256_hex(&json!([identity,session,parent,draft,revision,card]).to_string());
        Ok(json!({"activity_ref":reference,"parent_turn":parent,"version":revision,"draft_ref":draft,"draft_revision":revision,"phase":"stopped","reason":"obsolete",
            "card_ref":card,"since_ms":r.get::<_,i64>(4)?,"seats":seats(&r.get::<_,String>(5)?,stored_json(r.get(6)?)?)?,"actions":["repreview"]}))
    })?{
        let view=item?;
        let turn=receipt(db,field(&view,"parent_turn")?)?;
        targets.push(Target{view,turn});
    }
    Ok(targets)
}

pub(super) fn page(db: &Connection, view: &mut Value) -> Result<()> {
    let Some(session) = view["session"].as_str() else {
        view["activity"] = json!([]);
        return Ok(());
    };
    let targets = candidates(db, field(&view["peer"]["address"], "identity")?, session)?;
    view["activity"] = Value::Array(targets.into_iter().map(|t| t.view).collect());
    Ok(())
}

fn resume(db: &Connection, t: &Value, control_id: &str) -> Result<String> {
    let key = field(t, "request_id")?;
    let turn = receipt(db, key)?;
    current(db, &turn)?;
    let d = draft(db, t)?.ok_or_else(|| Error::Conflict("activity_changed".into()))?;
    if !available(db, t, &d)? {
        return conflict("activity_changed");
    }
    let uid = field(&d, "instance")?;
    let local = match d["project"].as_str() {
        Some(project) if requests::items::staffing::batch_operation(field(&d, "op_kind")?) => {
            requests::items::staffing::batch_instance(db, &turn, project, uid)?
        }
        _ => false,
    };
    if !local {
        let live = requests::v2::snapshot(db, &turn)?;
        if !turn["project_refs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|saved| {
                saved["project_ref"] == uid
                    && live.as_array().into_iter().flatten().any(|candidate| {
                        [
                            "project",
                            "project_ref",
                            "manager_version",
                            "manager_epoch",
                            "leader",
                            "appointment",
                        ]
                        .iter()
                        .all(|k| candidate[*k] == saved[*k])
                    })
            })
        {
            return conflict("outside_appointment");
        }
    }
    let round = t["round"].as_i64().unwrap_or(0);
    let now = now_ms();
    let archived = json!({"attempt":t["starts"],"round":round,"reason":t["reason"],"dispatch":t["progress"]["dispatch"],"until_ms":now});
    if db.execute("UPDATE personal_turns SET status='queued',queue_seq=?1,updated_ms=?2,
        body=json_remove(json_set(json_insert(json_insert(body,'$.prior_attempts',json('[]')),'$.prior_attempts[#]',json(?3)),
            '$.round',?4,'$.resume_rearmed',?4,'$.progress.wait',json(?5),'$.progress.stage','rebuilding',
            '$.draft_ref',?6,'$.draft_revision',?7,'$.resume_control_id',?11),
            '$.cancelling','$.reason','$.progress.dispatch','$.progress.wake','$.answer','$.loop_stop_reason')
        WHERE request_id=?8 AND status IN ('interrupted','done') AND coalesce(body->>'round',0)=?9
          AND body->>'resume_decision_id'=?10",
        params![next_queue_seq(db)?,now,archived.to_string(),round+1,progress::initial(now)["wait"].to_string(),
            d["draft_ref"].as_str(),d["draft_revision"].as_i64(),key,round,t["resume_decision_id"].as_str(),control_id])? !=1 {
        return conflict("activity_changed");
    }
    Ok(key.to_owned())
}

fn interrupt(db: &Connection, t: &Value, withdraw: bool) -> Result<&'static str> {
    let key = field(t, "request_id")?;
    let attempt = t["starts"].as_i64().unwrap_or(0);
    let round = t["round"].as_i64().unwrap_or(0);
    if t["status"] == "generating" && !withdraw {
        if db.execute("UPDATE personal_turns SET body=json_set(body,'$.cancelling',json('true')),updated_ms=?1
            WHERE request_id=?2 AND status='generating' AND body->>'starts'=?3 AND coalesce(body->>'round',0)=?4
            AND coalesce(body->>'cancelling',0)=0 AND body->>'waiting' IS NULL",
            params![now_ms(),key,attempt,round])?!=1 {return conflict("activity_changed");}
        super::host_slots::stopping(db, key, attempt)?;
        return Ok("stopping");
    }
    let reason = if withdraw {
        "message_withdrawn"
    } else {
        "service_interrupted"
    };
    if db.execute("UPDATE personal_turns SET status='interrupted',updated_ms=?1,
        body=json_remove(json_set(body,'$.reason',?2),'$.progress.wake','$.resume_rearmed')
        WHERE request_id=?3 AND status='queued' AND coalesce(body->>'starts',0)=?4 AND coalesce(body->>'round',0)=?5
         AND body->>'$.progress.dispatch.phase' IS NOT 'sent' AND body->>'result_event' IS NULL
         AND NOT EXISTS(SELECT 1 FROM personal_host_slots WHERE request_id=?3)
         AND ((?6 AND ?4=0 AND body->>'resume_id' IS NULL AND body->>'source'='local_human_composer'
             AND NOT EXISTS(SELECT 1 FROM personal_turns p WHERE p.body->>'parent_turn'=?3)
             AND NOT EXISTS(SELECT 1 FROM chat_calls c WHERE c.turn=?3)
             AND NOT EXISTS(SELECT 1 FROM chat_requests q WHERE q.turn=?3))
           OR (NOT ?6 AND body->>'resume_id'=?3 AND body->>'resume_decision_id'=?7
             AND NOT EXISTS(SELECT 1 FROM chat_requests q WHERE q.body->>'call_turn'=?3 AND q.state IN ('item_pending','item_deferred','executing'))))",
        params![now_ms(),reason,key,attempt,round,withdraw,t["resume_decision_id"].as_str()])? !=1 {
        return conflict("activity_changed");
    }
    if !withdraw {
        let mut stopped = t.clone();
        stopped["reason"] = json!(reason);
        requests::items::project(db, &stopped)?;
    }
    Ok(if withdraw { "withdrawn" } else { "stopped" })
}

// Two clicks may race the transition out of the activity list. Preserve
// the result of the second click too, only for references the session owns.
fn retired(db: &Connection, identity: &str, session: &str, reference: &str) -> Result<Target> {
    let turn = db
        .query_row(
            &format!(
                "{SELECT} WHERE identity=? AND body->>'session'=? AND body->>'activity_ref'=?"
            ),
            params![identity, session, reference],
            row,
        )
        .optional()?;
    if let Some(t) = turn {
        let parent = t.get("parent_turn").unwrap_or(&t["request_id"]);
        let view = json!({"activity_ref":reference,"parent_turn":parent,"actions":[],"phase":"finished",
            "card_ref":t["resume_card"]["request"],"card_state":t["resume_card"]["state"],"reason":t["reason"]});
        return Ok(Target { view, turn: t });
    }
    let view=db.query_row("SELECT parent_turn,draft_ref,draft_revision,card_ref FROM personal_control_receipts
        WHERE identity=? AND session=? AND audience='human:0' AND activity_ref=? AND action_kind='repreview'
          AND resume_id IS NOT NULL ORDER BY created_ms DESC LIMIT 1",
        params![identity,session,reference],|r|Ok(json!({"parent_turn":r.get::<_,String>(0)?,
            "draft_ref":r.get::<_,String>(1)?,"draft_revision":r.get::<_,i64>(2)?,"card_ref":r.get::<_,String>(3)?,
            "activity_ref":reference,"reason":"obsolete","phase":"finished","actions":[]}))).optional()?
        .ok_or_else(||Error::Conflict("activity_changed".into()))?;
    Ok(Target {
        view,
        turn: Value::Null,
    })
}

// The public receipt is immutable. The internal wake fields are added
// after persistence, so a lost response never signals a newer attempt.
pub(super) fn control(db: &Connection, req: &Value) -> Result<Value> {
    let who = peer(db, req)?;
    let identity = who.address.identity;
    let mut payload = req.clone();
    let obj = payload
        .as_object_mut()
        .ok_or_else(|| Error::Request("invalid_personal_control".into()))?;
    obj.remove("action");
    obj.remove("to");
    let control = serde_json::from_value::<Control>(payload)
        .map_err(|_| Error::Request("invalid_personal_control".into()))?;
    let digest = sha256_hex(&json!(control).to_string());
    let request = field(req, "request_id")?;
    validate_request_id(request)?;
    let session = db
        .query_row(
            "SELECT session FROM chat_sessions WHERE identity=?",
            [&identity],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("chat_session_revoked".into()))?;
    if let Some((saved, scope, parent, result)) = db
        .query_row(
            "SELECT digest,session,parent_turn,result FROM personal_control_receipts
        WHERE identity=? AND request_id=? AND audience='human:0'",
            params![identity, request],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    stored_json(r.get(3)?)?,
                ))
            },
        )
        .optional()?
    {
        if scope != session {
            return conflict("chat_session_revoked");
        }
        let original = receipt(db, &parent)?;
        requests::check_session(db, &original)?;
        if peer(db, &original)?.address.identity != identity {
            return conflict("contact_changed");
        }
        if saved != digest {
            return conflict("request_id_conflict");
        }
        return Ok(result);
    }
    let action = field(req, "action_kind")?;
    let reference = field(req, "activity_ref")?;
    let version = integer(req.get("version"), 0, i64::MAX, "invalid_activity_version")?;
    let targets = candidates(db, &identity, &session)?;
    let target = match targets
        .into_iter()
        .find(|t| t.view["activity_ref"] == reference)
    {
        Some(target) => target,
        None => retired(db, &identity, &session, reference)?,
    };
    if action == "repreview" && target.view["reason"] != "obsolete" {
        return conflict("activity_changed");
    }
    let view = &target.view;
    let t = &target.turn;
    let parent = field(view, "parent_turn")?;
    let original = receipt(db, parent)?;
    requests::check_session(db, &original)?;
    if peer(db, &original)?.address.identity != identity {
        return conflict("contact_changed");
    }
    let control_id = mint_random_hex(16)?;
    let mut result = json!({"control_id":control_id,"request_id":request,"parent_turn":parent,"activity_ref":reference});
    let mut launch = None;
    let changed = view["version"] != version
        || !view["actions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == action))
        || ["card_ref", "draft_ref", "draft_revision"]
            .iter()
            .any(|k| req.get(*k).is_some_and(|v| *v != view[*k]));
    // Never bind a conflict receipt to a client-supplied card or draft.
    if changed {
        result["state"] = json!("activity_changed");
        result["current"] = view.clone();
    } else {
        let state = match control {
            Control::Withdraw { .. } => interrupt(db, t, true)?,
            Control::Stop { .. } => interrupt(db, t, false)?,
            Control::ResumeDraft { .. } => {
                launch = Some(resume(db, t, &control_id)?);
                "queued"
            }
            Control::Repreview { .. } => {
                current(db, &original)?;
                let card = requests::get(db, field(view, "card_ref")?)?;
                launch = Some(requests::items::repreview(db, &card, &control_id)?);
                "queued"
            }
        };
        result["state"] = json!(state);
    }
    let linked = if action == "repreview" {
        launch.as_deref()
    } else {
        launch.as_deref().or(t["resume_id"].as_str())
    };
    db.execute("INSERT INTO personal_control_receipts(identity,request_id,control_id,session,audience,digest,
        action_kind,activity_ref,version,parent_turn,draft_ref,draft_revision,card_ref,resume_id,result,created_ms)
        VALUES(?,?,?,?,'human:0',?,?,?,?,?,?,?,?,?,?,?)",
        params![identity,request,control_id,session,digest,action,reference,version,parent,
            view["draft_ref"].as_str(),view["draft_revision"].as_i64(),view["card_ref"].as_str(),linked,result.to_string(),now_ms()])?;
    if !changed {
        result["_changed"] = json!(true);
        if result["state"] == "stopping" {
            result["_interrupt"] = json!({"request_id":t["request_id"],"attempt":t["starts"]});
        }
        if let Some(key) = launch {
            result["_resume"] = receipt(db, &key)?;
        }
    }
    Ok(result)
}
