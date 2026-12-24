//! Resolve names to concrete project incarnations. The directory never goes
//! into a prompt just because a conversation began.
use super::*;

pub(super) fn project_ref(db: &Connection, name: &str, uid: &str) -> Result<()> {
    let current = db
        .query_row(
            "SELECT uid FROM project_instances WHERE project=?",
            [name],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if current.as_deref() != Some(uid) {
        return conflict("stale_project_instance");
    }
    Ok(())
}

impl Call<'_> {
    pub(super) fn targets(&self) -> Result<Vec<Value>> {
        let project = self.args["project"].as_str().unwrap_or("").trim();
        if project.is_empty() {
            let prior=self.db.query_row("SELECT result->'source' FROM chat_calls WHERE session=? AND result->>'state' IN ('verified','done')
                AND json_type(result,'$.source.project')='text' ORDER BY seq DESC LIMIT 1",[self.session()],|r|stored_json(r.get(0)?)).optional()?;
            return match prior {
                Some(p) => {
                    project_ref(self.db, field(&p, "project")?, field(&p, "instance")?)?;
                    Ok(vec![
                        json!({"project":p["project"],"instance":p["instance"]}),
                    ])
                }
                None => invalid("project_reference_required"),
            };
        }
        let needle = people::fold(project);
        let mut options = Vec::new();
        let mut names = self
            .db
            .prepare("SELECT project,uid FROM project_instances ORDER BY project")?;
        let mut rows = names.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let uid: String = row.get(1)?;
            let normalized = people::fold(&name);
            let option = json!({"project":name,"instance":uid});
            if project == name {
                return Ok(vec![option]);
            }
            if normalized.contains(&needle) && options.len() < 9 {
                options.push(option)
            }
        }
        if options.len() > 8 {
            return invalid("narrow_project_reference");
        }
        Ok(options)
    }

    pub(super) fn membership(&self, project: &str) -> Result<String> {
        let id = field(&self.turn["to"], "id")?;
        let p = Store::query_project(self.db, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(self.db, &p)?;
        if !board.seats.contains_key(id) {
            return invalid("outside_appointment");
        }
        let hired = p
            .members
            .iter()
            .find(|m| m.agent_id == id)
            .map(|m| m.hired_ms);
        Ok(sha256_hex(
            &json!([board.appointments.get(id), hired, board.leader(id)]).to_string(),
        ))
    }

    pub(super) fn can_read(&self, resource: &Value) -> Result<()> {
        if let Some(name) = resource["project"].as_str() {
            project_ref(self.db, name, field(resource, "instance")?)?;
            if !self.secretary() && resource["membership"] != self.membership(name)? {
                return conflict("stale_appointment");
            }
        } else if !self.secretary() {
            return invalid("outside_appointment");
        }
        Ok(())
    }

    pub(super) fn lookup(&self, granted: Option<&Value>) -> Result<Value> {
        models::check_fields(self.args, &["view", "project", "cursor"])?;
        let topic = field(self.args, "view")?;
        let global = matches!(topic, "people" | "models" | "projects" | "coordination");
        if matches!(
            topic,
            "candidates" | "briefing" | "meetings" | "coordination" | "deliveries"
        ) && !self.secretary()
        {
            return invalid("outside_appointment");
        }
        if !global
            && !matches!(
                topic,
                "team_names"
                    | "team_leader"
                    | "team_load"
                    | "candidates"
                    | "team_count"
                    | "team_members"
                    | "progress"
                    | "attention"
                    | "reports"
                    | "meetings"
                    | "deliveries"
                    | "briefing"
                    | "decisions"
                    | "groups"
            )
        {
            return invalid("invalid_chat_view");
        }
        if self.args.get("project").is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| s.len() > 256 || s.chars().any(people::unsafe_char))
        }) {
            return invalid("invalid_project_reference");
        }
        let resource = if let Some(scope) = granted {
            scope.clone()
        } else if global {
            if self.args.get("project").is_some() {
                return invalid("invalid_project_reference");
            }
            json!({"view":topic})
        } else {
            let mut targets = self.targets()?;
            if !self.secretary() {
                let mut visible = Vec::new();
                for mut target in targets {
                    match self.membership(field(&target, "project")?) {
                        Ok(current) => {
                            target["membership"] = json!(current);
                            visible.push(target);
                        }
                        Err(e) if e.code() == "outside_appointment" => {}
                        Err(e) => return Err(e),
                    }
                }
                targets = visible;
            }
            if targets.is_empty() {
                return self.record(
                    &json!({"view":topic}),
                    json!({"state":"unavailable","reason":"no_visible_match"}),
                );
            }
            if targets.len() > 1 {
                let names = targets
                    .iter()
                    .map(|p| p["project"].clone())
                    .collect::<Vec<_>>();
                return self.ask("question",&json!({"kind":"project_choice"}),
                     json!({"question":"Which project? · 请选择本次指代的项目","choices":names,"objects":targets,"multiple":false,"allow_text":false}));
            }
            let mut target = targets.pop().unwrap();
            target["view"] = json!(topic);
            target
        };
        self.can_read(&resource)?;
        if granted.is_none() {
            match self.allowed(&resource)? {
                Some(true) => {
                    if let Some(reused) = self.reuse_in_turn(&resource)? {
                        return self.record(&resource, reused);
                    }
                }
                Some(false) => {
                    return self.record(
                        &json!({"view":topic}),
                        json!({"state":"denied","reason":"user_denied_scope"}),
                    )
                }
                None => {
                    return self.ask(
                        "permission",
                        &resource,
                        json!({"session_allowed":!matches!(topic,"coordination"|"reports"),"minutes":15,
                        "purpose":"answer_current_question","operation":"read","max_items":if matches!(topic,"meetings"|"reports") {3} else {24},"runs":0}),
                    )
                }
            }
        }
        let mut result = if global {
            self.directory(topic)?
        } else {
            self.project(&resource, topic)?
        };
        result["state"] = json!("verified");
        self.record(&resource, result)
    }

    /// Project evidence comes from an actual submission, never the personal
    /// mailbox, handoff, reasoning or work memory. A team member can cite
    /// only their own work from their current appointment.
    fn reports(&self, resource: &Value, board: &Board) -> Result<Value> {
        let project = field(resource, "project")?;
        let instance = field(resource, "instance")?;
        let actor = field(&self.turn["to"], "id")?;
        let secretary = self.secretary();
        let candidates: Vec<_> = board
            .orders
            .iter()
            .enumerate()
            .filter_map(|(index, o)| {
                if !matches!(o.state.as_str(), "SUBMITTED" | "ACCEPTED")
                    || !o.owner_verified
                    || o.result.is_none()
                    || (!secretary && !o.owned_by(actor))
                {
                    return None;
                }
                let run = o.delivery_run.as_deref()?;
                Some(json!({"index":index,"run":run,"order":o.id,"owner":o.owner}))
            })
            .collect();
        let mut query=self.db.prepare_cached(
            "SELECT c.value->>'index',p.display_name,w.ended_ms,w.result->>'evidence'
             FROM json_each(?1) c CROSS JOIN work_runs w ON w.id=c.value->>'run'
             JOIN run_environments e ON e.run=w.id
             JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
             JOIN work_log l ON l.project=w.project AND l.actor=w.owner AND l.request_id='internal:finish-'||w.id
             WHERE w.project=?2 AND e.claim->>'instance'=?3 AND w.owner=c.value->>'owner'
               AND w.order_id=c.value->>'order' AND w.ended_ms IS NOT NULL AND w.result->>'action'='submit'
               AND l.response->>'state'='SUBMITTED' AND l.response->>'id'=w.order_id
               AND (?4 OR e.claim->>'appointment'=?5)
             ORDER BY w.ended_ms DESC,w.rowid DESC")?;
        let mut rows = query.query(params![
            json!(candidates).to_string(),
            project,
            instance,
            secretary,
            board.appointments.get(actor)
        ])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let o = &board.orders[row.get::<_, i64>(0)? as usize];
            let evidence: String = row.get(3)?;
            if o.result.as_deref() != Some(evidence.as_str()) {
                continue;
            }
            let safe = |text: &str, n| {
                prompt_text(text)
                    .unwrap_or_else(|_| "[withheld]".into())
                    .chars()
                    .take(n)
                    .collect::<String>()
            };
            items.push(json!({"source":"submitted_evidence","order_id":o.id,"version":o.version,"state":o.state,
                "run":o.delivery_run,"ended_ms":row.get::<_,i64>(2)?,"owner":o.owner,"name":safe(&row.get::<_,String>(1)?,128),
                "title":safe(&o.outcome,128),"evidence":safe(&evidence,768),"truncated":evidence.chars().count()>768}));
        }
        let mut result = json!({"project":project,"version":board.version,"topic":"reports","items":items,"total":items.len()});
        page_size(&mut result, "items", &self.args["cursor"], 3)?;
        Ok(result)
    }

    fn reuse_in_turn(&self, resource: &Value) -> Result<Option<Value>> {
        let mut stmt = self.db.prepare(
            "SELECT result FROM chat_calls
             WHERE session=?1 AND turn=?2 AND tool='chat_lookup' AND scope=?3
               AND args=?4 AND result->>'state'='verified'
             ORDER BY seq DESC",
        )?;
        let rows = stmt
            .query_map(
                params![
                    self.session(),
                    self.key(),
                    self.scope(resource),
                    self.args.to_string()
                ],
                |r| stored_json(r.get(0)?),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let Some(latest) = rows.first() else {
            return Ok(None);
        };
        if !fresh(self.db, resource, latest)? {
            return Ok(None);
        }
        let mut reused = latest.clone();
        reused["reused"] = json!(true);
        reused["no_new_information"] = json!(true);
        reused["next_steps"] = json!([
            "use_existing_verified_result",
            "ask_user_for_missing_constraint_or_change_query"
        ]);
        Ok(Some(reused))
    }

    fn directory(&self, topic: &str) -> Result<Value> {
        match topic {
            "coordination" => {
                let snap = director::coordination::owner::snapshot(self.db)?;
                let mut demand = Vec::new();
                for c in snap["conflicts"].as_array().into_iter().flatten() {
                    for r in c["requests"].as_array().into_iter().flatten() {
                        let alt = &c["options"]["move"]["candidate"];
                        demand.push(json!({"agent":c["agent"],"name":c["name"],"project":r["project"],"order":r["order"],
                            "version":r["version"],"priority":r["priority"],"phase":r["phase"],"can_advance":alt["project"]==r["project"] && alt["before"]==r["order"]}));
                    }
                }
                let mut page = json!({"version":sha256_hex(&snap["conflicts"].to_string()),"items":demand,"total":demand.len()});
                paginate(&mut page, "items", &self.args["cursor"])?;
                Ok(page)
            }
            "projects" => {
                let (ver, items) = projects_directory(self.db)?;
                let mut result = json!({"version":ver,"items":items,"total":items.len()});
                paginate(&mut result, "items", &self.args["cursor"])?;
                Ok(result)
            }
            "models" => {
                let ver = models::version(self.db)?;
                let items: Vec<Value> = models::list(self.db, ver)?["profiles"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["disabled"] != true)
                    .map(|p| {
                        json!({"profile":p["profile_id"],"revision":p["revision"],"name":p["name"],"harness":p["harness"],"model":p["model"],"effort":p["effort"]})
                    })
                    .collect();
                let mut result = json!({"version":ver,"items":items,"total":items.len()});
                paginate(&mut result, "items", &self.args["cursor"])?;
                Ok(result)
            }
            "people" => {
                let snap = availability::snapshot(self.db, &json!({}), None)?;
                let items: Vec<Value> = snap["people"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| {
                        json!({"id":p["id"],"name":p["display_name"],"role":p["role"],"available":p["availability"],
                             "eligible":p["eligible"],"reason":p["reason"],"active":p["active"],"queued":p["queued"]})
                    })
                    .collect();
                let mut result =
                    json!({"version":snap["observation"],"items":items,"total":items.len()});
                paginate(&mut result, "items", &self.args["cursor"])?;
                Ok(result)
            }
            _ => invalid("invalid_chat_view"),
        }
    }

    fn project(&self, resource: &Value, topic: &str) -> Result<Value> {
        if topic == "decisions" && self.secretary() {
            let mut page =
                secretary::answers::decision_page(self.db, resource, &self.args["cursor"])?;
            for row in page["items"].as_array_mut().into_iter().flatten() {
                let title = row["title"]
                    .as_str()
                    .or_else(|| row["outcome"].as_str())
                    .unwrap_or_default();
                let safe = prompt_text(title).unwrap_or_else(|_| "[withheld]".into());
                *row = json!({"kind":row["kind"],"id":row["id"],"title":safe.chars().take(160).collect::<String>(),
                        "phase":row["phase"],"next":row["next"],"updated_ms":row["updated_ms"]});
            }
            return Ok(page);
        }
        let project = field(resource, "project")?;
        let p = Store::query_project(self.db, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(self.db, &p)?;
        if topic == "reports" {
            return self.reports(resource, &board);
        }
        if topic == "deliveries" {
            let mut s = self
                .db
                .prepare("SELECT body FROM delivery_orders WHERE uid=? ORDER BY rowid DESC")?;
            let rows = s.query_map([field(resource, "instance")?], |row| {
                stored_json(row.get(0)?)
            })?;
            let mut items = Vec::new();
            for order in rows {
                let o = order?;
                items.push(json!({"delivery":o["id"],"method":o["method"],"status":o["state"],
                    "revision":o["source"]["revision"],"step":o["step"],"serial":o["serial"],"updated_ms":o["updated_ms"]}));
            }
            let mut result = json!({"items":items,"version":board.version});
            paginate(&mut result, "items", &self.args["cursor"])?;
            return Ok(result);
        }
        if topic == "meetings" {
            let mut items =
                meetings::chat::active_questions(self.db, field(resource, "instance")?)?;
            for row in &mut items {
                let q = &row["question"];
                let safe = |s: &Value, n: usize| {
                    prompt_text(s.as_str().unwrap_or_default())
                        .unwrap_or_else(|_| "[withheld]".into())
                        .chars()
                        .take(n)
                        .collect::<String>()
                };
                *row = json!({"id":row["id"],"title":safe(&row["topic"],96),"phase":row["phase"],"goal":row["goal"],
                    "question":safe(&q["text"],256),"revision":q["revision"],"impact":safe(&q["impact"],160),
                    "options":q["options"].as_array().into_iter().flatten().map(|o|safe(o,96)).collect::<Vec<_>>(),
                    "awaiting_answer":q["invitation"].is_number() && q["decision"].is_null()});
            }
            let mut result = json!({"project":project,"version":board.version,"items":items,"total":items.len()});
            page_size(&mut result, "items", &self.args["cursor"], 3)?;
            return Ok(result);
        }
        if topic == "briefing" {
            let mut page =
                secretary::briefing::chat(self.db, resource, &self.args["cursor"], board.version)?;
            for item in page["items"].as_array_mut().into_iter().flatten() {
                item["title"] = json!(prompt_text(item["title"].as_str().unwrap_or_default())
                    .unwrap_or_else(|_| "[withheld]".into())
                    .chars()
                    .take(128)
                    .collect::<String>());
            }
            page["topic"] = json!("briefing");
            return Ok(page);
        }
        if topic == "candidates" {
            let availability = availability::snapshot(
                self.db,
                &json!({"project":project,"expected_instance":resource["instance"]}),
                None,
            )?;
            let mut candidates = availability["people"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| {
                    p["eligible"] == true
                        && matches!(p["availability"].as_str(), Some("idle" | "shareable"))
                })
                .map(|p| {
                    json!({"id":p["id"],"name":p["display_name"],
                    "availability":p["availability"],"active":p["active"],"queued":p["queued"]})
                })
                .collect::<Vec<_>>();
            candidates.sort_by_key(|p| p["availability"] != "idle");
            let mut result = json!({"project":project,"project_status":p.status,"version":board.version,"observation":availability["observation"],"topic":topic,
                "people":candidates,"total":candidates.len()});
            paginate(&mut result, "people", &self.args["cursor"])?;
            return Ok(result);
        }
        let view = secretary::answers::read(
            self.db,
            &json!({"action":"work.answer","project":project,"instance":resource["instance"],"topic":topic}),
        )?;
        let mut result = json!({"project":project,"project_status":p.status,"version":board.version,"topic":topic});
        if topic.starts_with("team_") {
            result["people_version"] = json!(team_people_fingerprint(self.db, &board)?);
        } else if matches!(topic, "progress" | "attention") {
            result["meetings_version"] =
                json!(meetings_fingerprint(self.db, field(resource, "instance")?)?);
        }
        for k in ["total", "leaders", "people", "lines"] {
            if let Some(v) = view.get(k) {
                result[k] = v.clone()
            }
        }
        if matches!(topic, "attention" | "progress") && self.secretary() {
            for line in result["lines"].as_array_mut().into_iter().flatten() {
                if line["kind"] == "order" && line["phase"] == "failed" {
                    let o = &board.orders[board.index(field(line, "order_id")?)?];
                    line["failure_receipt"] =
                        failure(self.db, project, field(resource, "instance")?, o)?;
                }
            }
        }
        if result["people"].is_array() {
            paginate(&mut result, "people", &self.args["cursor"])?;
        } else if !self.args["cursor"].is_null() {
            return invalid("invalid_cursor");
        }
        Ok(result)
    }
}

// Only a matching final daemon receipt for the latest attempt can explain
// a failure. Never project arbitrary diagnostic text, notes, or older runs.
fn failure(db: &Connection, project: &str, uid: &str, o: &Order) -> Result<Value> {
    if o.state != "FAILED" || !o.owner_verified {
        return Ok(Value::Null);
    }
    let row=db.query_row(
       "SELECT w.id,w.ended_ms,w.owner,w.result->>'error',l.response->>'state',l.response->>'id',
        e.claim->>'instance',e.claim->>'owner_identity'
        FROM work_runs w LEFT JOIN work_log l ON l.project=w.project AND l.actor=w.owner
           AND l.request_id='internal:finish-'||w.id
        LEFT JOIN run_environments e ON e.run=w.id WHERE w.project=? AND w.order_id=?
        ORDER BY w.rowid DESC LIMIT 1",params![project,o.id],|r|
            Ok(json!({"id":r.get::<_,String>(0)?,"ended_ms":r.get::<_,Option<i64>>(1)?,
                "owner":r.get::<_,String>(2)?,"code":r.get::<_,Option<String>>(3)?,
                "state":r.get::<_,Option<String>>(4)?,"order":r.get::<_,Option<String>>(5)?,
                "instance":r.get::<_,Option<String>>(6)?,"identity":r.get::<_,Option<String>>(7)?}))).optional()?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    if row["owner"] != o.owner
        || row["instance"] != uid
        || row["order"] != o.id
        || row["state"] != "FAILED"
        || row["ended_ms"].is_null()
        || row["code"] != o.note
        || row["identity"] != address::person(db, &o.owner)?.address.identity
    {
        return Ok(Value::Null);
    }
    let reason = secretary::failure_category(&o.note);
    if reason == "run_failed" {
        return Ok(Value::Null);
    }
    Ok(
        json!({"source":"work_run_receipt","run":row["id"],"ended_ms":row["ended_ms"],"cause":reason}),
    )
}

fn projects_directory(db: &Connection) -> Result<(String, Vec<Value>)> {
    let mut names = db.prepare(
        "SELECT project,uid,status FROM project_instances JOIN projects ON name=project ORDER BY project",
    )?;
    let raw = names
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let ver = sha256_hex(&json!(raw).to_string());
    let items = raw
        .into_iter()
        .map(|(project, _, status)| json!({"project":project,"status":status}))
        .collect();
    Ok((ver, items))
}

fn team_people_fingerprint(db: &Connection, board: &Board) -> Result<String> {
    let mut stmt = db.prepare_cached(
        "SELECT identity,revision,display_name FROM person_profiles WHERE agent=?",
    )?;
    let mut rows = Vec::with_capacity(board.seats.len());
    for id in board.seats.keys() {
        let profile = stmt
            .query_row([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .optional()?;
        rows.push((id.as_str(), profile));
    }
    Ok(sha256_hex(&json!(rows).to_string()))
}

fn meetings_fingerprint(db: &Connection, uid: &str) -> Result<String> {
    let mut stmt = db
        .prepare_cached("SELECT id,phase,body FROM requirement_meetings WHERE uid=? ORDER BY id")?;
    let rows = stmt
        .query_map([uid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(sha256_hex(&json!(rows).to_string()))
}

pub(super) fn fresh(db: &Connection, resource: &Value, result: &Value) -> Result<bool> {
    let Some(view) = resource["view"].as_str() else {
        return Ok(false);
    };
    match view {
        "people" => {
            let snap = availability::snapshot(db, &json!({}), None)?;
            Ok(result["version"] == snap["observation"])
        }
        "models" => Ok(result["version"] == json!(models::version(db)?)),
        "projects" => Ok(result["version"] == json!(projects_directory(db)?.0)),
        "coordination" => {
            let snap = director::coordination::owner::snapshot(db)?;
            Ok(result["version"] == sha256_hex(&snap["conflicts"].to_string()))
        }
        // Deliveries, meetings, decisions, groups, and one-time reports can change independently of board.version.
        "deliveries" | "meetings" | "decisions" | "groups" | "reports" => Ok(false),
        _ => {
            let (Some(name), Some(uid)) =
                (resource["project"].as_str(), resource["instance"].as_str())
            else {
                return Ok(false);
            };
            if project_ref(db, name, uid).is_err() {
                return Ok(false);
            }
            if view == "briefing" && secretary::briefing::verify_chat_scope(db, result).is_err() {
                return Ok(false);
            }
            let Some(p) = Store::query_project(db, name)? else {
                return Ok(false);
            };
            let board = Board::load(db, &p)?;
            if result["version"] != board.version {
                return Ok(false);
            }
            if view != "briefing" && result["project_status"] != p.status {
                return Ok(false);
            }
            if view == "candidates" {
                let snap = availability::snapshot(
                    db,
                    &json!({"project": name, "expected_instance": uid}),
                    None,
                )?;
                return Ok(result["observation"] == snap["observation"]);
            }
            if view.starts_with("team_") {
                return Ok(result["people_version"] == team_people_fingerprint(db, &board)?);
            }
            if matches!(view, "progress" | "attention") {
                return Ok(result["meetings_version"] == meetings_fingerprint(db, uid)?);
            }
            Ok(true)
        }
    }
}

pub(super) fn observed_people(
    db: &Connection,
    resource: &Value,
    result: &Value,
    call_id: &str,
) -> Result<Vec<Value>> {
    let Some(view) = resource["view"].as_str() else {
        return Ok(vec![]);
    };
    if !matches!(
        view,
        "people" | "team_names" | "team_load" | "team_leader" | "candidates"
    ) {
        return Ok(vec![]);
    }
    let list = if view == "people" {
        result["items"].as_array()
    } else {
        result["people"].as_array()
    };
    let mut stmt = db.prepare_cached("SELECT identity FROM person_profiles WHERE agent=?")?;
    let mut out = Vec::new();
    for row in list.into_iter().flatten() {
        let Some(id) = row["id"].as_str().or_else(|| row["agent_id"].as_str()) else {
            continue;
        };
        let Some(identity): Option<String> = stmt.query_row([id], |r| r.get(0)).optional()? else {
            continue;
        };
        let name = row["name"]
            .as_str()
            .or_else(|| row["display_name"].as_str())
            .unwrap_or_default();
        let mut entry = json!({
            "id": id,
            "identity": identity,
            "name": name,
            "role": row["role"],
            "view": view,
            "call_id": call_id,
        });
        if let Some(project) = resource["project"].as_str() {
            entry["project"] = json!(project);
            entry["instance"] = resource["instance"].clone();
        }
        out.push(entry);
    }
    Ok(out)
}

fn paginate(result: &mut Value, key: &str, cursor: &Value) -> Result<()> {
    page_size(result, key, cursor, 24)
}

fn page_size(result: &mut Value, key: &str, cursor: &Value, limit: usize) -> Result<()> {
    let revision = sha256_hex(&result.to_string());
    let Some(values) = result[key].as_array() else {
        return Ok(());
    };
    let offset = if cursor.is_null() {
        0
    } else {
        models::check_fields(cursor, &["revision", "offset"])?;
        if cursor["revision"] != revision {
            return conflict("chat_page_changed");
        }
        integer(
            cursor.get("offset"),
            1,
            values.len() as i64,
            "invalid_cursor",
        )? as usize
    };
    let end = (offset + limit).min(values.len());
    let more = end < values.len();
    result[key] = json!(&values[offset..end]);
    if more {
        result["cursor"] = json!({"revision":revision,"offset":end})
    }
    Ok(())
}
