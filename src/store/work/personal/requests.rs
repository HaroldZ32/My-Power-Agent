//! Decisions belong to the local human and the authenticated turn. Model
//! output and mailbox text are never interpreted as decisions.
use super::*;

pub(super) mod items;
mod lookup;
mod provenance;
pub(super) use provenance::inherit;
pub(super) mod native;
pub(in crate::store) mod plans;
pub(in crate::store::work) mod v2;

// Bound the model context, not the ledger. Keep the tail in chronological
// order so recent decisions and receipts survive long research turns.
pub(super) const RECENT_CALLS: &str = "SELECT id,tool,args,result FROM (
    SELECT seq,id,tool,args,result FROM chat_calls
    WHERE turn=? AND session=? ORDER BY seq DESC LIMIT 24
) ORDER BY seq";

const WAIT_MS: i64 = 24 * 60 * 60 * 1000;
const ALLOW_MS: i64 = 15 * 60 * 1000;

pub(super) fn project_ref(db: &Connection, name: &str, uid: &str) -> Result<()> {
    lookup::project_ref(db, name, uid)
}

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "chat_requests")? {
        return plans::initialize(db);
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE chat_sessions(identity TEXT PRIMARY KEY,session TEXT NOT NULL UNIQUE,fingerprint TEXT NOT NULL);
        CREATE TABLE chat_calls(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL UNIQUE,
            session TEXT NOT NULL,turn TEXT NOT NULL,tool TEXT NOT NULL,scope TEXT NOT NULL,
            args TEXT NOT NULL,result TEXT NOT NULL,created_ms INTEGER NOT NULL);
        CREATE INDEX chat_call_history ON chat_calls(session,seq);
        CREATE INDEX chat_call_turn ON chat_calls(turn,seq);
        CREATE TABLE chat_requests(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL UNIQUE,identity TEXT NOT NULL,
            session TEXT NOT NULL,turn TEXT NOT NULL,call_id TEXT NOT NULL,kind TEXT NOT NULL,
            revision INTEGER NOT NULL,scope TEXT NOT NULL,state TEXT NOT NULL,created_ms INTEGER NOT NULL,
            expires_ms INTEGER NOT NULL,body TEXT NOT NULL,decision TEXT,receipt TEXT);
        CREATE INDEX chat_pending ON chat_requests(identity,state,seq);
        CREATE INDEX chat_permits ON chat_requests(session,scope,state);
        CREATE UNIQUE INDEX chat_one_request ON chat_requests(turn) WHERE state IN ('pending','deferred');")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CHAT_REQUEST_WRITER],
    )?;
    tx.commit()?;
    plans::initialize(db)
}

pub(super) fn session_with_seat(
    db: &Connection,
    identity: &str,
    model: &Value,
    seat: &Seat,
) -> Result<String> {
    let fp = field(model, "fingerprint")?;
    if let Some((id, saved_fp)) = db
        .query_row(
            "SELECT session, fingerprint FROM chat_sessions WHERE identity=?",
            [identity],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        if saved_fp == fp {
            return Ok(id);
        }
        if profile::legacy_secretary_fingerprint(model, seat).as_deref() == Some(saved_fp.as_str())
        {
            db.execute(
                "UPDATE chat_sessions SET fingerprint=?1 WHERE identity=?2",
                params![fp, identity],
            )?;
            return Ok(id);
        }
    }
    revoke_identity(db, identity)?;
    let id = mint_random_hex(16)?;
    db.execute(
        "INSERT INTO chat_sessions VALUES(?,?,?)",
        params![identity, id, fp],
    )?;
    Ok(id)
}

pub(super) fn turn_approved_own_secretary_switch(db: &Connection, turn: &Value) -> Result<bool> {
    let Some(turn_id) = turn["request_id"].as_str() else {
        return Ok(false);
    };
    if !database::has_table(db, "chat_requests")? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM chat_requests
           WHERE turn=?1 AND kind='plan' AND state='done'
             AND body->'effect'->>'kind'='model_config'
             AND body->'effect'->>'action'='service_set'
             AND body->'effect'->>'service_role'='secretary'
         )",
        [turn_id],
        |r| r.get(0),
    )?)
}

pub(super) fn check_session(db: &Connection, turn: &Value) -> Result<()> {
    let identity = field(&turn["to"], "identity")?;
    let want_sess = field(turn, "session")?;
    let turn_fp = field(&turn["model"], "fingerprint")?;
    let Some(saved_fp): Option<String> = db
        .query_row(
            "SELECT fingerprint FROM chat_sessions WHERE identity=?1 AND session=?2",
            params![identity, want_sess],
            |r| r.get(0),
        )
        .optional()?
    else {
        return conflict("chat_session_revoked");
    };
    if saved_fp == turn_fp {
        return Ok(());
    }
    if turn["model"]["origin"] == "secretary" {
        let addr: address::Address = serde_json::from_value(turn["to"].clone())
            .map_err(|_| Error::Request("invalid_contact".into()))?;
        if let Ok((selected, seat)) = profile::selected(db, &addr) {
            if selected["fingerprint"].as_str() == Some(saved_fp.as_str())
                && profile::fingerprint_matches(&selected, &seat, turn_fp)
            {
                return Ok(());
            }
        }
        if turn_approved_own_secretary_switch(db, turn)? {
            return Ok(());
        }
    }
    conflict("chat_session_revoked")
}

// A stopped home plan must release only its own incomplete baseline, never an
// ordinary import or an already published version.
fn release_empty_reservations(db: &Connection) -> Result<()> {
    if !database::has_table(db, "snapshot_import_requests")? {
        return Ok(());
    }
    let mut stmt = db.prepare(
        "SELECT i.name,i.id FROM snapshot_imports i
         JOIN snapshot_operations o USING(uid,id)
         JOIN chat_requests r ON r.id=o.intent->>'$.source.external.identity'
         WHERE i.state='pending' AND o.intent->>'$.source.external.kind'='managed_empty'
           AND r.state IN ('cancelled','expired','revoked')",
    )?;
    let pending = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, id) in pending {
        snapshots::cancel_import(db, &name, &id)?;
    }
    Ok(())
}

fn revoke_identity(db: &Connection, identity: &str) -> Result<()> {
    let mut pending = db.prepare("SELECT id FROM chat_requests WHERE identity=? AND state='executing'
        AND body->>'$.effect.action'='consult_manager' AND body->>'$.effect.dispatch_item' IS NOT NULL")?;
    for id in pending.query_map([identity], |r| r.get::<_, String>(0))? {
        plans::delegation::interrupt(
            db,
            &get(db, &id?)?,
            plans::delegation::Interruption::Cancelled,
        )?;
    }
    db.execute("DELETE FROM chat_sessions WHERE identity=?", [identity])?;
    db.execute("UPDATE chat_requests SET state='revoked' WHERE identity=? AND state IN ('pending','deferred','item_pending','item_deferred','executing','allowed_session','native_live','native_held','native_dispatch')",[identity])?;
    manager_queue::cancel_declined(db)?;
    release_empty_reservations(db)?;
    db.execute("UPDATE personal_turns SET status='interrupted',updated_ms=?,body=json_set(body,'$.reason','chat_session_revoked') WHERE identity=? AND status IN ('waiting','queued')",params![now_ms(),identity])?;
    Ok(())
}

pub(super) fn revoke(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "to", "session"])?;
    let contact = peer(db, req)?;
    let identity = contact.address.identity;
    let session = field(req, "session")?;
    let current: Option<String> = db
        .query_row(
            "SELECT session FROM chat_sessions WHERE identity=?",
            [&identity],
            |r| r.get(0),
        )
        .optional()?;
    if current.as_deref() != Some(session) {
        return conflict("chat_session_changed");
    }
    let active = db
        .query_row(
            "SELECT request_id FROM personal_turns WHERE identity=? AND status='generating'",
            [&identity],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let mut stmt=db.prepare("SELECT id FROM chat_requests WHERE identity=? AND state='executing' AND body->>'$.effect.action'='consult_manager'")?;
    let managers = stmt
        .query_map([&identity], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    revoke_identity(db, &identity)?;
    Ok(json!({"revoked":true,"interrupt":active,"stop_managers":managers}))
}

pub(super) fn expire(db: &Connection) -> Result<()> {
    let now = now_ms();
    let expired: Vec<(String, i64)> = {
        let mut stmt = db.prepare(
            "SELECT id, revision FROM chat_requests
             WHERE state IN ('pending','deferred','item_pending','item_deferred','executing') AND (state!='executing' OR decision->>'decision' IS NOT 'manager_advice') AND expires_ms<=?",
        )?;
        let rows = stmt
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    db.execute("UPDATE personal_turns SET status='interrupted',updated_ms=?1,body=json_set(body,'$.reason','request_expired')
        WHERE status='waiting' AND request_id IN (SELECT turn FROM chat_requests WHERE coalesce(body->>'reviewed_operation',0)=0 AND state IN ('pending','deferred','executing') AND (state!='executing' OR decision->>'decision' IS NOT 'manager_advice') AND expires_ms<=?1)",[now])?;
    db.execute("UPDATE chat_requests SET state='expired' WHERE state IN ('pending','deferred','item_pending','item_deferred','executing','allowed_session','native_live','native_held','native_dispatch') AND (state!='executing' OR decision->>'decision' IS NOT 'manager_advice') AND expires_ms<=?",[now])?;
    if !expired.is_empty() {
        manager_queue::cancel_declined(db)?;
        release_empty_reservations(db)?;
    }
    for (id, revision) in expired {
        plans::delegation::interrupt(
            db,
            &get(db, &id)?,
            plans::delegation::Interruption::Cancelled,
        )?;
        matters::sync_decision(
            db,
            &json!({"id": id, "revision": revision}),
            "expired",
            &Value::Null,
        )?;
    }
    Ok(())
}

const REQUEST:&str="SELECT id,kind,revision,state,created_ms,expires_ms,turn,call_id,body,decision,receipt,session,scope FROM chat_requests";

pub(super) fn request_category(r: &Value) -> &'static str {
    match r["kind"].as_str() {
        Some("permission") => "read_permission",
        Some("question") => {
            if r["choice_options"].is_array()
                || r["list_version"].is_string()
                || r["objects"].is_array()
                || r["local_choices"] == true
            {
                "user_choice"
            } else {
                "clarification"
            }
        }
        Some("plan") => {
            let has_completed_steps = r["receipt"]["completed"]
                .as_array()
                .is_some_and(|a| !a.is_empty());
            if r["state"] == "done" || (r["state"] == "executing" && has_completed_steps) {
                return "executed_operation";
            }
            let ek = r["effect"]["kind"].as_str().unwrap_or_default();
            let ea = r["effect"]["action"].as_str().unwrap_or_default();
            if (ek == "delivery" && matches!(ea, "publish" | "inspect"))
                || (ek == "goal"
                    && (matches!(ea, "run" | "start" | "publish" | "approve")
                        || r["effect"]["grant"].is_object()))
                || (ek == "order"
                    && (matches!(ea, "publish" | "approve" | "release")
                        || (ea == "automatic" && r["effect"]["after_automatic"] == true)))
                || plans::may_start_work(&r["effect"])
            {
                "work_release"
            } else {
                "unapproved_plan"
            }
        }
        _ => "clarification",
    }
}

pub(super) fn unified_request_state(r: &Value, stale_project: bool) -> &'static str {
    let st = r["state"].as_str().unwrap_or_default();
    let reconcile_req = r["receipt"]["reconcile_required"] == true
        || r["receipt"]["result"]["reconcile_required"] == true
        || matches!(
            r["receipt"]["result"]["status"].as_str(),
            Some("UNCERTAIN" | "ISSUED")
        );
    if reconcile_req {
        return "reconcile_required";
    }
    let completed_steps = r["receipt"]["completed"].as_array().map_or(0, Vec::len);
    match st {
        "pending" | "deferred" | "native_live" | "native_held" => {
            if stale_project {
                "invalidated"
            } else {
                "pending"
            }
        }
        "executing" => {
            if completed_steps > 0 {
                "partially_completed"
            } else {
                "pending"
            }
        }
        "denied" => "denied",
        "cancelled" => {
            if completed_steps > 0 {
                "partially_completed"
            } else {
                "withdrawn"
            }
        }
        "expired" | "revoked" | "superseded" | "replaced" | "obsolete" => "invalidated",
        "done" | "answered" | "allowed_once" | "allowed_session" => "completed",
        _ => "pending",
    }
}

fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut body = stored_json(r.get(8)?)?;
    for (i, k) in [
        (0, "id"),
        (1, "kind"),
        (3, "state"),
        (6, "turn"),
        (7, "call_id"),
        (11, "session"),
        (12, "scope"),
    ] {
        body[k] = json!(r.get::<_, String>(i)?);
    }
    for (i, k) in [(2, "revision"), (4, "created_ms"), (5, "expires_ms")] {
        body[k] = json!(r.get::<_, i64>(i)?);
    }
    for (i, k) in [(9, "decision"), (10, "receipt")] {
        if let Some(v) = r.get::<_, Option<String>>(i)? {
            body[k] = stored_json(v)?;
        }
    }
    // Keep the existing client vocabulary on all list, inspect and follow surfaces.
    match body["state"].as_str() {
        Some("item_pending") => body["state"] = json!("pending"),
        Some("item_deferred") => body["state"] = json!("deferred"),
        _ => {}
    }
    if body["native"] == true {
        match body["state"].as_str() {
            Some("native_live") => body["state"] = json!("pending"),
            Some("native_held") => body["state"] = json!("deferred"),
            _ => {}
        }
    }
    body["category"] = json!(request_category(&body));
    body["unified_state"] = json!(unified_request_state(&body, false));
    Ok(body)
}

