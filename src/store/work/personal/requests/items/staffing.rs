//! Project only the original staffing operation and the current draft.
// A draft reference alone never grants access to a roster.
use super::*;

fn seat(row: &Value) -> Value {
    let mut out = json!({});
    for key in [
        "seat_ref",
        "person_ref",
        "name",
        "role",
        "title",
        "position",
        "source",
    ] {
        if let Some(v) = row[key].as_str() {
            out[key] = json!(v);
        }
    }
    let runtime = &row["runtime"];
    for key in [
        "harness",
        "policy",
        "model",
        "effort",
        "profile_id",
        "revision",
    ] {
        if runtime[key].is_string() || runtime[key].is_number() {
            out[key] = runtime[key].clone()
        }
    }
    if let Some(alias) = runtime["account_alias"]
        .as_str()
        .or_else(|| runtime["account"].as_str())
    {
        out["account_alias"] = json!(alias);
    }
    out
}

fn page(db: &Connection, t: &Value, reference: &str, offset: usize) -> Result<Value> {
    let (rev, phase, seats, pins) = db
        .query_row(
            "SELECT d.draft_revision,d.phase,d.seats,coalesce(d.selections->'pins','{}') FROM staffing_drafts d
        JOIN dispatch_call_items m ON m.source_id=d.source_id AND m.operation_id=d.operation_id
        AND m.item=d.item AND m.op_kind=d.op_kind AND m.question_id=?1
        WHERE d.draft_ref=?2 AND d.identity=?3 AND d.session=?4 AND d.operation_id=?5
        AND d.parent_turn=?6 AND (d.root_question_id IS NULL OR d.root_question_id=?1)
        ORDER BY d.draft_revision DESC LIMIT 1",
            params![
                t["root_question_id"].as_str(),
                reference,
                t["to"]["identity"].as_str(),
                t["session"].as_str(),
                t["operation_id"].as_str(),
                t["parent_turn"].as_str()
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    stored_json(r.get(2)?)?,
                    stored_json(r.get(3)?)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("stale_draft".into()))?;
    let roster = seats
        .as_array()
        .ok_or_else(|| Error::Conflict("stale_draft".into()))?;
    if offset > roster.len() {
        return invalid("invalid_offset");
    }
    let rows: Vec<_> = roster
        .iter()
        .skip(offset)
        .take(16)
        .map(|raw| {
            let mut view = seat(raw);
            if let Some(id) = raw["seat_ref"].as_str() {
                let rt = &pins[id]["runtime"];
                if rt.is_object() {
                    let mut pinned = seat(&json!({"runtime":rt}));
                    for key in ["profile_id", "revision"] {
                        pinned[key] = rt["binding"][key].clone();
                    }
                    view.as_object_mut()
                        .unwrap()
                        .extend(pinned.as_object().unwrap().clone());
                }
            }
            view
        })
        .collect();
    let next = offset + rows.len();
    Ok(
        json!({"draft_revision":rev,"draft_ref":reference,"phase":phase,"seats":rows,"offset":offset,
        "total":roster.len(),"next_offset":(next<roster.len()).then_some(next)}),
    )
}

pub(super) fn scope(db: &Connection, t: &Value, answer: &mut Value) -> Result<Value> {
    // A generic clarification owns its answer, not the original staffing
    // constraints. Re-read the last resolved business input (which includes
    // choices applied by the store), even for receipts from older writers.
    let (q,prior,visible_question) = db.query_row(
        "SELECT q.body,c.result,coalesce(leaf.body->>'conversation_clarification'=1
            AND leaf.body->>'$.resource.kind'='clarification' AND leaf.body->>'local_choices' IS NOT 1,0)
         FROM chat_requests q JOIN chat_calls c ON c.id=q.call_id AND c.session=q.session
           AND c.turn=q.body->>'call_turn' AND c.tool='chat_staffing'
         JOIN chat_requests leaf ON leaf.id=?6 AND q.seq<=leaf.seq
         WHERE q.turn=?1 AND q.identity=?2 AND q.session=?3 AND q.body->>'$.requester.identity'=?2
           AND q.body->>'operation_id'=?4 AND q.body->>'root_question_id'=?5
           AND q.body->>'tool'='chat_staffing' AND q.body->>'audience'='human:0'
           AND ((q.state='answered' AND q.decision->>'decision'='answer')
             OR (q.state='superseded' AND q.decision->>'decision'='edit'))
           AND c.result->>'state'='answered'
         ORDER BY q.seq DESC LIMIT 1",
        params![t["parent_turn"].as_str(),t["to"]["identity"].as_str(),t["session"].as_str(),
             t["operation_id"].as_str(),t["root_question_id"].as_str(),t["resume_decision_id"].as_str()],
        |r|Ok((stored_json(r.get(0)?)?,stored_json(r.get(1)?)?,r.get::<_,bool>(2)?)))?;
    if answer["tool"] == "chat_question" {
        for key in ["prior_input", "selected_option", "list_version", "change"] {
            if let Some(v) = prior.get(key) {
                answer[key] = v.clone();
            }
        }
        if !visible_question {
            answer.as_object_mut().unwrap().remove("question");
        }
    }
    if !answer["prior_input"].is_object() {
        answer["prior_input"] = q["input"].clone();
    }
    let input = &answer["prior_input"];
    let project = q["resource"]["topic_project"]
        .as_str()
        .or_else(|| q["effect"]["target"]["project"].as_str())
        .or_else(|| input["project"].as_str());
    let uid = q["resource"]["topic_instance"]
        .as_str()
        .or_else(|| q["effect"]["target"]["instance"].as_str())
        .or_else(|| {
            t["project_refs"]
                .as_array()?
                .iter()
                .find(|r| r["project"].as_str() == project)?["project_ref"]
                .as_str()
        });
    let mut out =
        if let Some(reference) = t["draft_ref"].as_str().or_else(|| q["draft_ref"].as_str()) {
            page(db, t, reference, 0)?
        } else {
            let rows: Vec<_> = q["effect"]["people"]
                .as_array()
                .into_iter()
                .flatten()
                .take(16)
                .map(seat)
                .collect();
            json!({"seats":rows})
        };
    out["project"] = json!(project);
    out["project_ref"] = json!(uid);
    out["standalone"] = json!(input["standalone"] == true);
    if let Some(code) = t["progress"]["last_write_error"].as_str() {
        out["blocker"] = json!(code)
    }
    Ok(out)
}

