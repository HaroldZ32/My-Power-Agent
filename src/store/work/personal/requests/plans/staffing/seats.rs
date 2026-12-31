//! Materialize one reviewed appointment batch from a versioned, incremental
//! roster. Only the authenticated dispatch operation owns a draft.
use super::*;
pub(in crate::store::work::personal) use crate::secretary::staffing_protocol::FORMAT;
use draft::Draft;

mod draft;
pub(in crate::store::work) mod manager;
mod resolve;
pub(super) use resolve::verify;
mod discovery;

pub(in crate::store::work::personal) fn oversized() -> Value {
    json!({"state":"unavailable","reason":"staffing_arguments_too_large","max_bytes":8192,
           "split":{"mode":"seats","base_revision":0,"final":false,"continue_with":["draft_ref","draft_revision"]}})
}

fn strict(v: &Value, keys: &[&str]) -> Result<()> {
    models::check_fields(v, keys)?;
    if v.as_object().is_none_or(|m| m.values().any(Value::is_null)) {
        return invalid("invalid_seat_fields");
    }
    Ok(())
}

fn installed(env: &Value) -> Vec<&str> {
    entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect()
}

fn bind(d: &Draft, body: &mut Value) {
    body["draft_ref"] = json!(d.id);
    body["draft_revision"] = json!(d.rev);
}

fn pin(p: &Value, effect: &Value) -> Value {
    let spec = entries(&effect["create_profiles"])
        .iter()
        .find(|v| v["profile_id"] == p["runtime"]["binding"]["profile_id"]);
    json!({"runtime":p["runtime"],"chat":p["chat"],"spec":spec})
}

pub(in crate::store::work::personal) fn edit(
    db: &Connection,
    q: &Value,
    body: &mut Value,
) -> Result<()> {
    let e = &q["effect"];
    if q["tool"] != "chat_staffing"
        || e["kind"] != "staffing"
        || !e["target"]["instance"].is_string()
    {
        return Ok(());
    }
    let mut d = if q["format"] == FORMAT {
        Draft::for_card(db, q)?
    } else {
        let (source, kind, item) = draft::mapping(db, q)?;
        let mut seats = vec![];
        let mut pins = json!({});
        for p in entries(&e["people"]) {
            let id = mint_random_hex(16)?;
            let new = p["create"] == true;
            let identity = field(p, if new { "reference" } else { "identity" })?;
            pins[&id] = pin(p, e);
            seats.push(json!({"seat_ref":id,"person_ref":identity,"name":p["name"],"generated":p["generated"],
                "role":p["role"],"title":p["position"],"source":if new{"hire"}else{"transfer"},
                "runtime":{"policy":"keep","profile_id":p["runtime"]["binding"]["profile_id"],"revision":p["runtime"]["binding"]["revision"]}}));
        }
        let leader = e["target"]["leader"]
            .as_str()
            .filter(|id| !entries(&e["people"]).iter().any(|p| p["id"] == *id));
        Draft {
            id: mint_random_hex(16)?,
            rev: 0,
            source,
            kind,
            item,
            identity: field(&q["requester"], "identity")?.into(),
            session: field(q, "session")?.into(),
            parent: field(q, "turn")?.into(),
            uid: field(&e["target"], "instance")?.into(),
            op: field(q, "operation_id")?.into(),
            root: Some(field(q, "root_question_id")?.into()),
            seats,
            data: json!({"project":e["target"]["project"],"exclude":e["exclude"],"group":q["input"]["group"],
                "leader":leader,"pins":pins}),
            phase: String::new(),
            digest: String::new(),
            missing: Value::Null,
            discovery: Value::Null,
        }
    };
    d.data["baseline"] = json!(d.seats);
    d.data["prior_card"] = q["id"].clone();
    d.phase = "editing".into();
    d.append(db, &sha256_hex(&json!(["edit", q["id"]]).to_string()))?;
    bind(&d, body);
    Ok(())
}

