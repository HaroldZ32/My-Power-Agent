//! A card is a durable hand-off to the human, even if the host never sends
//! final text. Recovery checks the same ledger links as the committing writer.
use super::*;

pub(super) fn binding(db: &Connection, t: &Value) -> Result<bool> {
    let Some(op) = t["operation_id"].as_str() else {
        return Ok(false);
    };
    let source = db.query_row(
        "SELECT c.tool, s.request=?2 AND s.session=?3 AND s.audience=?4
           AND s.issuer='0' AND s.device='local' AND s.sealed=1
           AND c.session=s.session AND m.question_id=?5 AND m.protocol=2
           AND root.turn=s.request AND root.session=s.session AND root.identity=s.audience
           AND root.body->>'root_question_id'=root.id AND root.body->>'audience'='human:0'
           AND p.identity=s.audience AND p.body->>'session'=s.session
           AND p.body->>'source'='local_human_composer' AND p.body->>'dispatch_protocol'=2
           AND p.body->>'$.model.origin'='secretary' AND p.body->>'resume_id' IS NULL
           AND EXISTS(SELECT 1 FROM chat_requests first WHERE first.turn=s.request
             AND first.call_id=c.id AND first.session=c.session AND first.identity=s.audience
             AND first.body->>'call_turn'=c.turn AND first.body->>'operation_id'=m.operation_id
             AND first.body->>'root_question_id'=root.id AND first.body->>'tool'=c.tool)
           AND leaf.turn=s.request AND leaf.session=s.session AND leaf.identity=s.audience
           AND leaf.body->>'operation_id'=m.operation_id AND leaf.body->>'root_question_id'=root.id
           AND leaf.body->>'audience'='human:0'
           AND ((?7 AND EXISTS(SELECT 1 FROM personal_control_receipts ctrl WHERE ctrl.control_id=?9
              AND ctrl.action_kind='repreview' AND ctrl.identity=s.audience AND ctrl.session=s.session
              AND ctrl.parent_turn=s.request AND ctrl.resume_id=?8 AND ctrl.card_ref=leaf.id))
             OR (NOT ?7 AND leaf.receipt->>'resume_id'=?8 AND lc.result->>'state'='answered'
             AND ((leaf.state='answered' AND leaf.decision->>'decision'='answer')
               OR (leaf.state='superseded' AND leaf.decision->>'decision'='edit'
                 AND leaf.body->>'reviewed_operation'=1))))
         FROM dispatch_call_items m JOIN dispatch_sources s ON s.id=m.source_id
         JOIN chat_calls c ON c.id=m.call_id LEFT JOIN personal_turns p ON p.request_id=s.request
         LEFT JOIN chat_requests root ON root.id=m.question_id LEFT JOIN chat_requests leaf ON leaf.id=?6
         LEFT JOIN chat_calls lc ON lc.id=leaf.call_id AND lc.turn=leaf.body->>'call_turn' AND lc.session=leaf.session
         WHERE m.operation_id=?1",
        params![op,t["parent_turn"].as_str(),t["session"].as_str(),t["to"]["identity"].as_str(),
            t["root_question_id"].as_str(), if t["trigger_kind"]=="repreview" {t["repreview_card"].as_str()} else {t["resume_decision_id"].as_str()},
            t["runner"]=="platform" && t["trigger_kind"]=="repreview", t["resume_id"].as_str(),t["resume_decision_id"].as_str()],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<bool>>(1)?))).optional()?;
    match source {
        Some((tool, valid)) if tool == "chat_staffing" => {
            if valid != Some(true) {
                return conflict("invalid_resume");
            }
            Ok(true)
        }
        _ if db.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests q WHERE q.turn=? AND q.body->>'root_question_id'=?
             AND q.body->>'tool'='chat_staffing' AND q.body->>'reviewed_operation'=1)",
             params![t["parent_turn"].as_str(), t["root_question_id"].as_str()],|r|r.get::<_,bool>(0))?=>conflict("invalid_resume"),
        _ => Ok(false),
    }
}