pub(in crate::store::work::personal) fn authorize(
    db: &Connection,
    t: &Value,
    req: &Value,
) -> Result<()> {
    let scope = &t["staffing_resume"];
    if !scope.is_object() {
        return Ok(());
    }
    if t["runner"] == "platform"
        || !req["attempt"].is_number()
        || t["starts"] != req["attempt"]
        || !(t["status"] == "generating" || (t["status"] == "done" && t["resume_card"].is_object()))
        || t["cancelling"] == true
        || t["to"]["id"] != req["actor"]
    {
        return conflict("personal_turn_inactive");
    }
    crate::secretary::staffing_protocol::check_resume(scope, field(req, "tool")?, &req["args"])
        .map_err(|e| Error::Conflict(e.into()))?;
    current_project(db, t)
}

pub(in crate::store::work::personal) fn current_project(db: &Connection, t: &Value) -> Result<()> {
    let scope = &t["staffing_resume"];
    if scope["project"].is_string() {
        v2::check_choice(
            db,
            t,
            &json!({"project":scope["project"],"instance":scope["project_ref"]}),
        )?;
    }
    Ok(())
}

pub(in crate::store::work::personal) fn read(call: &Call<'_>) -> Result<Value> {
    let args = call.args;
    let mut result = if call.tool == "chat_follow" {
        call.turn["staffing_resume"].clone()
    } else {
        let offset = match args.get("offset") {
            Some(v) => integer(Some(v), 0, i64::MAX, "invalid_offset")? as usize,
            None => 0,
        };
        let view = page(call.db, call.turn, field(args, "draft_ref")?, offset)?;
        if args["draft_revision"] != view["draft_revision"] {
            return conflict("stale_draft");
        }
        view
    };
    result["state"] = json!("verified");
    call.record(&json!({"kind":"staffing"}), result)
}

