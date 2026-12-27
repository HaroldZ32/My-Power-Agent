//! The review contains the exact typed command. The private turn, original
//! question, model answer, grant and reviewer never enter secretary_messages.
use super::*;

fn subscription(db: &Connection, project: &str, uid: &str, kind: &str) -> Result<Value> {
    let mut rows = secretary::briefing::chat_subscriptions(db, project)?;
    let Some(row) = rows
        .as_array_mut()
        .into_iter()
        .flatten()
        .find(|r| r["kind"] == kind)
    else {
        return Ok(Value::Null);
    };
    // Manual subscriptions have no revision column. Bind a change even when
    // two clients disable and re-enable with the same minute and zone.
    let receipt: Option<String> = db
        .query_row(
            "SELECT op FROM secretary_messages WHERE uid=? AND origin='user'
        AND body->>'action'='subscribe' AND body->>'kind'=? ORDER BY seq DESC LIMIT 1",
            params![uid, kind],
            |r| r.get(0),
        )
        .optional()?;
    row["revision"] = json!(sha256_hex(&json!([receipt, row]).to_string()));
    Ok(row.take())
}

fn shared_matter(db: &Connection, uid: &str, id: &str) -> Result<Value> {
    let row = db.query_row(
        &format!("SELECT revision,state,goal,next_action,due_ms,timezone,waiting_for,order_id,reminded,updated_ms
        FROM secretary_matters m WHERE {} AND id=?2", lookup::TRACKING_SCOPE),
        params![uid,id], |r| Ok(json!({
            "matter_id":id,"revision":r.get::<_,i64>(0)?,"state":r.get::<_,String>(1)?,
            "text":r.get::<_,String>(2)?,"next":r.get::<_,String>(3)?,
            "due_ms":r.get::<_,Option<i64>>(4)?,"timezone":r.get::<_,String>(5)?,
            "waiting_for":r.get::<_,Option<String>>(6)?,"order_id":r.get::<_,Option<String>>(7)?,
            "reminded":r.get::<_,Option<i64>>(8)?.is_some(),"updated_ms":r.get::<_,i64>(9)?
        }))
    ).optional()?;
    Ok(row.unwrap_or(Value::Null))
}

// The receipt and subsequent checks return only durable identifiers, versions
// and status, never shared text or terminal delivery and read timestamps.
fn state_summary(value: &Value) -> Value {
    let mut result = value.clone();
    if let Some(fields) = result.as_object_mut() {
        for key in [
            "text",
            "next",
            "waiting_for",
            "updated_ms",
            "project",
            "instance",
        ] {
            fields.remove(key);
        }
    }
    result
}

pub(super) fn current_state(
    db: &Connection,
    project: &str,
    uid: &str,
    item: &Value,
) -> Result<Value> {
    let current = match field(item, "action")? {
        "set" => secretary::briefing::chat_settings(db, project)?,
        "subscribe" => subscription(db, project, uid, field(item, "subscription")?)?,
        _ => shared_matter(db, uid, field(item, "matter_id")?)?,
    };
    Ok(state_summary(&current))
}

fn only(args: &Value, fields: &[&str]) -> Result<()> {
    if args.as_object().is_none_or(|o| {
        o.keys()
            .any(|k| k != "action" && k != "project" && !fields.contains(&k.as_str()))
    }) {
        return invalid("invalid_briefing_plan_fields");
    }
    Ok(())
}

fn validate_subject(input: &Value) -> Result<()> {
    for (k, cap) in [("text", 500), ("next", 240)] {
        if input.get(k).is_some() {
            let raw = field(input, k)?;
            if raw != raw.trim()
                || raw.chars().count() > cap
                || raw.chars().any(people::unsafe_char)
                || prompt_text(raw)? != raw
            {
                return invalid("invalid_shared_tracking_text");
            }
        }
    }
    if let Some(due) = input.get("due_ms") {
        integer(Some(due), 1, 253_402_300_799_999, "invalid_deadline")?;
        if input["clear_due"] == true {
            return invalid("conflicting_deadline");
        }
    }
    if input.get("clear_due").is_some() && input["clear_due"] != true {
        return invalid("invalid_clear_due");
    }
    Ok(())
}

pub(super) fn preview(call: &Call<'_>, prior: &Value) -> Result<Preview> {
    let db = call.db;
    let args = call.args;
    let action = field(args, "action")?;
    match action {
        "set" => only(args, &["enabled"])?,
        "subscribe" => only(args, &["kind", "enabled", "minute", "timezone"])?,
        "track" => only(
            args,
            &[
                "text",
                "next",
                "order_id",
                "version",
                "due_ms",
                "timezone",
                "waiting_for",
            ],
        )?,
        "track_order" => only(args, &["briefing_id", "order_id", "version"])?,
        "revise" => only(
            args,
            &[
                "matter_id",
                "revision",
                "text",
                "next",
                "due_ms",
                "clear_due",
                "timezone",
                "waiting_for",
            ],
        )?,
        "cancel" | "finish" => only(args, &["matter_id", "revision"])?,
        _ => return invalid("invalid_briefing_plan_action"),
    }
    if args.get("project").is_some() {
        field(args, "project")?;
    }
    let mut projects = call.targets()?;
    if lookup::needs_project_clarification(&projects) {
        return clarify(
            "Which project? · 请选择项目",
            projects
                .iter()
                .map(|p| field(p, "project").map(str::to_owned))
                .collect::<Result<_>>()?,
        );
    }
    let Some(target) = projects.pop() else {
        return Ok(Preview::Unavailable("project_not_found"));
    };
    let project = field(&target, "project")?;
    let uid = field(&target, "instance")?;
    if prior["state"] == "executing"
        && (prior["effect"]["target"]["instance"] != uid
            || prior["effect"]["target"]["project"] != project)
    {
        return conflict("stale_project_instance");
    }
    let settings = secretary::briefing::chat_settings(db, project)?;
    let mut input = args.clone();
    input["project"] = json!(project);
    let mut before = Value::Null;
    let mut work_order = Value::Null;
    let mut appointment = Value::Null;
    if args.get("timezone").is_some() {
        secretary::check_timezone(field(args, "timezone")?)?;
    }
    if matches!(action, "set" | "subscribe") && !args["enabled"].is_boolean() {
        return invalid("invalid_briefing_setting");
    }
    if args.get("order_id").is_some() || action == "track_order" {
        let order = field(args, "order_id")?;
        let p = Store::query_project(db, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(db, &p)?;
        let Some(o) = board.orders.iter().find(|o| o.id == order) else {
            return Ok(Preview::Unavailable("order_not_found"));
        };
        if matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED") {
            return Ok(Preview::Unavailable("tracking_closed"));
        }
        if (args.get("version").is_some() || action == "track_order")
            && args["version"] != o.version
        {
            return Ok(Preview::Unavailable("stale_briefing_item"));
        }
        work_order = json!({"id":o.id,"version":o.version,"state":o.state,"title":prompt_text(&o.outcome).unwrap_or_else(|_|"[withheld]".into()).chars().take(128).collect::<String>()});
        if action == "track" {
            input.as_object_mut().unwrap().remove("version");
        }
    } else if args.get("version").is_some() {
        return invalid("missing_order_id");
    }
    if args.get("waiting_for").is_some() {
        let who = field(args, "waiting_for")?;
        if who != "0" {
            let p = Store::query_project(db, project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let b = Board::load(db, &p)?;
            if !b.seats.contains_key(who) {
                return Ok(Preview::Unavailable("person_not_in_project"));
            }
            appointment = json!({"id":who,"appointment":b.appointments.get(who),"hired_ms":p.members.iter().find(|m|m.agent_id==who).map(|m|m.hired_ms)});
        }
    }
    match action {
        "set" => {
            if args["enabled"] == true && settings["granted"] != true {
                return Ok(Preview::Unavailable("secretary_authority_changed"));
            }
            before = settings.clone();
            input = json!({"action":"briefing.set","project":project,"expected_instance":uid,"version":settings["version"],"policy_version":settings["policy_version"],"enabled":args["enabled"]});
        }
        "subscribe" => {
            let kind = field(args, "kind")?;
            if !matches!(kind, "daily" | "failed" | "blocked" | "accepted") {
                return invalid("invalid_subscription");
            }
            if kind != "daily" && (args.get("minute").is_some() || args.get("timezone").is_some()) {
                return invalid("invalid_digest_time");
            }
            before = subscription(db, project, uid, kind)?;
            if before.is_null() && args["enabled"] == false {
                return Ok(Preview::Unavailable("subscription_not_found"));
            }
            let minute = match args.get("minute") {
                Some(v) => integer(Some(v), 0, 1439, "invalid_digest_time")?,
                None => before["minute"].as_i64().unwrap_or(540),
            };
            input["minute"] = json!(minute);
            input["timezone"] = json!(args["timezone"]
                .as_str()
                .or_else(|| before["timezone"].as_str())
                .unwrap_or("UTC"));
        }
        "track_order" => {
            let briefing = field(args, "briefing_id")?;
            let order = field(args, "order_id")?;
            if settings["enabled"] != true || settings["granted"] != true {
                return Ok(Preview::Unavailable("briefing_access_changed"));
            }
            let Some(event) = secretary::briefing::order_event(db, uid, briefing, order)? else {
                return Ok(Preview::Unavailable("stale_briefing_item"));
            };
            let existing:Option<String>=db.query_row(
                "SELECT id FROM secretary_matters WHERE uid=? AND order_id=? AND state NOT IN ('done','cancelled')
                ORDER BY updated_ms DESC,id LIMIT 1",params![uid,order],|r|r.get(0)).optional()?;
            if let Some(id) = existing {
                before = shared_matter(db, uid, &id)?;
                if before.is_null() {
                    return Ok(Preview::Unavailable("tracking_requires_original_operation"));
                }
            }
            input["action"] = json!("briefing.track");
            input["expected_instance"] = json!(uid);
            input["event_id"] = json!(event);
        }
        "track" => {
            if args.get("text").is_none() {
                return Ok(Preview::Unavailable(
                    "explicit_shared_tracking_text_required",
                ));
            }
            validate_subject(args)?;
        }
        "revise" | "cancel" | "finish" => {
            let id = field(args, "matter_id")?;
            before = shared_matter(db, uid, id)?;
            if before.is_null() {
                return Ok(Preview::Unavailable("shared_tracking_not_found"));
            }
            if matches!(before["state"].as_str(), Some("done" | "cancelled")) {
                return Ok(Preview::Unavailable("tracking_closed"));
            }
            if args.get("revision").is_some() && args["revision"] != before["revision"] {
                return Ok(Preview::Unavailable("matter_revision_changed"));
            }
            input["revision"] = before["revision"].clone();
            if action == "revise" {
                validate_subject(args)?;
                if ![
                    "text",
                    "next",
                    "waiting_for",
                    "timezone",
                    "due_ms",
                    "clear_due",
                ]
                .iter()
                .any(|k| args.get(*k).is_some())
                {
                    return invalid("missing_tracking_change");
                }
            }
        }
        _ => unreachable!(),
    }
    let audience = if action == "set" {
        "local_control_plane"
    } else {
        "project_shared"
    };
    Ok(Preview::Plan(json!({
        "kind":"briefing","action":action,"target":target,"audience":audience,
        "share_project":input["text"].is_string() || input["next"].is_string(),
        "before":before,"input":input,"work_order":work_order,"appointment":appointment,
        "before_version_digest":sha256_hex(&json!([uid,settings,before,work_order,appointment]).to_string()),
        "execution_impact":{"may_trigger_paid_runs":false,"marks_read":false,"work_order_changed":false}
    })))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value) -> Result<ControlOutcome> {
    let id = field(r, "id")?;
    if let Some(saved) = step(tx, id, "briefing")? {
        return Ok(ControlOutcome::plain(saved));
    }
    let e = &r["effect"];
    let action = field(e, "action")?;
    let project = field(&e["target"], "project")?;
    let uid = field(&e["target"], "instance")?;
    lookup::project_ref(tx, project, uid)?;
    if e["share_project"] == true && r["decision"]["share_project"] != true {
        return conflict("explicit_project_share_required");
    }
    let mut input = e["input"].clone();
    if action != "track_order" {
        input["request_id"] = json!(format!("chat-{id}-briefing"));
    }
    let mut out = Store::secretary_tx(tx, &input)?;
    let mut result = json!({
        "kind":"briefing","action":action,"project":project,"instance":uid,
        "before":state_summary(&e["before"]),"audience":e["audience"],
        "marks_read":false,"work_order_changed":false,"business_resolved":false,
        "request_id":input["request_id"],"order_id":input["order_id"],
        "briefing_id":input["briefing_id"],"subscription":input["kind"],
        "matter_id":out.value["matter_id"],"reused":action=="track_order" && e["before"].is_object()
    });
    result["after"] = current_state(tx, project, uid, &result)?;
    register(tx, id, "briefing", &result)?;
    out.value = result;
    Ok(out)
}
