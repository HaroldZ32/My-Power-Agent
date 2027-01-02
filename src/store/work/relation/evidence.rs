//! Publication and adoption are local references. A separate user decision
//! can require a specific adoption for a work step. No content is delivered
//! to a Run and no promotion or external release is authorized here.
use super::*;
use adoption::unavailable;
mod binding;
pub(in crate::store::work) mod joint;
pub(in crate::store::work) mod required;
mod version;

const INVALID: &str = "invalid_version_evidence";

fn only(r: &Value, args: &[&str]) -> Result<()> {
    models::check_fields(r, args).map_err(|_| Error::Request(INVALID.into()))
}

fn positive(r: &Value, key: &str) -> Result<i64> {
    integer(r.get(key), 1, i64::MAX, INVALID)
}

fn hidden(err: Error) -> Error {
    match err {
        Error::Storage(_) => err,
        _ => unavailable(),
    }
}

fn digest(r: &Value, key: &str) -> Result<String> {
    let value = field(r, key)?;
    if value.len() != 64
        || !value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return invalid(INVALID);
    }
    Ok(value.into())
}

// Resolve only an endpoint of a previously authorized link. Never look it up
// by a supplied display name or use an old project with the same name.
fn active(db: &Connection, scope: &str) -> Result<(ProjectRecord, Board)> {
    let project: String = db
        .query_row(
            "SELECT project FROM project_instances WHERE uid=?",
            [scope],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(unavailable)?;
    let p = Store::query_project(db, &project)?.ok_or_else(unavailable)?;
    let board = Board::load(db, &p)?;
    if p.status != "active" || !board.enabled || migration_pending(db, &project)? {
        return Err(unavailable());
    }
    Ok((p, board))
}

// Board revisions fence creation. An unrelated change elsewhere on the
// board should not invalidate a reference to this exact step and appointment.
fn step_digest(db: &Connection, scope: &str, board: &Board, req: &Value) -> Result<String> {
    let view = adoption::step(db, scope, board, req)?;
    let order = &board.orders[board.index(field(&view, "order_id")?)?];
    let parent = order
        .parent
        .as_deref()
        .map(|id| -> Result<Value> {
            let root = &board.orders[board.index(id)?];
            Ok(json!([
                root.id,
                root.owner,
                board.owner_identity(root),
                board.appointments.get(&root.owner),
                root.outcome,
                root.scope,
                root.acceptance
            ]))
        })
        .transpose()?;
    Ok(sha256_hex(
        &json!([
            scope,
            order.id,
            order.version,
            order.owner,
            board.owner_identity(order),
            board.appointments.get(&order.owner),
            board.seats.get(&order.owner),
            order.outcome,
            order.scope,
            order.acceptance,
            parent
        ])
        .to_string(),
    ))
}

fn retire(db: &Connection, scope: &str, r: &Value, grant: bool) -> Result<String> {
    let id = field(r, "id")?;
    let changed = if grant {
        let n = db.execute(
            "UPDATE version_evidence SET invalid='version_revoked'
             WHERE provider=? AND id=? AND invalid IS NULL",
            params![scope, id],
        )?;
        if n == 1 {
            db.execute(
                "UPDATE publication_adoptions SET invalid='version_revoked'
                 WHERE grant_id=? AND invalid IS NULL",
                [id],
            )?;
        }
        n
    } else {
        db.execute(
            "UPDATE publication_adoptions SET invalid='cancelled'
             WHERE consumer=? AND id=? AND invalid IS NULL",
            params![scope, id],
        )?
    };
    if changed != 1 {
        return Err(unavailable());
    }
    Ok(id.into())
}

pub(in crate::store::work) fn status(
    db: &Connection,
    p: &ProjectRecord,
    actor: &str,
    r: &Value,
) -> Result<ControlOutcome> {
    if actor != "0"
        || !db
            .prepare_cached("SELECT 1 FROM work_boards WHERE project=? AND body->>'enabled'=1")?
            .exists([&p.name])?
    {
        return invalid("requires_work_project");
    }
    if p.status != "active" {
        return conflict("project_not_active");
    }
    let scope = knowledge::uid(db, &p.name)?;
    if r["expected_instance"] != scope {
        return conflict("stale_project_instance");
    }
    if r.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    only(r, &["action", "expected_instance", "id"])?;
    if migration_pending(db, &p.name)? {
        return Err(unavailable());
    }
    Ok(ControlOutcome::plain(binding::status(
        db,
        &scope,
        field(r, "id")?,
    )?))
}

pub(in crate::store::work) fn request(
    db: &Connection,
    p: &ProjectRecord,
    scope: &str,
    board: &Board,
    r: &Value,
) -> Result<Value> {
    if r["expected_instance"] != scope {
        return conflict("stale_project_instance");
    }
    if r.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    let action = field(r, "action")?;
    let mut args = vec!["action", "expected_instance", "version", "request_id"];
    match action {
        "relation.adoption.check" => {
            only(
                r,
                &[
                    "action",
                    "expected_instance",
                    "id",
                    "environment",
                    "input_digest",
                ],
            )?;
            if migration_pending(db, &p.name)? {
                return Err(unavailable());
            }
            return binding::check(db, scope, board, r);
        }
        "relation.version.publish" => args.extend(["relation", "expires_ms", "fields", "source"]),
        "relation.adoption.bind" => args.extend(["owner", "order_id", "order_version", "source"]),
        "relation.adoption.cancel" | "relation.version.revoke" => args.push("id"),
        _ => return invalid(INVALID),
    }
    only(r, &args)?;
    let key = name(r.get("request_id"), "missing_request_id")?;
    validate_request_id(key)?;
    if key.starts_with("internal:") {
        return invalid("reserved_request_id");
    }
    let hash = sha256_hex(&r.to_string());
    // The private receipt only proves that an operation was recorded. A
    // replay cannot disclose an earlier projection or restore its authority.
    let previous: Option<(String, String)> = db
        .query_row(
            "SELECT digest,object_id FROM version_operations WHERE uid=? AND request_id=?",
            params![scope, key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((prior, id)) = previous {
        if hash != prior {
            return conflict("request_id_conflict");
        }
        return Ok(json!({"recorded":true,"id":id}));
    }
    if r["version"].as_u64() != Some(board.version) {
        return conflict("stale_work_version");
    }
    if matches!(
        action,
        "relation.version.publish" | "relation.adoption.bind"
    ) && migration_pending(db, &p.name)?
    {
        return Err(unavailable());
    }
    let id = match action {
        "relation.version.publish" => version::publish(db, p, scope, board, r)?,
        "relation.adoption.bind" => binding::bind(db, scope, board, r)?,
        _ => retire(db, scope, r, action == "relation.version.revoke")?,
    };
    db.execute(
        "INSERT INTO version_operations(uid,request_id,action,digest,object_id,created_ms)
         VALUES(?,?,?,?,?,?)",
        params![scope, key, action, hash, id, now_ms()],
    )?;
    Ok(json!({"recorded":true,"id":id}))
}

#[test]
fn publication_actions_do_not_authorize_a_seated_leader() {
    let mut store = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    store
        .execute_control(ControlCommand::CreateProject {
            name: "lab".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
    let mut board = Board {
        enabled: true,
        leader: Some("8117".into()),
        ..Board::default()
    };
    board.seats.insert("8117".into(), Seat::native("pi", None));
    store
        .db
        .execute(
            "INSERT INTO work_boards(project,body) VALUES('lab',?)
         ON CONFLICT(project) DO UPDATE SET body=excluded.body",
            [json!(board).to_string()],
        )
        .unwrap();
    for action in [
        "relation.sources",
        "relation.adoption.preview",
        "relation.adoption.bind",
        "relation.adoption.status",
        "relation.adoption.check",
        "relation.adoption.cancel",
        "relation.input.review",
        "relation.input.set",
        "relation.input.get",
        "relation.input.release",
        "relation.version.publish",
        "relation.version.revoke",
    ] {
        let denied = store
            .work_request("lab", "8117", &json!({"action":action}))
            .unwrap_err();
        assert_eq!(denied.code(), "requires_work_project");
    }
}