// A single call may own several question pages. Follow every stored edge,
// including the last page's lack of a successor. A second call is ambiguous.
fn card(db: &Connection, t: &Value, output: Option<&Value>) -> Result<Option<Value>> {
    let mut stmt=db.prepare("SELECT q.id,q.revision,q.kind,q.state,q.call_id,q.receipt->>'state',q.receipt->>'next_id',
        q.turn=?2 AND q.session=?3 AND q.identity=?4 AND q.body->>'call_turn'=?1
        AND q.body->>'root_question_id'=?5 AND q.body->>'operation_id'=?6
        AND q.body->>'audience'='human:0' AND q.body->>'$.requester.identity'=?4
        AND q.body->>'dispatch_protocol'=2 AND c.turn=?1 AND c.session=q.session AND c.tool=q.body->>'tool'
        AND (c.tool='chat_staffing' OR (c.tool='chat_question' AND q.kind='question')),
        c.result->>'request',c.result->>'state',c.result->>'revision',c.result->>'call_id'
      FROM chat_requests q LEFT JOIN chat_calls c ON c.id=q.call_id
      WHERE (q.body->>'call_turn'=?1 OR c.turn=?1) AND q.body->>'native' IS NOT 1 AND q.kind IN ('question','plan')
      ORDER BY q.seq")?;
    let mut rows = stmt.query(params![
        t["resume_id"].as_str(),
        t["parent_turn"].as_str(),
        t["session"].as_str(),
        t["to"]["identity"].as_str(),
        t["root_question_id"].as_str(),
        t["operation_id"].as_str()
    ])?;
    let mut last = None;
    let mut next: Option<String> = None;
    let mut chain = None;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let rev: i64 = row.get(1)?;
        let kind: String = row.get(2)?;
        let state: String = row.get(3)?;
        let call: String = row.get(4)?;
        let receipt: Option<String> = row.get(5)?;
        let edge: Option<String> = row.get(6)?;
        let pending = if kind == "question" {
            "needs_input"
        } else {
            "needs_review"
        };
        if row.get::<_, Option<bool>>(7)? != Some(true)
            || (receipt.as_deref() == Some("paged")) != edge.is_some()
            || (edge.is_some() && (state != "superseded" || kind != "question"))
            || last.is_some() && next.as_ref() != Some(&id)
        {
            return conflict("resume_reconcile");
        }
        let link = (&call, rev, &kind);
        if let Some((ref c, r, ref k)) = chain {
            if link != (c, r, k) {
                return conflict("resume_reconcile");
            }
        } else {
            let stored = row.get::<_, Option<String>>(9)?;
            if (output.is_some()
                || matches!(stored.as_deref(), Some("needs_input" | "needs_review")))
                && (row.get::<_, Option<String>>(8)?.as_ref() != Some(&id)
                    || stored.as_deref() != Some(pending)
                    || row.get::<_, Option<i64>>(10)? != Some(rev)
                    || row.get::<_, Option<String>>(11)?.as_ref() != Some(&call))
            {
                return conflict("resume_reconcile");
            }
        }
        if let Some(out) = output {
            if state != "item_pending"
                || out["request"] != id
                || out["revision"] != rev
                || out["call_id"] != call
                || out["state"] != pending
                || out["root_question_id"] != t["root_question_id"]
            {
                return conflict("invalid_resume_card");
            }
        }
        chain = Some((call, rev, kind));
        next = edge;
        last = Some(
            json!({"request":id,"revision":rev,"state":if matches!(state.as_str(),"item_pending"|"item_deferred"){pending}else{&state}}),
        );
    }
    if next.is_some() {
        return conflict("resume_reconcile");
    }
    Ok(last)
}

