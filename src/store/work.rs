//! Durable, opt-in work orders. All decisions run on the mailbox actor.
//! The caller identity is supplied by the transport, never taken from JSON.
use super::*;
mod director;

#[derive(Debug, Clone)]
pub enum WorkCommand {
    CheckResident {
        agent: String,
        project: String,
    },
    Director {
        request: Value,
        generated: Option<Value>,
        device: Option<String>,
    },

    User {
        project: String,
        request: Value,
    },
    Next,
    Stage {
        run: String,
        result: Value,
    },
    Finish {
        run: String,
    },
    Recover,
    Active {
        run: String,
    },
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Board {
    #[serde(default)]
    priority: i64,
    version: u64,
    automatic: bool,
    enabled: bool,
    leader: Option<String>,
    seats: BTreeMap<String, Seat>,
    orders: Vec<Order>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Seat {
    harness: String,
    model: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Order {
    id: String,
    issuer: String,
    owner: String,
    parent: Option<String>,
    outcome: String,
    scope: String,
    acceptance: String,
    depends_on: Vec<String>,
    hold: bool,
    approval: bool,
    state: String,
    note: String,
    result: Option<String>,
    commit: Option<String>,
    version: u64,
    run: Option<String>,
    #[serde(default)]
    pending: bool,
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    director::initialize(db)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS work_boards(
            project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,
            body TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS work_log(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
            actor TEXT NOT NULL, request_id TEXT NOT NULL, request TEXT NOT NULL,
            response TEXT NOT NULL, created_ms INTEGER NOT NULL,
            UNIQUE(project,actor,request_id));
         CREATE TABLE IF NOT EXISTS work_runs(
            id TEXT PRIMARY KEY, project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
            owner TEXT NOT NULL, order_id TEXT NOT NULL, started_ms INTEGER NOT NULL,
            result TEXT, ended_ms INTEGER);
         CREATE UNIQUE INDEX IF NOT EXISTS work_active ON work_runs(owner) WHERE ended_ms IS NULL;
         CREATE INDEX IF NOT EXISTS work_history ON work_log(project,seq);
         CREATE INDEX IF NOT EXISTS work_rotation ON work_runs(owner,project,started_ms);",
    )
}

fn field<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 4096 && !v.contains('\0'))
        .ok_or_else(|| Error::Request(format!("invalid_{k}")))
}
fn flag(r: &Value, k: &str) -> Result<bool> {
    match r.get(k) {
        None => Ok(false),
        Some(Value::Bool(v)) => Ok(*v),
        _ => invalid("invalid_flag"),
    }
}
fn decode<T: serde::de::DeserializeOwned>(text: String) -> Result<T> {
    serde_json::from_str(&text).map_err(|_| Error::Request("invalid_work_record".into()))
}

impl Board {
    pub(super) fn load(db: &Connection, project: &ProjectRecord) -> Result<Self> {
        let mut board: Self = db
            .query_row(
                "SELECT body FROM work_boards WHERE project=?",
                [&project.name],
                |r| r.get(0),
            )
            .optional()?
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        if !board.enabled {
            board.leader = project.leader_id.clone();
            board.seats = project
                .members
                .iter()
                .map(|m| {
                    (
                        m.agent_id.clone(),
                        Seat {
                            harness: m.harness.clone(),
                            model: m.model.clone(),
                        },
                    )
                })
                .collect();
        }
        for o in &mut board.orders {
            if o.parent.is_none() && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
                o.owner = board.leader.clone().unwrap_or_default();
            }
        }
        Ok(board)
    }

    pub(super) fn on_status(db: &Connection, p: &ProjectRecord) -> Result<()> {
        let mut board = Self::load(db, p)?;
        if board.orders.is_empty() && !board.enabled {
            return Ok(());
        }
        if matches!(p.status.as_str(), "aborted" | "deleted") {
            board.automatic = false;
            for order in &mut board.orders {
                if order.run.is_none() && !matches!(order.state.as_str(), "ACCEPTED" | "CANCELLED")
                {
                    order.state = "CANCELLED".into();
                    order.version += 1;
                }
            }
        }
        board.version += 1;
        board.save(db, &p.name)
    }

