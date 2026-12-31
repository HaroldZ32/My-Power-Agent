//! Read the permission from the original item. An API receipt never grants
//! access to an unrelated personal session, including the local secretary.
use super::*;

pub(super) fn item(
    db: &Connection,
    uid: &str,
    project: &str,
    root: &str,
    source: &Source,
) -> Result<bool> {
    if source.limits["project"] != project
        || source.limits["create"]["project_ref"] != uid
        || !source.limits["create"]["no_reply"].is_boolean()
    {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_dispatch d
         JOIN dispatch_sources s ON s.id=d.source AND s.sealed=1 AND s.issuer='0'
         JOIN dispatch_items i ON i.source=d.source AND i.slot=d.slot AND i.uid=d.uid
         JOIN dispatch_call_items m ON m.source_id=s.id AND m.item=i.slot+1
           AND m.protocol=i.constraints_json->>'dispatch_protocol' AND m.op_kind='root' AND m.operation_id=i.evidence
         JOIN dispatch_actions a ON a.uid=i.uid AND a.source=s.id AND a.slot=i.slot
           AND a.action='root' AND a.operation=m.operation_id
         JOIN dispatch_attempts t ON t.action=a.action AND t.operation=a.operation AND t.attempt=a.attempt
         WHERE d.uid=?1 AND d.order_id=?2 AND d.source=?3 AND i.constraints_json=d.constraints_json
           AND m.item=d.constraints_json->>'$.create.item'
           AND t.state='completed' AND t.receipt->>'goal'=d.order_id
           AND ((m.protocol=2 AND ((s.device='local' AND m.call_id IS NOT NULL)
              OR (s.device!='local' AND m.api_ref=m.operation_id)))
              OR (m.protocol=3 AND s.device='local' AND m.assignment_ref=i.constraints_json->>'assignment_ref'
                AND EXISTS(SELECT 1 FROM assignments x WHERE x.id=m.assignment_ref AND x.operation_id=m.operation_id
                 AND x.source_id=s.id AND x.item=m.item AND x.bound_uid=d.uid AND x.audience=s.audience
                 AND x.revision=i.constraints_json->>'assignment_revision' AND x.withdrawn_ms IS NULL))))",
        params![uid,root,source.source],
        |r| r.get(0),
    )?)
}

pub(super) fn api(db: &Connection, uid: &str, project: &str, source: &Source) -> Result<bool> {
    if !secretary::report_access(db, project, uid)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatch_sources s
         JOIN dispatch_call_items m ON m.source_id=s.id AND m.op_kind='root' AND m.item=?1
         JOIN secretary_requests a ON a.op=m.api_ref AND s.original=a.input
         JOIN secretary_service p ON p.slot=1 AND p.version=?2
         WHERE s.id=?3 AND s.audience=?4 AND s.session=?4
           AND a.input->>'project'=?5 AND a.input->>'expected_instance'=?4
           AND a.input->>'action'='work.submit' AND a.input->>'request_id'=s.request
           AND a.body->>'source_id'=s.id AND a.body->>'dispatch_protocol'=2
           AND ((s.device='local-admin' AND a.input->>'_device' IS NULL)
             OR EXISTS(SELECT 1 FROM conversation_devices d WHERE d.id=s.device
              AND d.id=a.input->>'_device' AND d.uid=?4 AND d.expires_ms>?6
              AND EXISTS (SELECT 1 FROM json_each(d.permissions) WHERE value='read')
              AND EXISTS (SELECT 1 FROM json_each(d.permissions) WHERE value='delivery_read'))))",
        params![
            source.limits["create"]["item"].as_i64(),
            source.limits["policy_version"].as_i64(),
            source.source,
            uid,
            project,
            now_ms()
        ],
        |r| r.get(0),
    )?)
}

pub(super) fn secretary(
    db: &Connection,
    uid: &str,
    project: &str,
    source: &Source,
    turn: &Value,
) -> Result<bool> {
    let scope = json!({"view":"reports","project":project,"instance":uid});
    Ok(secretary::report_access(db, project, uid)?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM secretary_service WHERE slot=1 AND version=?)",
            [source.limits["manager_version"].as_i64()],
            |r| r.get::<_, bool>(0),
        )?
        && !requests::scope_denied(db, turn, &scope)?)
}
