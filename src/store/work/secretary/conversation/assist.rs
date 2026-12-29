//! A project conversation is a separate recipient of explicit, one-use consent.
//! Only the accepting transaction returns launch material. Everything durable
//! is either a fingerprint or a receipt for this exact client and instance.
use super::*;
#[cfg(test)]
mod tests;
mod tools;

pub(super) const CAPABILITY: &str = "conversation.assist.v2";

struct Grant {
    project: ProjectRecord,
    binding: String,
    version: i64,
    recipient: Value,
    allowed: Vec<&'static str>,
}

impl Grant {
    fn access(
        tx: &Transaction<'_>,
        project: &str,
        device: Option<&Device>,
    ) -> Result<(ProjectRecord, String, Service)> {
        if let Some(d) = device {
            for p in ["read", "chat", "model"] {
                d.require(p)?;
            }
        }
        let uid = resolve(tx, project)?;
        let service = Service::load(tx)?;
        let p = Store::query_project(tx, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if p.status != "active"
            || device.is_some_and(|d| d.instance != uid || d.expires <= now_ms())
            || service.bindings["instances"][project] != uid
            || service
                .policy
                .roots
                .get(project)
                .is_none_or(|root| root != Path::new(&p.location))
        {
            return deny();
        }
        Ok((p, uid, service))
    }

    fn load(
        tx: &Transaction<'_>,
        scope: (ProjectRecord, String, Service),
        device: Option<&Device>,
    ) -> Result<Self> {
        let (p, uid, service) = scope;
        let (version, seat) = roles::service_seat(tx, "secretary")?;
        if service.version != version {
            return conflict("secretary_policy_changed");
        }
        if seat
            .model
            .as_deref()
            .is_none_or(|model| model.trim().is_empty())
        {
            return conflict("service_host_not_configured");
        }
        let allowed = ["create", "answer", "move", "rework", "automatic"]
            .into_iter()
            .filter(|kind| {
                service.policy.allow.contains(*kind)
                    && device.is_none_or(|d| d.permissions.contains(*kind))
            })
            .collect();
        // Bind account, profile revision, effort and source without putting
        // credentials, launch paths or account names in the model input.
        let binding = sha256_hex(
            &json!([
                CAPABILITY,
                service.id,
                p.name,
                uid,
                version,
                seat,
                device.map(|d| (&d.id, &d.permissions, d.expires))
            ])
            .to_string(),
        );
        Ok(Self {
            project: p,
            binding,
            version,
            recipient: json!({"harness":seat.harness,"model":seat.model}),
            allowed,
        })
    }

    fn context(&self, db: &Connection, share: &str) -> Result<Value> {
        if share == "message" {
            return Ok(json!({}));
        }
        let mut context = json!({"project":self.project.name});
        if share == "history" {
            // Do not touch general secretary messages, private conversations,
            // other devices, or proposal bodies. Only delivered summaries.
            let mut stmt = db.prepare(
                "SELECT body->>'$.receipt.summary' FROM secretary_requests
                 WHERE input->>'action'='assist.submit' AND input->>'binding'=?1
                   AND body->>'$.receipt.status'='done' AND body->>'$.receipt.summary' IS NOT NULL
                 ORDER BY rowid DESC LIMIT 12",
            )?;
            let mut history = stmt
                .query_map([&self.binding], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            history.reverse();
            context["history"] = json!(history);
        }
        Ok(context)
    }
}

pub(super) fn available(
    tx: &Transaction<'_>,
    project: Option<&str>,
    device: Option<&Device>,
) -> Result<bool> {
    let Some(project) = project.filter(|_| !crate::orchestrator::is_host_mode_off_env()) else {
        return Ok(false);
    };
    match Grant::access(tx, project, device).and_then(|scope| Grant::load(tx, scope, device)) {
        Ok(_) => Ok(true),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(false),
    }
}

fn validate(req: &Value) -> Result<&str> {
    let action = field(req, "action")?;
    let mut fields = vec![
        "action",
        "requires",
        "request_id",
        "project",
        "expected_instance",
        "expected_policy_version",
    ];
    match action {
        "assist.preview" | "assist.submit" => {
            fields.extend(["use_host", "share", "text"]);
            if req["use_host"] != true
                || !matches!(
                    req["share"].as_str(),
                    Some("message" | "project" | "history")
                )
            {
                return deny();
            }
            let text = field(req, "text")?;
            if text.len() > 16_384 || text.contains('\0') {
                return invalid("invalid_assist_message");
            }
            if action == "assist.submit" {
                fields.extend(["review_id", "operation_id", "revision", "approve"]);
                field(req, "review_id")?;
                field(req, "operation_id")?;
                if req["revision"] != 1 || req["approve"] != true {
                    return invalid("invalid_action_review");
                }
            }
        }
        "assist.receipt" | "assist.cancel" => {}
        "assist.check" | "assist.lookup" | "assist.propose" | "assist.finish" => {
            field(req, "operation_id")?;
            fields.push("operation_id");
            match action {
                "assist.lookup" | "assist.propose" => fields.push("args"),
                "assist.finish" => fields.extend(["summary", "reason"]),
                _ => (),
            }
        }
        _ => return deny(),
    }
    models::check_fields(req, &fields)?;
    if req["requires"] != CAPABILITY || !req["expected_policy_version"].is_u64() {
        return invalid("invalid_action_contract");
    }
    validate_request_id(field(req, "request_id")?)?;
    Ok(action)
}

// Reconcile a receipt after a policy change without restoring any old
// grant, returning generated content or reissuing a work preview.
fn retired_receipt(
    req: &Value,
    device: Option<&Device>,
    input: &Value,
    receipt: &Value,
) -> Result<Value> {
    if input["action"] != "assist.submit"
        || input["_device"] != json!(device.map(|d| &d.id))
        || req["request_id"] != receipt["request_id"]
        || req["expected_instance"] != receipt["instance"]
        || req["project"] != receipt["project"]
        || req["expected_policy_version"] != receipt["policy_version"]
    {
        return deny();
    }
    let status = match receipt["status"].as_str() {
        Some("done") => "done",
        Some("cancelled") => "cancelled",
        _ => "interrupted",
    };
    Ok(
        json!({"status":status,"reason":"secretary_policy_changed","proposals":[],
        "operation_id":receipt["operation_id"],"revision":receipt["revision"],"request_id":req["request_id"],
        "project":req["project"],"instance":req["expected_instance"],"policy_version":req["expected_policy_version"]}),
    )
}

pub(super) fn request(tx: &Transaction<'_>, req: &Value, device: Option<&Device>) -> Result<Value> {
    let action = validate(req)?;
    let project = field(req, "project")?;
    let scope = Grant::access(tx, project, device)?;
    if scope.1 != field(req, "expected_instance")? {
        return conflict("secretary_project_changed");
    }
    let key = request_key(device, field(req, "request_id")?);
    let existing = tx
        .query_row(
            "SELECT input,body FROM secretary_requests WHERE request_id=?",
            [&key],
            |r| Ok((stored_json(r.get(0)?)?, stored_json(r.get(1)?)?)),
        )
        .optional()?;
    if req["expected_policy_version"] != scope.2.version {
        if action == "assist.receipt" {
            if let Some((input, body)) = existing.as_ref() {
                return retired_receipt(req, device, input, &body["receipt"]);
            }
        }
        return conflict("secretary_policy_changed");
    }
    let grant = Grant::load(tx, scope, device)?;
    if let Some((input, body)) = existing {
        if input["action"] != "assist.submit" || input["binding"] != grant.binding {
            return conflict("request_id_conflict");
        }
        return existing_request(tx, req, device, &grant, &input, body);
    }
    let mut receipt = json!({"project":project,"instance":req["expected_instance"],"request_id":req["request_id"],
        "policy_version":grant.version,"revision":1,"recipient":grant.recipient,"proposals":[]});
    if action == "assist.cancel" {
        let id = actions::review::cancel_assist(tx, req, device)?
            .ok_or_else(|| Error::NotFound("unknown_secretary_request".into()))?;
        receipt["status"] = json!("cancelled");
        receipt["operation_id"] = json!(id);
    } else {
        if !matches!(action, "assist.preview" | "assist.submit") {
            return not_found("unknown_secretary_request");
        }
        if crate::orchestrator::is_host_mode_off_env() {
            return conflict("host_mode_off");
        }
        let share = field(req, "share")?;
        let context = grant.context(tx, share)?;
        let binding = json!([CAPABILITY, grant.binding, key, share, req["text"], context]);
        let ticket = actions::review::check(tx, req, &binding, device, true)?;
        receipt["operation_id"] = ticket["operation_id"].clone();
        receipt["share"] = json!(share);
        if action == "assist.preview" {
            receipt["status"] = json!("review");
            receipt["review_id"] = ticket["review_id"].clone();
            receipt["expires_ms"] = ticket["expires_ms"].clone();
            return Ok(receipt);
        }
        receipt["status"] = json!("generating");
        register(tx, &key, req, device, &grant, &receipt)?;
        receipt["_launch"] = json!(true);
        receipt["_input"] = json!({"user":req["text"],"context":context});
        receipt["_recipient"] = grant.recipient;
        return Ok(receipt);
    }
    register(tx, &key, req, device, &grant, &receipt)?;
    Ok(receipt)
}

fn register(
    tx: &Transaction<'_>,
    key: &str,
    req: &Value,
    device: Option<&Device>,
    grant: &Grant,
    receipt: &Value,
) -> Result<()> {
    let input = json!({"action":"assist.submit","_device":device.map(|d|&d.id),
        "binding":grant.binding,"digest":sha256_hex(&req.to_string())});
    // Nest the status to keep legacy hosted-turn recovery and shared
    // conversation scans from ever treating this as an ordinary chat.
    let body = json!({"receipt":receipt,"drafts":[]});
    tx.execute(
        "INSERT INTO secretary_requests(op,request_id,input,body,created_ms) VALUES(?,?,?,?,?)",
        params![
            field(receipt, "operation_id")?,
            key,
            input.to_string(),
            body.to_string(),
            now_ms()
        ],
    )?;
    Ok(())
}

fn existing_request(
    tx: &Transaction<'_>,
    req: &Value,
    device: Option<&Device>,
    grant: &Grant,
    input: &Value,
    mut body: Value,
) -> Result<Value> {
    let action = field(req, "action")?;
    let receipt = &body["receipt"];
    if action == "assist.submit" {
        if input["digest"] != sha256_hex(&req.to_string()) {
            return conflict("request_id_conflict");
        }
        return Ok(receipt.clone());
    }
    if action == "assist.receipt"
        || (action == "assist.cancel" && receipt["status"] != "generating")
    {
        return Ok(receipt.clone());
    }
    if action != "assist.cancel"
        && (req["operation_id"] != receipt["operation_id"] || receipt["status"] != "generating")
    {
        return conflict("assist_inactive");
    }
    let op = field(receipt, "operation_id")?.to_owned();
    let result = match action {
        "assist.cancel" => {
            body["receipt"]["status"] = json!("cancelled");
            body["drafts"] = json!([]);
            body["receipt"].clone()
        }
        "assist.finish" => {
            match (req.get("summary"), req.get("reason")) {
                (Some(Value::String(summary)), None)
                    if !summary.trim().is_empty() && summary.len() <= 16_384 =>
                {
                    body["receipt"]["summary"] = json!(summary);
                    body["receipt"]["status"] = json!("done");
                    let drafts = body["drafts"].take();
                    body["receipt"]["proposals"] = drafts;
                }
                (None, Some(Value::String(_))) => {
                    body["receipt"]["status"] = json!("interrupted");
                    body["receipt"]["reason"] = json!("service_interrupted");
                    body["drafts"] = json!([]);
                }
                _ => return invalid("invalid_assist_result"),
            }
            body["receipt"].clone()
        }
        "assist.propose" | "assist.lookup" | "assist.check" => {
            if crate::orchestrator::is_host_mode_off_env() {
                return conflict("host_mode_off");
            }
            let value = tools::call(tx, req, device, grant, &mut body)?;
            if action != "assist.propose" {
                return Ok(value);
            }
            value
        }
        _ => return conflict("request_id_conflict"),
    };
    if tx.execute("UPDATE secretary_requests SET body=? WHERE op=? AND input->>'binding'=? AND body->>'$.receipt.status'='generating'",
        params![body.to_string(),op,grant.binding])? != 1 {
        return conflict("assist_inactive");
    }
    Ok(result)
}

pub(in crate::store::work::secretary) fn recover(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "UPDATE secretary_requests SET body=json_remove(json_set(body,'$.receipt.status','interrupted',
            '$.receipt.reason','service_interrupted'),'$.drafts')
        WHERE input->>'action'='assist.submit' AND body->>'$.receipt.status'='generating'",[]
    )?;
    Ok(())
}
