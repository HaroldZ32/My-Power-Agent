//! Read-only projection for a local operator. Project membership, order
//! ownership, and actually running a job are three distinct relationships.
use super::*;
use std::cmp::Reverse;
mod appointments;
mod edit;
mod history;
pub(super) use appointments::on_demand_appointment;
pub(super) use edit::check_appointment;
pub(super) use history::Assignment;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    action: String,
    project: Option<String>,
    instance: Option<String>,
    agent_id: Option<String>,
    identity: Option<String>,
    role: Option<String>,
    load: Option<String>,
    q: Option<String>,
    section: Option<String>,
    state: Option<String>,
    from_ms: Option<i64>,
    until_ms: Option<i64>,
    cursor: Option<String>,
    limit: Option<usize>,
}

impl Query {
    fn parse(req: &Value) -> Result<Self> {
        let q: Self = serde_json::from_value(req.clone())
            .map_err(|_| Error::Request("invalid_people_query".into()))?;
        let directory = q.action == "people.list";
        if req
            .as_object()
            .is_none_or(|o| o.values().any(Value::is_null))
            || q.project.is_some() != q.instance.is_some()
            || q.q
                .as_ref()
                .is_some_and(|s| s.len() > 256 || s.chars().any(char::is_control))
            || q.limit.is_some_and(|n| !(1..=50).contains(&n))
            || q.from_ms.is_some_and(|t| t < 0)
            || q.until_ms.is_some_and(|t| t < q.from_ms.unwrap_or(0))
            || q.cursor.as_ref().is_some_and(|s| s.len() > 128)
            || q.role
                .as_ref()
                .is_some_and(|s| s.trim().is_empty() || s.len() > 128)
            || !matches!(
                q.load.as_deref(),
                None | Some(
                    "idle" | "assigned" | "active" | "queued" | "waiting" | "review" | "failed"
                )
            )
            || !matches!(
                q.section.as_deref(),
                None | Some("summary" | "orders" | "runs" | "appointments" | "configuration")
            )
            || directory
                && (q.section.is_some()
                    || q.agent_id.is_some()
                    || q.identity.is_some()
                    || q.state.is_some()
                    || q.from_ms.is_some()
                    || q.until_ms.is_some())
            || !directory
                && (q.role.is_some()
                    || q.load.is_some()
                    || q.identity.is_none()
                    || q.agent_id.is_none())
        {
            return invalid("invalid_people_query");
        }
        if let Some(project) = &q.project {
            validate_project_name(project)?;
        }
        if let Some(id) = &q.agent_id {
            validate_ai_agent_id(id)?;
        }
        Ok(q)
    }

    fn contains(&self, fields: &[&str]) -> bool {
        let Some(q) = &self.q else {
            return true;
        };
        let q = q.trim().to_lowercase();
        fields.iter().any(|v| v.to_lowercase().contains(&q))
    }

    fn matches(&self, state: &str, time: i64) -> bool {
        self.state.as_ref().is_none_or(|s| s == state)
            && self.from_ms.is_none_or(|start| time >= start)
            && self.until_ms.is_none_or(|end| time <= end)
    }
}

fn closed_order(state: &str) -> bool {
    matches!(state, "ACCEPTED" | "CANCELLED")
}