    fn save(&self, db: &Connection, project: &str) -> Result<()> {
        db.execute("INSERT INTO work_boards VALUES(?,?) ON CONFLICT(project) DO UPDATE SET body=excluded.body",
            params![project,json!(self).to_string()])?;
        Ok(())
    }

    fn index(&self, id: &str) -> Result<usize> {
        self.orders
            .iter()
            .position(|o| o.id == id)
            .ok_or_else(|| Error::NotFound("unknown_work_order".into()))
    }
    fn leader(&self, actor: &str) -> bool {
        self.leader.as_deref() == Some(actor)
    }
    fn blockers(&self, o: &Order, project: &ProjectRecord) -> Vec<String> {
        let mut b = vec![];
        if project.status != "active" {
            b.push(format!("project_{}", project.status));
        }
        if self.leader.is_none() {
            b.push("missing_leader".into());
        }
        if !self.seats.contains_key(&o.owner) || (o.parent.is_some() && self.leader(&o.owner)) {
            b.push("invalid_owner".into());
        }
        if o.parent.as_deref().is_some_and(|pid| {
            self.orders
                .iter()
                .any(|root| root.id == pid && (root.hold || root.approval || root.state == "DRAFT"))
        }) {
            b.push("parent_locked".into());
        }
        if o.hold {
            b.push("manual".into());
        }
        if o.approval {
            b.push("approval".into());
        }
        for id in &o.depends_on {
            if !self
                .orders
                .iter()
                .any(|d| &d.id == id && d.state == "ACCEPTED")
            {
                b.push(format!("dependency:{id}"));
            }
        }
        b
    }
    // Resident Captains need a hint only when something becomes actionable.
    // The hint carries no task or authority. The recipient must read the board.
    fn resident_targets(&self, p: &ProjectRecord) -> BTreeMap<String, String> {
        let mut targets = BTreeMap::new();
        if self.enabled || p.status != "active" {
            return targets;
        }
        for o in &self.orders {
            if o.state == "READY" && self.blockers(o, p).is_empty() {
                targets.insert(o.id.clone(), o.owner.clone());
            } else if o.parent.is_some()
                && matches!(o.state.as_str(), "WAITING" | "SUBMITTED" | "FAILED")
            {
                if let Some(leader) = &self.leader {
                    targets.insert(o.id.clone(), leader.clone());
                }
            }
        }
        targets
    }

    fn notify(
        &self,
        p: &ProjectRecord,
        before: BTreeMap<String, String>,
        result: Value,
    ) -> ControlOutcome {
        let mut out = changed(&p.name, result);
        let targets: BTreeSet<_> = self
            .resident_targets(p)
            .into_iter()
            .filter(|(id, owner)| before.get(id) != Some(owner))
            .map(|(_, owner)| owner)
            .collect();
        for id in targets {
            out.events.push(StoreEvent {
                project_name: p.name.clone(),
                agent_id: Some(id),
                kind: "work_inbox".into(),
                payload: json!({}),
            });
        }
        out
    }

