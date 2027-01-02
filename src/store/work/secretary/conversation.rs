//! Authentication and projection for the shared conversation. Plaintext
//! device secrets are returned once, never stored in a message or receipt.
use super::*;
pub(in crate::store::work) mod actions;
mod assist;
pub(super) use assist::recover as recover_assist;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "conversation_devices")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE conversation_devices(
        id TEXT PRIMARY KEY,digest TEXT NOT NULL UNIQUE,
        uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
        label TEXT NOT NULL,permissions TEXT NOT NULL,expires_ms INTEGER NOT NULL,UNIQUE(uid,label));
        CREATE VIEW conversation_private AS SELECT op FROM secretary_requests
            WHERE json_extract(input,'$.action')='remember'
               OR (json_extract(input,'$.action')='chat' AND coalesce(json_extract(input,'$._shared'),0)=0);")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::CONVERSATION_WRITER; 2],
    )?;
    tx.commit()
}

const PERMISSIONS: &[&str] = &[
    "read",
    "briefing_read",
    "chat",
    "model",
    "create",
    "answer",
    "move",
    "rework",
    "automatic",
    "confirm",
    "meeting_read",
    "meeting_speak",
    "meeting_decide",
    "delivery_read",
    "delivery_confirm",
    "track",
    "revise",
    "cancel",
    "finish",
    "interrupt",
    "subscribe",
];

fn deny<T>() -> Result<T> {
    invalid("conversation_action_denied")
}

fn resolve(db: &Connection, p: &str) -> Result<String> {
    db.query_row(
        "SELECT uid FROM project_instances WHERE project=?",
        [p],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound("project_not_found".into()))
}

