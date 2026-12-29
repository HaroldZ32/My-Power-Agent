//! One focused local proposal and independent parked drafts per owner and project. The admin
//! transport authenticates the human ("0"). Devices cannot invoke this API.
//! An edit creates no seat, grant, identity or work order. Business changes
//! and their draft receipts share the original staffing transaction.
use super::*;
mod deferred;
mod differences;
mod resolve;
mod settings;

// Only the explicit form supplies constraints. The stored display copy
// of a description never selects a person, a step or a review.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
struct Intent {
    count: Option<usize>,
    leader: bool,
    create: bool,
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    harness: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    source: Option<String>,
    change: bool,
    all_members: bool,
    shortage: bool,
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

impl Intent {
    fn valid(&self) -> bool {
        let selectors = usize::from(self.agent_id.is_some())
            + usize::from(self.name.is_some())
            + usize::from(self.names.is_some())
            + usize::from(self.all_members);
        selectors <= 1
            && self
                .count
                .is_none_or(|n| (n > 0 || self.leader) && i64::try_from(n).is_ok())
            && (!self.create
                || !(self.change
                    || self.all_members
                    || self.agent_id.is_some()
                    || self.names.is_some()))
            && (!self.change || !self.shortage)
            && (!self.all_members || self.change)
            && self
                .harness
                .as_deref()
                .is_none_or(|h| matches!(h, "pi" | "codex" | "dsh" | "agy"))
            && self.name.as_deref().is_none_or(label)
            && self
                .names
                .as_ref()
                .is_none_or(|names| !names.is_empty() && names.iter().all(|name| label(name)))
            && self.agent_id.as_ref().is_none_or(|id| {
                !id.is_empty() && id.len() <= 32 && id.bytes().all(|x| x.is_ascii_digit())
            })
            && [&self.source, &self.effort, &self.model]
                .into_iter()
                .flatten()
                .all(|key| {
                    label(key)
                        && !key.starts_with(['-', '/', '.'])
                        && !key.contains("..")
                        && key
                            .chars()
                            .all(|c| c.is_alphanumeric() || "-._/:+ ".contains(c))
                })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Turn {
    Inspect,
    Progress {
        name: Option<String>,
        agent_id: Option<String>,
        attention: bool,
    },
    Edit(Intent),
    Pick(serde_json::Value),
    Undo,
    Cancel,
    Refresh,
}

pub(in crate::store) fn initialize_proposals(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "secretary_drafts")? {
        return deferred::initialize(db);
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE secretary_drafts(
        uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
        owner TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,
        body TEXT NOT NULL,updated_ms INTEGER NOT NULL,PRIMARY KEY(uid,owner));
        CREATE TABLE secretary_draft_receipts(
        uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
        owner TEXT NOT NULL,request_id TEXT NOT NULL,digest TEXT NOT NULL,
        body TEXT NOT NULL,created_ms INTEGER NOT NULL,PRIMARY KEY(uid,owner,request_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::PROPOSAL_WRITER; 2],
    )?;
    deferred::initialize(&tx)?;
    tx.commit()
}

fn load(tx: &Connection, uid: &str) -> Result<Value> {
    tx.query_row(
        "SELECT body FROM secretary_drafts WHERE uid=? AND owner='0'",
        [uid],
        |r| r.get(0),
    )
    .optional()?
    .map(decode)
    .transpose()
    .map(Option::unwrap_or_default)
}

fn candidate_ref(d: &Value, choice: &Value) -> String {
    sha256_hex(&json!([d["instance"], d["draft_id"], d["revision"], choice]).to_string())
}

fn public(d: &Value) -> Value {
    let mut reply = d.clone();
    if let Some(o) = reply.as_object_mut() {
        for key in [
            "undo",
            "operation",
            "binding",
            "selection_text",
            "frozen",
            "pinned_source",
            "pinned_need",
        ] {
            o.remove(key);
        }
    }
    if active(d)
        && !rows(&d["undo"]).is_empty()
        && !d["created"].is_object()
        && d["status"] != "created"
    {
        reply["can_undo"] = json!(true);
    }
    if d["status"] == "choose" {
        if let Some(choices) = reply.get_mut("choices").and_then(Value::as_array_mut) {
            for choice in choices {
                let key = candidate_ref(d, choice);
                choice["candidate_ref"] = json!(key);
            }
        }
    }
    // Only expose the identity and display name frozen by this review.
    // An old receipt cannot inherit a new occupant of the same seat.
    let key = match d["status"].as_str() {
        Some("review") => "preview",
        Some("done") => "receipt",
        _ => return reply,
    };
    if d[key]["kind"] == "runtime" {
        if let Some(effects) = reply[key].get_mut("effects").and_then(Value::as_array_mut) {
            for effect in effects {
                if let Some(person) = rows(&d["binding"])
                    .iter()
                    .find(|p| p["id"] == effect["agent"])
                {
                    effect["identity"] = person["identity"].clone();
                    effect["name"] = person["name"].clone();
                }
            }
        }
    }
    reply
}

fn save(tx: &Transaction<'_>, uid: &str, d: &Value, input: &Value) -> Result<Value> {
    let reply = public(d);
    tx.execute("INSERT INTO secretary_drafts VALUES(?1,'0',?2,?3,?4,?5)
        ON CONFLICT(uid,owner) DO UPDATE SET id=excluded.id,revision=excluded.revision,body=excluded.body,updated_ms=excluded.updated_ms",
        params![uid,field(d,"draft_id")?,d["revision"].as_i64(),d.to_string(),now_ms()])?;
    record_reply(tx, uid, input, &reply)?;
    Ok(reply)
}

fn record_reply(tx: &Transaction<'_>, uid: &str, input: &Value, reply: &Value) -> Result<()> {
    tx.execute(
        "INSERT INTO secretary_draft_receipts VALUES(?,'0',?,?,?,?)",
        params![
            uid,
            field(input, "request_id")?,
            sha256_hex(&input.to_string()),
            reply.to_string(),
            now_ms()
        ],
    )?;
    Ok(())
}

fn snapshot(d: &Value) -> Value {
    json!({"intent":d["intent"],"binding":d["binding"],"selection_text":d["selection_text"],"frozen":d["frozen"],"pinned_source":d["pinned_source"],"pinned_need":d["pinned_need"],"original":d["original"]})
}

fn active(d: &Value) -> bool {
    d.is_object() && d["status"] != "cancelled" && d["status"] != "done"
}

fn merge(d: &mut Value, next: Intent) -> Result<()> {
    if next.count.is_some_and(|n| i64::try_from(n).is_err()) {
        return invalid("invalid_member_count");
    }
    let mut current: Intent = serde_json::from_value(d["intent"].clone()).unwrap_or_default();
    let selector = next.agent_id.is_some() || next.name.is_some() || next.names.is_some();
    if next.create && !current.create || selector {
        if d["created"].is_object() {
            return conflict("identity_already_created");
        }
        d["binding"] = Value::Null;
        d["selection_text"] = Value::Null;
        current.name = None;
        current.names = None;
        current.agent_id = None;
    }
    if next.all_members {
        if d["created"].is_object() || current.create {
            return conflict("conflicting_request");
        }
        // An explicit change to all members requires a fresh roster.
        d["binding"] = Value::Null;
        current.name = None;
        current.agent_id = None;
        current.names = None;
        d["selection_text"] = Value::Null;
        current.all_members = true;
    } else if selector {
        current.all_members = false;
    }
    if next.count.is_some() && next.count != current.count {
        if d["created"].is_object() {
            return conflict("identity_already_created");
        }
        d["binding"] = Value::Null;
    }
    if next.harness.is_some() && next.harness != current.harness {
        current.source = None;
        d["pinned_source"] = Value::Null;
        d["frozen"] = Value::Null;
    }
    if next.source.is_some() {
        d["pinned_source"] = Value::Null;
    }
    if next.source.is_some() || next.model.is_some() {
        d["frozen"] = Value::Null;
    }
    current.count = next.count.or(current.count);
    current.create |= next.create;
    current.shortage |= next.shortage;
    current.leader |= next.leader;
    current.change |= next.change;
    current.name = next.name.or(current.name);
    current.names = next.names.or(current.names);
    current.agent_id = next.agent_id.or(current.agent_id);
    current.model = next.model.or(current.model);
    current.harness = next.harness.or(current.harness);
    current.source = next.source.or(current.source);
    current.effort = next.effort.or(current.effort);
    if !current.valid() {
        return invalid("invalid_staffing_constraints");
    }
    d["intent"] = json!(current);
    Ok(())
}

fn advance_edit(d: &mut Value, turn: Turn) -> Result<()> {
    let mut history = rows(&d["undo"]).to_vec();
    if turn == Turn::Undo {
        let old = history
            .pop()
            .ok_or_else(|| Error::Conflict("no_previous_edit".into()))?;
        for k in [
            "intent",
            "binding",
            "selection_text",
            "frozen",
            "pinned_source",
            "pinned_need",
            "original",
        ] {
            d[k] = old[k].clone();
        }
    } else {
        if d["intent"].is_object() && turn != Turn::Refresh {
            history.push(snapshot(d));
            if history.len() > 16 {
                history.remove(0);
            }
        }
        match turn {
            Turn::Edit(next) => merge(d, next)?,
            Turn::Pick(choice) => {
                if choice["need"].is_object() && d["intent"]["shortage"] == true {
                    d["pinned_need"] = choice["need"].clone();
                } else if choice["identity"].is_string() {
                    if d["created"].is_object() {
                        return conflict("identity_already_created");
                    }
                    d["binding"] = json!([choice]);
                    d["intent"]["name"] = Value::Null;
                    d["intent"]["names"] = Value::Null;
                    d["intent"]["agent_id"] = Value::Null;
                    d["selection_text"] = Value::Null;
                    d["intent"]["all_members"] = json!(false);
                } else if d["intent"]["all_members"] == true
                    && d["intent"]["source"].is_null()
                    && d["pinned_source"].is_null()
                    && choice["login"] != true
                    && choice["runtime"]["model"].is_string()
                {
                    // Alternatives are scoped to the member whose lookup
                    // failed. Recheck this model on every original login.
                    d["intent"]["model"] = choice["runtime"]["model"].clone();
                    d["frozen"] = Value::Null;
                } else if choice["discovered"] == true {
                    let runtime = &choice["runtime"];
                    d["intent"]["harness"] = runtime["harness"].clone();
                    d["intent"]["model"] = runtime["model"].clone();
                    d["intent"]["source"] = Value::Null;
                    d["pinned_source"] = runtime["source_ref"].clone();
                    d["frozen"] = if runtime["source_ref"].is_object() {
                        Value::Null
                    } else {
                        runtime.clone()
                    };
                } else if choice["login"] == true {
                    d["pinned_source"] = choice["runtime"]["source_ref"].clone();
                    d["frozen"] = Value::Null;
                    d["intent"]["harness"] = choice["runtime"]["harness"].clone();
                } else if choice["runtime"].is_object() {
                    d["pinned_source"] = Value::Null;
                    d["frozen"] = choice["runtime"].clone();
                    d["intent"]["harness"] = choice["runtime"]["harness"].clone();
                    d["intent"]["model"] = choice["runtime"]["model"].clone();
                    d["intent"]["source"] = Value::Null;
                } else {
                    return invalid("invalid_draft_choice");
                }
            }
            Turn::Refresh => {}
            _ => return invalid("invalid_draft_edit"),
        }
    }
    d["undo"] = json!(history);
    Ok(())
}

fn invalidate(d: &mut Value) {
    let body = d.as_object_mut().unwrap();
    for key in [
        "operation",
        "preview",
        "review_id",
        "choices",
        "reason",
        "selected",
        "runtime",
        "may_start",
        "need",
        "other_needs",
        "changes",
        "evidence",
        "available_levels",
        "basis",
        "_discover",
        "_profile",
    ] {
        body.remove(key);
    }
}

fn apply(
    tx: &Transaction<'_>,
    service: &Service,
    r: &Value,
    uid: &str,
    mut d: Value,
) -> Result<ControlOutcome> {
    let input = &r["input"];
    if d["status"] != "review"
        || !d["review_id"].is_string()
        || d["review_id"] != input["review_id"]
    {
        return conflict("stale_secretary_review");
    }
    let mut req = r.clone();
    let mut operation = d["operation"].clone();
    operation["step"] = json!("apply");
    // Internal step key is stable across both credential phases and is
    // independent of any request ID used with the manual staffing form.
    operation["request_id"] = json!(format!(
        "draft-{}-{}",
        field(&d, "draft_id")?,
        d["revision"]
    ));
    req["input"] = operation.clone();
    let mut out = if operation["action"] == "runtime" {
        resolve::apply_runtime(tx, service, r, &d)?
    } else if operation["action"] == "profile" {
        let mut create = operation["request"].clone();
        if create["action"] != "create" {
            return invalid("invalid_profile_step");
        }
        create["request_id"] = operation["request_id"].clone();
        let mut reply = models::write_model(tx, &create)?;
        reply["kind"] = json!("profile");
        ControlOutcome::plain(reply)
    } else {
        super::handle(tx, service, &req)?
    };
    if out.value["issue"].is_object()
        || (r["phase"] == "issue" && operation["plan"]["kind"] == "people")
    {
        return Ok(out);
    }
    let issued = r["phase"] == "issue";
    let reply = if issued {
        receipt(tx, uid, field(&operation, "request_id")?, Some(&operation))?
            .ok_or_else(|| Error::Conflict("missing_person_receipt".into()))?
    } else {
        out.value.clone()
    };
    let mut steps = rows(&d["steps"]).to_vec();
    steps.push(json!({"kind":reply["kind"],"request_id":operation["request_id"],"review_id":input["review_id"],
        "profile_id":reply["profile_id"],"revision":reply["revision"],"agent":reply["agent"],"identity":reply["identity"],"added":reply["added"],"version":reply["version"]}));
    invalidate(&mut d);
    d["steps"] = json!(steps);
    d["receipt"] = reply.clone();
    d["undo"] = json!([]);
    d["revision"] = json!(d["revision"].as_u64().unwrap() + 1);
    if reply["kind"] == "profile" {
        d["status"] = json!("created");
    } else if reply["kind"] == "people" {
        d["created"] = reply["people"][0].clone();
        d["created_people"] = reply["people"].clone();
        d["status"] = json!("created");
        d["binding"] = reply["people"].clone();
    } else if reply["kind"] == "person" {
        d["created"] =
            json!({"id":reply["agent"],"identity":reply["identity"],"name":reply["name"]});
        d["status"] = json!("created");
        d["binding"] = json!([d["created"]]);
    } else {
        d["status"] = json!("done");
        // A draft receipt is keyed by the caller's apply request. Each
        // business step keeps its own independent request_id.
        d["receipt_id"] = input["request_id"].clone();
    }
    let result = save(tx, uid, &d, input)?;
    // The credential installer needs the raw AgentRecord internally. Its
    // caller retrieves the sanitized receipt by replaying the original turn.
    if !issued {
        out.value = result;
    }
    Ok(out)
}

pub(super) fn handle(tx: &Transaction<'_>, service: &Service, r: &Value) -> Result<ControlOutcome> {
    let input = &r["input"];
    let step = field(input, "step")?;
    let mut allowed = vec!["action", "project", "expected_instance", "step"];
    match step {
        "current" => {}
        "list" => allowed.push("offset"),
        "defer" | "refresh" | "cancel" | "undo" => {
            allowed.extend(["request_id", "draft_id", "revision"])
        }
        "pick" => allowed.extend(["request_id", "draft_id", "revision", "candidate_ref"]),
        "progress" => allowed.extend(["request_id", "agent_id", "name", "attention"]),
        "inspect" => allowed.push("request_id"),
        "select" => allowed.extend([
            "request_id",
            "draft_id",
            "revision",
            "selected_id",
            "selected_revision",
        ]),
        "receipt" | "interrupt" | "recover_interpretation" => allowed.push("request_id"),
        "interpret" => return invalid("use_project_assistant_v2"),
        "edit" | "new" => allowed.extend(["request_id", "draft_id", "revision", "text", "intent"]),
        "apply" => allowed.extend(["request_id", "draft_id", "revision", "review_id"]),
        _ => return invalid("invalid_draft_step"),
    }
    fields(input, &allowed)?;
    let project = field(input, "project")?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let uid = knowledge::uid(tx, project)?;
    if input["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let mut d = load(tx, &uid)?;
    if step == "list" {
        return Ok(ControlOutcome::plain(deferred::list(tx, &uid, input, &d)?));
    }
    if step == "current" {
        return Ok(ControlOutcome::plain(public(&d)));
    }
    let key = field(input, "request_id")?;
    validate_request_id(key)?;
    let cached:Option<(String,String)>=tx.query_row(
        "SELECT digest,body FROM secretary_draft_receipts WHERE uid=? AND owner='0' AND request_id=?",
        params![uid,key],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
    if let Some((digest, body)) = cached {
        let receipt: Value = decode(body)?;
        match step {
            "receipt" | "recover_interpretation" => {}
            "interrupt" if receipt["kind"] == "interpret" && receipt["status"] == "unknown" => {
                let stopped = json!({"kind":"interpret","instance":uid,"request_id":key,
                    "status":"interrupted"});
                tx.execute(
                    "UPDATE secretary_draft_receipts SET body=? WHERE uid=? AND owner='0' AND request_id=?",
                    params![stopped.to_string(),uid,key],
                )?;
                return Ok(ControlOutcome::plain(stopped));
            }
            "interrupt" if receipt["kind"] != "interpret" || receipt["status"] != "interrupted" => {
                return conflict("interpretation_not_pending");
            }
            "interrupt" => {}
            _ => check_request_match(&digest, &sha256_hex(&input.to_string()))?,
        }
        return Ok(ControlOutcome::plain(receipt));
    }
    if step == "receipt" {
        return not_found("draft_receipt_not_found");
    }
    if matches!(step, "recover_interpretation" | "interrupt") {
        // Older clients rely on a durable tombstone even when their initial
        // submission never reached this project instance.
        let status = if step == "interrupt" {
            "interrupted"
        } else {
            "unreserved"
        };
        let retired = json!({"kind":"interpret","status":status,"instance":uid,"request_id":key});
        record_reply(tx, &uid, input, &retired)?;
        return Ok(ControlOutcome::plain(retired));
    }
    let continuing = active(&d);
    // These reads target the current project instance, irrespective of
    // the operator's unfinished draft. Mutations still bind its revision.
    let scoped = (continuing && !matches!(step, "progress" | "inspect"))
        || matches!(step, "apply" | "refresh" | "cancel" | "pick" | "undo")
        || input.get("draft_id").is_some()
        || input.get("revision").is_some();
    if scoped
        && (!continuing || input["draft_id"] != d["draft_id"] || input["revision"] != d["revision"])
    {
        return conflict("stale_draft_revision");
    }
    if step == "apply" {
        if d["status"] != "review"
            || input["review_id"] != d["review_id"]
            || d["policy_version"] != service.version
            || !p.members.is_empty()
            || p.status != "active"
        {
            return conflict("stale_secretary_review");
        }
        let installed: Vec<_> = rows(&r["installed"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let review = Review::load(tx, &p, &uid, service, &installed)?;
        let board = Board::load(tx, &p)?;
        let mut fresh = d.clone();
        invalidate(&mut fresh);
        fresh["version"] = json!(board.version);
        if let Err(e) = review.prepare(&board, r, &mut fresh, false) {
            if fresh["_discover"].is_object() {
                return Ok(ControlOutcome::plain(
                    json!({"_discover":fresh["_discover"]}),
                ));
            }
            return Err(e);
        }
        if fresh["review_id"] != d["review_id"] || fresh["preview"] != d["preview"] {
            return conflict("stale_secretary_review");
        }
        return apply(tx, service, r, &uid, d);
    }
    if step == "defer" {
        deferred::park(tx, &uid, &d)?;
        let result = json!({"status":"deferred","instance":uid,"project":project,
            "draft_id":d["draft_id"],"revision":d["revision"]});
        record_reply(tx, &uid, input, &result)?;
        return Ok(ControlOutcome::plain(result));
    }
    let previous_focus = matches!(step, "new" | "select").then(|| d.take());
    if step == "select" {
        d = deferred::selected(tx, &uid, input)?;
    }
    let continuing = active(&d);
    let raw = input["text"].as_str().unwrap_or_default();
    let turn = match step {
        "cancel" => Turn::Cancel,
        "undo" if d["created"].is_null() && d["status"] != "created" => Turn::Undo,
        "select" | "refresh" => Turn::Refresh,
        "pick" => {
            if d["status"] != "choose"
                || d["policy_version"] != service.version
                || p.status != "active"
                || !p.members.is_empty()
            {
                return conflict("stale_draft_candidate");
            }
            let reference = field(input, "candidate_ref")?;
            let choice = rows(&d["choices"])
                .iter()
                .find(|choice| candidate_ref(&d, choice) == reference)
                .ok_or_else(|| Error::Conflict("stale_draft_candidate".into()))?;
            Turn::Pick(choice.clone())
        }
        "edit" | "new" => {
            // Historical text-only calls may replay the receipt above. A fresh
            // request must supply structured constraints before any mutation.
            let Ok(intent) = serde_json::from_value::<Intent>(input["intent"].clone()) else {
                return invalid("structured_draft_required");
            };
            if !intent.valid()
                || intent == Intent::default()
                || raw.trim().is_empty()
                || raw.len() > 4096
            {
                return invalid("invalid_staffing_constraints");
            }
            Turn::Edit(intent)
        }
        "inspect" => Turn::Inspect,
        "progress" => {
            let name = input["name"].as_str().map(str::to_owned);
            let agent_id = input["agent_id"].as_str().map(str::to_owned);
            if name.is_some() == agent_id.is_some()
                || input.get("agent_id").is_some_and(|id| !id.is_string())
                || input.get("name").is_some_and(|s| !s.is_string())
                || input.get("attention").is_some_and(|v| !v.is_boolean())
            {
                return invalid("invalid_member_selector");
            }
            Turn::Progress {
                name,
                agent_id,
                attention: input["attention"] == true,
            }
        }
        _ => return invalid("invalid_draft_step"),
    };
    let installed: Vec<_> = rows(&r["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let review = Review::load(tx, &p, &uid, service, &installed)?;
    let b = Board::load(tx, &p)?;
    if step == "pick" && d["version"] != b.version {
        return conflict("stale_draft_candidate");
    }
    if matches!(turn, Turn::Progress { .. } | Turn::Inspect) {
        return Ok(ControlOutcome::plain(review.answer(&b, turn)?));
    }
    if !continuing {
        d = json!({"draft_id":mint_random_hex(16)?,"owner":"0","instance":uid,"project":project,
            "revision":0,"original":raw,"steps":[]});
    }
    d["revision"] = json!(d["revision"].as_u64().unwrap() + 1);
    if !raw.is_empty() {
        d["last"] = json!(raw);
    }
    if turn == Turn::Cancel {
        invalidate(&mut d);
        d["status"] = json!("cancelled");
    } else {
        let previous = (continuing && turn == Turn::Refresh).then(|| d.clone());
        advance_edit(&mut d, turn)?;
        invalidate(&mut d);
        d["status"] = json!("choose");
        d["version"] = json!(b.version);
        d["policy_version"] = json!(service.version);
        if p.status != "active" || !p.members.is_empty() {
            d["reason"] = json!("staffing_requires_active_on_demand_project");
        } else if let Err(e) = review.prepare(&b, r, &mut d, previous.is_some()) {
            if d["_discover"].is_object() {
                return Ok(ControlOutcome::plain(json!({"_discover":d["_discover"]})));
            }
            if matches!(e, Error::Storage(_)) {
                return Err(e);
            }
            d["reason"] = json!(e.code());
        }
        if let Some(old) = previous {
            review.explain_changes(&old, &mut d);
        }
    }
    if let Some(current) = previous_focus {
        deferred::activate(tx, &uid, input, &current)?;
    }
    Ok(ControlOutcome::plain(save(tx, &uid, &d, input)?))
}
