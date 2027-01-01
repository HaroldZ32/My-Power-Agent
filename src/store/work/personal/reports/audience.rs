//! An order ID is not authorization. Resolve the same dispatch source on
//! admission, on delivery, before a model sees a report and on each read.
use super::*;
mod structured;

struct Source {
    intent: String,
    source: Option<String>,
    issuer: Option<String>,
    device: Option<String>,
    request: Option<String>,
    audience: Option<String>,
    session: Option<String>,
    limits: Value,
}

fn local_created(
    db: &Connection,
    project: &str,
    root: &str,
    original: Option<&str>,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_log WHERE project=?1 AND actor='0'
           AND request_id NOT LIKE 'device-%' AND request_id NOT LIKE 'internal:%'
           AND request->>'_device' IS NULL AND request->>'action'='create'
           AND response->>'id'=?2 AND (?3 IS NULL OR request_id=?3))",
        params![project, root, original],
        |r| r.get(0),
    )?)
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Route {
    LocalOnly,
    Secretary,
}

fn source(db: &Connection, uid: &str, root: &str) -> Result<Option<Source>> {
    Ok(db
        .query_row(
            "SELECT d.intent,d.source,s.issuer,s.device,s.request,s.audience,s.session,d.constraints_json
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
                    limits: stored_json(r.get(7)?)?,
                })
            },
        )
        .optional()?)
}

pub(super) fn assigned(
    db: &Connection,
    uid: &str,
    project: &str,
    root: &str,
    id: &str,
    audience: &str,
) -> Result<bool> {
    let Some(origin) = source(db, uid, root)? else {
        return Ok(false);
    };
    if matches!(origin.intent.as_str(), "historical" | "reconcile")
        || origin.issuer.as_deref() != Some("0")
        || origin.device.as_deref() != Some("local")
        || origin.audience.as_deref() != Some(audience)
        || origin.limits["dispatch_protocol"] != 3
        || origin.limits["assignment_ref"] != id
    {
        return Ok(false);
    }
    structured::item(db, uid, project, root, &origin)
}

/// Missing authorization withholds the entire report.
pub(super) fn access(
    db: &Connection,
    uid: &str,
    p: &ProjectRecord,
    root: &str,
    board: &Board,
) -> Result<Option<Route>> {
    let project = p.name.as_str();
    let origin = source(db, uid, root)?;
    if origin
        .as_ref()
        .is_some_and(|d| matches!(d.intent.as_str(), "historical" | "reconcile"))
    {
        return Ok(None);
    }
    let structured = origin
        .as_ref()
        .is_some_and(|d| matches!(d.limits["dispatch_protocol"].as_i64(), Some(2 | 3)));
    if let Some(s) = &origin {
        if structured && !structured::item(db, uid, project, root, s)? {
            return Ok(None);
        }
    }
    let Some(source) = origin.filter(|d| d.source.is_some()) else {
        return Ok(local_created(db, project, root, None)?.then_some(Route::LocalOnly));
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
    if structured && device != "local" {
        return Ok(structured::api(db, uid, project, &source)?.then_some(Route::LocalOnly));
    }
    if device == "local-admin" {
        let permitted =
            target == uid && session == uid && local_created(db, project, root, Some(request))?;
        return Ok(permitted.then_some(Route::LocalOnly));
    }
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
                AND r.op=? AND r.request_id=? AND r.input->>'project'=?
                AND EXISTS (SELECT 1 FROM json_each(d.permissions) WHERE value='read')
                AND EXISTS (SELECT 1 FROM json_each(d.permissions) WHERE value='delivery_read'))",
            params![device, uid, now_ms(), session, device_request, project],
            |r| r.get(0),
        )?;
        return Ok(live.then_some(Route::LocalOnly));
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
        if structured != (t["dispatch_protocol"] == 2)
            || (structured && t["source"] != "local_human_composer")
        {
            return Ok(None);
        }
        // Leader addresses include the observed board version to guard a
        // new command. Work itself changes that version. A report checks
        // the original appointment and project, never a new command lease.
        let leader = t["to"]["role"] == "leader";
        let resolved = if leader {
            address::role(db, "0", "leader", Some(project))
        } else {
            peer(db, &t)
        };
        let contact = match resolved {
            Ok(contact) => contact,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => return Ok(None),
        };
        if t["to"]["identity"] != target
            || contact.address.identity != target
            || t["to"]["id"] != contact.address.id
        {
            return Ok(None);
        }
        if let Err(error) = requests::check_session(db, &t) {
            return match error {
                Error::Storage(_) => Err(error),
                _ => Ok(None),
            };
        }
        if leader {
            if t["to"]["project"] != project
                || t["to"]["instance"] != uid
                || !t["leader_appointment"].is_string()
                || t["leader_appointment"] != json!(board.appointments.get(&contact.address.id))
            {
                return Ok(None);
            }
        } else if target != secretary.address.identity {
            let manager = director::appointment(db)?;
            if !matches!(contact.address.role.as_str(), "manager" | "person")
                || !t["manager_epoch"].is_number()
                || manager["agent"] != contact.address.id
                || t["manager_epoch"] != manager["epoch"]
                || manager["policy"]["level"] != 2
            {
                return Ok(None);
            }
            match director::check_scope(db, &manager["policy"], p) {
                Ok(()) => (),
                Err(e @ Error::Storage(_)) => return Err(e),
                Err(_) => return Ok(None),
            }
        }
        if structured
            && target == secretary.address.identity
            && !structured::secretary(db, uid, project, &source, &t)?
        {
            return Ok(None);
        }
        let permit = t["reply_protocol"] == 1
            && t["business_reads"] == true
            && target == secretary.address.identity
            && t["model"]["origin"] == "secretary"
            && structured
            && source.limits["create"]["no_reply"] == false;
        return Ok(Some(if permit {
            Route::Secretary
        } else {
            Route::LocalOnly
        }));
    }
    if structured {
        return Ok(None);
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
    // An operation in the compatibility workbench is not permission
    // to use a model in an unrelated private chat.
    Ok(Some(Route::LocalOnly))
}

#[cfg(test)]
mod tests;