fn manage(tx: &Transaction<'_>, req: &Value) -> Result<ControlOutcome> {
    let project = field(req, "project")?;
    let uid = resolve(tx, project)?;
    let action = field(req, "action")?;
    let now = now_ms();
    let mut deliveries_changed = false;
    let mut result = json!({"project":project,"instance":uid});
    match action {
        "devices" => {
            let mut stmt = tx.prepare(
                "SELECT id,label,permissions,expires_ms FROM conversation_devices
                                      WHERE uid=? ORDER BY label",
            )?;
            let rows = stmt
                .query_map([uid], |r| {
                    Ok(json!({"device_id":r.get::<_,String>(0)?,
                "label":r.get::<_,String>(1)?,"permissions":stored_json(r.get(2)?)?,
                "expires_ms":r.get::<_,i64>(3)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            result["devices"] = json!(rows);
            return Ok(ControlOutcome::plain(result));
        }
        "pair" => {
            let label = field(req, "label")?.trim();
            let allowed: BTreeSet<String> = decode(req["permissions"].to_string())?;
            if label.len() > 96
                || label.chars().any(char::is_control)
                || !allowed.contains("read")
                || ((allowed.contains("meeting_speak") || allowed.contains("meeting_decide"))
                    && !allowed.contains("meeting_read"))
                || (allowed.contains("delivery_confirm") && !allowed.contains("delivery_read"))
                || allowed.iter().any(|s| !PERMISSIONS.contains(&s.as_str()))
            {
                return invalid("invalid_conversation_device");
            }
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_devices WHERE uid=? AND label=?)",
                params![uid, label],
                |r| r.get::<_, bool>(0),
            )? {
                return conflict("device_label_in_use");
            }
            let expiry = if req["expires_ms"].is_null() {
                now + 86_400_000
            } else {
                integer(
                    req.get("expires_ms"),
                    now + 1,
                    253_402_300_799_999,
                    "invalid_expiry",
                )?
            };
            let id = mint_random_hex(16)?;
            let token = mint_random_hex(32)?;
            tx.execute(
                "INSERT INTO conversation_devices VALUES(?,?,?,?,?,?)",
                params![
                    id,
                    sha256_hex(&token),
                    uid,
                    label,
                    json!(allowed).to_string(),
                    expiry
                ],
            )?;
            result["device_id"] = json!(id);
            result["token"] = json!(token);
            result["expires_ms"] = json!(expiry);
            result["permissions"] = json!(allowed);
        }
        "unpair" => {
            let id = field(req, "device_id")?;
            if tx.execute(
                "DELETE FROM conversation_devices WHERE id=? AND uid=?",
                params![id, uid],
            )? != 1
            {
                return invalid("unknown_device");
            }
            deliveries_changed = delivery::cards::unpair(tx, &uid, id)?;
            result["revoked"] = json!(true);
        }
        _ => return deny(),
    }
    let mut out = if deliveries_changed {
        changed(project, result)
    } else {
        ControlOutcome::plain(result)
    };
    if action == "unpair" {
        personal::reports::members::reconcile_access(tx, &mut out)?;
    }
    out.events.push(StoreEvent {
        kind: "conversation_devices_changed".into(),
        project_name: project.to_owned(),
        agent_id: None,
        payload: json!({}),
    });
    Ok(out)
}

struct Device {
    id: String,
    instance: String,
    permissions: BTreeSet<String>,
    expires: i64,
}

impl Device {
    fn load(tx: &Transaction<'_>, digest: &str, project: Option<&str>) -> Result<Self> {
        let Some((id, instance, scope, permissions, expires)) = tx
            .query_row(
                "SELECT d.id,d.uid,i.project,d.permissions,d.expires_ms FROM conversation_devices d
             JOIN project_instances i ON i.uid=d.uid WHERE d.digest=? AND expires_ms>?",
                params![digest, now_ms()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get::<_, String>(2)?,
                        r.get(3)?,
                        r.get(4)?,
                    ))
                },
            )
            .optional()?
        else {
            return invalid("device_not_authorized");
        };
        let permissions: BTreeSet<String> = decode(permissions)?;
        if Some(scope.as_str()) != project || !permissions.contains("read") {
            return deny();
        }
        Ok(Self {
            id,
            instance,
            permissions,
            expires,
        })
    }

    fn require(&self, permission: &str) -> Result<()> {
        if !self.permissions.contains(permission) {
            return deny();
        }
        Ok(())
    }

    fn authorize(&self, tx: &Transaction<'_>, req: &mut Value) -> Result<()> {
        field(req, "project")?;
        match field(req, "action")? {
            "capabilities" | "messages" | "matters" | "receipt" | "subscriptions" | "context"
            | "stream_delta" => {}
            "briefing.get" => self.require("briefing_read")?,
            "meeting.list" | "meeting.get" | "meeting.events" | "meeting.minutes" => {
                self.require("meeting_read")?
            }
            "meeting.speak" | "meeting.decide" => {
                self.require("meeting_read")?;
                self.require(if req["action"] == "meeting.speak" {
                    "meeting_speak"
                } else {
                    "meeting_decide"
                })?;
            }
            "delivery_preview" | "delivery_decide" => {
                self.require("delivery_read")?;
                self.require("delivery_confirm")?;
            }
            "chat" => {
                self.require("chat")?;
                if req["use_host"] == true {
                    self.require("model")?;
                }
            }
            "confirm" | "advance" => {
                let plan = read_plan(tx, req)
                    .map_err(|_| Error::Request("conversation_action_denied".into()))?;
                if plan["instance"] != self.instance
                    || plan["personnel_changes"].is_array()
                    || plan["dispatch_protocol"] == 2
                {
                    return deny();
                }
                let next = &plan["pending"][0]["action"];
                let action = if req["action"] == "confirm" || next == "automatic" {
                    self.require("confirm")?;
                    // Goal approval and advance commit separately. Check the
                    // same device and work permissions before recording a
                    // decision, including replays after the steps are gone.
                    (plan["_constraints"]["review"] == true).then_some("create")
                } else {
                    next.as_str()
                };
                if let Some(action) = action {
                    self.require(action)?;
                    if plan["follow_up"].is_object() {
                        self.require("track")?;
                    }
                    let origin = device_origin(tx, field(req, "operation_id")?)?;
                    if origin.as_deref() != Some(self.id.as_str()) {
                        return deny();
                    }
                }
            }
            "cancel" | "revise" | "finish" => {
                self.require(field(req, "action")?)?;
                let id = field(req, "matter_id")?;
                if !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM secretary_matters WHERE id=? AND uid=?)",
                    params![id, self.instance],
                    |r| r.get::<_, bool>(0),
                )? {
                    return deny();
                }
            }
            "track" | "subscribe" | "interrupt" => self.require(field(req, "action")?)?,
            _ => return deny(),
        }
        if let Some(id) = req["request_id"].as_str() {
            validate_request_id(id)?;
            req["request_id"] = json!(request_key(Some(self), id));
        }
        req["_device"] = json!(self.id);
        Ok(())
    }
}

