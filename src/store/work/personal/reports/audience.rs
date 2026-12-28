//! An order ID is not authorization. Resolve the same dispatch source on
//! admission, on delivery, before a model sees a report and on each read.
use super::*;

struct Source {
    intent: String,
    source: Option<String>,
    issuer: Option<String>,
    device: Option<String>,
    request: Option<String>,
    audience: Option<String>,
    session: Option<String>,
}

/// None withholds the report. Some(false) permits a local receipt only.
pub(super) fn access(
    db: &Connection,
    uid: &str,
    project: &str,
    root: &str,
    board: &Board,
) -> Result<Option<bool>> {
    let origin = db
        .query_row(
            "SELECT d.intent,d.source,s.issuer,s.device,s.request,s.audience,s.session
         FROM order_dispatch d LEFT JOIN dispatch_sources s ON d.source=s.id
         WHERE d.uid=?1 AND d.order_id=?2",
            params![uid, root],
            |r| {
                Ok(Source {
                    intent: r.get(0)?,
                    source: r.get(1)?,
                    issuer: r.get(2)?,
                    device: r.get(3)?,
                    request: r.get(4)?,
                    audience: r.get(5)?,
                    session: r.get(6)?,
                })
            },
        )
        .optional()?;
    if origin
        .as_ref()
        .is_some_and(|d| matches!(d.intent.as_str(), "historical" | "reconcile"))
    {
        return Ok(None);
    }
    let Some(source) = origin.filter(|d| d.source.is_some()) else {
        let local: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_log WHERE project=? AND actor='0'
            AND request_id NOT LIKE 'device-%' AND request_id NOT LIKE 'internal:%'
            AND request->>'_device' IS NULL AND request->>'action'='create'
            AND response->>'id'=?)",
            params![project, root],
            |r| r.get(0),
        )?;
        return Ok(local.then_some(false));
    };
    let (Some("0"), Some(device), Some(request), Some(target), Some(session)) = (
        source.issuer.as_deref(),
        source.device.as_deref(),
        source.request.as_deref(),
        source.audience.as_deref(),
        source.session.as_deref(),
    ) else {
        return Ok(None);
    };
    let secretary = peer(db, &Value::Null)?;
    if device != "local" {
        let device_request = format!(
            "device-{}",
            sha256_hex(&json!([device, request]).to_string())
        );
        if target != secretary.address.identity || !secretary::report_access(db, project, uid)? {
            return Ok(None);
        }
        let live: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_devices d JOIN secretary_requests r
                ON r.input->>'_device'=d.id WHERE d.id=? AND d.uid=? AND d.expires_ms>?
                AND r.op=? AND r.request_id=? AND r.input->>'project'=? AND EXISTS (SELECT 1 FROM json_each(d.permissions) WHERE value='read'))",
            params![device, uid, now_ms(), session, device_request, project],
            |r| r.get(0),
        )?;
        return Ok(live.then_some(false));
    }
    let original = db
        .query_row(
            "SELECT body FROM personal_turns WHERE request_id=? AND identity=? AND body->>'session'=?",
            params![request, target, session],
            |r| stored_json(r.get(0)?),
        )
        .optional()?;
    if let Some(mut t) = original {
        t["request_id"] = json!(request);
        let contact = match peer(db, &t) {
            Ok(contact) => contact,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => return Ok(None),
        };
        if t["to"]["identity"] != target || contact.address.identity != target {
            return Ok(None);
        }
        if let Err(error) = requests::check_session(db, &t) {
            return match error {
                Error::Storage(_) => Err(error),
                _ => Ok(None),
            };
        }
        if target != secretary.address.identity {
            if t["manager"] == true
                || t["manager_epoch"].is_number()
                || contact.address.role == "manager"
            {
                let manager = director::appointment(db)?;
                if manager["agent"] != contact.address.id || t["manager_epoch"] != manager["epoch"]
                {
                    return Ok(None);
                }
            } else if board.leader.as_deref() != Some(contact.address.id.as_str()) {
                return Ok(None);
            }
        }
        let permit = t["reply_protocol"] == 1
            && t["business_reads"] == true
            && target == secretary.address.identity
            && t["model"]["origin"] == "secretary"
            && !intent::turn_holds_reply(&t);
        return Ok(Some(permit));
    }
    // Local workbench requests bind their operation ID, not a private
    // session. A deleted private session cannot fall through as a grant.
    let workbench: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM secretary_requests WHERE op=?1 AND input->>'_device' IS NULL
            AND input->>'project'=?2 AND request_id=?3)",
        params![session, project, request],
        |r| r.get(0),
    )?;
    if !workbench
        || secretary.address.identity != target
        || !secretary::report_access(db, project, uid)?
    {
        return Ok(None);
    }
    Ok(Some(true))
}