fn finish(db: &Connection, t: &Value, card: &Value) -> Result<()> {
    let id = field(t, "resume_id")?;
    let now = now_ms();
    native::close(db, id)?;
    let result=db.query_row("UPDATE personal_turns SET status='done',updated_ms=?1,
       body=json_remove(json_set(body,'$.resume_card',json(?2)),'$.waiting','$.reason','$.answer','$.progress.wake',
        '$.progress.wait','$.progress.failed','$.progress.failure_code','$.progress.last_write_error','$.progress.write_rejections')
       WHERE request_id=?3 AND body->>'resume_id'=request_id AND status='generating'
       AND body->>'starts' IS ?4 AND coalesce(body->>'cancelling',0)=0 AND identity=?5 RETURNING body",
       params![now,card.to_string(),id,t["starts"].as_i64(),field(&t["to"],"identity")?],|r|stored_json(r.get(0)?)).optional()?
       .ok_or_else(||Error::Conflict("personal_turn_inactive".into()))?;
    if t["runner"] != "platform" {
        db.execute(
            "UPDATE personal_host_slots SET phase='stopping',next_check_ms=?
         WHERE request_id=? AND round=? AND attempt=? AND identity=?",
            params![
                now,
                id,
                t["round"].as_i64(),
                t["starts"].as_i64(),
                field(&t["to"], "identity")?
            ],
        )?;
    }
    project(db, &result)
}

pub(in crate::store::work) fn finalize_card(
    tx: &Transaction<'_>,
    req: &Value,
    output: &mut Value,
) -> Result<()> {
    let Some(marker) = output
        .as_object_mut()
        .and_then(|o| o.remove("_card_commit"))
    else {
        return Ok(());
    };
    let key = field(req, "request_id")?;
    let t = tx.query_row(
        "SELECT body FROM personal_turns WHERE request_id=?",
        [key],
        |r| stored_json(r.get(0)?),
    )?;
    if !marker.is_string()
        || marker != output["call_id"]
        || t["resume_id"] != key
        || !req["attempt"].is_number()
        || req["attempt"] != t["starts"]
        || !binding(tx, &t)?
    {
        return conflict("invalid_resume_card");
    }
    let card =
        card(tx, &t, Some(output))?.ok_or_else(|| Error::Conflict("invalid_resume_card".into()))?;
    finish(tx, &t, &card)?;
    output.as_object_mut().unwrap().remove("item");
    if t["runner"] != "platform" && req["monitor"] == true {
        output["_resume_done"] =
            json!({"request":card["request"],"revision":card["revision"],"attempt":t["starts"]});
    }
    Ok(())
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT body FROM personal_turns WHERE status IN ('generating','queued')
        AND body->>'resume_id'=request_id AND body->>'operation_id' IS NOT NULL
        AND coalesce(body->>'cancelling',0)=0 AND EXISTS(SELECT 1 FROM personal_turns p
            WHERE p.request_id=personal_turns.body->>'parent_turn' AND p.body->>'$.model.origin'='secretary')",
    )?;
    let turns = stmt
        .query_map([], |r| stored_json(r.get(0)?))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for t in turns {
        let result = binding(db, &t).and_then(|bound| {
            if !bound {
                return Ok(None);
            }
            let found = card(db, &t, None)?;
            if found.is_none() && t["runner"]!="platform" {
                // Even a reserved attempt cannot be replayed if its ledger
                // already contains a receipt or a step with an unknown effect.
                let evidence=db.query_row("SELECT EXISTS(SELECT 1 FROM chat_calls c WHERE c.turn=?1
                    AND (c.result->>'request' IS NOT NULL OR c.result->>'reconcile_required'=1 OR c.result->>'state'='done'))
                    OR EXISTS(SELECT 1 FROM chat_plan_steps a JOIN chat_requests q ON q.id=a.request
                    WHERE q.body->>'call_turn'=?1)", [field(&t,"resume_id")?],|r|r.get::<_,bool>(0))?;
                if evidence || t["progress"]["dispatch"]["phase"] == "sent" {
                    return conflict("resume_reconcile");
                }
            }
            Ok(found)
        });
        match result {
            Ok(Some(ref c)) => finish(db, &t, c)?,
            Ok(None) => continue,
            Err(Error::Conflict(_)) => {
                let turn = db.query_row(
                    "UPDATE personal_turns SET status='interrupted',updated_ms=?,
                  body=json_set(json_remove(body,'$.progress.wake'),'$.reason','resume_reconcile','$.progress.stage','reconcile')
                  WHERE request_id=? RETURNING body",
                    params![now_ms(), field(&t, "resume_id")?],
                    |r| stored_json(r.get(0)?),
                )?;
                project(db, &turn)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