pub(super) fn get(db: &Connection, id: &str) -> Result<Value> {
    db.query_row(&format!("{REQUEST} WHERE id=?"), [id], read)
        .optional()?
        .ok_or_else(|| Error::NotFound("unknown_chat_request".into()))
}

const MAX_TOOL_RESULT_BYTES: usize = 24_576;

// Only the model-facing copy has a tool frame limit. The reviewed plan
// and the durable receipt retain every identity, position and runtime.
fn summarize_staffing_receipt(message: &mut Value) {
    if message["result"]["kind"] != "staffing" || message.to_string().len() <= MAX_TOOL_RESULT_BYTES
    {
        return;
    }
    let Some(people) = message["result"]["people"].as_array() else {
        return;
    };
    let total = people.len();
    let result = message["result"].as_object_mut().unwrap();
    result.remove("people");
    result.insert("people_total".into(), json!(total));
    result.insert("people_in_local_receipt".into(), json!(true));
}

// Only disclose the outcome of a consultation already in this secretary's
// visible history. Never copy the manager prompt, reply or project contents.
pub(super) fn prior_failure(db: &Connection, turn: &Value, history: &[Value]) -> Result<Value> {
    let Some(last) = history
        .last()
        .filter(|v| v["outcome"]["status"] == "interrupted")
    else {
        return Ok(Value::Null);
    };
    let request = db
        .query_row(
            &format!(
                "{REQUEST} WHERE turn=?1 AND session=?2 AND identity=?3
            AND kind='plan' AND state='obsolete' ORDER BY seq DESC LIMIT 1"
            ),
            params![
                last["turn"].as_str(),
                turn["session"].as_str(),
                turn["to"]["identity"].as_str()
            ],
            read,
        )
        .optional()?;
    let Some(r) = request.filter(|r| r["effect"]["action"] == "consult_manager") else {
        return Ok(Value::Null);
    };
    let mut failure = json!({
        "stage":"consult_manager","tool":r["tool"],"action":r["input"]["action"],
        "request":r["id"],"reason":r["receipt"]["reason"],"project_action_executed":false,
        "manager_sent":plans::step(db,field(&r,"id")?,"manager_sent")?.is_some(),
    });
    // Older builds reported a generic model error for this invalid create
    // selector. Do not advise changing the login on that evidence.
    if failure["reason"] == "invalid_model_setting"
        && r["tool"] == "chat_goal"
        && r["input"]["action"] == "create"
        && r["input"]["goal"].is_string()
    {
        failure["detail"] = json!("legacy_create_goal_title_rejected");
    }
    Ok(failure)
}

pub(super) fn page(db: &Connection, view: &mut Value) -> Result<()> {
    let identity = field(&view["peer"]["address"], "identity")?.to_owned();
    let session = db
        .query_row(
            "SELECT session FROM chat_sessions WHERE identity=?",
            [&identity],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    view["session"] = json!(session);
    let mut stmt = db.prepare(&format!(
        "{REQUEST} WHERE identity=? AND state IN ('pending','deferred','item_pending','item_deferred','executing','native_live','native_held')
          AND EXISTS(SELECT 1 FROM personal_turns t WHERE t.request_id=chat_requests.turn
          AND (chat_requests.state IN ('item_pending','item_deferred') OR (chat_requests.state='executing' AND chat_requests.body->>'reviewed_operation'=1) OR t.status=CASE WHEN chat_requests.state IN ('native_live','native_held') THEN 'generating' ELSE 'waiting' END))
          ORDER BY seq LIMIT 50"
    ))?;
    let mut pending = stmt
        .query_map([&identity], read)?
        .collect::<rusqlite::Result<Vec<Value>>>()?;
    for item in &mut pending {
        if let Some(obj) = item.as_object_mut() {
            obj.remove("paged_all_choices");
            obj.remove("paged_all_objects");
            obj.remove("paged_all_choice_options");
        }
    }
    if let Some(turns) = view["items"].as_array_mut() {
        for turn in turns {
            if pending.iter().any(|r| {
                r["turn"] == turn["request_id"]
                    && r["state"] == "executing"
                    && r["decision"]["decision"] == "manager_advice"
            }) {
                turn["manager_consulting"] = json!(true);
            }
        }
    }
    view["pending"] = json!(pending);
    // Only local navigation data crosses thread boundaries. Do not project
    // prompts, arguments, decisions or previous model inputs here.
    let mut others = db.prepare_cached(
        "SELECT t.body->'to',COUNT(*),max(q.seq) FROM chat_requests q
        JOIN personal_turns t ON t.request_id=q.turn
        JOIN person_profiles p ON p.identity=q.identity
        WHERE q.identity<>? AND (q.state IN ('item_pending','item_deferred') OR (q.state='executing' AND q.body->>'reviewed_operation'=1) OR (q.state IN ('pending','deferred','executing') AND t.status='waiting')
        OR (q.state IN ('native_live','native_held') AND t.status='generating'))
        GROUP BY q.identity ORDER BY max(q.seq) DESC LIMIT 32",
    )?;
    let mut summaries = Vec::new();
    for row in others.query_map([&identity], |r| {
        Ok((stored_json(r.get(0)?)?, r.get::<_, i64>(1)?))
    })? {
        let (to, count) = row?;
        if let Ok(contact) = peer(db, &json!({"to":to})) {
            summaries.push(json!({"peer":contact,"count":count}))
        }
    }
    view["other_pending"] = json!(summaries);
    Ok(())
}

// The immutable host context supplies turn and actor. Never persist the
// channel envelope, token or raw transport headers in the ledger.
pub(super) struct Call<'a> {
    db: &'a Connection,
    turn: &'a Value,
    args: &'a Value,
    tool: &'a str,
    id: String,
}

