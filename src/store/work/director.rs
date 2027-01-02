//! Human inbox and proposal ledger. Model output never enters the user command
//! path directly. Check the appointment and the order version again at commit.
use super::*;
pub(crate) mod authority;

pub(in crate::store::work) const DIRECTOR_PROPOSAL_ACTIONS: &[&str] = &[
    "create",
    "issue.authorize",
    "move",
    "hold",
    "release",
    "answer",
    "answer_question",
    "accept",
    "rework",
    "approve",
    "retry",
    "cancel",
    "publish",
];
pub(super) mod coordination;

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS work_skills(agent TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
           slug TEXT NOT NULL,content TEXT NOT NULL,PRIMARY KEY(agent,slug));
           CREATE TABLE IF NOT EXISTS director_manager(
          slot INTEGER PRIMARY KEY CHECK(slot=1), epoch INTEGER NOT NULL,
          agent TEXT, policy TEXT NOT NULL);
        INSERT OR IGNORE INTO director_manager VALUES(1,0,NULL,'{}');
        CREATE TABLE IF NOT EXISTS director_entries(
          seq INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
          author TEXT NOT NULL, epoch INTEGER NOT NULL, version INTEGER NOT NULL, request_id TEXT NOT NULL,
          input TEXT NOT NULL, reply TEXT NOT NULL, status TEXT NOT NULL, created_ms INTEGER NOT NULL,
          UNIQUE(project,author,request_id));
        CREATE INDEX IF NOT EXISTS director_feed ON director_entries(project,seq);
        CREATE TABLE IF NOT EXISTS director_devices(
          digest TEXT PRIMARY KEY, project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
          label TEXT NOT NULL, UNIQUE(project,label));")
}

// Keep the reviewed office independent of the changing project directory.
// Only the effective policy gets a live map, so all existing instance checks
// (including checks against a turn's saved references) remain mandatory.
pub(super) fn appointment_terms(db: &Connection) -> Result<Value> {
    Ok(db.query_row("SELECT epoch,agent,policy FROM director_manager WHERE slot=1",[],|r|
        Ok(json!({"epoch":r.get::<_,i64>(0)?,"agent":r.get::<_,Option<String>>(1)?,"policy":authority::active_policy(stored_json(r.get(2)?)?)})))?)
}

fn organization_projects(db: &Connection) -> Result<Value> {
    Ok(db.query_row(
        "SELECT json_group_object(i.project,i.uid) FROM project_instances i
         JOIN projects p ON p.name=i.project WHERE p.status IN ('active','paused')",
        [],
        |row| stored_json(row.get(0)?),
    )?)
}

pub(super) fn appointment(db: &Connection) -> Result<Value> {
    let mut office = appointment_terms(db)?;
    if office["policy"]["scope"] == "organization" {
        office["policy"]["projects"] = organization_projects(db)?;
    }
    Ok(office)
}

pub(super) fn check_scope(db: &Connection, policy: &Value, project: &ProjectRecord) -> Result<()> {
    if policy["projects"][&project.name] != knowledge::uid(db, &project.name)?
        || !authority::in_term(policy, now_ms())
    {
        return conflict("manager_not_authorized");
    }
    Ok(())
}

fn entry(
    db: &Connection,
    project: &str,
    author: &str,
    key: &str,
    epoch: Option<i64>,
    watch: bool,
    req: &Value,
) -> Result<Option<Value>> {
    let row=db.query_row("SELECT seq,input,reply,status,version,epoch FROM director_entries WHERE project=? AND author=? AND request_id=?",
        params![project,author,key],|r|Ok((r.get::<_,i64>(0)?,stored_json(r.get(1)?)?,stored_json(r.get(2)?)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?))).optional()?;
    if let Some((seq, input, reply, status, version, term)) = row {
        if epoch.is_some_and(|current| term != current) {
            return conflict("appointment_changed");
        }
        // Older daemons used the same hash of the pending snapshot but
        // recorded a prose request. Never rebill an already observed set.
        // The trusted scheduler needs no data from the historical reply.
        if watch
            && input["action"] == "advise"
            && input.get("pending").is_none()
            && input["expected_instance"] == req["expected_instance"]
            && input["expected_epoch"] == req["expected_epoch"]
        {
            return Ok(Some(json!({"status":"recorded"})));
        }
        check_request_match(&input, req)?;
        if status == "stale" {
            return Ok(Some(stale_entry(db, project, seq, version, &reply)?));
        }
        return Ok(Some(json!({"seq":seq,"reply":reply,"status":status})));
    }
    Ok(None)
}