// A retried request can read its own committed card, never start a second
// proposal or read an answer that arrived after the first call.
pub(in crate::store::work::personal) fn replay(
    db: &Connection,
    t: &Value,
    req: &Value,
) -> Result<Value> {
    current(db, t)?;
    let (args,id,state,kind)=db.query_row("SELECT c.args,c.id,q.state,q.kind FROM chat_calls c
        JOIN chat_requests q ON q.call_id=c.id AND q.session=c.session AND q.body->>'call_turn'=c.turn
        WHERE q.id=? AND c.turn=? AND c.session=? AND c.tool=? AND q.body->>'operation_id'=?",
        params![t["resume_card"]["request"].as_str(),t["resume_id"].as_str(),t["session"].as_str(),req["tool"].as_str(),t["operation_id"].as_str()],
        |r|Ok((stored_json(r.get(0)?)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).optional()?
        .ok_or_else(||Error::Conflict("personal_turn_inactive".into()))?;
    if req["args"] != args {
        return conflict("personal_turn_inactive");
    }
    let mut result = t["resume_card"].clone();
    if !matches!(state.as_str(), "item_pending" | "item_deferred") {
        result["state"] = json!(state);
    }
    result["replay"] = json!(true);
    result["operation_id"] = t["operation_id"].clone();
    result["root_question_id"] = t["root_question_id"].clone();
    result["tool"] = req["tool"].clone();
    result["call_id"] = json!(id);
    result["source"] = json!({"kind":kind});
    Ok(result)
}

pub(super) fn verify_plan(db: &Connection, parent: &Value, q: &Value) -> Result<()> {
    plans::check_plan_turn(db, parent, q)?;
    let call = Call {
        db,
        turn: parent,
        args: &q["input"],
        tool: "chat_staffing",
        id: field(q, "call_id")?.into(),
    };
    if q["tool"] != "chat_staffing"
        || q["reviewed_operation"] != true
        || !q["envelope"].is_object()
        || q["review_id"]
            != plans::review_id_with_envelope(&call, &q["effect"], Some(&q["envelope"]))
    {
        return conflict("invalid_review");
    }
    Ok(())
}

// Pre-60 edits had no draft row. Materialize only an authenticated,
// unconsumed edit. Never infer a roster from a prompt or pick a sibling.
pub(super) fn recover_edits(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT p.body,q.id FROM personal_turns p JOIN chat_requests q
        ON q.id=p.body->>'resume_decision_id' AND q.kind='plan' AND q.body->>'tool'='chat_staffing'
        WHERE p.status IN ('interrupted','queued') AND p.body->>'resume_id'=p.request_id
          AND p.body->>'draft_ref' IS NULL AND p.body->>'resume_card' IS NULL
          AND p.body->>'reason' IS NOT 'resume_reconcile' AND q.body->>'format' IS NULL
          AND q.body->>'$.effect.target.instance' IS NOT NULL AND q.decision->>'decision'='edit'
          AND NOT EXISTS(SELECT 1 FROM chat_requests n WHERE n.turn=q.turn AND n.seq>q.seq
             AND n.body->>'operation_id'=q.body->>'operation_id')",
    )?;
    let edits = stmt
        .query_map([], |r| {
            Ok((stored_json(r.get(0)?)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (mut t, id) in edits {
        let q = get(db, &id)?;
        let checked = (|| {
            if !completion::binding(db, &t)?
                || q["receipt"]["resume_id"] != t["resume_id"]
                || db
                    .prepare(
                        "SELECT 1 FROM staffing_drafts WHERE operation_id=? UNION ALL
                  SELECT 1 FROM chat_plan_steps WHERE request=?",
                    )?
                    .exists(params![q["operation_id"].as_str(), id])?
            {
                return conflict("resume_reconcile");
            }
            let parent = receipt(db, field(&q, "turn")?)?;
            verify_plan(db, &parent, &q)?;
            plans::seats::edit(db, &q, &mut t)
        })();
        match checked {
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => {
                db.execute("UPDATE personal_turns SET status='interrupted',body=json_set(body,
                    '$.reason','resume_reconcile','$.progress.stage','reconcile') WHERE request_id=?",
                    [field(&t,"resume_id")?])?;
            }
            Ok(()) => {
                db.execute(
                    "UPDATE personal_turns SET body=? WHERE request_id=?",
                    params![t.to_string(), field(&t, "resume_id")?],
                )?;
            }
        }
    }
    Ok(())
}