fn request_key(device: Option<&Device>, id: &str) -> String {
    match device {
        Some(d) => format!("device-{}", sha256_hex(&json!([d.id, id]).to_string())),
        None => id.to_owned(),
    }
}

pub(super) fn local_legacy_receipt(tx: &Transaction<'_>, req: &Value) -> Result<ControlOutcome> {
    legacy_receipt(tx, req.clone(), None)
}

/// Older clients may still be waiting for the acknowledgment of a send.
/// A receipt lookup must never reactivate its saved steps or a hosted turn.
fn legacy_receipt(
    tx: &Transaction<'_>,
    mut req: Value,
    device: Option<&Device>,
) -> Result<ControlOutcome> {
    let key = field(&req, "request_id")?.to_owned();
    validate_request_id(&key)?;
    let internal = request_key(device, &key);
    let Some((mut input, body)) = lookup(tx, &internal)? else {
        return invalid("structured_action_required");
    };
    if input["action"] != "send"
        || input["_device"].as_str() != device.map(|d| d.id.as_str())
        || device.is_some_and(|d| body["instance"] != d.instance)
        || req
            .get("expected_instance")
            .is_some_and(|uid| *uid != body["instance"])
    {
        return deny();
    }
    if req["action"] == "preview" {
        req["action"] = json!("send");
        req["use_host"] = json!(false);
        input.as_object_mut().unwrap().remove("review_id");
    }
    req.as_object_mut().unwrap().remove("expected_instance");
    req.as_object_mut()
        .unwrap()
        .remove("expected_policy_version");
    req["request_id"] = json!(internal);
    if let Some(d) = device {
        req["_device"] = json!(d.id);
    }
    check_request_match(&input, &req)?;
    let mut result = public(body);
    if device.is_some() {
        project_result(&mut result);
    }
    result["request_id"] = json!(key);
    Ok(ControlOutcome::plain(result))
}

pub(super) fn device_origin(db: &Connection, op: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT json_extract(input,'$._device') FROM secretary_requests WHERE op=?",
        [op],
        |r| r.get(0),
    )?)
}

pub(super) fn check_origin(db: &Connection, plan: &Value) -> Result<()> {
    if let Some(origin) = device_origin(db, field(plan, "operation_id")?)? {
        let valid:bool=db.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_devices WHERE id=? AND uid=? AND expires_ms>?)",
            params![origin,plan["instance"].as_str(),now_ms()],|r|r.get(0))?;
        if !valid {
            return invalid("device_not_authorized");
        }
    }
    Ok(())
}

fn check_cursor(tx: &Transaction<'_>, req: &Value, uid: Option<&str>) -> Result<()> {
    if req["after"].is_null() || req["after"] == 0 {
        return Ok(());
    }
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM secretary_messages m
        WHERE seq=?1 AND (?2 IS NULL OR uid=?2) AND (?3 OR kind!='delivery') AND (?4 OR kind!='meeting') AND (?5 OR coalesce(m.matter,'') NOT GLOB 'IQ-*') AND NOT EXISTS(
        SELECT 1 FROM conversation_private p WHERE p.op=m.op))",
        params![req["after"].as_i64(), uid, req["_delivery_read"] == true,req["_meeting_read"]==true,req["_device"].is_null()],
        |r| r.get(0),
    )?;
    if !valid {
        return conflict("cursor_expired");
    }
    Ok(())
}