impl Board {
    // Resolve each number once per read, even when a person's workspace
    // includes orders from multiple projects and past participants.
    pub(super) fn verify_stored_owners<'a>(
        db: &Connection,
        boards: impl Iterator<Item = &'a mut Board>,
    ) -> Result<()> {
        let boards: Vec<_> = boards.collect();
        let owners: BTreeSet<_> = boards
            .iter()
            .flat_map(|b| b.orders.iter().map(|o| &o.owner))
            .collect();
        if owners.is_empty() {
            return Ok(());
        }
        let mut st = db.prepare_cached(
            "SELECT agent,identity FROM person_profiles WHERE agent IN (SELECT value FROM json_each(?))",
        )?;
        let identities = st
            .query_map([json!(owners).to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<String, String>>>()?;
        for board in boards {
            board.verify_owners(|id| identities.get(id).map(String::as_str));
        }
        Ok(())
    }

    pub(super) fn verify_owners<'a>(&mut self, identity: impl Fn(&str) -> Option<&'a str>) {
        for i in 0..self.orders.len() {
            let order = &self.orders[i];
            self.orders[i].owner_verified =
                identity(&order.owner).is_some_and(|current| self.owner_verified(order, current));
        }
    }

    // Both work and people views compare the recorded owner with the
    // profile for that number. Only a live root follows the current leader
    // when the old board contains no record of the assignment.
    pub(super) fn owner_verified(&self, order: &Order, identity: &str) -> bool {
        match self.owner_identity(order) {
            Some(recorded) => recorded == identity,
            None => {
                !closed_order(&order.state)
                    && order.parent.is_none()
                    && self.seats.contains_key(&order.owner)
                    && self.leader(&order.owner)
            }
        }
    }
}

// The order list sorts open work before closed work. A previously read order
// can move past the cursor, or the anchor itself can move past unread orders.
// Bind the closed partition to the cursor while allowing new open work at the top.
fn page(
    req: &Value,
    q: &Query,
    mut rows: Vec<Value>,
    key: &str,
) -> Result<(Vec<Value>, Option<String>)> {
    let mut filters = req.clone();
    filters.as_object_mut().unwrap().remove("cursor");
    let mut scope = Sha256::new();
    scope.update(filters.to_string());
    if key == "order_id" {
        for row in rows
            .iter()
            .rev()
            .take_while(|row| row["state"].as_str().is_some_and(closed_order))
        {
            scope.update(json!([row["instance"], row[key]]).to_string());
        }
    }
    let digest = hex::encode(scope.finalize());
    let token =
        |item: &Value| sha256_hex(&json!([digest, item["instance"], item[key]]).to_string());
    if let Some(cursor) = &q.cursor {
        let index = rows
            .iter()
            .position(|row| &token(row) == cursor)
            .ok_or_else(|| Error::Conflict("stale_people_cursor".into()))?;
        rows.drain(..=index);
    }
    let limit = q.limit.unwrap_or(24);
    let next = (rows.len() > limit).then(|| token(&rows[limit - 1]));
    rows.truncate(limit);
    Ok((rows, next))
}

#[derive(Default, Serialize)]
struct Counts {
    queued: usize,
    active: usize,
    waiting: usize,
    review: usize,
    failed: usize,
    accepted: usize,
    cancelled: usize,
}

impl Counts {
    fn add(&mut self, phase: &str) {
        match phase {
            "queued" => self.queued += 1,
            "running" | "starting" | "finishing" => self.active += 1,
            "leader_review" | "user_review" => self.review += 1,
            "failed" => self.failed += 1,
            "accepted" => self.accepted += 1,
            "cancelled" => self.cancelled += 1,
            _ => self.waiting += 1,
        }
    }
    fn matches(&self, load: Option<&str>, assigned: bool) -> bool {
        match load {
            Some("idle") => {
                !assigned
                    && self.active + self.queued + self.waiting + self.review + self.failed == 0
            }
            Some("assigned") => assigned,
            Some("active") => self.active > 0,
            Some("queued") => self.queued > 0,
            Some("waiting") => self.waiting > 0,
            Some("review") => self.review > 0,
            Some("failed") => self.failed > 0,
            _ => true,
        }
    }
}

#[derive(Default, Serialize)]
struct Person {
    id: String,
    identity: String,
    display_name: String,
    revision: i64,
    appointments: Vec<Value>,
    counts: Counts,
    current: Option<Value>,
    #[serde(skip)]
    current_priority: u8,
    #[serde(skip)]
    worked: bool,
    #[serde(skip)]
    projects: BTreeMap<String, String>,
}