// Only the scheduler can select a pending snapshot. Rebuild the same
// authorized choices at commit. Neither issue text nor its originating
// project's private details are part of this service's context.
fn issue_candidates(
    tx: &Connection,
    p: &ProjectRecord,
    b: &Board,
    m: &Value,
    req: &Value,
) -> Result<Vec<Value>> {
    let uid = knowledge::uid(tx, &p.name)?;
    if req["expected_instance"] != uid
        || req["expected_epoch"] != m["epoch"]
        || m["policy"]["watch"] != true
        || !b.enabled
        || p.status != "active"
        || migration_pending(tx, &p.name)?
        || (p.hub_git_path.is_empty() && p.snapshot_id.is_none())
    {
        return conflict("coordination_changed");
    }
    let mut pending = vec![];
    let mut candidates = vec![];
    for v in issue::list(tx, &uid)?
        .into_iter()
        .filter(|v| v["next"] == "0")
    {
        pending.push(json!([v["id"], v["serial"]]));
        if v["to"] == uid
            && matches!(v["state"].as_str(), Some("REPORTED" | "REOPENED"))
            && v["reference_stale"] != true
            && (m["policy"]["level"] != 3
                || authority::permits_issue(&m["policy"], &v, &p.name, now_ms()))
        {
            candidates.push(json!({"id":v["id"],"serial":v["serial"],"round":v["round"],
                "state":v["state"],"category":v["category"]}));
        }
    }
    if req["pending"] != Value::Array(pending) {
        return conflict("coordination_changed");
    }
    Ok(candidates)
}

fn stale_entry(
    db: &Connection,
    project: &str,
    seq: i64,
    version: i64,
    reply: &Value,
) -> Result<Value> {
    let current: i64 = db.query_row(
        "SELECT coalesce((SELECT json_extract(body,'$.version')
        FROM work_boards WHERE project=?),0)",
        [project],
        |r| r.get(0),
    )?;
    Ok(
        json!({"seq":seq,"status":"stale","observed_version":version,"current_version":current,
        "reply":reply,"refresh":{"action":"refresh","project":project,"seq":seq,
        "expected_instance":knowledge::uid(db,project)?}}),
    )
}

// Only the original, still-appointed Manager may see the old suggestion in
// a fresh model call. Never resubmit the operation under a newer board version.
fn refresh_source(
    db: &Connection,
    p: &ProjectRecord,
    req: &Value,
    manager: &Value,
) -> Result<Value> {
    let seq = integer(req.get("seq"), 1, i64::MAX, "invalid_seq")?;
    if req["expected_instance"] != knowledge::uid(db, &p.name)? {
        return conflict("stale_project_instance");
    }
    let (version, reply) = db
        .query_row(
            "SELECT version,reply FROM director_entries
        WHERE project=? AND seq=? AND author=? AND epoch=? AND status='stale'",
            params![
                p.name,
                seq,
                manager["agent"].as_str(),
                manager["epoch"].as_i64()
            ],
            |row| Ok((row.get::<_, i64>(0)?, stored_json(row.get(1)?)?)),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("proposal_not_refreshable".into()))?;
    Ok(json!({"seq":seq,"version":version,"previous":reply}))
}

// Proposal replies are shared with paired devices, including when the
// question came from the administrator.
fn proposal_board(db: &Connection, p: &ProjectRecord, b: &Board) -> Result<Value> {
    let mut board = b.shared_view(db, p)?;
    if let Some(map) = board.as_object_mut() {
        delivery::hide_from_board(map);
    }
    Ok(board)
}