pub(in crate::store::work::personal) fn select(
    db: &Connection,
    q: &Value,
    option: &Value,
    body: &mut Value,
) -> Result<()> {
    let mut d = Draft::for_card(db, q)?;
    let id = field(q, "seat_ref")?;
    if d.phase != "needs_input"
        || d.missing[0]["seat_ref"] != id
        || d.missing[0]["field"] != q["field"]
        || !entries(&d.missing[0]["options"]).iter().any(|v| {
            v == option
                || v["candidate_ref"].is_string()
                    && ["candidate_ref", "harness", "selection", "effort", "account"]
                        .iter()
                        .all(|k| v[*k] == option[*k])
        })
    {
        return conflict("choice_conflict");
    }
    let s = d
        .seats
        .iter_mut()
        .find(|s| s["seat_ref"] == id)
        .ok_or_else(|| Error::Conflict("unknown_seat_ref".into()))?;
    let r = &mut s["runtime"];
    match option["field"].as_str() {
        Some("profile") if option["staffing_binding"] == true => {
            *r = json!({"policy":"set","profile_id":option["value"],"revision":option["revision"]});
        }
        Some("harness") if option["choose_model"] == true => {
            r["harness"] = option["value"].clone();
            r["policy"] = json!("choose");
        }
        None if option["candidate_ref"].is_string() => {
            *r = json!({"policy":"set","candidate_ref":option["candidate_ref"],"choice_list_version":q["list_version"],
                     "model":option["selection"],"harness":option["harness"],"account":option["account"],
                     "effort":option["effort"],"selected_card":q["id"]});
        }
        _ => return conflict("choice_conflict"),
    }
    d.data["pins"].as_object_mut().unwrap().remove(id);
    d.phase = "editing".into();
    d.append(
        db,
        &sha256_hex(&json!(["answer", q["id"], option]).to_string()),
    )?;
    bind(&d, body);
    Ok(())
}

pub(in crate::store::work::personal) fn repreview(
    db: &Connection,
    q: &Value,
    body: &mut Value,
) -> Result<()> {
    let mut d = Draft::for_card(db, q)?;
    if d.data["proposal"].is_object()
        || q["state"] != "obsolete"
        || d.phase != "obsolete"
        || q["receipt"]["reconcile_required"] == true
    {
        return conflict("stale_staffing_draft");
    }
    d.data["baseline"] = json!(d.seats);
    d.data["prior_card"] = q["id"].clone();
    d.data["repreview_card"] = q["id"].clone();
    for change in entries(&q["receipt"]["drift_diff"]) {
        if change["field"] != "runtime" {
            continue;
        }
        let id = field(change, "seat_ref")?;
        let Some(s) = d.seats.iter_mut().find(|s| s["seat_ref"] == id) else {
            return conflict("unknown_seat_ref");
        };
        let old = &d.data["pins"][id]["runtime"];
        if s["runtime"]["candidate_ref"].is_string() {
            s["runtime"] = json!({"policy":"choose","harness":old["harness"],"account":old["account"],
                "model":old["model"],"effort":old["effort"]});
            d.data["pins"].as_object_mut().unwrap().remove(id);
        }
    }
    d.phase = "editing".into();
    d.append(db, &sha256_hex(&json!(["repreview", q["id"]]).to_string()))?;
    bind(&d, body);
    Ok(())
}

pub(in crate::store::work::personal) fn authority(
    db: &Connection,
    origin: &Value,
    kind: &str,
    project: &str,
    uid: &str,
) -> Result<Value> {
    if items::staffing::batch_operation(kind)
        && items::staffing::batch_instance(db, origin, project, uid)?
    {
        return Ok(Value::Null);
    }
    let Some(old) = entries(&origin["project_refs"])
        .iter()
        .find(|p| p["project_ref"] == uid && p["project"] == project)
    else {
        return conflict("outside_appointment");
    };
    let live = v2::snapshot(db, origin)?;
    if !entries(&live).iter().any(|p| {
        p["project_ref"] == uid
            && p["project"] == project
            && p["manager_version"] == old["manager_version"]
    }) {
        return conflict("outside_appointment");
    }
    Ok(old["manager_version"].clone())
}

