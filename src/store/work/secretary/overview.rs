//! Read-only local projections. Every link is resolved against the original
//! project instance. This module has no write, model, or notification path.
use super::*;
mod records;
mod stages;
use stages::Progress;
pub(in crate::store::work) use stages::{order_activity, People};

const LIMIT: usize = 32;
const MAX_LIMIT: usize = 64;

struct Page<'a> {
    req: &'a Value,
    after: &'a str,
    context: String,
    limit: usize,
    needle: String,
    last: String,
    items: Vec<Value>,
    more: bool,
}

impl<'a> Page<'a> {
    fn new(req: &'a Value) -> Result<Self> {
        let view = field(req, "view")?;
        let allowed: &[&str] = match view {
            "projects" => &["query", "filter"],
            "project" | "decisions" => &[],
            "team" => &["query", "goal"],
            "orders" => &["query", "filter", "goal", "parent", "owner", "identity"],
            "order" => &["order_id"],
            "runs" => &["order_id", "run_id"],
            "meetings" | "deliveries" => &["order_id"],
            "history" => &[],
            _ => return invalid("unknown_work_view"),
        };
        for (k, v) in req.as_object().unwrap() {
            match k.as_str() {
                "action" | "view" | "limit" | "cursor" => (),
                "project" | "instance" if view != "projects" => {
                    field(req, k)?;
                }
                k if allowed.contains(&k)
                    && v.as_str()
                        .is_some_and(|s| !s.contains(char::is_control) && s.len() <= 256) => {}
                _ => return invalid("invalid_work_query"),
            }
        }
        if view == "order" || view == "runs" {
            field(req, "order_id")?;
        }
        if req.get("owner").is_some() != req.get("identity").is_some() {
            return invalid("work_identity_required");
        }
        if let Some(filter) = req["filter"].as_str() {
            let valid = match filter {
                "all" | "attention" | "decisions" => true,
                "goals" | "included" | "blocked" | "queued" | "starting" | "running"
                | "finishing" | "waiting" | "failed" | "draft" | "accepted" | "cancelled"
                | "unverified" | "user_review" | "leader_review" | "active" | "open" => {
                    view == "orders"
                }
                _ => false,
            };
            if !valid {
                return invalid("invalid_work_filter");
            }
        }
        let limit = match req.get("limit") {
            Some(n) => integer(Some(n), 1, MAX_LIMIT as i64, "invalid_work_limit")? as usize,
            None => LIMIT,
        };
        let mut scope = req.clone();
        scope.as_object_mut().unwrap().remove("cursor");
        let context = sha256_hex(&scope.to_string());
        let after = if let Some(cursor) = req.get("cursor") {
            if cursor["context"] != context || cursor.as_object().is_none_or(|m| m.len() != 2) {
                return conflict("work_cursor_expired");
            }
            field(cursor, "after")?
        } else {
            ""
        };
        Ok(Self {
            req,
            after,
            context,
            limit,
            needle: req["query"].as_str().unwrap_or_default().to_lowercase(),
            last: String::new(),
            items: Vec::with_capacity(limit),
            more: false,
        })
    }

    fn matches(&self, text: &str) -> bool {
        self.needle.is_empty() || text.to_lowercase().contains(&self.needle)
    }

    // Callers enumerate immutable keys in ascending order, independent of
    // queue priority. A new item before the boundary cannot shift the page.
    fn push(&mut self, key: &str, row: impl FnOnce() -> Value) -> bool {
        if key <= self.after {
            return true;
        }
        if self.items.len() == self.limit {
            self.more = true;
            return false;
        }
        self.last = key.into();
        self.items.push(row());
        true
    }

    fn finish(self, mut response: Value) -> Value {
        response["view"] = self.req["view"].clone();
        response["observed_ms"] = json!(now_ms());
        response["items"] = Value::Array(self.items);
        if self.more {
            response["cursor"] = json!({"after":self.last,"context":self.context});
        }
        response
    }
}

pub(in crate::store::work) fn people(db: &Connection) -> Result<People> {
    let mut stmt = db.prepare("SELECT agent,display_name,identity FROM person_profiles")?;
    let people = stmt
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<People>>()?;
    Ok(people)
}