    fn user_view(&self, db: &Connection, p: &ProjectRecord) -> Result<Value> {
        let mut view = self.view(p, "0");
        let mut stmt=db.prepare("SELECT id,order_id,owner,started_ms,result IS NOT NULL FROM work_runs WHERE project=? AND ended_ms IS NULL")?;
        let runs = stmt
            .query_map([&p.name], |r| {
                Ok(json!({
                    "id":r.get::<_,String>(0)?,"order_id":r.get::<_,String>(1)?,
                    "owner":r.get::<_,String>(2)?,"started_ms":r.get::<_,i64>(3)?,
                    "closing":r.get::<_,bool>(4)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        view["active_runs"] = json!(runs);
        Ok(view)
    }
    pub(super) fn view(&self, p: &ProjectRecord, actor: &str) -> Value {
        let all = actor == "0" || self.leader(actor);
        let orders: Vec<_> = self
            .orders
            .iter()
            .filter(|o| all || o.owner == actor)
            .map(|o| {
                let mut value = json!(o);
                let blockers = if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED" | "SUBMITTED")
                {
                    vec![]
                } else {
                    self.blockers(o, p)
                };
                if !blockers.is_empty() && o.state == "READY" {
                    value["state"] = json!("LOCKED");
                }
                value["blockers"] = json!(blockers);
                value
            })
            .collect();
        json!({"project":p.name,"status":p.status,"priority":self.priority,"version":self.version,"enabled":self.enabled,"automatic":self.automatic,
               "leader":self.leader,"seats":self.seats,"orders":orders})
    }

    fn create(&mut self, actor: &str, r: &Value) -> Result<String> {
        if self.orders.len() >= 1024 {
            return conflict("work_queue_full");
        }
        let leader = self
            .leader
            .clone()
            .ok_or_else(|| Error::Conflict("missing_leader".into()))?;
        let (owner, parent) = if r.get("parent").is_some() {
            if actor != leader {
                return invalid("only_leader_can_delegate");
            }
            let pid = field(r, "parent")?;
            let root = &self.orders[self.index(pid)?];
            if root.parent.is_some()
                || !matches!(root.state.as_str(), "RUNNING" | "WAITING" | "READY")
            {
                return conflict("inactive_parent");
            }
            let owner = field(r, "owner")?;
            if owner == leader || !self.seats.contains_key(owner) {
                return invalid("invalid_member");
            }
            (owner.to_owned(), Some(pid.to_owned()))
        } else {
            if actor != "0" || r.get("owner").is_some() {
                return invalid("only_user_can_issue_goal");
            }
            (leader, None)
        };
        let deps: Vec<String> =
            serde_json::from_value(r.get("depends_on").cloned().unwrap_or(json!([])))
                .map_err(|_| Error::Request("invalid_dependencies".into()))?;
        let mut ancestors = BTreeSet::new();
        for d in &deps {
            let dep = &self.orders[self.index(d)?];
            if dep.state == "CANCELLED" || dep.parent != parent || !ancestors.insert(d.clone()) {
                return invalid("invalid_dependencies");
            }
        }
        // Dependencies are immutable and refer only to earlier creations.
        for _ in 0..self.orders.len() {
            let size = ancestors.len();
            for prev in &self.orders {
                if ancestors.contains(&prev.id) {
                    ancestors.extend(prev.depends_on.iter().cloned());
                }
            }
            if ancestors.len() == size {
                break;
            }
        }
        let scope = field(r, "scope")?;
        if parent.is_some()
            && self.orders.iter().any(|o| {
                o.parent.is_some()
                    && o.scope == scope
                    && !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED")
                    && !ancestors.contains(&o.id)
            })
        {
            return conflict("unordered_task_scope");
        }
        let id = format!("WO-{}", mint_random_hex(10)?);
        self.orders.push(Order {
            id: id.clone(),
            owner,
            parent,
            issuer: actor.into(),
            scope: scope.into(),
            outcome: field(r, "outcome")?.into(),
            acceptance: field(r, "acceptance")?.into(),
            depends_on: deps,
            hold: flag(r, "hold")?,
            approval: flag(r, "approval")?,
            state: if flag(r, "draft")? { "DRAFT" } else { "READY" }.into(),
            note: String::new(),
            result: None,
            commit: None,
            version: 1,
            run: None,
            pending: false,
        });
        Ok(id)
    }
    // Reopen only the changed delivery and its downstream dependents.
    // Historical submissions remain in work_log, including after rework.
    fn revise(&mut self, index: usize, r: &Value) -> Result<Value> {
        let target = &self.orders[index];
        let id = target.id.clone();
        let mut affected = BTreeSet::from([id.clone()]);
        if target.state == "CANCELLED" {
            return conflict("closed_work_order");
        }
        while let Some(o) = self.orders.iter().find(|o| {
            o.state != "CANCELLED"
                && !affected.contains(&o.id)
                && o.depends_on.iter().any(|d| affected.contains(d))
        }) {
            affected.insert(o.id.clone());
        }
        if let Some(parent) = &target.parent {
            let root = &self.orders[self.index(parent)?];
            if matches!(root.state.as_str(), "SUBMITTED" | "ACCEPTED" | "CANCELLED") {
                return conflict("inactive_parent");
            }
        }
        if self.orders.iter().any(|o| {
            (affected.contains(&o.id) || o.parent.as_ref().is_some_and(|p| affected.contains(p)))
                && o.state == "RUNNING"
        }) {
            return conflict("active_work_run");
        }
        let target = &mut self.orders[index];
        target.outcome = field(r, "outcome")?.into();
        target.acceptance = field(r, "acceptance")?.into();
        for o in &mut self.orders {
            if affected.contains(&o.id) {
                if o.state != "DRAFT" {
                    o.state = "READY".into();
                }
                o.result = None;
                o.commit = None;
                o.note.clear();
                o.version += 1;
            }
        }
        Ok(json!({"id":id,"affected":affected}))
    }

    fn wake_parent(&mut self, parent: &str) {
        if let Some(o) = self
            .orders
            .iter_mut()
            .find(|o| o.id == parent && matches!(o.state.as_str(), "WAITING" | "RUNNING"))
        {
            if o.state == "RUNNING" {
                o.pending = true;
            } else {
                o.state = "READY".into();
            }
            o.version += 1;
        }
    }

    fn apply(&mut self, p: &ProjectRecord, actor: &str, r: &Value) -> Result<Value> {
        let op = field(r, "action")?;
        let user = actor == "0";
        if p.status != "active" && !(op == "leave" && user && p.status == "aborted") {
            return conflict("project_not_active");
        }
        if !user && !self.seats.contains_key(actor) {
            return invalid("agent_not_in_project");
        }
        if user {
            match op {
                "enable" => {
                    if !p.members.is_empty()
                        || self.enabled
                        || self.orders.iter().any(|o| o.state == "RUNNING")
                    {
                        return conflict("requires_idle_project_without_residents");
                    }
                    self.enabled = true;
                    return Ok(json!({}));
                }
                "join" | "leave" | "leader" if self.enabled => {
                    let id = field(r, "agent")?;
                    validate_ai_agent_id(id)?;
                    if self.orders.iter().any(|o| o.run.is_some()) {
                        return conflict("active_work_run");
                    }
                    if op == "join" {
                        let harness = field(r, "harness")?;
                        crate::orchestrator::HarnessKind::parse(harness).map_err(Error::Request)?;
                        self.seats.insert(
                            id.into(),
                            Seat {
                                harness: harness.into(),
                                model: r["model"].as_str().map(String::from),
                            },
                        );
                    } else if !self.seats.contains_key(id) {
                        return invalid("agent_not_in_project");
                    } else if op == "leave" {
                        if self.leader(id) {
                            if p.status != "aborted" {
                                return conflict("transfer_leadership_first");
                            }
                            self.leader = None;
                        }
                        self.seats.remove(id);
                    } else {
                        self.leader = Some(id.into());
                        for o in &mut self.orders {
                            if o.parent.is_none()
                                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                            {
                                o.owner = id.into();
                                o.version += 1;
                            }
                        }
                    }
                    return Ok(json!({}));
                }
                "priority" if self.enabled => {
                    self.priority = integer(r.get("priority"), 0, 100, "invalid_priority")?;
                    return Ok(json!({}));
                }
                "automatic" if self.enabled => {
                    self.automatic = r["on"]
                        .as_bool()
                        .ok_or_else(|| Error::Request("invalid_flag".into()))?;
                    return Ok(json!({}));
                }
                _ => {}
            }
        }
        if op == "create" {
            if let Some(pid) = r["parent"].as_str() {
                let parent = &self.orders[self.index(pid)?];
                if !self.blockers(parent, p).is_empty() {
                    return conflict("work_order_locked");
                }
            }
            return Ok(json!({"id":self.create(actor,r)?}));
        }
        let id = field(r, "id")?;
        let i = self.index(id)?;
        let o = &self.orders[i];
        let manager = user || (o.parent.is_some() && self.leader(actor));
        let owner = actor == o.owner;
        if o.run.is_some() {
            return conflict("active_work_run");
        }
        if op == "revise" && manager {
            return self.revise(i, r);
        }
        if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
            return conflict("closed_work_order");
        }
        if op == "move" && manager {
            let n = integer(
                r.get("position"),
                1,
                self.orders.len() as i64,
                "invalid_position",
            )? as usize;
            let item = self.orders.remove(i);
            self.orders.insert(n - 1, item);
            return Ok(json!({"id":id}));
        }
        if op == "start"
            && self
                .orders
                .iter()
                .any(|active| active.owner == actor && active.state == "RUNNING")
        {
            return conflict("agent_already_running");
        }
        if op == "start" && owner && o.state == "READY" && !self.blockers(o, p).is_empty() {
            return conflict("work_order_locked");
        }
        if matches!(op, "submit" | "cancel")
            && self.orders.iter().any(|c| {
                c.parent.as_deref() == Some(id)
                    && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
            })
        {
            return conflict("unfinished_children");
        }
        if op == "reassign" && manager && o.parent.is_some() {
            let new_owner = field(r, "owner")?;
            if !self.seats.contains_key(new_owner) || self.leader(new_owner) {
                return invalid("invalid_member");
            }
        }
        let o = &mut self.orders[i];
        let mut wake = None;
        match op {
            "publish" if manager && o.state == "DRAFT" => o.state = "READY".into(),
            "hold" | "release" if manager && o.state == "READY" => o.hold = op == "hold",
            "approve" if user && o.state == "READY" => o.approval = false,
            "start" if owner && o.state == "READY" => o.state = "RUNNING".into(),
            "submit" if owner && o.state == "RUNNING" => {
                o.state = "SUBMITTED".into();
                o.result = Some(field(r, "evidence")?.into());
                o.commit = match r.get("commit") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(sha))
                        if matches!(sha.len(), 40 | 64)
                            && sha.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    {
                        Some(sha.clone())
                    }
                    _ => return invalid("invalid_commit"),
                };
                wake = o.parent.clone();
            }
            "wait" if owner && o.state == "RUNNING" => {
                o.state = if o.pending { "READY" } else { "WAITING" }.into();
                o.pending = false;
                o.note = field(r, "note")?.into();
                wake = o.parent.clone();
            }
            "answer" if manager && o.state == "WAITING" => {
                o.note = field(r, "note")?.into();
                o.state = "READY".into();
            }
            "accept" | "rework" if manager && !owner && o.state == "SUBMITTED" => {
                if user {
                    wake = o.parent.clone();
                }
                o.note = field(r, "note")?.into();
                o.state = if op == "accept" { "ACCEPTED" } else { "READY" }.into();
            }
            "retry" if manager && o.state == "FAILED" => o.state = "READY".into(),
            "cancel" if manager => {
                o.state = "CANCELLED".into();
                if user {
                    wake = o.parent.clone();
                }
            }
            "reassign" if manager && o.parent.is_some() && o.state != "RUNNING" => {
                o.owner = field(r, "owner")?.into();
                o.state = "READY".into();
                o.result = None;
                o.commit = None;
            }
            _ => return invalid("forbidden_or_invalid_transition"),
        }
        o.version += 1;
        if let Some(parent) = wake {
            self.wake_parent(&parent);
        }
        Ok(json!({"id":id}))
    }
}

fn log(
    db: &Connection,
    project: &str,
    actor: &str,
    key: &str,
    req: &Value,
    res: &Value,
) -> Result<()> {
    db.execute("INSERT INTO work_log(project,actor,request_id,request,response,created_ms) VALUES(?,?,?,?,?,?)",
        params![project,actor,key,req.to_string(),res.to_string(),now_ms()])?;
    Ok(())
}
fn changed(project: &str, value: Value) -> ControlOutcome {
    let mut out = ControlOutcome::plain(value);
    out.events.push(StoreEvent {
        project_name: project.into(),
        kind: "work_changed".into(),
        agent_id: None,
        payload: json!({}),
    });
    out
}
fn history(db: &Connection, project: &str, req: &Value) -> Result<Value> {
    let mut stmt=db.prepare("SELECT seq,actor,request,response,created_ms FROM work_log WHERE project=? AND seq>? ORDER BY seq LIMIT 50")?;
    let rows=stmt.query_map(params![project,req["after"].as_i64().unwrap_or(0)],|r|Ok(json!({
        "seq":r.get::<_,i64>(0)?,"actor":r.get::<_,String>(1)?,"request":stored_json(r.get(2)?)?,
        "response":stored_json(r.get(3)?)?,"created_ms":r.get::<_,i64>(4)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"events":rows,"cursor":rows.last().map(|r|&r["seq"])}))
}
impl Store {
    pub(super) fn work_request(
        &mut self,
        project: &str,
        actor: &str,
        req: &Value,
    ) -> Result<ControlOutcome> {
        validate_project_name(project)?;
        let tx = self.db.transaction()?;
        let p = Self::query_project(&tx, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let mut b = Board::load(&tx, &p)?;
        if actor != "0" && !b.seats.contains_key(actor) {
            return invalid("agent_not_in_project");
        }
        let action = field(req, "action")?;
        if action == "list" {
            let view = if actor == "0" {
                b.user_view(&tx, &p)?
            } else {
                b.view(&p, actor)
            };
            return Ok(ControlOutcome::plain(view));
        }
        if action == "history" && actor == "0" {
            return Ok(ControlOutcome::plain(history(&tx, project, req)?));
        }
        if req.to_string().len() > 65536 {
            return invalid("request_too_large");
        }
        let key = name(req.get("request_id"), "missing_request_id")?;
        if key.starts_with("internal:") {
            return invalid("reserved_request_id");
        }
        if let Some((before,result))=tx.query_row("SELECT request,response FROM work_log WHERE project=? AND actor=? AND request_id=?",
            params![project,actor,key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?{
            if decode::<Value>(before)?!=*req{return conflict("request_id_conflict");}
            return Ok(ControlOutcome::plain(decode(result)?));
        }
        if req["version"].as_u64() != Some(b.version) {
            return conflict("stale_work_version");
        }
        if action == "join" {
            let id = field(req, "agent")?;
            let agent = Self::query_agent(&tx, id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            if agent.project_name.is_some()
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM director_manager WHERE agent=?)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return conflict("agent_has_resident_host");
            }
        }
        if action == "create" && req.get("parent").is_some() && actor == "0" {
            return invalid("only_leader_can_delegate");
        }
        let before = b.resident_targets(&p);
        let mut result = b.apply(&p, actor, req)?;
        b.version += 1;
        result["version"] = json!(b.version);
        b.save(&tx, project)?;
        log(&tx, project, actor, key, req, &result)?;
        tx.commit()?;
        Ok(b.notify(&p, before, result))
    }

    fn next_work(&mut self) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let mut selected = None;
        let mut best = (i64::MAX, i64::MAX);
        {
            let mut stmt = tx.prepare(
                "SELECT project FROM work_boards JOIN projects ON name=project
                WHERE status='active' AND json_extract(body,'$.automatic') ORDER BY project",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let project: String = row.get(0)?;
                let p = Self::query_project(&tx, &project)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let board = Board::load(&tx, &p)?;
                for (idx, o) in board.orders.iter().enumerate() {
                    if o.state != "READY" || !board.blockers(o, &p).is_empty() {
                        continue;
                    }
                    if tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM work_runs WHERE owner=? AND ended_ms IS NULL)",
                        [&o.owner],
                        |r| r.get::<_, bool>(0),
                    )? {
                        continue;
                    }
                    let last = tx.query_row(
                        "SELECT coalesce(max(rowid),0) FROM work_runs WHERE owner=? AND project=?",
                        params![o.owner, project],
                        |r| r.get::<_, i64>(0),
                    )?;
                    if (-board.priority, last) < best {
                        best = (-board.priority, last);
                        selected = Some((p, board, idx));
                    }
                    break;
                }
            }
        }
        let Some((p, mut b, idx)) = selected else {
            return Ok(ControlOutcome::plain(Value::Null));
        };
        let run = mint_random_hex(16)?;
        let o = &mut b.orders[idx];
        o.state = "RUNNING".into();
        o.run = Some(run.clone());
        o.version += 1;
        b.version += 1;
        tx.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES(?,?,?,?,?)",
            params![run, p.name, o.owner, o.id, now_ms()],
        )?;
        let o = &b.orders[idx];
        let dependencies: Vec<_> = b
            .orders
            .iter()
            .filter(|d| o.depends_on.contains(&d.id))
            .collect();
        let skills = {
            let mut st = tx.prepare(
                "SELECT slug,content FROM work_skills WHERE agent=? ORDER BY slug LIMIT 8",
            )?;
            let rows = st
                .query_map([&o.owner], |r| {
                    Ok(json!({"slug":r.get::<_,String>(0)?,"content":r.get::<_,String>(1)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let result = json!({"order_id":o.id,"skills":skills,"created_ms":p.created_ms,"run":run,"project":p.name,"hub":p.hub_git_path,"owner":o.owner,
            "seat":b.seats[&o.owner],"leader":b.leader(&o.owner),"order":o,"dependencies":dependencies,
            "board":b.view(&p,&o.owner)});
        log(
            &tx,
            &p.name,
            &o.owner,
            &format!("internal:start-{run}"),
            &json!({"action":"start","id":o.id}),
            &json!({"run":run,"version":b.version}),
        )?;
        b.save(&tx, &p.name)?;
        tx.commit()?;
        Ok(ControlOutcome::plain(result))
    }

    fn finish_work(&mut self, run: &str) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let (project,actor,id,raw):(String,String,String,String)=tx.query_row(
            "SELECT project,owner,order_id,result FROM work_runs WHERE id=? AND ended_ms IS NULL AND result IS NOT NULL",
            [run],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?.ok_or_else(||Error::Conflict("stale_run".into()))?;
        let p = Self::query_project(&tx, &project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let mut b = Board::load(&tx, &p)?;
        let i = b.index(&id)?;
        if b.orders[i].run.as_deref() != Some(run) {
            return conflict("stale_run");
        }
        b.orders[i].run = None;
        let reply: Value = decode(raw)?;
        let mut candidate = b.clone();
        // Pausing prevents new claims but preserves in-flight deliveries.
        let mut completion_project = p.clone();
        if p.status == "paused" {
            completion_project.status = "active".into();
        }
        let decision = candidate.complete(&completion_project, &actor, &id, &reply);
        let mut res = match decision {
            Ok(()) => {
                b = candidate;
                json!({"id":id,"state":b.orders[i].state})
            }
            Err(err) => {
                let o = &mut b.orders[i];
                o.state = if matches!(p.status.as_str(), "aborted" | "deleted") {
                    "CANCELLED"
                } else {
                    "FAILED"
                }
                .into();
                o.note = reply["error"]
                    .as_str()
                    .unwrap_or(err.code())
                    .chars()
                    .take(1024)
                    .collect();
                o.version += 1;
                let parent = o.parent.clone();
                if let Some(pid) = parent {
                    b.wake_parent(&pid);
                }
                json!({"id":id,"error":err.code(),"state":b.orders[i].state})
            }
        };
        b.version += 1;
        res["version"] = json!(b.version);
        b.save(&tx, &project)?;
        tx.execute(
            "UPDATE work_runs SET ended_ms=? WHERE id=?",
            params![now_ms(), run],
        )?;
        log(
            &tx,
            &project,
            &actor,
            &format!("internal:finish-{run}"),
            &reply,
            &res,
        )?;
        tx.commit()?;
        Ok(changed(&project, res))
    }

    pub(super) fn work_control(&mut self, command: WorkCommand) -> Result<ControlOutcome> {
        match command {
            WorkCommand::CheckResident { agent, project } => {
                check_resident(&self.db, &agent, &project)?;
                Ok(ControlOutcome::plain(json!({})))
            }
            WorkCommand::Director {
                request,
                generated,
                device,
            } => self.director(&request, generated, device.as_deref()),
            WorkCommand::User { project, request } => self.work_request(&project, "0", &request),
            WorkCommand::Next => self.next_work(),
            WorkCommand::Active { run } => {
                let active: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_runs r JOIN projects p ON p.name=r.project
                     WHERE r.id=? AND ended_ms IS NULL AND status IN ('paused','active'))",
                    [run],
                    |r| r.get(0),
                )?;
                Ok(ControlOutcome::plain(json!(active)))
            }
            WorkCommand::Stage { run, result } => {
                let staged=self.db.execute(
                    "UPDATE work_runs SET result=? WHERE id=? AND result IS NULL AND ended_ms IS NULL",
                    params![result.to_string(),run])?;
                if staged != 1 {
                    return conflict("stale_run");
                }
                Ok(ControlOutcome::plain(json!({})))
            }
            WorkCommand::Finish { run } => self.finish_work(&run),
            WorkCommand::Recover => {
                self.db.execute(
                    "UPDATE work_runs SET result=? WHERE ended_ms IS NULL AND result IS NULL",
                    [json!({"error":"interrupted; inspect workspace before retry"}).to_string()],
                )?;
                let mut stmt = self.db.prepare(
                    "SELECT id,owner,project,result,(SELECT created_ms FROM projects WHERE name=project),order_id FROM work_runs WHERE ended_ms IS NULL",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(
                            json!({"run":r.get::<_,String>(0)?,"owner":r.get::<_,String>(1)?,
                    "project":r.get::<_,String>(2)?,"reply":stored_json(r.get(3)?)?,"created_ms":r.get::<_,i64>(4)?,"order_id":r.get::<_,String>(5)?}),
                        )
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(ControlOutcome::plain(json!(rows)))
            }
        }
    }
}

impl Board {
    // The host can act only on this Run and its own children. Reject the
    // entire batch on any invalid operation, including attempts to self-review.
    fn complete(&mut self, p: &ProjectRecord, actor: &str, id: &str, reply: &Value) -> Result<()> {
        if reply.get("actions").is_some_and(|a| !a.is_array()) {
            return invalid("invalid_leader_actions");
        }
        if let Some(actions) = reply["actions"].as_array() {
            if (!self.leader(actor) && !actions.is_empty()) || actions.len() > 128 {
                return invalid("invalid_leader_actions");
            }
            let mut refs = BTreeMap::new();
            for a in actions {
                let mut a = a.clone();
                let op = field(&a, "action")?.to_owned();
                if op == "create" {
                    a["parent"] = json!(id);
                    if let Some(deps) = a.get_mut("depends_on").and_then(Value::as_array_mut) {
                        for dep in deps {
                            if let Some(resolved) = dep.as_str().and_then(|k| refs.get(k)) {
                                *dep = Value::clone(resolved);
                            }
                        }
                    }
                } else {
                    let child = &self.orders[self.index(field(&a, "id")?)?];
                    if child.parent.as_deref() != Some(id)
                        || !matches!(
                            op.as_str(),
                            "accept"
                                | "rework"
                                | "revise"
                                | "release"
                                | "hold"
                                | "answer"
                                | "publish"
                                | "retry"
                                | "cancel"
                                | "reassign"
                        )
                    {
                        return invalid("wrong_parent");
                    }
                }
                let res = self.apply(p, actor, &a)?;
                if let Some(k) = a["ref"].as_str() {
                    if k.starts_with("WO-")
                        || refs.insert(k.to_owned(), res["id"].clone()).is_some()
                    {
                        return invalid("invalid_ref");
                    }
                }
            }
        }
        let op = field(reply, "action")?;
        if !matches!(op, "submit" | "wait") {
            return invalid("expected_submit_or_wait");
        }
        if self.leader(actor) && op == "submit" {
            if let Some(sha) = reply["commit"].as_str() {
                if !self.orders.iter().any(|child| {
                    child.parent.as_deref() == Some(id)
                        && child.state == "ACCEPTED"
                        && child
                            .commit
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case(sha))
                }) {
                    return conflict("commit_not_from_accepted_child");
                }
            }
        }
        let mut r = reply.clone();
        r["id"] = json!(id);
        self.apply(p, actor, &r)?;
        Ok(())
    }
}

pub(super) fn check_resident(db: &Connection, agent: &str, project: &str) -> Result<()> {
    if has_seat(db,agent)? || db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_boards WHERE project=? AND json_extract(body,'$.enabled'))",
        [project], |r|r.get::<_,bool>(0))? {
        return conflict("use_work_seats");
    }
    Ok(())
}

pub(super) fn has_seat(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_boards b, json_each(b.body,'$.seats') s
        WHERE json_extract(b.body,'$.enabled') AND s.key=?1) OR EXISTS(SELECT 1 FROM director_manager WHERE agent=?1)",
        [id],
        |row| row.get(0),
    )?)
}