fn authenticate(call: &Call<'_>, origin: &Value, d: &Draft) -> Result<()> {
    let t = call.turn;
    if d.parent != items::parent(t)?
        || d.session != call.session()
        || origin["to"]["identity"] != d.identity
        || call
            .args
            .get("project")
            .is_some_and(|v| *v != d.data["project"])
        || call.args.get("draft_ref").is_some_and(|v| *v != d.id)
        || call.args.get("item").is_some_and(|v| *v != d.item)
    {
        return conflict("unbound_staffing_draft");
    }
    if !t["resume_id"].is_string() {
        return Ok(());
    }
    if t["operation_id"].is_string() && t["operation_id"] != d.op
        || d.root.as_ref().is_some_and(|v| t["root_question_id"] != *v)
        || t["draft_ref"].is_string() && t["draft_ref"] != d.id
    {
        return conflict("resume_requires_bound_item");
    }
    if call.db.query_row("SELECT EXISTS(SELECT 1 FROM personal_control_receipts c
        LEFT JOIN chat_requests q ON q.id=c.card_ref
        WHERE c.control_id=? AND c.parent_turn=? AND c.resume_id=? AND c.identity=? AND c.session=?
        AND c.draft_ref=? AND c.draft_revision+(c.action_kind='repreview')=? AND (c.action_kind='resume_draft' OR
        (c.action_kind='repreview' AND q.id=? AND q.state='obsolete' AND q.body->>'operation_id'=?)))",
        params![t["resume_control_id"].as_str().or_else(||t["resume_decision_id"].as_str()),d.parent,call.key(),d.identity,d.session,d.id,
            t["draft_revision"].as_i64(),t["repreview_card"].as_str(),d.op],|r|r.get::<_,bool>(0))? { return Ok(()) }
    let q = get(call.db, field(t, "resume_decision_id")?)?;
    if q["receipt"]["resume_id"] != call.key()
        || q["turn"] != d.parent
        || q["root_question_id"] != t["root_question_id"]
        || !(q["state"] == "answered" && q["kind"] == "question"
            || q["state"] == "superseded" && q["decision"]["decision"] == "edit")
        || (q["operation_id"].is_string()
            && (q["operation_id"] != d.op
                || draft::mapping(call.db, &q)? != (d.source.clone(), d.kind.clone(), d.item)))
    {
        return conflict("resume_requires_bound_item");
    }
    Ok(())
}