// Fetch each board and its activity once for the whole page. The caller has
// already checked the secretary grant for each project instance in this read.
pub(super) fn briefing_cards(
    db: &Connection,
    name: &str,
    uid: &str,
    ids: &BTreeSet<String>,
    profiles: &People,
) -> Result<BTreeMap<String, Value>> {
    let Some(p) = Store::query_project(db, name)? else {
        return Ok(BTreeMap::new());
    };
    if knowledge::uid(db, name)? != uid {
        return Ok(BTreeMap::new());
    }
    let board = Board::load(db, &p)?;
    current_cards(db, &p, &board, ids, profiles)
}

// The caller authorizes the project for its own role. Reuse the same rules
// for deciding who is expected to act, independently of the delivery channel.
pub(in crate::store::work) fn current_cards(
    db: &Connection,
    p: &ProjectRecord,
    board: &Board,
    ids: &BTreeSet<String>,
    profiles: &People,
) -> Result<BTreeMap<String, Value>> {
    let mut result = BTreeMap::new();
    let activity = Activity::load(db, &p.name, board)?;
    let project = stages::Project {
        board,
        activity: &activity,
        profiles,
        status: &p.status,
        updated: p.updated_ms,
    };
    let progress = Progress::new(board);
    for order in board.orders.iter().filter(|o| ids.contains(&o.id)) {
        let mut card = project.card(order, &progress, false);
        if p.status == "aborted" {
            card["phase"] = json!("cancelled");
            card["decision"] = json!(false);
            card["actor"] = json!("");
            card["next"] = json!("none");
        } else if order.state == "WAITING" && order.scope_request["status"] == "pending" {
            let user = order.scope_request["requires_user"] == true;
            card["actor"] = json!(if user { "user" } else { "leader" });
            card["decision"] = json!(user);
            card["next"] = json!("scope_review");
        }
        let actor = match card["actor"].as_str() {
            Some("leader") => board.leader.as_deref(),
            Some(id) if board.seats.contains_key(id) => Some(id),
            _ => None,
        };
        if let Some((name, _)) = actor.and_then(|id| profiles.get(id)) {
            card["actor_name"] = json!(name);
        }
        result.insert(order.id.clone(), card);
    }
    Ok(result)
}

pub(super) fn read(db: &Connection, req: &Value) -> Result<Value> {
    let mut page = Page::new(req)?;
    let view = field(req, "view")?;
    if view == "projects" {
        projects(db, &mut page)?;
        return Ok(page.finish(json!({"scope":"local"})));
    }
    let name = field(req, "project")?;
    let uid = field(req, "instance")?;
    let p = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    // Aborting keeps the project instance and its historical evidence. Both
    // of these views require an exact order ID, checked against this board.
    let historical = p.status == "aborted" && matches!(view, "order" | "runs");
    if !(historical || matches!(p.status.as_str(), "active" | "paused"))
        || knowledge::uid(db, name)? != uid
    {
        return conflict("stale_project_instance");
    }
    let board = Board::load(db, &p)?;
    let mut response =
        json!({"scope":"project","project":name,"instance":uid,"version":board.version});
    if historical {
        response["historical"] = json!(true);
    }
    if let Some(id) = req["order_id"].as_str() {
        board.index(id)?;
    }
    if matches!(view, "runs" | "meetings" | "deliveries" | "history") {
        records::list(db, &mut page, name, uid)?;
        return Ok(page.finish(response));
    }
    let profiles = people(db)?;
    let activity = Activity::load(db, name, &board)?;
    let project = stages::Project {
        board: &board,
        activity: &activity,
        profiles: &profiles,
        status: &p.status,
        updated: p.updated_ms,
    };
    match view {
        "project" => {
            let (pending, latest) = records::statistics(db, name, uid)?;
            response = project.summary(name, uid, pending, latest);
        }
        "order" => {
            let order = &board.orders[board.index(field(req, "order_id")?)?];
            let progress = Progress::new(&board);
            let mut card = project.card(order, &progress, true);
            card["acceptance"] = json!(order.acceptance);
            card["scope"] = json!(order.scope);
            // Execution failures can contain provider diagnostics. Only
            // project-authored notes and known failure categories are public.
            if order.state == "FAILED" {
                card["failure"] = json!(match order.note.as_str() {
                    "run timed out" => "run_timeout",
                    "interrupted; inspect workspace before retry" => "run_interrupted",
                    "host exited before delivery" => "host_exited",
                    "result too long" | "snapshot_result_contains_reserved_fields" =>
                        "invalid_result",
                    "invalid commit" | "commit not found on assigned hub branch" =>
                        "invalid_commit",
                    "missing_work_host_probe" | "incompatible_work_host_protocol" =>
                        "incompatible_host",
                    _ => "run_failed",
                });
            } else if !records::host_diagnostic(db, name, order)? {
                card["note"] = json!(order.note);
            }
            card["evidence"] = json!(order.result);
            card["commit"] = json!(order.commit);
            card["dependencies"] = json!(order.depends_on);
            card["meetings"] = json!(order.meeting_waits);
            card["staffing"] = json!(order.staffing_waits);
            card["artifact_id"] = json!(order.artifact_id);
            if let Some(integration) = &order.integration {
                card["revision"] = integration["promoted_revision"].clone();
            }
            response["order"] = card;
        }
        "team" => {
            response["staffing_available"] = json!(staffing::available(&p));
            project.team(&mut page)?;
        }
        "orders" | "decisions" => {
            if view == "decisions" {
                records::decisions(db, &mut page, uid)?;
            }
            if !page.more {
                project.orders(&mut page)?;
            }
        }
        _ => return invalid("unknown_work_view"),
    }
    Ok(page.finish(response))
}