impl Call<'_> {
    fn secretary(&self) -> bool {
        self.turn["model"]["origin"] == "secretary"
    }
    fn key(&self) -> &str {
        self.turn["request_id"].as_str().unwrap_or_default()
    }
    fn session(&self) -> &str {
        self.turn["session"].as_str().unwrap_or_default()
    }
    fn scope(&self, resource: &Value) -> String {
        sha256_hex(
            &json!([
                self.tool,
                self.turn["to"],
                self.turn["model"]["fingerprint"],
                resource
            ])
            .to_string(),
        )
    }

    fn record(&self, resource: &Value, mut result: Value) -> Result<Value> {
        let now = now_ms();
        result["tool"] = json!(self.tool);
        result["call_id"] = json!(self.id);
        result["observed_ms"] = json!(now);
        result["input_version"] = json!(self.turn["round"].as_u64().unwrap_or_default() + 1);
        result["source"] = resource.clone();
        if let Some(source) = result["source"].as_object_mut() {
            // An appointment is part of the local permission, not a model input.
            source.remove("membership");
        }
        if self.turn["dispatch_protocol"] == 2
            && self.tool == "chat_lookup"
            && result["state"] == "verified"
        {
            v2::assignee_refs(self.turn, resource, &mut result);
        }
        summarize_staffing_receipt(&mut result);
        if result.to_string().len() > MAX_TOOL_RESULT_BYTES {
            return invalid("tool_result_too_large");
        }
        self.record_disclosure(resource, &result)?;
        self.db.execute("INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms) VALUES(?,?,?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET scope=excluded.scope,result=excluded.result WHERE chat_calls.turn=excluded.turn AND chat_calls.session=excluded.session AND chat_calls.result->>'state' IN ('waiting','accepting')",
            params![self.id,self.session(),self.key(),self.tool,self.scope(resource),self.args.to_string(),result.to_string(),now])?;
        let event = json!({"tool":self.tool,"call_id":self.id,"observed_ms":now,"source":resource,"state":result["state"],"request":result["request"],"input_version":result["input_version"]});
        self.db.execute("UPDATE personal_turns SET body=json_insert(json_set(body,'$.restricted',json('true'),'$.calls',coalesce(body->'calls',json('[]'))->'$'),'$.calls[#]',json(?)) WHERE request_id=?",
            params![event.to_string(),self.key()])?;
        if self.secretary() && self.tool == "chat_lookup" && result["state"] == "verified" {
            let people = lookup::observed_people(self.db, resource, &result, &self.id)?;
            if !people.is_empty() {
                let mut existing: Vec<Value> = self
                    .db
                    .query_row(
                        "SELECT body->'observed_people' FROM personal_turns WHERE request_id=?",
                        [self.key()],
                        |r| r.get::<_, Option<String>>(0),
                    )?
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default();
                for entry in people {
                    existing.retain(|old| {
                        !(old["id"] == entry["id"] && old["identity"] == entry["identity"])
                    });
                    existing.push(entry);
                }
                if existing.len() > 64 {
                    let drop = existing.len() - 64;
                    existing.drain(0..drop);
                }
                self.db.execute(
                    "UPDATE personal_turns SET body=json_set(body,'$.observed_people',json(?)) WHERE request_id=?",
                    params![json!(existing).to_string(), self.key()],
                )?;
            }
            let is_progress_orders =
                matches!(resource["view"].as_str(), Some("progress" | "attention"))
                    && result["orders"].is_array();
            let is_group_detail_orders = resource["view"].as_str() == Some("groups")
                && result["found"] == true
                && (result["orders_total"].as_u64().unwrap_or(0) > 0
                    || result["collaborating_total"].as_u64().unwrap_or(0) > 0
                    || result["orders"].as_array().is_some_and(|a| !a.is_empty())
                    || result["collaborating"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty()));
            if is_progress_orders || is_group_detail_orders {
                if let (Some(proj), Some(inst)) =
                    (result["project"].as_str(), result["instance"].as_str())
                {
                    let view_topic = resource["view"].as_str().unwrap_or("progress");
                    let (filt, offset, query_digest, raw_rows, section_ambiguous) =
                        if is_group_detail_orders {
                            let o_arr = result["orders"]
                                .as_array()
                                .map(Vec::as_slice)
                                .unwrap_or_default();
                            let c_arr = result["collaborating"]
                                .as_array()
                                .map(Vec::as_slice)
                                .unwrap_or_default();
                            let o_tot = result["orders_total"]
                                .as_u64()
                                .unwrap_or(o_arr.len() as u64);
                            let c_tot = result["collaborating_total"]
                                .as_u64()
                                .unwrap_or(c_arr.len() as u64);
                            let o_off = result["orders_offset"].as_u64().unwrap_or(0);
                            let c_off = result["collaborating_offset"].as_u64().unwrap_or(0);
                            let multi_or_paged = (o_tot > 0 && c_tot > 0)
                                || o_off > 0
                                || c_off > 0
                                || result["orders_truncated"] == true
                                || result["collaborating_truncated"] == true
                                || result["truncated"] == true;
                            let single_rows = if o_tot > 0 && c_tot == 0 {
                                o_arr
                            } else if o_tot == 0 && c_tot > 0 {
                                c_arr
                            } else {
                                o_arr
                            };
                            (
                                result["group_id"].as_str().unwrap_or("group"),
                                o_off.max(c_off),
                                None,
                                single_rows,
                                multi_or_paged,
                            )
                        } else {
                            (
                                result["filter"].as_str().unwrap_or("all"),
                                result["offset"].as_u64().unwrap_or(0),
                                self.args
                                    .get("query")
                                    .and_then(Value::as_str)
                                    .map(|q| sha256_hex(&people::fold(q))),
                                result["orders"]
                                    .as_array()
                                    .map(Vec::as_slice)
                                    .unwrap_or_default(),
                                false,
                            )
                        };
                    let mut existing: Vec<Value> = self
                        .db
                        .query_row(
                            "SELECT body->'observed_orders' FROM personal_turns WHERE request_id=?",
                            [self.key()],
                            |r| r.get::<_, Option<String>>(0),
                        )?
                        .and_then(|raw| serde_json::from_str(&raw).ok())
                        .unwrap_or_default();
                    let prior = existing
                        .iter()
                        .find(|e| e["project"] == proj && e["instance"] == inst)
                        .cloned();
                    let items: Vec<Value> = raw_rows
                        .iter()
                        .enumerate()
                        .map(|(idx, row)| {
                            json!({
                                "ordinal": idx + 1,
                                "order_id": row["order_id"],
                                "title": row["outcome"].as_str().or_else(|| row["title"].as_str())
                                    .map(|s| s.chars().take(80).collect::<String>()),
                                "version": row["version"],
                                "state": row["state"],
                                "phase": row["phase"],
                                "queue_position": row["queue_position"],
                            })
                        })
                        .collect();
                    let curr_ids: Vec<&str> = items
                        .iter()
                        .filter_map(|i| i["order_id"].as_str())
                        .collect();
                    let ambiguous = section_ambiguous
                        || offset > 0
                        || prior.as_ref().is_some_and(|prev| {
                            let prev_ids: Vec<&str> = prev["items"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|i| i["order_id"].as_str())
                                .collect();
                            prev["ordinal_ambiguous"] == true
                                || prev["topic"].as_str().unwrap_or("progress") != view_topic
                                || prev["offset"].as_u64().unwrap_or(0) != offset
                                || prev["filter"].as_str().unwrap_or("all") != filt
                                || prev["query_digest"].as_str() != query_digest.as_deref()
                                || prev_ids != curr_ids
                        });
                    existing.retain(|e| !(e["project"] == proj && e["instance"] == inst));
                    existing.push(json!({
                        "project": proj,
                        "instance": inst,
                        "topic": view_topic,
                        "board_version": result["version"],
                        "filter": filt,
                        "query_digest": query_digest,
                        "offset": offset,
                        "sort_order": result["sort_order"],
                        "ordinal_ambiguous": ambiguous,
                        "items": items,
                    }));
                    if existing.len() > 16 {
                        let drop = existing.len() - 16;
                        existing.drain(0..drop);
                    }
                    self.db.execute(
                        "UPDATE personal_turns SET body=json_set(body,'$.observed_orders',json(?)) WHERE request_id=?",
                        params![json!(existing).to_string(), self.key()],
                    )?;
                }
            }
        }
        progress::observe(self.db, self.key(), &result)?;
        Ok(result)
    }

    fn ask(&self, kind: &str, resource: &Value, mut details: Value) -> Result<Value> {
        let id = mint_random_hex(16)?;
        let now = now_ms();
        let duration = if kind == "permission" {
            ALLOW_MS
        } else {
            WAIT_MS
        };
        details["requester"] = self.turn["to"].clone();
        details["name"] = self.turn["name"].clone();
        details["audience"] = json!("human:0");
        details["resource"] = resource.clone();
        details["model"] = self.turn["model"].clone();
        details["tool"] = json!(self.tool);
        // Preserve the meaning of conversation-only clarifications across
        // fresh hosts. Project-generated picks and questions following a
        // body read retain only their references in default context.
        if self.tool == "chat_question"
            && resource["kind"] == "clarification"
            && self.turn["review_required"] != true
        {
            details["conversation_clarification"] = json!(true);
        }
        if let Some(op) = self.turn["review_operation"].as_str() {
            details["operation_id"] = json!(op);
            details["reviewed_operation"] = json!(true);
        }
        if self.turn["dispatch_protocol"] == 2
            && (kind == "question" || details["operation_id"].is_string())
        {
            return items::ask(self, &id, kind, resource, details);
        }
        // Only a new human-facing question advances the visible revision.
        let version = self.db.query_row(
            "SELECT count(*)+1 FROM chat_requests WHERE turn=?
               AND coalesce(body->>'native',0)=0 AND coalesce(body->>'paged_flip',0)=0",
            [self.key()],
            |r| r.get::<_, i64>(0),
        )?;
        self.db.execute("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
            VALUES(?,?,?,?,?,?,?,?,'pending',?,?,?)",params![id,field(&self.turn["to"],"identity")?,self.session(),self.key(),self.id,kind,version,self.scope(resource),now,now+duration,details.to_string()])?;
        self.db.execute(
            "UPDATE personal_turns SET body=json_set(body,'$.waiting',?) WHERE request_id=?",
            params![id, self.key()],
        )?;
        // The options are private until the operator has answered; retain only
        // non-sensitive topic scope markers so session topic resolution updates.
        let mut recorded_source = json!({"kind":kind});
        for k in [
            "topic_project",
            "topic_instance",
            "unresolved_topic_project",
        ] {
            if !resource[k].is_null() {
                recorded_source[k] = resource[k].clone();
            }
        }
        self.record(
            &recorded_source,
            json!({"state":"waiting","request":id,"revision":version}),
        )
    }

    fn question(&self) -> Result<Value> {
        models::check_fields(
            self.args,
            &[
                "question",
                "choices",
                "recommended",
                "multiple",
                "allow_text",
            ],
        )?;
        let question = field(self.args, "question")?;
        if question.chars().count() > 500 || question.chars().any(people::unsafe_char) {
            return invalid("invalid_chat_question");
        }
        let choices = self.args["choices"]
            .as_array()
            .ok_or_else(|| Error::Request("missing_question_choices".into()))?;
        if choices.len() > 8
            || choices.iter().any(|s| {
                s.as_str().is_none_or(|s| {
                    s.trim().is_empty()
                        || s.chars().count() > 160
                        || s.chars().any(people::unsafe_char)
                })
            })
            || choices
                .iter()
                .map(|s| people::fold(s.as_str().unwrap_or_default()))
                .collect::<BTreeSet<_>>()
                .len()
                != choices.len()
            || choices.is_empty() && self.args["allow_text"] == false
            || ["multiple", "allow_text"]
                .iter()
                .any(|k| self.args.get(k).is_some_and(|v| !v.is_boolean()))
        {
            return invalid("invalid_question_choices");
        }
        if let Some(v) = self.args.get("recommended").filter(|v| !v.is_null()) {
            integer(Some(v), 1, choices.len() as i64, "invalid_recommendation")?;
        }
        self.ask(
            "question",
            &json!({"kind":"clarification"}),
            self.args.clone(),
        )
    }

    fn allowed(&self, resource: &Value) -> Result<Option<bool>> {
        let permission = self
            .db
            .query_row(
                "SELECT state FROM chat_requests WHERE session=? AND scope=? AND kind='permission'
            AND (state='denied' OR (body->>'native'=1 AND decision->>'decision'='deny')
              OR (state IN ('allowed_session','native_live','native_held') AND expires_ms>?))
            ORDER BY seq DESC LIMIT 1",
                params![self.session(), self.scope(resource), now_ms()],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        match permission.as_deref() {
            Some("native_live" | "native_held") => conflict("permission_already_pending"),
            Some("allowed_session") => Ok(Some(true)),
            Some(_) => Ok(Some(false)),
            None => Ok(None),
        }
    }

    fn run(&self, platform: &Value, capacity: i64) -> Result<Value> {
        use super::catalog::PersonalTool;
        if v2::direct::is_direct(self.turn) {
            if self.tool == "chat_lookup" {
                return v2::direct::lookup(self);
            }
            if self.tool != "chat_question" {
                return invalid("tool_not_available");
            }
        }
        match PersonalTool::parse(self.tool) {
            Some(PersonalTool::Question) => self.question(),
            Some(PersonalTool::Lookup) => self.lookup(None, platform),
            Some(PersonalTool::Plan(_) | PersonalTool::Follow) => {
                if !self.secretary()
                    && !plans::manager::routing::direct_tool(self.turn, self.tool, self.args)
                {
                    return self.record(
                        &json!({"kind":"plan_guard"}),
                        json!({"state":"unavailable","reason":"office_dispatch_not_authorized"}),
                    );
                }
                let mut args = self.args.clone();
                let purpose = args.as_object_mut().unwrap().remove("after_failure");
                let reading = self.tool == "chat_follow"
                    && matches!(args["action"].as_str(), Some("status" | "matters"));
                if reading && self.turn["dispatch_protocol"] == 2 {
                    return plans::follow(self);
                }
                if !reading && !plans::manager::remaining::permitted(self)? {
                    return self.record(
                        &json!({"kind":"plan_guard"}),
                        json!({"state":"unavailable","reason":"declined_personnel_change"}),
                    );
                }
                if self.turn["continuation"]["state"] == "denied"
                    && !self.turn["remaining_scope"].is_array()
                    && !reading
                    && !(self.tool == "chat_goal" && args["action"] == "create")
                {
                    return self.record(
                        &json!({"kind":"plan_guard"}),
                        json!({
                            "state":"unavailable","reason":"only_remaining_dispatch_items"
                        }),
                    );
                }
                let previous = &self.turn["prior_failure"];
                if !reading && (previous.is_object() || purpose.is_some()) {
                    // The agent, not the user's phrasing, distinguishes a
                    // question from an explicit retry or a different task.
                    // This never substitutes for a policy or approval check.
                    let settings = self.tool == "chat_model_config";
                    let actionable = match purpose.as_ref().and_then(Value::as_str) {
                        Some("retry") => {
                            previous["tool"] == self.tool && previous["action"] == args["action"]
                        }
                        Some("change_settings") => settings,
                        Some("new_request") => !settings,
                        _ => false,
                    };
                    if !actionable {
                        return self.record(&json!({"kind":"plan_guard"}), json!({
                            "state":"blocked_by_turn_intent","blocked_by_intent":true,
                            "reason":"clarify_current_request","prior_failure":previous,
                            "next_steps":["Explain the failure using the receipt and read tools. Only if the current user requested action, identify its purpose with after_failure. Do not ask the user for tool parameters."]
                        }));
                    }
                }
                if purpose.as_ref().is_some_and(|v| v == "retry") {
                    if let Some(result) = plans::delegation::prior(self, previous)? {
                        return Ok(result);
                    }
                }
                let call = Call {
                    args: &args,
                    id: self.id.clone(),
                    ..*self
                };
                if self.tool == "chat_follow" {
                    plans::follow(&call)
                } else {
                    plans::propose(&call, platform, capacity)
                }
            }
            None => invalid("tool_not_available"),
        }
    }
}

pub(super) fn tool(db: &Connection, req: &Value) -> Result<Value> {
    let cap = req["platform"]["mailbox_capacity"].as_i64().unwrap_or(256);
    tool_with_capacity(db, req, cap)
}

pub(in crate::store::work) fn tool_with_capacity(
    db: &Connection,
    req: &Value,
    capacity: i64,
) -> Result<Value> {
    let turn = receipt(db, field(req, "request_id")?)?;
    current(db, &turn)?;
    if turn["result_event"].is_number()
        || turn["status"] != "generating"
        || turn["to"]["id"] != req["actor"]
        || turn["cancelling"] == true
        || turn["waiting"].is_string()
        || req.get("attempt").is_some_and(|a| turn["starts"] != *a)
    {
        return conflict("personal_turn_inactive");
    }
    if turn["loop_stop_reason"].is_string() && turn["model"]["origin"] != "secretary" {
        return conflict("lookup_no_progress_loop");
    }
    let tool = field(req, "tool")?;
    let args = &req["args"];
    if !args.is_object() || args.to_string().len() > 8192 {
        return invalid("invalid_tool_arguments");
    }
    if (turn["resume_id"].is_string() || turn["dispatch_protocol"] == 2)
        && !matches!(tool, "chat_lookup" | "chat_question")
        && !(tool == "chat_follow"
            && turn["model"]["origin"] == "secretary"
            && matches!(args["action"].as_str(), Some("status" | "matters")))
    {
        return conflict("resume_requires_bound_item");
    }
    let call = Call {
        db,
        turn: &turn,
        args,
        tool,
        id: mint_random_hex(16)?,
    };
    let mut result = if tool == "chat_lookup" && req["native_grant"].is_object() {
        native::read_once(&call, &req["native_grant"], &req["platform"])?
    } else {
        call.run(&req["platform"], capacity)?
    };
    if req["monitor"] == true && result["call_id"].is_string() {
        // This envelope is consumed at the service boundary, never persisted
        // as tool evidence or added to an authorization fingerprint.
        let p = db
            .query_row(
                "SELECT body->'progress' FROM personal_turns WHERE request_id=?",
                [call.key()],
                |r| r.get::<_, Option<String>>(0),
            )?
            .map(stored_json)
            .transpose()?
            .unwrap_or_default();
        result["_monitor"] = json!({"advanced":p["version"].is_number() && p["version"]!=turn["progress"]["version"],
          "stage":p["stage"],"reference":p["reference"],"step":p["step"]});
    }
    Ok(result)
}

/// Local history is independent of new model access. Resolve the caller's
/// current contact and then match the immutable identity, turn and call.
/// Never run a lookup or make a decision while displaying a past receipt.
pub(super) fn evidence(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "to", "request_id", "call_id"])?;
    let recipient = peer(db, req)?;
    let turn = receipt(db, field(req, "request_id")?)?;
    if turn["resume_id"].is_string() || turn["to"]["identity"] != recipient.address.identity {
        return conflict("receipt_recipient_changed");
    }
    let call = field(req, "call_id")?;
    let key = field(&turn, "request_id")?;
    let session = field(&turn, "session")?;
    let find = |items: &Value| {
        items
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|c| c["call_id"] == call)
            .cloned()
    };
    let mut output = json!({"turn":key,"to":turn["to"],"name":turn["name"],"message":turn["text"],
        "harness":turn["model"]["harness"],"model":turn["model"]["model"],"starts":turn["starts"]});
    let decision = if let Some(event) = find(&turn["calls"]) {
        let result = db.query_row(
            "SELECT result FROM chat_calls WHERE id=? AND turn=? AND session=?",
            params![call, key, session],
            |r| stored_json(r.get(0)?),
        )?;
        output["call"] = event;
        if result["state"] != "waiting" {
            output["result"] = result;
        }
        // A follow-up may name a plan in a different turn. Only a
        // waiting event owns a decision, even after an approved retry
        // has appended a second event for this call.
        turn["calls"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["call_id"] == call && c["state"] == "waiting")
            .map(|c| c["request"].clone())
            .unwrap_or(Value::Null)
    } else if let Some(event) = find(&turn["host_records"]) {
        output["call"] = event;
        json!(call)
    } else {
        return invalid("unknown_chat_call");
    };
    if let Some(id) = decision.as_str() {
        let r = get(db, id)?;
        let native = output["call"]["native"] == true;
        if r["turn"] != key
            || r["session"] != session
            || r["requester"] != turn["to"]
            || (r["native"] == true) != native
            || (!native && r["call_id"] != call)
        {
            return conflict("receipt_call_changed");
        }
        for field in [
            "id",
            "revision",
            "state",
            "kind",
            "category",
            "unified_state",
            "question",
            "choices",
            "decision",
            "receipt",
            "effect",
            "envelope",
            "previous_effect",
            "review_id",
            "original",
            "resource",
            "created_ms",
            "expires_ms",
        ] {
            if let Some(v) = r.get(field) {
                output["request"][field] = v.clone();
            }
        }
        if r["kind"] == "plan" && r["receipt"].is_object() {
            output["request"]["live_status"] = plans::live_receipt_drift(db, &r)?;
        }
        if let Some(resource) = output["request"]["resource"].as_object_mut() {
            resource.remove("membership");
        }
    }
    if let Some(source) = output["call"]["source"].as_object_mut() {
        source.remove("membership");
    }
    Ok(output)
}