fn feed(db: &Connection, p: &str, after: i64) -> Result<Value> {
    let mut stmt=db.prepare("SELECT seq,author,input,reply,status,created_ms,version FROM director_entries WHERE project=? AND seq>? ORDER BY seq LIMIT 50")?;
    let entries=stmt.query_map(params![p,after],|r| Ok(json!({"seq":r.get::<_,i64>(0)?,"author":r.get::<_,String>(1)?,
        "input":stored_json(r.get(2)?)?,"reply":stored_json(r.get(3)?)?,"status":r.get::<_,String>(4)?,
        "created_ms":r.get::<_,i64>(5)?,"version":r.get::<_,i64>(6)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(entries))
}

// A slow request can finish beyond the first inbox page. Look it up by
// the original unique key and never hydrate unrelated reports or questions.
fn receipt_feed(
    db: &Connection,
    project: &str,
    author: &str,
    key: &str,
    epoch: Option<i64>,
) -> Result<Value> {
    let row = db
        .query_row(
            "SELECT seq,input,reply,status,version FROM director_entries
        WHERE project=? AND author=? AND request_id=? AND (?4 IS NULL OR epoch=?4)",
            params![project, author, key, epoch],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    stored_json(r.get(1)?)?,
                    stored_json(r.get(2)?)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((seq, input, reply, status, version)) = row else {
        return Ok(json!([]));
    };
    let mut entry = json!({"seq":seq,"input":input,"reply":reply,"status":status});
    // A proposal is not evidence that it ran. Recover only the decision
    // written in the same commit by the scoped manager for this entry.
    if epoch.is_some() {
        match status.as_str() {
            "delegated" => {
                let applied:Option<Value>=db.query_row(
                    "SELECT response FROM work_log WHERE project=? AND actor=? AND request_id=? AND request=?",
                    params![project,author,format!("internal:decision-{seq}"),reply.to_string()],
                    |r|stored_json(r.get(0)?)).optional()?;
                if let Some(decision) = applied {
                    entry["decision"] = decision;
                }
            }
            "stale" => entry["decision"] = stale_entry(db, project, seq, version, &reply)?,
            _ => {}
        }
    }
    Ok(json!([entry]))
}

fn can_delegate(board: &Board, p: &ProjectRecord, op: &Value) -> bool {
    if p.status != "active" {
        return false;
    }
    let Some(o) = board
        .orders
        .iter()
        .find(|o| op["id"] == o.id && o.run.is_none())
    else {
        return false;
    };
    let ready = o.state == "READY" && board.blockers(o, p).is_empty();
    match op["action"].as_str() {
        Some("move") => {
            ready
                && op["position"]
                    .as_u64()
                    .is_some_and(|n| n > 0 && n <= board.orders.len() as u64)
        }
        Some("hold") => ready,
        // Only routine child-work feedback. Never clear a human hold,
        // accept a deliverable or grant scope on the user's behalf.
        Some("rework") => {
            o.parent.is_some()
                && o.state == "SUBMITTED"
                && field(op, "note").is_ok()
                && o.scope_request["status"] != "pending"
        }
        _ => false,
    }
}

fn execute_proposal(
    tx: &rusqlite::Transaction<'_>,
    p: &ProjectRecord,
    b: &mut Board,
    seq: i64,
    accept: bool,
    auto: bool,
) -> Result<ControlOutcome> {
    let before = b.resident_targets(p);
    let mut delivery = None;
    let (author,epoch,version,reply,status)=tx.query_row(
        "SELECT author,epoch,version,reply,status FROM director_entries WHERE project=? AND seq=?",
        params![p.name,seq],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,stored_json(r.get(3)?)?,r.get::<_,String>(4)?)))
        .optional()?.ok_or_else(||Error::NotFound("unknown_proposal".into()))?;
    if !auto
        && accept
        && author != "secretary"
        && (status == "stale" || (status == "pending" && version != b.version as i64))
    {
        let m = appointment(tx)?;
        if m["epoch"] != epoch || m["agent"] != author {
            return conflict("appointment_changed");
        }
        check_scope(tx, &m["policy"], p)?;
        tx.execute(
            "UPDATE director_entries SET status='stale' WHERE seq=? AND status='pending'",
            [seq],
        )?;
        return Ok(ControlOutcome::plain(stale_entry(
            tx, &p.name, seq, version, &reply,
        )?));
    }
    if status != "pending" {
        if !auto && ((accept && status == "approved") || (!accept && status == "rejected")) {
            return Ok(ControlOutcome::plain(tx.query_row(
                "SELECT response FROM work_log WHERE project=? AND actor='0' AND request_id=?",
                params![p.name, format!("internal:decision-{seq}")],
                |r| stored_json(r.get(0)?),
            )?));
        }
        return conflict("proposal_already_decided");
    }
    let decision = if !accept {
        "rejected"
    } else if auto {
        "delegated"
    } else {
        "approved"
    };
    let mut result = json!({"seq":seq,"author":author,"status":decision});
    if accept {
        if version != b.version as i64 {
            return conflict("stale_work_version");
        }
        let op = &reply["operation"];
        let action = field(op, "action")?;
        if !DIRECTOR_PROPOSAL_ACTIONS.contains(&action) {
            return invalid("unsupported_proposal");
        }
        if author != "secretary" {
            let m = appointment(tx)?;
            if m["epoch"] != epoch || m["agent"] != author {
                return conflict("appointment_changed");
            }
            check_scope(tx, &m["policy"], p)?;
            if auto
                && !((m["policy"]["level"] == 2 && can_delegate(b, p, op))
                    || (m["policy"]["level"] == 3 && action == "issue.authorize"))
            {
                return conflict("outside_delegation");
            }
        } else if auto {
            return invalid("secretary_cannot_approve");
        }
        if action == "issue.authorize" {
            if !b.enabled || p.status != "active" {
                return conflict("project_not_active");
            }
            result["applied"] = if auto {
                issue::delegate(tx, p, b, &author, op, &appointment(tx)?["policy"])?
            } else {
                issue::edit(tx, p, b, "0", op, None)?
            };
        } else if action == "answer_question" {
            if author != "secretary" || p.status != "active" || b.enabled {
                return invalid("unsupported_proposal");
            }
            // A confirmed text answer cannot carry any Git grants.
            let outcome = Store::answer_question_tx(
                tx,
                p.name.clone(),
                field(op, "id")?.into(),
                field(op, "note")?.into(),
                None,
                None,
            )?;
            result["applied"] = outcome.value.clone();
            delivery = Some(outcome);
        } else {
            result["applied"] = b.apply(p, "0", op)?;
            resolution::review(tx, p, b)?;
            if matches!(action, "cancel" | "hold" | "release" | "approve" | "rework") {
                composition::invalidate(tx, p, b)?;
            }
            b.after_action(tx, p, "0", op)?;
        }
        b.version += 1;
        b.save(tx, &p.name)?;
    }
    tx.execute(
        "UPDATE director_entries SET status=? WHERE seq=?",
        params![decision, seq],
    )?;
    result["version"] = json!(b.version);
    log(
        tx,
        &p.name,
        if auto { &author } else { "0" },
        &format!("internal:decision-{seq}"),
        &reply,
        &result,
    )?;
    let mut out = b.notify(p, before, result);
    if let Some(answer) = delivery {
        out.wake = answer.wake;
        out.events.extend(answer.events);
    }
    Ok(out)
}

// Any change of scope starts a new epoch. Superseded decisions and
// meeting memberships must follow the ordinary appointment path.
pub(super) fn replace_appointment(
    tx: &Connection,
    id: Option<&str>,
    policy: &Value,
) -> Result<ControlOutcome> {
    tx.execute(
        "UPDATE director_manager SET epoch=epoch+1,agent=?,policy=?",
        params![id, policy.to_string()],
    )?;
    tx.execute("UPDATE director_entries SET status='revoked' WHERE author!='secretary' AND status='pending'",[])?;
    let mut out = ControlOutcome::plain(appointment(tx)?);
    let epoch = tx.query_row("SELECT epoch FROM director_manager", [], |row| row.get(0))?;
    assignment::invalidate(tx, assignment::Scope::Manager(epoch))?;
    secretary::retire_delegations(tx)?;
    out.events.extend(meetings::manager_changed(tx)?);
    personal::reports::members::reconcile_access(tx, &mut out)?;
    out.events.push(StoreEvent {
        project_name: String::new(),
        kind: "manager_changed".into(),
        agent_id: None,
        payload: json!({}),
    });
    Ok(out)
}

impl Store {
    pub(super) fn manager_policy(
        tx: &Connection,
        req: &Value,
        m: &Value,
    ) -> Result<(Option<String>, Value)> {
        let action = field(req, "action")?;
        if req["epoch"] != m["epoch"] {
            return conflict("appointment_changed");
        }
        if authority::retired_parameters(req) {
            return invalid("retired_manager_limits_upgrade_client");
        }
        if req.get("project").is_some() {
            return invalid("invalid_manager_scope");
        }
        let mut policy = json!({});
        let mut id = None;
        if action == "appoint" {
            let agent = field(req, "agent")?;
            let record = Self::query_agent(tx, agent)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            if record.project_name.is_some() || has_seat(tx, agent)? && m["agent"] != agent {
                return conflict("manager_requires_free_agent");
            }
            let level = authority::proposed_level(req, m, agent)
                .map_err(|reason| Error::Request(reason.into()))?;
            policy = json!({"level":level,"watch":flag(req,"watch")?});
            if !req["scope"].is_null() {
                if req["scope"] != "organization" || !req["projects"].is_null() || level == 3 {
                    return invalid("invalid_manager_scope");
                }
                policy["scope"] = json!("organization");
            } else {
                let mut projects = json!({});
                for item in req["projects"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| Error::Request("projects_required".into()))?
                {
                    let p = Self::query_project(tx, item.as_str().unwrap_or(""))?
                        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                    if !matches!(p.status.as_str(), "active" | "paused") {
                        return conflict("stale_project_instance");
                    }
                    projects[&p.name] = json!(knowledge::uid(tx, &p.name)?);
                }
                policy["projects"] = projects;
            }
            if let Some(expiry) = authority::proposed_expiry(req, m, agent, now_ms())
                .map_err(|reason| Error::Request(reason.into()))?
            {
                policy["expires_ms"] = json!(expiry);
            }
            if level != 3 && !req["delegation"].is_null() {
                return invalid("unexpected_delegation");
            }
            if flag(req, "contact")? {
                if level == 0 {
                    return invalid("contact_requires_adviser");
                }
                policy["contact"] = json!(true);
            }
            if req.get("meeting_technical").is_some() {
                return invalid("retired_meeting_settings_upgrade_client");
            }
            id = Some(agent);
            if level == 3 {
                if req["delegation"].is_null() {
                    return invalid("explicit_delegation_required");
                }
                let grant = &req["delegation"];
                let provider = field(grant, "provider")?;
                let scope = field(&policy["projects"], provider)?;
                let link = relation::live(tx, field(grant, "relation")?, scope)?;
                if link["to"] != scope
                    || policy["projects"][field(&link, "caller")?] != link["from"]
                    || !relation::enabled(&link, "report")
                    || !relation::enabled(&link, "receipt")
                {
                    return conflict("outside_delegation");
                }
                policy["delegation"] = json!({"relation":link["id"],"provider":provider,"category":field(grant,"category")?});
            }
        }
        Ok((id.map(str::to_owned), policy))
    }

    pub(in crate::store) fn director(
        &mut self,
        req: &Value,
        mut generated: Option<Value>,
        device: Option<&str>,
    ) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let action = field(req, "action")?;
        if let Some(digest) = device {
            if !matches!(action, "ask" | "inbox" | "decide")
                || !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM director_devices WHERE digest=? AND project=?)",
                    params![digest, req["project"].as_str().unwrap_or_default()],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return invalid("device_not_authorized");
            }
        }
        if action == "coordination.replay" {
            if generated.is_some() || req != &json!({"action":"coordination.replay"}) {
                return invalid("invalid_coordination_action");
            }
            let Some(history) = &self.schedule_replay else {
                return invalid("schedule_replay_disabled");
            };
            return Ok(ControlOutcome::plain(history.page(&tx)?));
        }
        let m = appointment(&tx)?;
        if let Some(gen) = generated
            .as_mut()
            .filter(|g| g.get("manager_version").is_some())
        {
            let version: i64 = tx.query_row(
                "SELECT version FROM secretary_service WHERE slot=1",
                [],
                |r| r.get(0),
            )?;
            if gen["manager_version"] != version {
                if action != "coordination.review" {
                    return conflict("secretary_policy_changed");
                }
                gen["error"] = json!("secretary_policy_changed");
            }
        }
        if action.starts_with("coordination.") {
            let result = coordination::handle(
                &tx,
                &m,
                req,
                generated.as_ref(),
                self.move_once,
                self.cross_priority,
            )?;
            tx.commit()?;
            return Ok(result);
        }
        if action == "projects" {
            let mut projects = vec![];
            let filter = req.get("agent").map(|_| field(req, "agent")).transpose()?;
            for p in Self::query_all_projects(&tx)? {
                let board = Board::load(&tx, &p)?;
                if filter.is_some_and(|id| !board.seats.contains_key(id)) {
                    continue;
                }
                let mut view = board.view(&p, "0");
                view["status"] = json!(p.status);
                if let Some(id) = filter {
                    if let Some(orders) = view["orders"].as_array_mut() {
                        orders.retain(|o| o["owner"] == id);
                    }
                }
                projects.push(view);
            }
            return Ok(ControlOutcome::plain(json!({"projects":projects})));
        }
        if action == "manager" {
            let mut status = m;
            if req["include_staffing"] == true {
                status["staffing_pending"] = json!(tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM staffing_decisions WHERE state='pending')",
                    [],
                    |r| r.get::<_, bool>(0)
                )?);
            }
            return Ok(ControlOutcome::plain(status));
        }
        if matches!(action, "appoint" | "dismiss") {
            let (id, policy) = Self::manager_policy(&tx, req, &m)?;
            let out = replace_appointment(&tx, id.as_deref(), &policy)?;
            tx.commit()?;
            return Ok(out);
        }
        let project = field(req, "project")?;
        let p = Self::query_project(&tx, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if req.get("expected_instance").is_some() {
            Self::require_current_project(&tx, project, field(req, "expected_instance")?)?;
        }
        let mut b = Board::load(&tx, &p)?;
        let out = match action {
            "question.respond" => questions::respond(&tx, &p, req)?,
            "share_skill" | "remove_skill" => {
                let agent = field(req, "agent")?;
                if !b.seats.contains_key(agent) {
                    return invalid("agent_not_in_project");
                }
                let slug = name(req.get("slug"), "invalid_slug")?;
                if action == "share_skill" {
                    tx.execute("INSERT INTO work_skills VALUES(?,?,?) ON CONFLICT(agent,slug) DO UPDATE SET content=excluded.content",params![agent,slug,field(req,"content")?])?;
                } else {
                    tx.execute(
                        "DELETE FROM work_skills WHERE agent=? AND slug=?",
                        params![agent, slug],
                    )?;
                }
                ControlOutcome::plain(json!({"agent":agent,"slug":slug}))
            }
            "pair" | "unpair" => {
                let label = name(req.get("label"), "invalid_label")?;
                tx.execute(
                    "DELETE FROM director_devices WHERE project=? AND label=?",
                    params![project, label],
                )?;
                let mut v = json!({"label":label});
                if action == "pair" {
                    let raw = mint_random_hex(32)?;
                    tx.execute(
                        "INSERT INTO director_devices VALUES(?,?,?)",
                        params![sha256_hex(&raw), project, label],
                    )?;
                    v["token"] = json!(raw);
                }
                ControlOutcome::plain(v)
            }
            "inbox" if req.get("receipt_for").is_some() => {
                let read = &req["receipt_for"];
                let key = field(read, "request_id")?;
                validate_request_id(key)?;
                let (author, epoch) =
                    match field(read, "action")? {
                        "ask" => ("secretary", None),
                        "advise" | "refresh" if device.is_none() => {
                            check_scope(&tx, &m["policy"], &p)?;
                            (
                                field(&m, "agent")?,
                                Some(m["epoch"].as_i64().ok_or_else(|| {
                                    Error::Conflict("appointment_changed".into())
                                })?),
                            )
                        }
                        _ => return invalid("invalid_director_receipt"),
                    };
                ControlOutcome::plain(json!({
                    "board":{"instance":knowledge::uid(&tx,project)?},
                    "entries":receipt_feed(&tx,project,author,key,epoch)?
                }))
            }
            "inbox" => {
                let mut stmt=tx.prepare("SELECT id,sender,payload,created_ms FROM submissions WHERE project_name=? AND destination='0' AND id>? ORDER BY id LIMIT 50")?;
                let reports=stmt.query_map(params![project,req["after_report"].as_i64().unwrap_or(0)],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"sender":r.get::<_,String>(1)?,"payload":stored_json(r.get(2)?)?,"created_ms":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                let focus = req
                    .get("focus_question")
                    .map(|_| field(req, "focus_question"))
                    .transpose()?;
                if focus.is_some() && (device.is_some() || req.get("expected_instance").is_none()) {
                    return invalid("invalid_question_scope");
                }
                let mut questions=tx.prepare("SELECT id,asked_by,prompt,kind,options_json,metadata_json,submission_id FROM human_questions WHERE project_name=?1 AND status='pending' AND (?2 IS NULL OR id=?2) ORDER BY created_ms,id LIMIT 100")?;
                let pending=questions.query_map(params![project, focus],|r|{
                    let mut q=json!({"id":r.get::<_,String>(0)?,"agent":r.get::<_,String>(1)?,"prompt":r.get::<_,String>(2)?,"kind":r.get::<_,String>(3)?});
                    if device.is_none(){
                        let parse=|i:usize|r.get::<_,Option<String>>(i)?.map(stored_json).transpose();
                        if let (Some(opts),Some(sub))=(parse(4)?,r.get::<_,Option<i64>>(6)?){
                            if let Ok(choices)=questions::options(&opts,&parse(5)?.unwrap_or_default()){
                                q["options"]=choices;
                                q["revision"]=json!(sub);
                            }
                        }
                    }
                    Ok(q)
                })?.collect::<rusqlite::Result<Vec<_>>>()?;
                let (board, view) = if device.is_some() {
                    (proposal_board(&tx, &p, &b)?, HistoryView::ProposalDevice)
                } else {
                    let mut board = b.user_view(&tx, &p, true)?;
                    text_acceptance::annotate(&tx, &p, &b, &mut board)?;
                    (board, HistoryView::Admin)
                };
                ControlOutcome::plain(
                    json!({"board":board,"reviews":knowledge::review_queue(&tx,&p,&b,"0")?,"reports":reports,"questions":pending,"history":history(&tx,project,req,view)?,
                    "entries":feed(&tx,project,req["after_entry"].as_i64().unwrap_or(0))?}),
                )
            }
            "decide" => {
                let seq = integer(req.get("seq"), 1, i64::MAX, "invalid_seq")?;
                let yes = req["approve"]
                    .as_bool()
                    .ok_or_else(|| Error::Request("approve_required".into()))?;
                if yes && device.is_some() && tx.query_row("SELECT EXISTS(SELECT 1 FROM director_entries WHERE seq=? AND json_extract(reply,'$.operation.action')='issue.authorize')",[seq],|row|row.get::<_,bool>(0))?{return invalid("device_not_authorized");}
                execute_proposal(&tx, &p, &mut b, seq, yes, false)?
            }
            "ask" | "advise" | "refresh" => {
                let key = name(req.get("request_id"), "missing_request_id")?;
                let refresh = action == "refresh";
                let watch = action == "advise"
                    && device.is_none()
                    && generated.as_ref().is_some_and(|g| g["issue_watch"] == true);
                if !refresh && !watch {
                    field(req, "text")?;
                }
                let manager = action != "ask";
                let author = if manager {
                    if req
                        .get("expected_epoch")
                        .is_some_and(|epoch| *epoch != m["epoch"])
                    {
                        return conflict("appointment_changed");
                    }
                    check_scope(&tx, &m["policy"], &p)?;
                    m["agent"]
                        .as_str()
                        .ok_or_else(|| Error::Conflict("manager_not_appointed".into()))?
                } else {
                    "secretary"
                };
                if let Some(prior) = entry(
                    &tx,
                    project,
                    author,
                    key,
                    if manager { m["epoch"].as_i64() } else { None },
                    watch,
                    req,
                )? {
                    return Ok(ControlOutcome::plain(prior));
                }
                if generated
                    .as_ref()
                    .is_some_and(|g| g["receipt_only"] == true)
                {
                    return conflict("upgrade_required_use_project_assistant");
                }
                if watch {
                    let issues = issue_candidates(&tx, &p, &b, &m, req)?;
                    let gen = generated.as_ref().unwrap();
                    if gen.get("reply").is_none() {
                        if issues.is_empty() {
                            return Ok(ControlOutcome::plain(json!({})));
                        }
                        return Ok(ControlOutcome::plain(
                            json!({"issue_watch":true,"author":author,
                            "instance":knowledge::uid(&tx,project)?,"version":b.version,"epoch":m["epoch"],
                            "created_ms":p.created_ms,"context":{"author":author,"epoch":m["epoch"],
                            "project":project,"issues":issues}}),
                        ));
                    }
                    let reply = &gen["reply"];
                    let op = &reply["operation"];
                    let valid = match reply["choice"].as_str() {
                        Some("wait") => op.is_null(),
                        Some("repair") => issues.iter().any(|i| {
                            *op == json!({"action":"issue.authorize",
                            "id":i["id"],"round":i["round"],"serial":i["serial"]})
                        }),
                        _ => false,
                    };
                    if !valid || !gen["manager_version"].is_number() {
                        return conflict("coordination_changed");
                    }
                }
                let source = if refresh {
                    refresh_source(&tx, &p, req, &m)?
                } else {
                    Value::Null
                };
                let Some(gen) = generated else {
                    let mut recent=tx.prepare("SELECT input,reply,status FROM director_entries WHERE project=? AND author=? ORDER BY seq DESC LIMIT 4")?;
                    let past=recent.query_map(params![project,author],|r|Ok(json!({"input":stored_json(r.get(0)?)?,"reply":stored_json(r.get(1)?)?,"status":r.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                    let mut reports=tx.prepare("SELECT id,sender,payload FROM submissions WHERE project_name=? AND destination='0' ORDER BY id DESC LIMIT 5")?;
                    let reports = reports
                        .query_map([project], |r| {
                            Ok(
                                json!({"id":r.get::<_,i64>(0)?,"sender":r.get::<_,String>(1)?,
                        "preview":r.get::<_,String>(2)?.chars().take(1500).collect::<String>()}),
                            )
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let mut questions=tx.prepare("SELECT id,prompt FROM human_questions WHERE project_name=? AND status='pending' ORDER BY created_ms DESC LIMIT 10")?;
                    let questions = questions
                        .query_map([project], |r| {
                            Ok(json!({"id":r.get::<_,String>(0)?,
                        "prompt":r.get::<_,String>(1)?.chars().take(1000).collect::<String>()}))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    return Ok(ControlOutcome::plain(
                        json!({"reports":reports,"questions":questions,"context":proposal_board(&tx,&p,&b)?,"instance":knowledge::uid(&tx,project)?,"past":past,"author":author,"epoch":m["epoch"],"created_ms":p.created_ms,"refresh_source":source}),
                    ));
                };
                if gen["instance"] != knowledge::uid(&tx, project)?
                    || gen["created_ms"] != p.created_ms
                    || (!manager && gen["version"] != b.version)
                    || gen["version"].as_u64().is_none_or(|v| v > b.version)
                    || (refresh && gen["refresh_source"] != source)
                    || gen["author"] != author
                    || (manager && gen["epoch"] != m["epoch"])
                {
                    return conflict("stale_proposal");
                }
                let reply = &gen["reply"];
                field(reply, "summary")?;
                let status = if manager && gen["version"] != b.version {
                    "stale"
                } else if manager && m["policy"]["level"] == 0 {
                    "observation"
                } else if reply["operation"].is_object() {
                    "pending"
                } else {
                    "report"
                };
                tx.execute("INSERT INTO director_entries(project,author,epoch,version,request_id,input,reply,status,created_ms) VALUES(?,?,?,?,?,?,?,?,?)",
                    params![project,author,m["epoch"].as_i64(),gen["version"].as_i64(),key,req.to_string(),reply.to_string(),status,now_ms()])?;
                let seq = tx.last_insert_rowid();
                if status == "stale" {
                    ControlOutcome::plain(stale_entry(
                        &tx,
                        project,
                        seq,
                        gen["version"].as_i64().unwrap(),
                        reply,
                    )?)
                } else if manager
                    && !refresh
                    && ((m["policy"]["level"] == 2 && can_delegate(&b, &p, &reply["operation"]))
                        || (m["policy"]["level"] == 3
                            && reply["operation"]["action"] == "issue.authorize"))
                {
                    execute_proposal(&tx, &p, &mut b, seq, true, true)?
                } else {
                    ControlOutcome::plain(json!({"seq":seq,"status":status,"reply":reply}))
                }
            }
            _ => return invalid("invalid_director_action"),
        };
        tx.commit()?;
        Ok(out)
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    #[test]
    fn watch_upgrade_skips_an_existing_snapshot_without_relaxing_client_replay() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE projects(name TEXT PRIMARY KEY); INSERT INTO projects VALUES('p');",
        )
        .unwrap();
        initialize(&db).unwrap();
        let mut input = json!({"action":"advise","expected_instance":"u","expected_epoch":2,
            "request_id":"watch","project":"p","text":"opaque"});
        db.execute("INSERT INTO director_entries(project,author,epoch,version,request_id,input,reply,status,created_ms)
            VALUES('p','9',2,1,'watch',?,'{}','report',0)",[input.to_string()]).unwrap();
        input.as_object_mut().unwrap().remove("text");
        input["pending"] = json!([["i", 2]]);
        let read = |epoch, watch| entry(&db, "p", "9", "watch", Some(epoch), watch, &input);
        assert_eq!(read(2, true).unwrap(), Some(json!({"status":"recorded"})));
        assert!(read(2, false).is_err());
        assert!(read(3, true).is_err());
    }

    #[test]
    fn v21_service_receipt_crosses_page_without_crossing_author_project_or_term() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE projects(name TEXT PRIMARY KEY);
            INSERT INTO projects VALUES('a'),('b');",
        )
        .unwrap();
        initialize(&db).unwrap();
        for n in 1..=51 {
            db.execute("INSERT INTO director_entries(project,author,epoch,version,request_id,input,reply,status,created_ms)
            VALUES('a','secretary',0,1,?,'{}','{}','report',0)",[n.to_string()]).unwrap();
        }
        db.execute_batch("INSERT INTO director_entries(project,author,epoch,version,request_id,input,reply,status,created_ms)
            VALUES('b','secretary',0,1,'51','{}','{}','report',0),('a','996',3,1,'51','{}','{}','report',0)").unwrap();
        assert_eq!(feed(&db, "a", 0).unwrap().as_array().unwrap().len(), 50);
        let rows = receipt_feed(&db, "a", "secretary", "51", None).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["seq"], 51);
        assert_eq!(
            receipt_feed(&db, "a", "996", "51", Some(3)).unwrap()[0]["seq"],
            53
        );
        assert_eq!(
            receipt_feed(&db, "a", "996", "51", Some(4)).unwrap(),
            json!([])
        );
    }
}