fn profiles(db: &Connection, q: &Query) -> Result<BTreeMap<String, Person>> {
    let mut people = BTreeMap::new();
    let mut query = db.prepare("SELECT agent,identity,display_name,revision FROM person_profiles WHERE ?1 IS NULL OR agent=?1")?;
    let mut rows = query.query([&q.agent_id])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let identity: String = row.get(1)?;
        if q.identity.as_ref().is_some_and(|v| v != &identity) {
            return conflict("stale_person_identity");
        }
        people.insert(
            id.clone(),
            Person {
                id,
                identity,
                display_name: row.get(2)?,
                revision: row.get(3)?,
                ..Person::default()
            },
        );
    }
    if q.agent_id.is_some() && people.is_empty() {
        return not_found("agent_not_found");
    }
    Ok(people)
}

struct Item {
    closed: bool,
    created: i64,
    sequence: u64,
    row: Value,
}

// One pass per board, independent of the number of people in the directory.
// Closed records with no current identity proof require a matching Run claim.
fn collect(
    db: &Connection,
    q: &Query,
    people: &mut BTreeMap<String, Person>,
    projects: &[appointments::Project],
) -> Result<Vec<Value>> {
    let claims = match (&q.agent_id, &q.identity) {
        (Some(id), Some(identity)) => history::claims(db, id, identity, q.instance.as_deref())?,
        _ => BTreeMap::new(),
    };
    // The person filter may omit the owner of a blocking dependency.
    // Verify all possible next actors once for this snapshot.
    let profiles = secretary::overview_people(db)?;
    let mut rows = vec![];
    for p in projects {
        let board = &p.board;
        if board.orders.is_empty() {
            continue;
        }
        let activity = secretary::Activity::current(db, &p.project, board)?;
        for (o, stage) in secretary::order_activity(board, &activity, &p.status, &profiles) {
            let closed = closed_order(&o.state);
            let claimed = claims.get(&(p.instance.clone(), o.id.clone()));
            let target = q.agent_id.as_ref().unwrap_or(&o.owner);
            let Some(person) = people.get_mut(target) else {
                continue;
            };
            let owner = o.owned_by(target);
            if !owner && claimed.is_none() && !history::participated(board, o, &person.identity) {
                continue;
            }
            person.worked = true;
            if q.agent_id.is_some() {
                person
                    .projects
                    .insert(p.project.clone(), p.instance.clone());
            }
            let phase = stage.phase;
            let (created, sequence, last) = history::order_key(board, o);
            let updated = last.max(claimed.copied().unwrap_or_default());
            if owner {
                person.counts.add(phase);
            }
            let priority = match phase {
                "running" | "starting" | "finishing" => 4,
                "failed" | "waiting" => 3,
                "leader_review" | "user_review" => 2,
                _ => 1,
            };
            let current = owner && !closed && priority > person.current_priority;
            if q.agent_id.is_none() && !current {
                continue;
            }
            let item = json!({"project":p.project,"instance":p.instance,"order_id":o.id,
                "parent":o.parent,"outcome":o.outcome,"state":o.state,"phase":phase,"owner":o.owner,
                "relation":if owner{"owner"}else{"participant"},"blockers":stage.blockers,"next":stage.next,"actor":stage.actor,"decision":stage.decision,"attention":stage.attention,
                "updated_ms":(updated>0).then_some(updated),"version":o.version,
                "milestones":history::milestones(board,o)});
            if current {
                person.current_priority = priority;
                person.current = Some(item.clone());
            }
            if q.agent_id.is_some()
                && q.matches(&o.state, updated)
                && q.contains(&[&o.id, &o.outcome, &p.project])
            {
                rows.push(Item {
                    closed,
                    created,
                    sequence,
                    row: item,
                });
            }
        }
    }
    rows.sort_by(|a, b| {
        let key = |i: &Item| (i.closed, Reverse(i.created), Reverse(i.sequence));
        key(a)
            .cmp(&key(b))
            .then_with(|| a.row["instance"].as_str().cmp(&b.row["instance"].as_str()))
            .then_with(|| a.row["order_id"].as_str().cmp(&b.row["order_id"].as_str()))
    });
    Ok(rows.into_iter().map(|i| i.row).collect())
}