pub(super) fn inspect(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "id"])?;
    expire(db)?;
    let request = get(db, field(req, "id")?)?;
    if request["dispatch_protocol"] == 2 || request["effect"]["dispatch_item"].is_object() {
        let turn = receipt(db, field(&request, "turn")?)?;
        if request["requester"]["identity"] != peer(db, &turn)?.address.identity {
            return conflict("receipt_recipient_changed");
        }
    }
    Ok(request)
}

fn answer(body: &Value, req: &Value) -> Result<Value> {
    let choices = body["choices"]
        .as_array()
        .ok_or_else(|| Error::Request("invalid_question_choices".into()))?;
    let mut picked = Vec::new();
    if let Some(input) = req.get("choices") {
        for index in input
            .as_array()
            .ok_or_else(|| Error::Request("invalid_choice".into()))?
        {
            let n = integer(Some(index), 1, choices.len() as i64, "invalid_choice")? as usize;
            if picked.contains(&choices[n - 1]) {
                return invalid("duplicate_choice");
            }
            picked.push(choices[n - 1].clone());
        }
    }
    let free = if req.get("text").is_some() {
        if body["allow_text"] == false {
            return invalid("invalid_question_text");
        }
        let v = field(req, "text")?;
        if v.len() > 2048 {
            return invalid("invalid_question_text");
        }
        Some(prompt_text(v)?)
    } else {
        None
    };
    if picked.is_empty() && free.is_none()
        || (picked.len() + usize::from(free.is_some()) > 1 && body["multiple"] != true)
    {
        return invalid("invalid_number_of_choices");
    }
    Ok(json!({"state":"answered","question":body["question"],"choices":picked,"text":free}))
}