// Never ask the director for every inbox. Read the resident seats, profiles
// and live runs once, then decode only one matching board at a time.
fn projects(db: &Connection, page: &mut Page<'_>) -> Result<()> {
    let profiles = people(db)?;
    let mut residents = BTreeMap::<String, BTreeMap<String, Seat>>::new();
    let mut seats = db.prepare(
        "SELECT project_name,agent_id,harness FROM project_members WHERE project_name>?",
    )?;
    let mut rows = seats.query([page.after])?;
    while let Some(row) = rows.next()? {
        residents
            .entry(row.get(0)?)
            .or_default()
            .insert(row.get(1)?, Seat::native(&row.get::<_, String>(2)?, None));
    }
    let mut activity = Activity::all_runs(db)?;
    let mut evidence = availability::Evidence::load(db, None)?;
    let mut stmt = db.prepare(records::PROJECTS)?;
    let mut rows = stmt.query([page.after])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        if !page.matches(&name) {
            continue;
        }
        let uid: String = row.get(1)?;
        let status: String = row.get(2)?;
        let updated: i64 = row.get(3)?;
        let mut board: Board = row
            .get::<_, Option<String>>(4)?
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        let head: Option<String> = row.get(5)?;
        if !board.enabled {
            board.leader = row.get(6)?;
            board.seats = residents.remove(&name).unwrap_or_default();
        } else {
            for (agent, seat) in &board.seats {
                if let Some(error) = evidence.error(seat, head.is_some()) {
                    board.runtime_errors.insert(agent.clone(), error.into());
                }
            }
        }
        if !board.orders.is_empty() {
            board.hydrate_orders(db, &name, head.as_deref())?;
            board.verify_owners(|id| profiles.get(id).map(|(_, identity)| identity.as_str()));
        }
        activity.scope = name.clone();
        activity.execution = if board.automatic || row.get::<_, bool>(7)? {
            grants::Gate::load(db, &name, &board)?
        } else {
            grants::Gate::Off
        };
        let project = stages::Project {
            board: &board,
            activity: &activity,
            profiles: &profiles,
            status: &status,
            updated,
        };
        let summary = project.summary(&name, &uid, row.get::<_, u32>(8)? as usize, row.get(9)?);
        match page.req["filter"].as_str() {
            Some("decisions") if summary["decisions"] == 0 => continue,
            Some("attention") if summary["attention"] == 0 => continue,
            _ => (),
        }
        if !page.push(&name, || summary) {
            break;
        }
    }
    Ok(())
}

#[test]
fn overview_batches_the_project_list_without_per_project_inbox_queries() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let mut store = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
    for n in 0..70 {
        store
            .execute_control(ControlCommand::CreateProject {
                name: format!("proj-{n:03}"),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
    }
    let statements = Arc::new(AtomicUsize::new(0));
    let counter = statements.clone();
    store
        .db
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |_: TraceEvent<'_>| {
                counter.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .unwrap();
    let query_count = |limit: usize| {
        statements.store(0, Ordering::Relaxed);
        let value = read(&store.db, &json!({"view":"projects","limit":limit})).unwrap();
        assert_eq!(value["items"].as_array().unwrap().len(), limit);
        assert!(value["cursor"].is_object());
        statements.load(Ordering::Relaxed)
    };
    let single = query_count(1);
    let full = query_count(MAX_LIMIT);
    eprintln!("70 resident projects, statements for one row = {single}, for 64 = {full}");
    assert_eq!(single, full);
    assert!(full <= 8);
}
