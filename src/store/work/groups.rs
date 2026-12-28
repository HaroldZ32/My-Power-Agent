//! A named group describes collaboration within one existing project. No
//! group operation grants a project role or dispatches, reviews or runs work.
use super::*;
use rusqlite::Transaction;
mod schema;
pub(in crate::store) use schema::initialize_groups;

mod read;
mod write;

const UNGROUPED: &str = "ungrouped";

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Assignment {
    agent_id: String,
    identity: String,
    appointment: String,
}

#[derive(Serialize)]
struct Member {
    #[serde(flatten)]
    assignment: Assignment,
    mode: &'static str,
    role: String,
    display_name: String,
    groups: BTreeSet<String>,
}

struct Group {
    id: String,
    name: String,
    version: i64,
    contact: Option<String>,
    archived: bool,
    members: BTreeMap<String, i64>,
    orders: usize,
    blocked: usize,
    decisions: usize,
}

struct View {
    project: String,
    uid: String,
    status: String,
    board_version: u64,
    version: i64,
    roster: BTreeMap<String, Member>,
    groups: BTreeMap<String, Group>,
    orders: Vec<Value>,
}

impl View {
    fn group(&self, id: &str) -> Result<&Group> {
        self.groups
            .get(id)
            .ok_or_else(|| Error::NotFound("group_not_found".into()))
    }

    fn order(&self, id: &str) -> Result<&Value> {
        self.orders
            .iter()
            .find(|o| o["order_id"] == id)
            .ok_or_else(|| Error::NotFound("unknown_work_order".into()))
    }
}

// Every link and every replay must name the live project instance. The
// request cannot supply a sender, authority, member name, or event body.
fn context(db: &Connection, req: &Value) -> Result<(ProjectRecord, String)> {
    let action = field(req, "action")?;
    let keys: &[&str] = match action {
        "groups.list" => &["order_id"],
        "groups.detail" => &["group_id"],
        "groups.preview" => &["version", "plan"],
        "groups.apply" => &["version", "plan", "review_id", "request_id"],
        "groups.receipt" => &["request_id"],
        _ => return invalid("invalid_group_action"),
    };
    if req.as_object().is_none_or(|m| {
        m.iter().any(|(k, v)| {
            v.is_null()
                || !(matches!(k.as_str(), "action" | "project" | "instance")
                    || keys.contains(&k.as_str()))
        })
    }) {
        return invalid("invalid_group_request");
    }
    let name = field(req, "project")?;
    validate_project_name(name)?;
    let project = Store::query_project(db, name)?
        .filter(|p| p.status != "deleted")
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let uid = knowledge::uid(db, name)?;
    if field(req, "instance")? != uid {
        return conflict("stale_project_instance");
    }
    Ok((project, uid))
}

/// Shared by local projections. A link cannot invoke a write or query a receipt.
pub(super) fn query(db: &Connection, req: &Value) -> Result<Value> {
    let (project, uid) = context(db, req)?;
    let view = View::load(db, project, uid)?;
    match field(req, "action")? {
        "groups.list" => view.list(
            req.get("order_id")
                .map(|_| field(req, "order_id"))
                .transpose()?,
        ),
        "groups.detail" => view.detail(db, field(req, "group_id")?),
        _ => invalid("invalid_group_query"),
    }
}

/// Read-only preview of a group write plan without opening a nested transaction.
pub(super) fn preview(db: &Connection, req: &Value) -> Result<Value> {
    if field(req, "action")? != "groups.preview" {
        return invalid("invalid_group_action");
    }
    let (project, uid) = context(db, req)?;
    View::load(db, project, uid)?
        .change(db, req)
        .map(|o| o.value)
}

pub(super) fn handle(db: &Transaction<'_>, req: &Value) -> Result<ControlOutcome> {
    let action = field(req, "action")?;
    if matches!(action, "groups.list" | "groups.detail") {
        return query(db, req).map(ControlOutcome::plain);
    }
    let (project, uid) = context(db, req)?;
    if matches!(action, "groups.apply" | "groups.receipt") {
        let id = field(req, "request_id")?;
        validate_request_id(id)?;
        let receipt: Option<(String, String)> = db
            .query_row(
                "SELECT digest,reply FROM work_group_receipts WHERE uid=? AND request_id=?",
                params![uid, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((digest, raw)) = receipt {
            if action == "groups.apply" {
                check_request_match(&digest, &sha256_hex(&req.to_string()))?;
            }
            return Ok(ControlOutcome::plain(stored_json(raw)?));
        }
        if action == "groups.receipt" {
            return not_found("group_receipt_not_found");
        }
    }
    View::load(db, project, uid)?.change(db, req)
}