fn directory(q: &Query, people: BTreeMap<String, Person>) -> Vec<Value> {
    let mut rows = people
        .into_values()
        .filter(|p| {
            let assigned = !p.appointments.is_empty();
            let name = match q.q.as_deref().and_then(|s| s.trim().strip_prefix('#')) {
                Some(id) => p.id == id,
                None => q.contains(&[&p.id, &p.display_name]),
            };
            name && (q.instance.is_none() || assigned)
                && p.counts.matches(q.load.as_deref(), assigned)
                && q.role
                    .as_ref()
                    .is_none_or(|role| p.appointments.iter().any(|a| a["role"] == *role))
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|p| p.id.parse::<u64>().unwrap_or(u64::MAX));
    rows.into_iter().map(|p| json!(p)).collect()
}

pub(super) fn query(db: &Connection, req: &Value) -> Result<Value> {
    query_filtered(db, req, |_| true)
}

// Filter the secretary's local references before pagination, without
// changing the counts, membership checks or the public workspace schema.
pub(super) fn query_filtered(
    db: &Connection,
    req: &Value,
    include: impl Fn(&Value) -> bool,
) -> Result<Value> {
    let q = Query::parse(req)?;
    let observed = now_ms();
    let mut people = profiles(db, &q)?;
    let mut projects = appointments::projects(db, &q)?;
    appointments::load(db, &q, &mut projects, &mut people)?;
    if q.agent_id.is_some() {
        Board::verify_stored_owners(db, projects.iter_mut().map(|p| &mut p.board))?;
    } else {
        for p in &mut projects {
            p.board
                .verify_owners(|id| people.get(id).map(|p| p.identity.as_str()));
        }
    }
    for project in &mut projects {
        project.board.hydrate_inputs(db, &project.project)?;
    }
    let mut orders = collect(db, &q, &mut people, &projects)?;
    orders.retain(include);
    let mut result = json!({"capabilities":["people.workspace.v1"],"observed_ms":observed});
    let (items, next) = if let Some(id) = &q.agent_id {
        let mut person = people
            .remove(id)
            .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
        let reports = history::reports(db, &q)?;
        if q.instance.is_some()
            && person.appointments.is_empty()
            && !person.worked
            && reports.is_empty()
        {
            return not_found("person_not_in_project");
        }
        for item in person.appointments.iter().chain(&reports) {
            if let (Some(project), Some(instance)) = (
                item["project"].as_str().filter(|v| !v.is_empty()),
                item["instance"].as_str(),
            ) {
                person
                    .projects
                    .insert(project.to_owned(), instance.to_owned());
            }
        }
        result["projects"] = Value::Array(
            person
                .projects
                .iter()
                .map(|(project, instance)| json!({"project":project,"instance":instance}))
                .collect(),
        );
        result["person"] = json!({"id":id,"identity":person.identity,"revision":person.revision,"display_name":person.display_name});
        result["counts"] = json!(person.counts);
        result["appointments"] = json!(person.appointments);
        result["current"] = json!(person.current);
        result["reports"] = json!(reports);
        match q.section.as_deref() {
            Some("runs") => history::runs(db, &q, req)?,
            Some("configuration" | "appointments") => (vec![], None),
            _ => page(req, &q, orders, "order_id")?,
        }
    } else {
        result["projects"] = Value::Array(
            projects
                .iter()
                .map(|p| json!({"project":p.project,"instance":p.instance}))
                .collect(),
        );
        let rows = directory(&q, people);
        result["total"] = json!(rows.len());
        page(req, &q, rows, "identity")?
    };
    result["items"] = Value::Array(items);
    result["next_cursor"] = json!(next);
    Ok(result)
}