pub(super) fn decide(db: &Connection, req: &Value) -> Result<Value> {
    // The public channel always supplies this field (null for legacy clients).
    // Keep decision identity stable for replay of already completed requests.
    let mut decision;
    let review = req
        .get("review_id")
        .filter(|_| req["decision"] == "approve");
    let req = if review.is_some() {
        decision = req.clone();
        decision.as_object_mut().unwrap().remove("review_id");
        &decision
    } else {
        req
    };
    let id = field(req, "id")?;
    let action = field(req, "decision")?;
    if action == "edit" {
        models::check_fields(req, &["action", "id", "revision", "decision", "text"])?;
    } else if action == "approve" {
        models::check_fields(
            req,
            &["action", "id", "revision", "decision", "share_project"],
        )?;
    } else if action == "answer" {
        models::check_fields(
            req,
            &["action", "id", "revision", "decision", "choices", "text"],
        )?;
    } else {
        models::check_fields(req, &["action", "id", "revision", "decision"])?;
    }
    let request = get(db, id)?;
    if action == "approve"
        && request["effect"]["share_project"] == true
        && req["share_project"] != true
    {
        return conflict("explicit_project_share_required");
    }
    if req.get("share_project").is_some() && request["effect"]["share_project"] != true {
        return invalid("unexpected_project_share");
    }
    if request["revision"] != req["revision"] {
        return conflict("stale_chat_request");
    }
    if let Some(presented) = review {
        if request["kind"] != "plan" {
            return invalid("invalid_plan_review");
        }
        if presented.is_string() && presented != &request["review_id"] {
            return conflict("stale_review");
        }
        if request["envelope"].is_object()
            && matches!(
                request["state"].as_str(),
                Some("pending" | "deferred" | "executing")
            )
            && !presented.is_string()
        {
            return conflict("upgrade_client_to_review_plan");
        }
    }
    let item = request["dispatch_protocol"] == 2;
    if item {
        items::check(db, &request, &receipt(db, field(&request, "turn")?)?)?;
    }
    if request["native"] == true {
        return native::decide(db, &request, req);
    }
    if request["state"] == "executing" && request["kind"] == "plan" && action == "defer" {
        return Ok(json!({"state":"deferred","id":id,"turn":request["turn"]}));
    }
    if request["state"] == "executing" && request["kind"] == "plan" && action == "cancel" {
        plans::delegation::interrupt(db, &request, plans::delegation::Interruption::Cancelled)?;
        let mut result = request["receipt"].clone();
        result["state"] = json!("cancelled");
        result["updated_ms"] = json!(now_ms());
        result["cancel"] = req.clone();
        db.execute(
            "UPDATE chat_requests SET state='cancelled',receipt=? WHERE id=?",
            params![result.to_string(), id],
        )?;
        if !item {
            db.execute("UPDATE personal_turns SET status='interrupted',updated_ms=?,body=json_set(body,'$.reason','cancelled','$.business',json(?)) WHERE request_id=?",
            params![now_ms(),result.to_string(),field(&request,"turn")?])?;
        }
        if request["effect"]["workspace_mode"] == "managed_snapshot" {
            release_empty_reservations(db)?;
        }
        matters::sync_decision(db, &request, "cancel", &result)?;
        return Ok(result);
    }
    if request["decision"].is_object() {
        if matches!(request["state"].as_str(), Some("revoked" | "expired")) {
            return conflict("inactive_chat_request");
        }
        if request["state"] == "cancelled" && request["receipt"]["cancel"] == *req {
            return Ok(request["receipt"].clone());
        }
        if action == "approve" && review.is_some_and(Value::is_string) {
            if let Some(mut reply) = plans::delegation::saved(db, &request)? {
                reply["replay"] = json!(true);
                return Ok(reply);
            }
        }
        check_request_match(&request["decision"], req)?;
        let mut receipt = request["receipt"].clone();
        receipt["replay"] = json!(true);
        return Ok(receipt);
    }
    if !matches!(request["state"].as_str(), Some("pending" | "deferred")) {
        return conflict("inactive_chat_request");
    }
    let key = field(&request, "turn")?;
    let turn = receipt(db, key)?;
    if !item && (turn["waiting"] != id || turn["status"] != "waiting") {
        return conflict("chat_request_not_ready");
    }
    if turn["reply_protocol"] != 1
        && request["kind"] == "plan"
        && matches!(action, "approve" | "edit")
    {
        return conflict("review_required_after_upgrade");
    }
    let expired = request["expires_ms"].as_i64().unwrap_or(0) <= now_ms();
    let mut result = json!({"id":id,"revision":request["revision"],"turn":key});
    if action == "defer" && !expired {
        if db.execute("UPDATE chat_requests SET state=CASE WHEN state IN ('item_pending','item_deferred') THEN 'item_deferred' ELSE 'deferred' END
            WHERE id=? AND state IN ('pending','deferred','item_pending','item_deferred') AND decision IS NULL", [id])?!=1 {return conflict("inactive_chat_request");}
        result["state"] = json!("deferred");
        matters::sync_decision(db, &request, "defer", &result)?;
        return Ok(result);
    }
    let mut reply = match (field(&request, "kind")?, action) {
        _ if expired => json!({"state":"expired"}),
        (_, "cancel") => json!({"state":"cancelled"}),
        ("permission" | "plan", "deny") => json!({"state":"denied"}),
        ("plan", "approve") if item && request["reviewed_operation"] == true => {
            if review != Some(&request["review_id"]) {
                return conflict("stale_review");
            }
            return plans::authorize(db, &request, req);
        }
        ("plan", "approve" | "edit") if item => return conflict("item_review_required"),
        ("plan", "approve") => return plans::authorize(db, &request, req),
        (kind, choice) => {
            current(db, &turn)?;
            if turn["session"] != request["session"] {
                return conflict("chat_session_revoked");
            }
            let call_id = field(&request, "call_id")?;
            let call_key = if item {
                field(&request, "call_turn")?
            } else {
                key
            };
            let args = db.query_row(
                "SELECT args FROM chat_calls WHERE id=? AND turn=?",
                params![call_id, call_key],
                |r| stored_json(r.get(0)?),
            )?;
            let call = Call {
                db,
                turn: &turn,
                args: &args,
                tool: field(&request, "tool")?,
                id: call_id.to_owned(),
            };
            match (kind, choice) {
                ("plan", "edit") => {
                    let text = field(req, "text")?;
                    if text.len() > 2048 {
                        return invalid("invalid_revision");
                    }
                    let mut edit_source = json!({"kind":"edit"});
                    for k in [
                        "topic_project",
                        "topic_instance",
                        "unresolved_topic_project",
                    ] {
                        if !request["resource"][k].is_null() {
                            edit_source[k] = request["resource"][k].clone();
                        }
                    }
                    call.record(
                        &edit_source,
                        json!({"state":"answered","change":prompt_text(text)?,"prior_input":request["input"]}),
                    )?
                }
                ("question", "answer") => {
                    if req.get("text").is_none() {
                        if let Some(picked_idx) = req["choices"]
                            .as_array()
                            .filter(|a| a.len() == 1)
                            .and_then(|a| a[0].as_u64())
                            .map(|n| n as usize)
                        {
                            if let Some(target_offset) = request["paged_nav"]
                                .as_array()
                                .and_then(|nav| nav.get(picked_idx.saturating_sub(1)))
                                .and_then(Value::as_u64)
                                .map(|n| n as usize)
                            {
                                let all_choices: Vec<String> = request["paged_all_choices"]
                                    .as_array()
                                    .ok_or_else(|| Error::Request("invalid_choice".into()))?
                                    .iter()
                                    .filter_map(|v| v.as_str().map(str::to_owned))
                                    .collect();
                                let all_objects = request["paged_all_objects"].as_array().cloned();
                                let all_choice_opts =
                                    request["paged_all_choice_options"].as_array().cloned();
                                let base_q = request["base_question"]
                                    .as_str()
                                    .or_else(|| request["question"].as_str())
                                    .unwrap_or_default();
                                let allow_text = request["allow_text"] == true;
                                let mut next_details = build_paged_question(
                                    base_q,
                                    all_choices,
                                    all_objects,
                                    target_offset,
                                    allow_text,
                                )?;
                                if let Some(full_opts) = all_choice_opts {
                                    attach_paged_choice_options(
                                        &mut next_details,
                                        full_opts,
                                        target_offset,
                                        call.session(),
                                        key,
                                    )?;
                                }
                                for carry in [
                                    "requester",
                                    "name",
                                    "audience",
                                    "resource",
                                    "model",
                                    "tool",
                                    "input",
                                    "local_choices",
                                    "root_question_id",
                                    "reviewed_operation",
                                    "operation_id",
                                    "create",
                                    "selected_instance",
                                    "dispatch_protocol",
                                    "call_turn",
                                ] {
                                    if !request[carry].is_null() {
                                        next_details[carry] = request[carry].clone();
                                    }
                                }
                                next_details["paged_flip"] = json!(true);
                                let next_id = mint_random_hex(16)?;
                                let now = now_ms();
                                let identity = field(&turn["to"], "identity")?;
                                let rev = request["revision"].as_i64().unwrap_or(1);
                                let scope_str = call.scope(&request["resource"]);
                                if db.execute(
                                    "UPDATE chat_requests SET state='superseded', decision=?1 WHERE id=?2 AND revision=?3
                                      AND state IN ('pending','deferred','item_pending','item_deferred') AND decision IS NULL AND expires_ms>?4",
                                    params![req.to_string(), id,rev,now],
                                )?!=1{return conflict("inactive_chat_request");}
                                db.execute(
                                    "INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
                                     VALUES(?1,?2,?3,?4,?5,'question',?6,?7,?11,?8,?9,?10)",
                                    params![
                                        next_id,
                                        identity,
                                        call.session(),
                                        key,
                                        call_id,
                                        rev,
                                        scope_str,
                                        now,
                                        request["expires_ms"].as_i64(),
                                        next_details.to_string(),
                                        if item {"item_pending"} else {"pending"},
                                    ],
                                )?;
                                if !item {
                                    db.execute(
                                    "UPDATE personal_turns SET body=json_set(body,'$.waiting',?1), updated_ms=?2 WHERE request_id=?3",
                                    params![next_id, now, key],
                                )?;
                                }
                                matters::record_page_flip(
                                    db,
                                    identity,
                                    id,
                                    &next_id,
                                    target_offset,
                                    &next_details,
                                )?;
                                let mut next_req = get(db, &next_id)?;
                                if !item {
                                    progress::waiting(db, &next_req, "question")?;
                                }
                                if let Some(obj) = next_req.as_object_mut() {
                                    obj.remove("paged_all_choices");
                                    obj.remove("paged_all_objects");
                                    obj.remove("paged_all_choice_options");
                                }
                                let paged = json!({
                                    "id": id,
                                    "revision": rev,
                                    "turn": key,
                                    "state": "paged",
                                    "unified_state": "pending",
                                    "next_id": next_id,
                                    "next_request": next_req,
                                });
                                db.execute(
                                    "UPDATE chat_requests SET receipt=? WHERE id=?",
                                    params![paged.to_string(), id],
                                )?;
                                return Ok(paged);
                            }
                        }
                    }
                    let mut reply = answer(&request, req)?;
                    if (request["tool"] == "chat_import" || request["local_choices"] == true)
                        && request["allow_text"] == false
                    {
                        // Source choices are local file paths, not model data.
                        let base_off = request["paged_offset"].as_u64().unwrap_or(0);
                        let local_idx = req["choices"][0].as_u64().unwrap_or(1);
                        reply["choices"] = json!([base_off + local_idx]);
                        reply["source_index"] = json!(base_off + local_idx);
                    } else if let Some(base_off) = request["paged_offset"].as_u64() {
                        if let Some(local_idx) = req["choices"]
                            .as_array()
                            .filter(|a| a.len() == 1)
                            .and_then(|a| a[0].as_u64())
                        {
                            reply["selected_index"] = json!(base_off + local_idx);
                        }
                    }
                    if request["input"].is_object() {
                        reply["prior_input"] = request["input"].clone()
                    }
                    if let Some(opts) = request["choice_options"].as_array() {
                        if let Some(idx) = req["choices"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(Value::as_u64)
                        {
                            if let Some(opt) = opts.get(idx.saturating_sub(1) as usize) {
                                reply["selected_option"] = opt.clone();
                            }
                        }
                        if request["list_version"].is_string() {
                            reply["list_version"] = request["list_version"].clone();
                        }
                    }
                    if let Some(options) = request["objects"].as_array() {
                        let index = req["choices"][0]
                            .as_u64()
                            .ok_or_else(|| Error::Request("select_an_object".into()))?
                            as usize;
                        let selected = options
                            .get(index - 1)
                            .ok_or_else(|| Error::Request("invalid_choice".into()))?;
                        if item {
                            v2::check_choice(db, &turn, selected)?;
                        } else {
                            call.check_project_choice(selected)?;
                        }
                        let selected_reply = json!({"state":"answered","project":selected["project"],"instance":selected["instance"],"source":{"kind":"selected_project"}});
                        if item {
                            selected_reply
                        } else {
                            call.record(&json!({"kind":"selected_project"}), selected_reply)?
                        }
                    } else if item {
                        reply["source"] = request["resource"].clone();
                        reply
                    } else {
                        call.record(&request["resource"], reply)?
                    }
                }
                ("permission", "once" | "session")
                    if choice == "once" || request["session_allowed"] == true =>
                {
                    if call.scope(&request["resource"]) != request["scope"] {
                        return conflict("permission_scope_changed");
                    }
                    call.lookup(Some(&request["resource"]), &Value::Null)?
                }
                _ => return invalid("invalid_chat_decision"),
            }
        }
    };
    if item && reply["state"] == "answered" {
        result["state"] = json!("answered");
        result["unified_state"] = json!("completed");
        result["updated_ms"] = json!(now_ms());
        return items::enqueue(db, &request, &turn, req, &reply, result);
    }
    let independent = if !item && reply["state"] == "denied" {
        plans::manager::remaining::instruction(db, &request)?
    } else {
        None
    };
    let pending = if independent.is_some() {
        vec![1]
    } else if !item && reply["state"] == "denied" {
        plans::delegation::decline(db, &request)?
    } else {
        Vec::new()
    };
    let resume =
        matches!(reply["state"].as_str(), Some("answered" | "verified")) || !pending.is_empty();
    if !pending.is_empty() {
        reply["remaining_items"] = json!(pending);
        reply["tool"] = request["tool"].clone();
        reply["request"] = request["id"].clone();
    }
    let state = match (action, resume) {
        ("edit", true) => "superseded",
        ("once", true) => "allowed_once",
        ("session", true) => "allowed_session",
        _ => field(&reply, "state")?,
    };
    result["state"] = json!(state);
    result["unified_state"] = json!(match state {
        "denied" => "denied",
        "cancelled" => "withdrawn",
        "expired" | "superseded" | "revoked" => "invalidated",
        "allowed_once" | "allowed_session" | "answered" | "done" => "completed",
        _ => "pending",
    });
    result["updated_ms"] = json!(now_ms());
    let expires = if state == "allowed_session" {
        now_ms() + ALLOW_MS
    } else {
        request["expires_ms"].as_i64().unwrap_or_default()
    };
    if db.execute(
        "UPDATE chat_requests SET state=?,decision=?,receipt=?,expires_ms=? WHERE id=? AND revision=? AND decision IS NULL
          AND state IN ('pending','deferred','item_pending','item_deferred')",
        params![state, req.to_string(), result.to_string(), expires, id,request["revision"].as_i64()],
    )?!=1 {return conflict("inactive_chat_request");}
    match (action, state) {
        ("answer", _) if resume => matters::sync_decision(db, &request, "answer", &reply)?,
        ("edit", _) if resume => matters::sync_decision(db, &request, "edit", &reply)?,
        (_, "denied") => matters::sync_decision(db, &request, "deny", &result)?,
        (_, "cancelled") => matters::sync_decision(db, &request, "cancel", &result)?,
        (_, "expired") => matters::sync_decision(db, &request, "expired", &result)?,
        _ => {}
    }
    if item {
        if matches!(state, "denied" | "expired" | "cancelled" | "revoked") {
            manager_queue::cancel_declined(db)?;
        }
        return Ok(result);
    }
    let mut body = receipt(db, key)?;
    if resume {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("loop_stop_reason");
        }
        // A current answer or explicit read decision may resume this exact
        // question. It cannot reauthorize a prior plan or any other turn.
        body["reply_protocol"] = json!(1);
        if let Some(remaining) = independent {
            body["remaining_scope"] = remaining["scope"].clone();
            body["prompt"] = remaining["instruction"].clone();
            let raw = field(&body, "prompt")?;
            body["turn_intent"] =
                intent::classify_utterance(raw).to_json(raw, "local_human_composer");
        }
        body["continuation"] = reply;
        body["decision_id"] = json!(id);
        body["round"] = json!(body["round"].as_u64().unwrap_or_default() + 1);
    } else {
        body["reason"] = json!(state);
    }
    if body["resume_id"].is_string() {
        // The newly authorized read has not been sent yet. Its original
        // question stays bound separately from this permission decision.
        if let Some(progress) = body["progress"].as_object_mut() {
            progress.remove("dispatch");
        }
        for key in [
            "prompt",
            "source",
            "project_refs",
            "model",
            "name",
            "manager",
            "manager_epoch",
            "leader_appointment",
            "dispatch_role",
            "business_reads",
        ] {
            body.as_object_mut().unwrap().remove(key);
        }
        if !resume {
            items::project(db, &body)?;
        }
    }
    let next = if resume { "queued" } else { "interrupted" };
    db.execute("UPDATE personal_turns SET body=json_remove(?1,'$.waiting','$.seq','$.status','$.request_id','$.created_ms','$.updated_ms','$.seen_ms'),status=?2,updated_ms=?3,seen_ms=NULL WHERE request_id=?4",
        params![body.to_string(),next,now_ms(),key])?;
    if resume {
        progress::completed(db, key, id, true)?;
        result["resume"] = receipt(db, key)?;
    }
    Ok(result)
}

pub(super) fn recover(db: &Connection, resume: bool) -> Result<()> {
    let mut stmt = db.prepare("SELECT r.id,coalesce(t.body->>'$.reply_protocol'=1,0)
        FROM chat_requests r LEFT JOIN personal_turns t ON t.request_id=r.turn
        WHERE r.state='executing' AND
        (r.decision->>'decision'='manager_advice' OR (r.body->>'$.effect.action'='consult_manager' AND
            EXISTS(SELECT 1 FROM chat_plan_steps WHERE request=r.id AND step='manager_dispatch')))
        AND NOT (?1 AND coalesce(t.status='waiting' AND t.body->>'waiting'=r.id
            AND t.body->>'$.progress.protocol'=1 AND t.body->>'$.reply_protocol'=1,0))")?;
    let interrupted = stmt
        .query_map([resume], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, current) in interrupted {
        let reason = if current {
            "manager_consultation_interrupted"
        } else {
            "review_required_after_upgrade"
        };
        plans::pause(db, &json!({"id":id,"reason":reason}))?;
    }
    // Model processes may die between creating a decision and closing
    // the host. Recover the business question, never the old invocation.
    if db.execute("UPDATE chat_requests SET state='cancelled' WHERE state IN ('pending','deferred','item_pending','item_deferred') AND turn IN
        (SELECT request_id FROM personal_turns WHERE status='generating' AND body->>'cancelling'=1)",[])? > 0 {
        manager_queue::cancel_declined(db)?;
    }
    db.execute("UPDATE personal_turns SET status='waiting' WHERE status='generating' AND
        EXISTS(SELECT 1 FROM chat_requests r WHERE r.id=personal_turns.body->>'waiting' AND r.turn=personal_turns.request_id AND r.state IN ('pending','deferred','item_pending','item_deferred'))",[])?;
    db.execute(
        "UPDATE chat_requests SET state='expired',receipt=NULL WHERE state IN ('native_live','native_held','native_dispatch')",
        [],
    )?;
    db.execute(
        "UPDATE chat_requests SET state='expired' WHERE state='allowed_session'",
        [],
    )?;
    expire(db)
}

// Each answer resumes in a fresh host. Reconstruct earlier clarifications
// from the same turn, never from a previous chat or a read-permission body.
pub(super) fn earlier_answers(db: &Connection, turn: &Value) -> Result<Vec<Value>> {
    let Some(latest) = turn["decision_id"].as_str() else {
        return Ok(vec![]);
    };
    let mut stmt = db.prepare(
        "SELECT c.result,r.id,r.revision,r.decision->'choices',
            coalesce(c.tool='chat_question' AND r.body->>'conversation_clarification'=1
                AND r.body->>'$.resource.kind'='clarification' AND r.body->>'local_choices' IS NOT 1,0)
        FROM chat_requests r
        JOIN chat_calls c ON c.id=r.call_id AND c.turn=coalesce(r.body->>'call_turn',r.turn) AND c.session=r.session
        WHERE r.turn=?1 AND r.session=?2 AND r.kind='question' AND r.state='answered'
        AND r.id!=?3 AND r.expires_ms>?4 AND json_type(c.result,'$.question')='text'
        AND r.identity=?5 AND r.body->>'$.requester.identity'=?5 AND r.body->>'audience'='human:0'
        AND c.result->>'state'='answered' AND r.decision->>'decision'='answer'
        AND r.body->>'root_question_id' IS ?6
        ORDER BY r.seq DESC",
    )?;
    let rows = stmt.query_map(
        params![
            items::parent(turn)?,
            field(turn, "session")?,
            latest,
            now_ms(),
            field(&turn["to"], "identity")?,
            turn["root_question_id"].as_str()
        ],
        |r| {
            let value = stored_json(r.get(0)?)?;
            let selected = r
                .get::<_, Option<String>>(3)?
                .map(stored_json)
                .transpose()?;
            let mut answer = json!({"text":value["text"],"request_id":r.get::<_,String>(1)?,
                "revision":r.get::<_,i64>(2)?,"selection":selected});
            if r.get::<_, bool>(4)? {
                // answer() saved only the chosen labels. Never copy the
                // original list of choices, the tool input or local paths.
                let question = value["question"].as_str().and_then(|s| prompt_text(s).ok());
                let choices = value["choices"].as_array().and_then(|labels| {
                    labels
                        .iter()
                        .map(|label| label.as_str().and_then(|s| prompt_text(s).ok()))
                        .collect::<Option<Vec<_>>>()
                });
                if let (Some(question), Some(choices)) = (question, choices) {
                    answer["question"] = json!(question);
                    answer["choices"] = json!(choices);
                    answer["origin"] = json!("chat_question");
                }
            }
            Ok(answer)
        },
    )?;
    let mut answers = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    answers.reverse();
    Ok(answers)
}

pub(super) fn references(db: &Connection, turn: &Value) -> Result<bool> {
    let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM chat_calls WHERE session=? AND result->>'state' IN ('verified','done') AND json_type(result,'$.source.project')='text')",
        [field(turn,"session")?],|r|r.get(0))?;
    Ok(exists)
}

pub(super) fn safe_args_fields(tool: &str) -> Option<&'static [&'static str]> {
    Some(match tool {
        "chat_lookup" => &[
            "view",
            "report_ref",
            "project",
            "person",
            "people",
            "role",
            "harness",
            "discover",
            "refresh",
            "query",
            "model",
            "account",
            "effort",
            "scene",
            "profile",
            "turn",
            "target_revision",
            "object_id",
            "knowledge_state",
            "relation",
            "group",
        ],
        "chat_staffing" => &[
            "mode",
            "standalone",
            "project",
            "count",
            "names",
            "people",
            "exclude",
            "position",
            "positions",
            "harness",
            "profile",
            "model",
            "effort",
            "account",
            "choose_model",
            "candidate_ref",
            "choice_list_version",
            "group",
            "leader",
        ],
        "chat_assignment" => &[
            "action",
            "person",
            "project",
            "projects",
            "days",
            "until",
            "level",
            "transfers",
            "roles",
            "delegation_id",
            "need_id",
            "role",
            "people",
            "exclude",
            "profile",
            "new_profile",
            "harness",
            "account",
            "model",
            "effort",
            "inherit",
            "reset_model",
            "reset_effort",
        ],
        "chat_person" => &[
            "action",
            "person",
            "name",
            "project",
            "harness",
            "profile",
            "account",
            "model",
            "effort",
            "sub_model",
            "sub_effort",
            "role",
            "is_leader",
            "inherit",
            "reset_model",
            "reset_effort",
            "force",
            "confirm_delete_history",
        ],
        "chat_briefing" => &[
            "action",
            "project",
            "enabled",
            "kind",
            "minute",
            "timezone",
            "matter_id",
            "revision",
            "due_ms",
            "clear_due",
            "order_id",
            "briefing_id",
            "version",
        ],
        "chat_governance" => &[
            "action", "project", "provider", "relation", "id", "round", "serial", "revision",
        ],
        "chat_group" => &[
            "action",
            "project",
            "group",
            "from_group",
            "name",
            "members",
            "add_members",
            "remove_members",
            "member",
            "contact",
            "clear_contact",
            "order",
            "collaborators",
        ],
        "chat_model_config" => &[
            "action",
            "profile",
            "profile_id",
            "base_profile",
            "name",
            "harness",
            "account",
            "model",
            "effort",
            "reset_model",
            "reset_effort",
            "project",
            "role",
            "person",
            "clean_mode",
            "chat_scope",
            "service_role",
            "clear",
            "timezone",
        ],
        "chat_project" => &[
            "action",
            "project",
            "source",
            "snapshot",
            "versioned",
            "force",
            "branch",
            "target_ref",
            "git_mode",
            "operation_id",
            "target_revision",
            "staffing",
        ],
        "chat_goal" => &["action", "item", "project", "goal", "work_kind", "dispatch"],
        "chat_order" => &[
            "action",
            "project",
            "order",
            "orders",
            "include_held",
            "include_awaiting_approval",
            "parent",
            "owner",
            "draft",
            "hold",
            "approval",
            "position",
            "question_id",
            "choices",
            "priority",
            "automatic",
            "scope_id",
            "approve",
            "extend_goal",
            "integration_id",
        ],
        "chat_meeting" => &[
            "action",
            "project",
            "goal",
            "meeting",
            "choice",
            "run",
            "speak_kind",
            "enabled",
            "reserve_decision",
            "no_effect",
            "include_manager",
            "deadline_ms",
        ],
        "chat_coordination" => &["action", "person", "project", "profile"],
        "chat_delivery" => &[
            "action", "project", "method", "goal", "delivery", "base", "branch", "person",
        ],
        "chat_inquiry" => &["project", "immediate"],
        "chat_message" => &[
            "audience",
            "project",
            "recipient",
            "to",
            "recipient_role",
            "order",
            "immediate",
        ],
        "chat_follow" => &[
            "action",
            "request",
            "matter_id",
            "project",
            "status",
            "revision",
            "query",
            "cursor",
        ],
        _ => return None,
    })
}