fn check_reference(tx: &Transaction<'_>, req: &Value, uid: Option<&str>) -> Result<()> {
    if req["reply_to"].is_null() {
        return Ok(());
    }
    let visible: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM secretary_messages m
        WHERE seq=?1 AND uid IS ?2 AND project IS ?3 AND coalesce(m.matter,'') NOT GLOB 'IQ-*' AND kind NOT IN ('delivery','meeting')
        AND NOT EXISTS(SELECT 1 FROM conversation_private x WHERE x.op=m.op))",
        params![req["reply_to"].as_i64(), uid, req["project"].as_str()],
        |r| r.get(0),
    )?;
    if !visible {
        return deny();
    }
    Ok(())
}

fn project_result(value: &mut Value) {
    if let Some(map) = value.as_object_mut() {
        map.remove("_device");
        map.remove("_shared");
    }
    if let Some(board) = value.get_mut("board").and_then(Value::as_object_mut) {
        board.remove("issues");
        board.remove("relations");
        delivery::hide_from_board(board);
        meetings::hide(board);
    }
}

impl Store {
    pub(in crate::store::work) fn conversation(
        &mut self,
        mut req: Value,
        token: Option<&str>,
    ) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        if req["action"] == "recover_dialogue"
            && (token.is_some() || !req["expected_instance"].is_string())
        {
            return deny();
        }
        let project = req["project"].as_str().map(str::to_owned);
        let device = token
            .map(|d| Device::load(&tx, d, project.as_deref()))
            .transpose()?;
        match req["action"].as_str() {
            Some(
                "assist.preview" | "assist.submit" | "assist.receipt" | "assist.cancel"
                | "assist.check" | "assist.lookup" | "assist.propose" | "assist.finish",
            ) => {
                let value = assist::request(&tx, &req, device.as_ref())?;
                tx.commit()?;
                return Ok(ControlOutcome::plain(value));
            }
            Some("work.preview" | "work.submit") => {
                let out = actions::request(&tx, req, device.as_ref())?;
                tx.commit()?;
                return Ok(out);
            }
            Some("send" | "preview") => return legacy_receipt(&tx, req, device.as_ref()),
            // Newly delegated local work must only be confirmed or advanced
            // on its original control plane, even when a device can view it.
            Some("confirm" | "advance") if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM secretary_requests WHERE op=? AND input->>'action'='delegate')",
                [field(&req,"operation_id")?], |r|r.get::<_,bool>(0),
            )? => return deny(),
            Some("progress" | "private") => {
                if device.is_some() {
                    return deny();
                }
                if !req["expected_instance"].is_string() {
                    return invalid("missing_action_scope");
                }
            }
            _ => {}
        }
        if req["action"]
            .as_str()
            .is_some_and(|a| a.starts_with("meeting."))
        {
            if let Some(d) = &device {
                d.authorize(&tx, &mut req)?;
            }
            let actor = device
                .as_ref()
                .map(|d| format!("device:{}", d.id))
                .unwrap_or_else(|| "0".into());
            let p = Self::query_project(&tx, field(&req, "project")?)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let mut board = Board::load(&tx, &p)?;
            let out = meetings::request(&tx, &p, &mut board, &actor, &req, None)?;
            tx.commit()?;
            return Ok(out);
        }
        if let Some(expected) = req
            .as_object_mut()
            .and_then(|v| v.remove("expected_instance"))
        {
            if expected != resolve(&tx, field(&req, "project")?)? {
                return conflict("secretary_project_changed");
            }
        }
        if let Some(d) = &device {
            d.authorize(&tx, &mut req)?;
        }
        if let Some(version) = req
            .as_object_mut()
            .and_then(|v| v.remove("expected_policy_version"))
        {
            if version != Service::load(&tx)?.version {
                return conflict("secretary_policy_changed");
            }
        }
        let action = field(&req, "action")?.to_owned();
        if matches!(action.as_str(), "devices" | "pair" | "unpair") {
            if device.is_some() {
                return deny();
            }
            let out = manage(&tx, &req)?;
            tx.commit()?;
            return Ok(out);
        }
        let uid = match &project {
            Some(p) => Some(resolve(&tx, p)?),
            None => None,
        };
        if action == "briefing.get" {
            let Some(scope) = uid.as_deref().filter(|_| device.is_some()) else {
                return deny();
            };
            let result = briefing::presence::view(&tx, &req, Some(scope))?;
            tx.commit()?;
            return Ok(ControlOutcome::plain(result));
        }
        if matches!(action.as_str(), "delivery_preview" | "delivery_decide") {
            let scope = uid
                .as_deref()
                .ok_or_else(|| Error::Request("invalid_project".into()))?;
            let out = delivery::cards::request(&tx, field(&req, "project")?, scope, &req)?;
            tx.commit()?;
            return Ok(out);
        }
        let meeting_read = device
            .as_ref()
            .is_none_or(|d| d.permissions.contains("meeting_read"));
        if matches!(action.as_str(), "messages" | "matters") {
            req["_meeting_read"] = json!(meeting_read);
        }
        if let Some(matter) = req["matter_id"].as_str() {
            if matter.starts_with("IQ-")
                && (device.is_some()
                    || !matches!(action.as_str(), "messages" | "matters" | "cancel"))
            {
                return deny();
            }
            if matter.starts_with("RM-")
                && (!meeting_read || !matches!(action.as_str(), "messages" | "matters"))
            {
                return deny();
            }
            if let Some(uid) = &uid {
                let valid: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM secretary_matters WHERE uid=? AND id=?)",
                    params![uid, matter],
                    |r| r.get(0),
                )?;
                if !valid {
                    return deny();
                }
            }
        }
        if let Some(uid) = &uid {
            if let Some(op) = req["operation_id"].as_str() {
                let valid: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM secretary_requests WHERE op=?
                        AND json_extract(body,'$.instance')=? AND NOT EXISTS(
                            SELECT 1 FROM conversation_private WHERE op=secretary_requests.op))",
                    params![op, uid],
                    |r| r.get(0),
                )?;
                if !valid {
                    return deny();
                }
            }
        }
        check_reference(&tx, &req, uid.as_deref())?;
        if matches!(action.as_str(), "chat" | "context" | "messages") {
            req["_shared"] = json!(true);
        }
        let mut out = match action.as_str() {
            "capabilities" => {
                let (permissions, expires) = match &device {
                    Some(d) => (json!(d.permissions), json!(d.expires)),
                    None => (json!(PERMISSIONS), Value::Null),
                };
                let mut names = vec![
                    "conversation.v1",
                    crate::store::action::api::CAPABILITY,
                    "conversation.sse.v1",
                    "secretary.continuity.v1",
                    "secretary.followups.v1",
                ];
                if assist::available(&tx, project.as_deref(), device.as_ref())? {
                    names.push(assist::CAPABILITY);
                }
                if device
                    .as_ref()
                    .is_some_and(|d| d.permissions.contains("briefing_read"))
                {
                    names.push("briefing.read.v1");
                }
                // Match the board's two meeting modes. Resident membership
                // exists independently of the first persisted work board.
                if meeting_read && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_boards WHERE project=?1 AND json_extract(body,'$.enabled')=1)
                         OR EXISTS(SELECT 1 FROM project_members WHERE project_name=?1)",
                    [project.as_deref()], |r| r.get::<_,bool>(0),
                )? {
                    names.extend(["meetings.v1","meetings.events.v1","meetings.search.v1","meetings.receipts.v1"]);
                }
                if device.is_none() {
                    names.extend(["director.proposals", "secretary.cards.v1"]);
                }
                let available = if let Some(scope) = uid.as_deref() {
                    tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM snapshot_projects WHERE uid=?)",
                        [scope],
                        |r| r.get::<_, bool>(0),
                    )?
                } else {
                    device.is_none()
                };
                let read = available
                    && device
                        .as_ref()
                        .is_none_or(|d| d.permissions.contains("delivery_read"));
                let confirm = read
                    && device
                        .as_ref()
                        .is_none_or(|d| d.permissions.contains("delivery_confirm"));
                if read {
                    names.push("delivery.cards.v1");
                }
                if confirm {
                    names.push("delivery.confirm.v1");
                }
                ControlOutcome::plain(
                    json!({"capabilities":names,"project":project,"instance":uid,
                    "policy_version":Service::load(&tx)?.version,"permissions":permissions,"expires_ms":expires,"device":device.is_some(),"delivery_confirmation":confirm}),
                )
            }
            "private" => {
                // Store this local-only note through the existing private chat path.
                req["action"] = json!("chat");
                req["use_host"] = json!(false);
                Self::secretary_tx(&tx, &req)?
            }
            "progress" => ControlOutcome::plain(cards::progress(&tx, field(&req, "project")?, "")?),
            "messages" => {
                req["_delivery_read"] = json!(device
                    .as_ref()
                    .is_none_or(|d| d.permissions.contains("delivery_read")));
                check_cursor(&tx, &req, uid.as_deref())?;
                Self::secretary_tx(&tx, &req)?
            }
            "interrupt" | "receipt" | "recover_dialogue" => {
                let key = field(&req, "request_id")?;
                let Some((input, plan)) = lookup(&tx, key)? else {
                    if action != "recover_dialogue" {
                        return not_found("unknown_secretary_request");
                    }
                    // Fence the old key in the same transaction that observed
                    // its absence. A delayed POST cannot start another turn.
                    validate_request_id(key)?;
                    let id = mint_random_hex(16)?;
                    let plan = json!({"operation_id":id,"request_id":key,"project":project,
                        "instance":uid,"status":"interrupted","reason":"dialogue_not_reserved"});
                    let marker = json!({"action":"chat","_shared":true,"_retired":true});
                    tx.execute(
                        "INSERT INTO secretary_requests VALUES(?,?,?,?,?)",
                        params![id, key, marker.to_string(), plan.to_string(), now_ms()],
                    )?;
                    tx.commit()?;
                    return Ok(ControlOutcome::plain(plan));
                };
                if plan["dispatch_protocol"] == 2 {
                    if action != "receipt"
                        || plan["instance"].as_str() != uid.as_deref()
                        || input["_device"].as_str() != device.as_ref().map(|d| d.id.as_str())
                    {
                        return deny();
                    }
                    return Ok(ControlOutcome::plain(plan["receipt"].clone()));
                }
                if action == "recover_dialogue"
                    && (input["action"] != "chat" || input["_device"].is_string())
                {
                    return deny();
                }
                if uid.is_some() && plan["instance"].as_str() != uid.as_deref()
                    || input["_device"] != req["_device"] && device.is_some()
                    || input["action"] == "remember"
                    || (input["action"] == "chat" && input["_shared"] != true)
                {
                    return deny();
                }
                if action == "interrupt" && plan["status"] == "generating" {
                    // Also interrupt turns waiting for a host slot. A late
                    // completion must not replace this transaction's reply.
                    let mut stopped = Self::secretary_tx(
                        &tx,
                        &json!({
                            "action":"finish_turn","operation_id":plan["operation_id"],
                            "reason":"service_interrupted"
                        }),
                    )?;
                    stopped.value["interrupted"] = json!(true);
                    stopped
                } else {
                    ControlOutcome::plain(public(plan))
                }
            }
            "stream_delta" => {
                let plan = read_plan(&tx, &req)?;
                let mut visible =
                    plan["status"] == "generating" && check_origin(&tx, &plan).is_ok();
                if let Some(id) = plan["matter_id"].as_str() {
                    visible &= continuity::recorded(&tx, id)?["revision"] == plan["revision"];
                }
                visible &= plan["authority_version"] == Service::load(&tx)?.version;
                ControlOutcome::plain(json!({"visible":visible}))
            }
            "chat" | "confirm" | "advance" | "matters" | "track" | "revise" | "cancel"
            | "finish" | "subscribe" | "subscriptions" | "context" => {
                Self::secretary_tx(&tx, &req)?
            }
            _ => return invalid("invalid_conversation_request"),
        };
        if let Some(d) = &device {
            if matches!(
                action.as_str(),
                "chat" | "confirm" | "track" | "revise" | "finish" | "cancel" | "advance"
            ) && out.value["instance"] != d.instance
            {
                return deny();
            }
            project_result(&mut out.value);
            for row in out
                .value
                .get_mut("messages")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                project_result(&mut row["body"]);
            }
        }
        tx.commit()?;
        Ok(out)
    }
}