fn open(call: &Call<'_>, origin: &Value) -> Result<Draft> {
    let a = call.args;
    let source = v2::source(call.db, origin)?;
    let (kind, item) = if let Some(id) = a["draft_ref"].as_str() {
        call.db.query_row("SELECT op_kind,item FROM staffing_drafts WHERE source_id=? AND draft_ref=? AND draft_revision=1",
            params![source,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?
            .ok_or_else(||Error::Conflict("unbound_staffing_draft".into()))?
    } else {
        if call.turn["operation_id"].is_string() || call.turn["draft_ref"].is_string() {
            return conflict("resume_requires_bound_item");
        }
        (
            "chat_staffing:seats".into(),
            match a.get("item") {
                Some(v) => integer(Some(v), 1, i64::MAX, "invalid_dispatch_item")?,
                None => 1,
            },
        )
    };
    if let Some(d) = Draft::load(call.db, &source, &kind, item)? {
        return Ok(d);
    }
    let name = field(a, "project")?;
    let targets = call.targets()?;
    if targets.len() != 1 || targets[0]["project"] != name {
        return invalid("specify_existing_project");
    }
    let uid = field(&targets[0], "instance")?;
    Ok(Draft {
        id: mint_random_hex(16)?,
        rev: 0,
        source,
        kind,
        item,
        identity: field(&origin["to"], "identity")?.into(),
        session: call.session().into(),
        parent: items::parent(call.turn)?.into(),
        uid: uid.into(),
        op: mint_random_hex(16)?,
        root: None,
        seats: vec![],
        phase: "editing".into(),
        data: json!({"project":name,"group":a["group"],"exclude":a["exclude"],"pins":{}}),
        missing: Value::Null,
        discovery: Value::Null,
        digest: String::new(),
    })
}

pub(in crate::store::work::personal) fn propose(
    call: &Call<'_>,
    origin: &Value,
    platform: &Value,
) -> Result<ControlOutcome> {
    if !call.secretary() {
        return invalid("seats_unavailable");
    }
    let a = call.args;
    let cursor = a.get("discovery_cursor").is_some();
    if cursor || call.turn["runner"] == "platform" {
        strict(
            a,
            &["mode", "draft_ref", "base_revision", "discovery_cursor"],
        )?;
    } else if a.get("draft_ref").is_some() {
        strict(
            a,
            &[
                "mode",
                "draft_ref",
                "base_revision",
                "seats",
                "project",
                "final",
            ],
        )?;
    } else {
        strict(
            a,
            &[
                "mode",
                "project",
                "base_revision",
                "item",
                "seats",
                "final",
                "group",
                "exclude",
            ],
        )?;
    }
    if a.get("final").is_some_and(|v| !v.is_boolean())
        || a.get("seats").is_some_and(|v| !v.is_array())
        || a.get("exclude").is_some_and(|v| {
            !v.is_array()
                || entries(v)
                    .iter()
                    .any(|e| !e.as_str().is_some_and(valid_name))
        })
        || a.get("group")
            .is_some_and(|v| !v.as_str().is_some_and(valid_name))
        || a.get("draft_ref").is_some_and(|v| !v.is_string())
    {
        return invalid("invalid_seat_fields");
    }
    let base = integer(a.get("base_revision"), 0, i64::MAX, "invalid_base_revision")?;
    if (base == 0) != a["draft_ref"].is_null() {
        return invalid("invalid_base_revision");
    }
    let mut d = open(call, origin)?;
    if d.data["proposal"].is_object() {
        return conflict("manager_proposal_required");
    }
    authenticate(call, origin, &d)?;
    d.data["manager_version"] =
        authority(call.db, origin, &d.kind, field(&d.data, "project")?, &d.uid)?;
    let db = call.db;
    let round = if call.turn["runner"] == "platform" {
        call.turn["round"].as_i64()
    } else {
        None
    };
    let digest = sha256_hex(&json!([call.key(), round, a]).to_string());
    let saved=db.query_row("SELECT selections->'receipts'->? FROM staffing_drafts WHERE draft_ref=? AND draft_revision BETWEEN ? AND ?
        AND selections->'receipts'->? IS NOT NULL",params![digest,d.id,base,base.saturating_add(1),digest],
        |row|stored_json(row.get(0)?)).optional()?;
    if let Some(mut r) = saved {
        r["replay"] = json!(true);
        return Ok(ControlOutcome::plain(r));
    }
    let repeated = d.phase == "collecting"
        && (d.data["active"] == digest
            || call.turn["runner"] == "platform" && d.data["platform_input"] == *a);
    if call.turn["runner"] == "platform" {
        d.data["platform_input"] = a.clone();
    }
    if d.phase == "blocked" && call.turn["resume_control_id"].is_string() {
        // An explicit retry can probe failed entries again. A cancellation
        // during a later batch must not discard earlier verified targets.
        if let Some(entries) = d.discovery["entries"].as_object_mut() {
            entries.retain(|_, v| {
                v["response"]["scope"] == "complete" && v["response"]["truncated"] != true
            });
        }
        if cursor && d.discovery["cursor"] == a["discovery_cursor"] {
            d.phase = "collecting".into();
        }
    }
    let mut added = vec![];
    if !repeated {
        if d.rev != base
            || !matches!(d.phase.as_str(), "editing" | "blocked" | "collecting")
            || d.root.is_some() && call.turn["operation_id"] != d.op
        {
            return conflict("stale_staffing_draft");
        }
        if cursor {
            if d.phase != "collecting"
                || !a["discovery_cursor"].is_string()
                || d.discovery["cursor"] != a["discovery_cursor"]
            {
                return conflict("stale_discovery_cursor");
            }
        } else {
            let old = d.seats.clone();
            let pins = d.data["pins"].clone();
            added = d.patch(call, platform)?;
            if old != d.seats || pins != d.data["pins"] {
                d.phase = "editing".into();
                d.append(db, &digest)?;
            } else if d.rev == 0 {
                return invalid("empty_staffing_draft");
            } else if d.phase == "collecting" {
                return conflict("discovery_cursor_required");
            }
        }
        d.data["active"] = json!(digest);
        d.data["added"] = json!(added);
    }
    let mut t = call.turn.clone();
    t["review_operation"] = json!(d.op);
    t["text"] = origin["text"].clone();
    let args =
        json!({"mode":"seats","project":d.data["project"],"draft_ref":d.id,"base_revision":d.rev});
    let proposal = Call {
        turn: &t,
        args: &args,
        id: call.id.clone(),
        ..*call
    };
    let mut result = if a["final"] == false {
        d.phase = "editing".into();
        call.record(
            &json!({"kind":"staffing_draft"}),
            json!({"state":"editing","draft_ref":d.id,
            "draft_revision":d.rev,"seats":added,"operation_id":d.op,"draft_changed":d.rev>base}),
        )?
    } else {
        let prior = if let Some(id) = d.data["prior_card"].as_str() {
            get(db, id)?
        } else {
            Value::Null
        };
        let mut preview = resolve::build(&proposal, platform, &mut d, &prior, false)?;
        if let Preview::Plan(e) = &mut preview {
            personnel::annotate(db, e)?;
            if e.to_string().len() >= crate::orchestrator::exec::MAX_MCP_FRAME_BYTES {
                preview = Preview::Unavailable("staffing_review_too_large");
            }
        }
        match preview {
            Preview::Discover(plan) => {
                d.phase = "collecting".into();
                d.save(db)?;
                return Ok(ControlOutcome::plain(json!({"model_discovery":plan})));
            }
            Preview::Unavailable(reason) => {
                d.phase = if reason == "discovery_pending" {
                    "collecting"
                } else {
                    "blocked"
                }
                .into();
                call.record(&json!({"kind":"staffing_draft"}),json!({"state":if reason=="discovery_pending"{"discovery_pending"}else{"blocked"},
                    "reason":reason,"draft_ref":d.id,"draft_revision":d.rev,"operation_id":d.op,"discovery_cursor":d.discovery["cursor"],"completed_targets":d.discovery["entries"].as_object().map_or(0,|m|m.len()),"draft_changed":d.rev>base}))?
            }
            _ => {
                let mut r = present_proposal(&proposal, preview, &prior)?;
                let root = field(&r, "root_question_id")?;
                if d.root.is_none() {
                    v2::map_call(&proposal, &d.source, &d.kind, d.item, &d.op)?;
                    if r["state"] == "needs_input" {
                        db.execute("UPDATE dispatch_call_items SET question_id=? WHERE operation_id=? AND question_id IS NULL",params![root,d.op])?;
                    }
                    d.root = Some(root.to_owned());
                }
                d.phase = field(&r, "state")?.into();
                r["item"] = json!(d.item);
                r
            }
        }
    };
    bind(&d, &mut result);
    result["operation_id"] = json!(d.op);
    let mut public = result.clone();
    public.as_object_mut().unwrap().remove("_card_commit");
    d.data["receipts"][&digest] = public.clone();
    db.execute(
        "UPDATE chat_calls SET result=? WHERE id=? AND turn=?",
        params![public.to_string(), call.id, call.key()],
    )?;
    d.save(db)?;
    Ok(ControlOutcome::plain(result))
}

pub(super) fn execute(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let mut d = Draft::for_card(call.db, prior)?;
    if d.phase != "needs_review"
        || prior["state"] != "executing"
        || call.args["draft_ref"] != d.id
        || call.args["base_revision"] != d.rev
        || d.seats
            .iter()
            .any(|s| !d.data["pins"][s["seat_ref"].as_str().unwrap_or_default()].is_object())
    {
        return conflict("stale_staffing_draft");
    }
    if d.data["proposal"].is_object() {
        manager::check(call.db, prior)?;
        seat_decision::check_proposal(prior, &prior["decision"])?;
    } else {
        authority(
            call.db,
            call.turn,
            &d.kind,
            field(&d.data, "project")?,
            &d.uid,
        )?;
    }
    let result = resolve::build(call, env, &mut d, prior, true)?;
    if !entries(&d.missing).is_empty() {
        call.db.execute(
            "UPDATE staffing_drafts SET missing=? WHERE draft_ref=? AND draft_revision=?",
            params![d.missing.to_string(), d.id, d.rev],
        )?;
    }
    Ok(result)
}

pub(in crate::store::work::personal) fn obsolete(
    db: &Connection,
    q: &Value,
    reason: &str,
    effect: &Value,
) -> Result<ControlOutcome> {
    let missing = db.query_row(
        "SELECT missing FROM staffing_drafts WHERE draft_ref=? AND draft_revision=?",
        params![field(q, "draft_ref")?, q["draft_revision"].as_i64()],
        |r| stored_json(r.get(0)?),
    )?;
    let mut diff = vec![];
    for p in entries(&q["effect"]["people"]) {
        if !entries(&missing).is_empty()
            && !entries(&missing)
                .iter()
                .any(|m| m["seat_ref"] == p["seat_ref"])
        {
            continue;
        }
        let fresh = entries(&effect["people"])
            .iter()
            .find(|v| v["seat_ref"] == p["seat_ref"])
            .unwrap_or(&Value::Null);
        for k in ["runtime", "chat", "role", "position", "observation"] {
            if p[k] != fresh[k] && (fresh.is_object() || k == "runtime") {
                let masked = |v: &Value| {
                    if matches!(k, "runtime" | "chat") {
                        v["binding"].clone()
                    } else if k == "observation" {
                        v["availability"].clone()
                    } else {
                        v.clone()
                    }
                };
                diff.push(json!({"seat_ref":p["seat_ref"],"field":k,"reason":reason,"before":masked(&p[k]),"after":masked(&fresh[k])}))
            }
        }
    }
    if diff.is_empty() {
        diff.push(json!({"seat_ref":q["effect"]["people"][0]["seat_ref"],"field":"project","reason":reason,
            "before":q["effect"]["target"]["version"],"after":effect["target"]["version"]}));
    }
    let result = publish(
        db,
        q,
        json!({"state":"obsolete","reason":reason,"drift_diff":diff}),
    )?;
    matters::sync_decision(db, q, "obsolete", &result)?;
    Ok(ControlOutcome::plain(result))
}