pub(super) fn safe_args(tool: &str, args: &Value) -> Option<Value> {
    let obj = args.as_object()?;
    let allowed = safe_args_fields(tool)?;
    let mut out = serde_json::Map::new();
    for &key in allowed {
        if let Some(v) = obj.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

#[test]
fn empty_project_history_preserves_workspace_mode() {
    for versioned in [true, false] {
        let saved = safe_args(
            "chat_project",
            &json!({"action":"create","versioned":versioned,"path":"private"}),
        );
        assert_eq!(
            saved,
            Some(json!({"action":"create","versioned":versioned}))
        );
    }
}

fn resource_for_check(call: &Call<'_>, source: &Value) -> Result<Value> {
    let mut resource = source.clone();
    if let Some(project) = resource["project"].as_str() {
        if !call.secretary() {
            resource["membership"] = json!(call.membership(project)?);
        }
    }
    Ok(resource)
}

pub(super) fn scope_denied(db: &Connection, turn: &Value, source: &Value) -> Result<bool> {
    let call = Call {
        db,
        turn,
        args: &Value::Null,
        tool: "chat_lookup",
        id: String::new(),
    };
    let Ok(resource) = resource_for_check(&call, source) else {
        return Ok(true);
    };
    Ok(call.allowed(&resource)? == Some(false))
}

pub(super) fn lookup_reusable(db: &Connection, turn: &Value, result: &Value) -> Result<bool> {
    let call = Call {
        db,
        turn,
        args: &Value::Null,
        tool: "chat_lookup",
        id: String::new(),
    };
    let Ok(resource) = resource_for_check(&call, &result["source"]) else {
        return Ok(false);
    };
    if call.can_read(&resource).is_err() {
        return Ok(false);
    }
    match call.allowed(&resource) {
        Ok(Some(true)) => lookup::fresh_for_turn(db, &resource, result, turn["seq"].as_i64()),
        Ok(None)
            if result["source"]["view"]
                .as_str()
                .is_some_and(|view| call.direct_read(view)) =>
        {
            lookup::fresh_for_turn(db, &resource, result, turn["seq"].as_i64())
        }
        _ => Ok(false),
    }
}

/// Reconstruct this turn's completed calls in order. Revalidate permission,
/// audience and data version on every launch; never replay one-time reads or
/// expired/revoked payloads across fresh host processes.
pub(super) fn turn_evidence(db: &Connection, turn: &Value) -> Result<(Vec<Value>, Vec<Value>)> {
    let key = field(turn, "request_id")?;
    let session = field(turn, "session")?;
    let latest_call: Option<String> = match turn["decision_id"].as_str() {
        Some(id) => db
            .query_row(
                "SELECT call_id FROM chat_requests WHERE id=? AND turn=? AND session=?",
                params![id, key, session],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let mut stmt = db.prepare(RECENT_CALLS)?;
    let rows = stmt
        .query_map(params![key, session], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                stored_json(r.get(2)?)?,
                stored_json(r.get(3)?)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut req_state = db.prepare(
        "SELECT state FROM chat_requests WHERE turn=? AND session=? AND call_id=? ORDER BY seq DESC LIMIT 1",
    )?;
    let mut evidence: Vec<Value> = Vec::new();
    let mut evidence_keys: Vec<(Value, String)> = Vec::new();
    let mut checked = Vec::new();
    for (id, tool, args, result) in rows {
        let state = result["state"].as_str().unwrap_or_default();
        if state == "waiting" {
            continue;
        }
        let source = &result["source"];
        if latest_call.as_deref() == Some(id.as_str()) {
            checked.push(json!({
                "call_id": id,
                "tool": tool,
                "source": source,
                "state": state,
                "in_continuation": true,
            }));
            continue;
        }
        if tool == "chat_question" {
            checked.push(json!({
                "call_id": id,
                "tool": tool,
                "state": state,
                "in_earlier_answers": true,
            }));
            continue;
        }
        if tool == "chat_lookup" && result["reused"] == true {
            checked.push(json!({
                "call_id": id,
                "tool": tool,
                "source": source,
                "state": "reused",
                "reused": true,
                "reference_call_id": result["reference_call_id"],
            }));
            continue;
        }
        if tool == "chat_lookup" && state == "verified" {
            let call = Call {
                db,
                turn,
                args: &args,
                tool: &tool,
                id: id.clone(),
            };
            let check = resource_for_check(&call, source).and_then(|res| {
                call.can_read(&res)?;
                Ok((res.clone(), call.allowed(&res)?))
            });
            let (reusable, reason) = match check {
                Err(_) => (false, Some("scope_changed")),
                Ok((_, Some(false))) => (false, Some("user_denied_scope")),
                Ok((res, Some(true))) => {
                    if lookup::fresh_for_turn(db, &res, &result, turn["seq"].as_i64())? {
                        (true, None)
                    } else {
                        (false, Some("data_changed"))
                    }
                }
                Ok((res, None))
                    if source["view"]
                        .as_str()
                        .is_some_and(|view| call.direct_read(view)) =>
                {
                    if lookup::fresh_for_turn(db, &res, &result, turn["seq"].as_i64())? {
                        (true, None)
                    } else {
                        (false, Some("data_changed"))
                    }
                }
                Ok((_, None)) => {
                    let prior: Option<String> = req_state
                        .query_row(params![key, session, &id], |r| r.get(0))
                        .optional()?;
                    let why = if matches!(prior.as_deref(), Some("allowed_once")) {
                        "one_time_read_not_replayed"
                    } else {
                        "permission_expired"
                    };
                    (false, Some(why))
                }
            };
            let (reusable, reason) = if reusable
                && provenance::contains_body(source["view"].as_str().unwrap_or_default(), &result)
            {
                (false, Some("body_requires_explicit_read"))
            } else {
                (reusable, reason)
            };
            checked.push(json!({
                "call_id": id,
                "tool": tool,
                "source": source,
                "state": if reusable { "verified" } else { "not_reusable" },
                "reusable": reusable,
                "reason": reason,
            }));
            if reusable {
                // Keep only the latest reusable verified payload per exact (source, args) so
                // distinct paginated or filtered queries remain independently reusable.
                let args_key = args.to_string();
                for (prev, (prev_source, prev_args)) in evidence.iter_mut().zip(&evidence_keys) {
                    if prev["tool"] == "chat_lookup"
                        && prev["reusable"] == true
                        && prev_source == source
                        && *prev_args == args_key
                    {
                        if let Some(obj) = prev.as_object_mut() {
                            obj.remove("result");
                            obj.insert("reusable".into(), json!(false));
                            obj.insert("reason".into(), json!("superseded_by_later_call"));
                        }
                    }
                }
                evidence.push(json!({
                    "call_id": id,
                    "tool": tool,
                    "source": source,
                    "state": "verified",
                    "reusable": true,
                    "result": result,
                }));
                evidence_keys.push((source.clone(), args_key));
            } else {
                evidence.push(json!({
                    "call_id": id,
                    "tool": tool,
                    "source": source,
                    "state": "not_reusable",
                    "reusable": false,
                    "reason": reason,
                }));
                evidence_keys.push((source.clone(), args.to_string()));
            }
        } else if matches!(
            state,
            "unavailable" | "denied" | "loop_stopped" | "blocked_by_turn_intent"
        ) {
            let mut item = json!({
                "call_id": id,
                "tool": tool,
                "source": source,
                "state": state,
                "reason": result["reason"],
                "reusable": false,
            });
            if let Some(input) = safe_args(&tool, &args) {
                item["input"] = input;
            }
            checked.push(json!({
                "call_id": id,
                "tool": tool,
                "source": source,
                "state": state,
                "reusable": false,
                "reason": result["reason"],
            }));
            evidence.push(item);
            evidence_keys.push((source.clone(), args.to_string()));
        } else if state == "done" {
            let item = json!({
                "call_id": id,
                "tool": tool,
                "source": source,
                "state": "done",
                "request": result["request"],
                "completed_action": result["completed_action"],
                "confirmed": result["confirmed"],
                "created": result["result"]["created"].as_u64(),
                "joined": result["result"]["joined"].as_u64(),
                "reusable": result["confirmed"] == true,
            });
            checked.push(item.clone());
            evidence.push(item);
            evidence_keys.push((source.clone(), args.to_string()));
        }
    }
    // Keep turn_evidence within a 16 KiB budget, trimming oldest payloads to references first.
    const BUDGET: usize = 16384;
    let mut total: usize = evidence.iter().map(|v| v.to_string().len()).sum();
    if total > BUDGET {
        for item in &mut evidence {
            if total <= BUDGET {
                break;
            }
            if item.get("result").is_some() {
                let before = item.to_string().len();
                item.as_object_mut().unwrap().remove("result");
                item["reusable"] = json!(false);
                item["reason"] = json!("budget_trimmed");
                let after = item.to_string().len();
                total = total.saturating_sub(before.saturating_sub(after));
            }
        }
    }
    Ok((evidence, checked))
}

/// A decision can wait behind an active project run. Validate it again at
/// launch and before giving an initialized host the reserved prompt.
pub(super) fn check_continuation(db: &Connection, turn: &Value) -> Result<()> {
    let Some(id) = turn["decision_id"].as_str() else {
        return Ok(());
    };
    let r = get(db, id)?;
    let mut owner = field(turn, "request_id")?;
    if turn["resume_id"].is_string() {
        let original = get(db, field(turn, "resume_decision_id")?)?;
        if original["turn"] != items::parent(turn)?
            || original["session"] != turn["session"]
            || original["receipt"]["resume_id"] != turn["resume_id"]
            || original["root_question_id"] != turn["root_question_id"]
            || original["state"] != "answered"
            || original["expires_ms"].as_i64().unwrap_or_default() <= now_ms()
        {
            return conflict("stale_chat_decision");
        }
        if original["id"] == id {
            owner = items::parent(turn)?
        } else if r["kind"] != "permission" {
            return conflict("stale_chat_decision");
        }
    }
    if r["turn"] != owner
        || r["session"] != turn["session"]
        || !(matches!(
            r["state"].as_str(),
            Some(
                "answered"
                    | "allowed_once"
                    | "allowed_session"
                    | "done"
                    | "superseded"
                    | "obsolete"
            )
        ) || r["state"] == "denied"
            && (r["effect"]["dispatch_item"].is_object()
                || r["effect"]["personnel_changes"].is_array()
                    && turn["remaining_scope"].as_array().is_some_and(|list| {
                        !list.is_empty() && list.iter().all(|g| g["denied"] == r["id"])
                    }))
            && turn["continuation"]["remaining_items"]
                .as_array()
                .is_some_and(|v| !v.is_empty()))
        || r["expires_ms"].as_i64().unwrap_or_default() <= now_ms()
    {
        return conflict("stale_chat_decision");
    }
    if r["state"] == "done" {
        let source: Option<String> = db.query_row(
            "SELECT result->'source' FROM chat_calls WHERE id=? AND turn=?",
            params![field(&r, "call_id")?, field(turn, "request_id")?],
            |row| row.get(0),
        )?;
        if let Some(source) = source {
            let binding: Value = serde_json::from_str(&source)
                .map_err(|_| Error::Conflict("invalid_project_reference".into()))?;
            lookup::project_ref(
                db,
                field(&binding, "project")?,
                field(&binding, "instance")?,
            )?
        }
    }
    let call = || -> Result<Call<'_>> {
        Ok(Call {
            db,
            turn,
            args: &Value::Null,
            tool: field(&r, "tool")?,
            id: field(&r, "call_id")?.to_owned(),
        })
    };
    if turn["continuation"]["source"]["kind"] == "selected_project" {
        let c = &turn["continuation"];
        let selected = r["objects"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["project"] == c["project"] && o["instance"] == c["instance"])
            .ok_or_else(|| Error::Conflict("stale_project_instance".into()))?;
        if turn["dispatch_protocol"] == 2 {
            v2::check_choice(db, turn, selected)?;
        } else {
            call()?.check_project_choice(selected)?;
        }
    }
    if r["kind"] == "permission" {
        let call = call()?;
        call.can_read(&r["resource"])?;
        secretary::briefing::verify_chat_scope(db, &turn["continuation"])?;
        if r["resource"]["view"]
            .as_str()
            .is_some_and(|v| v == "tracking" || lookup::governance::supports(v))
            && !lookup::fresh_for_turn(db, &r["resource"], &turn["continuation"], None)?
        {
            return conflict("project_facts_changed");
        }
        if r["resource"]["view"] == "coordination" {
            let current = director::coordination::owner::snapshot(db)?;
            if turn["continuation"]["version"] != sha256_hex(&current["conflicts"].to_string()) {
                return conflict("coordination_changed");
            }
        }
        if let Some(name) = r["resource"]["project"].as_str() {
            let project = Store::query_project(db, name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if turn["continuation"]["version"] != Board::load(db, &project)?.version {
                return conflict("project_facts_changed");
            }
        }
    }
    Ok(())
}

pub(super) fn build_paged_question(
    base_question: &str,
    all_choices: Vec<String>,
    all_objects: Option<Vec<Value>>,
    offset: usize,
    allow_text_when_paged: bool,
) -> Result<Value> {
    if all_choices.is_empty() {
        return invalid("narrow_the_selection");
    }
    if let Some(ref objs) = all_objects {
        if objs.len() != all_choices.len() {
            return invalid("invalid_question_choices");
        }
    }
    let total = all_choices.len();
    if total <= 8 && offset == 0 {
        let mut q = json!({
            "question": base_question,
            "choices": all_choices,
            "multiple": false,
            "allow_text": false,
        });
        if let Some(objs) = all_objects {
            q["objects"] = json!(objs);
        }
        return Ok(q);
    }
    if offset >= total {
        return invalid("invalid_choice");
    }
    let has_prev = offset > 0;
    let cap_if_last = 8 - usize::from(has_prev);
    let remaining = total - offset;
    let (item_count, has_next) = if remaining <= cap_if_last {
        (remaining, false)
    } else {
        (cap_if_last - 1, true)
    };
    let end = offset + item_count;
    let mut page_choices: Vec<String> = all_choices[offset..end].to_vec();
    let mut nav_targets: Vec<Value> = vec![Value::Null; item_count];
    if has_prev {
        let prev_offset = if offset <= 7 {
            0
        } else {
            offset.saturating_sub(6)
        };
        page_choices.push(format!(
            "Previous page · 上一页 ({}–{offset} / {total})",
            prev_offset + 1
        ));
        nav_targets.push(json!(prev_offset));
    }
    if has_next {
        let next_offset = end;
        let next_rem = total - next_offset;
        let next_span = if next_rem <= 7 { next_rem } else { 6 };
        let next_end = (next_offset + next_span).min(total);
        page_choices.push(format!(
            "Next page · 下一页 ({}–{next_end} / {total})",
            next_offset + 1
        ));
        nav_targets.push(json!(next_offset));
    }
    let paged_title = format!("{base_question} ({}–{end} / {total})", offset + 1);
    let mut q = json!({
        "question": paged_title,
        "base_question": base_question,
        "choices": page_choices,
        "paged_nav": nav_targets,
        "paged_all_choices": all_choices,
        "paged_offset": offset,
        "paged_total": total,
        "multiple": false,
        "allow_text": allow_text_when_paged,
    });
    if let Some(objs) = all_objects {
        q["objects"] = json!(objs[offset..end]);
        q["paged_all_objects"] = json!(objs);
    }
    Ok(q)
}

pub(super) fn attach_paged_choice_options(
    q: &mut Value,
    all_choice_options: Vec<Value>,
    offset: usize,
    session: &str,
    turn_id: &str,
) -> Result<()> {
    let item_count = q["paged_nav"]
        .as_array()
        .map(|nav| nav.iter().filter(|v| v.is_null()).count())
        .unwrap_or_else(|| q["choices"].as_array().map_or(0, Vec::len));
    let end = (offset + item_count).min(all_choice_options.len());
    let mut page_opts = Vec::with_capacity(end.saturating_sub(offset));
    let mut canonical = Vec::with_capacity(end.saturating_sub(offset));
    for (idx, raw) in all_choice_options[offset..end].iter().enumerate() {
        let ordinal = idx + 1;
        let mut item = raw.clone();
        item["ordinal"] = json!(ordinal);
        item["global_ordinal"] = json!(offset + ordinal);
        canonical.push(json!([
            ordinal,
            offset + ordinal,
            item["candidate_ref"],
            item["harness"],
            item["account"],
            item["selection"],
            item["effort"],
        ]));
        page_opts.push(item);
    }
    let nonce = mint_random_hex(6)?;
    let lv = format!(
        "ml-{}",
        &sha256_hex(&json!([session, turn_id, nonce, offset, canonical]).to_string())[..12]
    );
    q["choice_options"] = Value::Array(page_opts);
    if all_choice_options.len() > 8 || offset > 0 {
        q["paged_all_choice_options"] = Value::Array(all_choice_options);
    }
    q["list_version"] = json!(lv);
    Ok(())
}
