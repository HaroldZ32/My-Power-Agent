//! The claim records immutable inputs. The scheduler, host adapter and
//! authenticated tool server fill separate, write-once observations. A
//! previously stored model reply is never a source for these fields.
use super::*;
use crate::orchestrator::environment::RunUpdate;

pub(in crate::store) fn initialize_environments(db: &mut Connection) -> rusqlite::Result<()> {
    // Optional local diagnostics. Writer 63 can safely ignore this table.
    // Neither the immutable host report nor a command sample grants a lease.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS run_command_activity(
        run TEXT PRIMARY KEY REFERENCES work_runs(id) ON DELETE CASCADE,
        observed_ms INTEGER NOT NULL);",
    )?;
    if database::has_table(db, "run_environments")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE run_environments(
            run TEXT PRIMARY KEY REFERENCES work_runs(id) ON DELETE CASCADE,
            claim TEXT NOT NULL,host TEXT,session TEXT,mcp_protocol TEXT);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::ENVIRONMENT_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn claim(db: &Connection, p: &ProjectRecord, job: &Value) -> Result<()> {
    let snapshot = &job["snapshot"];
    let deps: Vec<_> = job["dependencies"].as_array().into_iter().flatten().map(|d|
        json!({"id":d["id"],"version":d["version"],"commit":d["commit"],"snapshot_id":d["snapshot_id"]})
    ).collect();
    let seat = &job["seat"];
    let mut claim = json!({
        "instance":knowledge::uid(db,&p.name)?,"appointment":job["appointment"],"order_version":job["order"]["version"],
        "acceptance":job["order"]["acceptance"],"dependencies":deps,
        "baseline":snapshot["baseline"],"input":snapshot["input"],"revision":snapshot["revision"],
        "mpa_version":env!("CARGO_PKG_VERSION"),"writer":database::MAILBOX_WRITER,
        "source_ref":seat["source_ref"],
        "profile_id":seat["profile_id"],"profile_revision":seat["revision"],
        "harness":seat["harness"],"requested_effort":seat["effort"],"requested_model":seat["model"].as_str().and_then(crate::orchestrator::environment::model)
    });
    if let Some(input) = job.get("git_input") {
        claim["git_input"] = input.clone();
    }
    if let Some(pin) = job.get("required_input_pin") {
        claim["required_input_pin"] = pin.clone();
    }
    // Numeric IDs may be reassigned after a person is removed. Preserve
    // the identity observed at admission for attribution across renames.
    let identity: Option<String> = db
        .query_row(
            "SELECT identity FROM person_profiles WHERE agent=?",
            [field(job, "owner")?],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(identity) = identity {
        claim["owner_identity"] = json!(identity);
    }
    if job["order"]["planning"] != true
        && job["order"]["write_paths"]
            .as_array()
            .is_some_and(|paths| !paths.is_empty())
    {
        claim["write_paths"] = job["order"]["write_paths"].clone();
        claim["bound_to_policy"] = json!(job["order"]["bound_to_policy"] == true);
    }
    if let Some(bound) = job["order"].get("dispatch_scope") {
        claim["dispatch_scope"] = bound.clone();
    }
    if let Some(seen) = job.get("reviews") {
        claim["reviews"] = seen.clone();
    }
    if let Some(questions) = job.get("questions") {
        claim["questions"] = questions.clone();
    }
    if let Some(observed) = job.get("member_question_refs") {
        claim["member_question_refs"] = observed.clone();
    }
    if let Some(m) = job.get("meeting") {
        claim["meeting"] = json!({"send_protocol":1,"meeting_id":m["meeting_id"],"round":m["round"],
            "cell":m["cell"],"stage":m["stage"],"role":m["role"],"material":m["material"],
            "service_version":job["service_version"]});
    }
    db.execute(
        "INSERT INTO run_environments(run,claim) VALUES(?,?)",
        params![field(job, "run")?, claim.to_string()],
    )?;
    Ok(())
}

// Old work stores are keyed by project incarnation and agent number.
// A number alone cannot connect a previous capture to the current person.
// None means the Run/order pair is invalid. Some(false) means a real Run
// without proof that it belongs to this person in this project instance.
pub(super) fn verified_captures(
    db: &Connection,
    project: &str,
    agent: &str,
    candidates: &[(String, String)],
) -> Result<Vec<Option<bool>>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(
        "SELECT (
             SELECT i.uid IS NOT NULL AND p.identity IS NOT NULL FROM work_runs w
             LEFT JOIN run_environments e ON e.run=w.id
             LEFT JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
             LEFT JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
             WHERE w.id=c.value->>0 AND w.order_id=c.value->>1
               AND w.project=?1 AND w.owner=?2 AND w.ended_ms IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM meeting_runs m WHERE m.run=w.id)
         ) FROM json_each(?3) c ORDER BY c.key",
    )?;
    let verified = stmt
        .query_map(
            params![project, agent, json!(candidates).to_string()],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<Vec<Option<bool>>>>()?;
    Ok(verified)
}

pub(super) fn recall(
    db: &Connection,
    run: &str,
    candidates: &[(String, String)],
) -> Result<ControlOutcome> {
    // Derive the reader from the active Run, not from the memory database.
    let reader: Option<(String, String, Option<String>)> = db
        .query_row(
            "SELECT w.project,w.owner,e.claim->>'required_input_pin' FROM work_runs w
         JOIN run_environments e ON e.run=w.id
         JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
         JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
         WHERE w.id=? AND w.ended_ms IS NULL AND w.result IS NULL
           AND NOT EXISTS(SELECT 1 FROM meeting_runs m WHERE m.run=w.id)",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((project, agent, pin)) = reader else {
        return conflict("work_memory_run_mismatch");
    };
    if let Some(pin) = pin {
        if !relation::required::run_current(db, &project, run, &pin)? {
            return conflict(relation::required::BLOCKED);
        }
    }
    let allowed: Vec<_> = verified_captures(db, &project, &agent, candidates)?
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect();
    Ok(ControlOutcome::plain(json!(allowed)))
}

pub(super) fn observe(db: &Connection, run: &str, update: RunUpdate) -> Result<ControlOutcome> {
    let (column, value) = match update {
        RunUpdate::Attempt(signal) => return liveness::observe(db, run, signal),
        RunUpdate::MeetingSending(group) => {
            if group<=1 || meetings::active(db,run)?!=Some(true)
                || db.execute(
                    "UPDATE run_environments SET host=json_set(host,'$._group',?,'$.sent_ms',?)
                    WHERE run=? AND host IS NOT NULL AND host->>'sent_ms' IS NULL
                    AND EXISTS(SELECT 1 FROM work_runs WHERE id=run_environments.run AND result IS NULL AND ended_ms IS NULL)",
                    params![group,now_ms(),run])?!=1{
                return conflict("stale_meeting_attempt");
            }
            return Ok(ControlOutcome::plain(Value::Null));
        }
        RunUpdate::MeetingProbe(identified) => {
            if meetings::active(db,run)?!=Some(true) ||
                db.execute(
                    "UPDATE run_environments SET host=json_set(host,'$.heartbeat_ms',?1,
                        '$.progress_ms',coalesce(host->>'progress_ms',CASE WHEN ?2 THEN ?1 END))
                    WHERE run=?3 AND host->>'sent_ms' IS NOT NULL
                    AND EXISTS(SELECT 1 FROM work_runs WHERE id=run_environments.run AND result IS NULL AND ended_ms IS NULL)",
                    params![now_ms(),identified,run])?!=1{
                return conflict("stale_meeting_attempt");
            }
            return Ok(ControlOutcome::plain(Value::Null));
        }
        RunUpdate::Host(info) => ("host", json!(info).to_string()),
        RunUpdate::Session(info) => ("session", json!(info).to_string()),
        RunUpdate::Mcp(version) => {
            if !crate::orchestrator::environment::MCP_VERSIONS.contains(&version.as_str()) {
                return invalid("unknown_mcp_protocol");
            }
            ("mcp_protocol", version)
        }
    };
    let project:Option<String>=db.query_row(&format!(
        "UPDATE run_environments SET {column}=? WHERE run=? AND {column} IS NULL
         AND EXISTS(SELECT 1 FROM work_runs w JOIN projects p ON p.name=w.project
            WHERE w.id=run_environments.run AND w.ended_ms IS NULL AND w.result IS NULL AND p.status IN ('active','paused'))
         RETURNING (SELECT project FROM work_runs w WHERE w.id=run_environments.run)"
    ), params![value,run], |row|row.get(0)).optional()?;
    let Some(project) = project else {
        return conflict("stale_run_observation");
    };
    Ok(if column == "session" {
        changed(&project, json!({}))
    } else {
        ControlOutcome::plain(json!({}))
    })
}

pub(super) fn history(db: &Connection, p: &ProjectRecord, req: &Value) -> Result<Value> {
    let uid = knowledge::uid(db, &p.name)?;
    if req.get("expected_instance").is_some() && req["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let after = match req.get("after") {
        None => 0,
        Some(n) => n
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| Error::Request("invalid_cursor".into()))?,
    };
    let filter = |key| req.get(key).map(|_| field(req, key)).transpose();
    let mut st=db.prepare(
        "SELECT w.rowid,w.id,w.owner,w.order_id,w.started_ms,w.ended_ms,json_remove(e.claim,'$.required_input_pin'),json_remove(e.host,'$._group'),e.session,e.mcp_protocol,
            (SELECT json_object('state',a.state,'started_ms',a.started_ms,
              'heartbeat_ms',a.heartbeat_ms,'progress_ms',a.progress_ms,'waiting_for',a.waiting_for,
              'retry',json((SELECT json_object('extra',json(CASE WHEN t.predecessor IS NULL THEN 'false' ELSE 'true' END),
                'phase',t.phase,'reserved_micros',t.reserved_micros,'spent_micros',t.spent_micros,
                'currency',l.currency,'cap_micros',l.cap_micros) FROM work_retry_attempts t
                LEFT JOIN work_retry_limits l ON l.uid=t.uid AND l.root_id=t.root_id WHERE t.run=a.run)),
              'last_report_ms',(SELECT i.created_ms FROM work_interactions i
                WHERE i.run=a.run AND i.kind='progress' ORDER BY i.rowid DESC LIMIT 1),
              'file_checkpoint',json((SELECT json_set(i.receipt->'file_checkpoint',
                  '$.saved_ms',i.created_ms,'$.pinned',json(CASE WHEN EXISTS(
                    SELECT 1 FROM snapshot_pins p WHERE p.uid=a.uid
                    AND p.id=i.receipt->>'$.file_checkpoint.draft' AND p.kind='checkpoint'
                    AND p.binding=i.run) THEN 'true' ELSE 'false' END))
                FROM work_interactions i WHERE i.run=a.run AND i.kind='checkpoint'
                  AND CASE WHEN json_valid(i.receipt) THEN i.receipt->>'status'='saved' ELSE 0 END
                ORDER BY i.rowid DESC LIMIT 1)),
              'last_active_command_ms',coalesce((SELECT c.observed_ms FROM run_command_activity c WHERE c.run=a.run),
                CASE WHEN a.waiting_for='active_command' THEN a.heartbeat_ms END),
              'checkpoint_kind',CASE
                WHEN a.checkpoint GLOB 'file:*' THEN 'file'
                WHEN a.checkpoint GLOB 'tool:*' THEN 'tool'
                WHEN a.checkpoint GLOB 'assistant:*' THEN 'assistant'
                WHEN a.checkpoint IS NOT NULL THEN 'legacy' END,
              'diagnostic',CASE WHEN a.ended_ms IS NULL AND a.waiting_for='active_command'
                AND a.heartbeat_ms-coalesce(a.progress_ms,a.started_ms)>=?5 THEN 'active_command_without_checkpoint' END,
              'ended_ms',a.ended_ms,'retry_ms',a.retry_ms) FROM order_attempts a WHERE a.run=w.id)
         FROM work_runs w LEFT JOIN run_environments e ON e.run=w.id
         WHERE w.project=?1 AND w.rowid>?2 AND (?3 IS NULL OR w.id=?3)
           AND (?4 IS NULL OR w.order_id=?4) ORDER BY w.rowid LIMIT 8"
    )?;
    let items = st
        .query_map(
            params![
                p.name,
                after,
                filter("run")?,
                filter("order_id")?,
                crate::secretary::STALL_AFTER.as_millis() as i64
            ],
            |row| {
                let record = |i| {
                    row.get::<_, Option<String>>(i)?
                        .map(stored_json)
                        .transpose()
                };
                Ok(
                    json!({"seq":row.get::<_,i64>(0)?,"run":row.get::<_,String>(1)?,
            "owner":row.get::<_,String>(2)?,"order_id":row.get::<_,String>(3)?,
            "started_ms":row.get::<_,i64>(4)?,"ended_ms":row.get::<_,Option<i64>>(5)?,
            "claim":record(6)?,"host":record(7)?,"session":record(8)?,
            "mcp_protocol":row.get::<_,Option<String>>(9)?,"attempt":record(10)?}),
                )
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"items":items,"instance":uid}))
}

pub(super) fn observations(db: &Connection, p: &ProjectRecord, board: &Board) -> Result<Value> {
    let mut out = json!({});
    let mut st=db.prepare(
        "SELECT w.id,json_extract(e.claim,'$.requested_model'),json_extract(e.session,'$.model'),json_extract(e.claim,'$.harness'),
                e.claim->>'requested_effort',e.session->>'sent_effort',e.session->>'effort',e.session->>'effort_status',
                e.claim->>'profile_id',e.claim->>'profile_revision'
         FROM work_runs w JOIN run_environments e ON e.run=w.id
         JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
         JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
         WHERE w.owner=? AND w.project=? ORDER BY w.started_ms DESC,w.rowid DESC LIMIT 1")?;
    for agent in board.seats.keys() {
        if let Some(last) = st
            .query_row(params![agent, p.name], |r| {
                Ok(json!({"run":r.get::<_,String>(0)?,
            "requested":r.get::<_,Option<String>>(1)?,"actual":r.get::<_,Option<String>>(2)?,
            "harness":r.get::<_,Option<String>>(3)?,
            "requested_effort":r.get::<_,Option<String>>(4)?,"sent_effort":r.get::<_,Option<String>>(5)?,
            "effort":r.get::<_,Option<String>>(6)?,"effort_status":r.get::<_,Option<String>>(7)?,
            "profile_id":r.get::<_,Option<String>>(8)?,"profile_revision":r.get::<_,Option<i64>>(9)?}))
            })
            .optional()?
        {
            out[agent] = last;
        }
    }
    Ok(out)
}

impl Seat {
    pub(super) fn native(harness: &str, model: Option<String>) -> Self {
        Self {
            harness: harness.trim().to_ascii_lowercase(),
            model,
            effort: None,
            profile: None,
            source_ref: None,
        }
    }

    pub(super) fn explicit(h: &str, item: &Value, prior: Option<&Seat>) -> Result<Self> {
        let mut seat = Self::native(h, models::model(item)?);
        let old = prior.filter(|p| p.harness == seat.harness);
        if let Some(value) = item.get("effort") {
            if old.is_some_and(|p| p.source_ref.is_some()) && !flag(item, "host_login")? {
                return conflict("source_requires_profile");
            }
            seat.effort = models::effort(h, seat.model.as_deref(), value)?;
        } else if let Some(old) = old.filter(|p| p.effort.is_some()) {
            if old.model != seat.model || old.source_ref.is_some() {
                return conflict("reselect_effort");
            }
            seat.effort.clone_from(&old.effort);
        }
        models::check_effort_login(h, seat.effort.as_deref(), None)?;
        Ok(seat)
    }

    pub(super) fn snapshot_allowed(&self) -> bool {
        !self.harness.trim().eq_ignore_ascii_case("agy")
            || crate::orchestrator::agy::snapshot_enabled(self.source_ref.as_ref())
    }

    pub(super) fn available(&self, db: &Connection) -> Result<()> {
        self.available_in(db, mailbox_state(db))
    }

    fn available_in(&self, db: &Connection, state: Option<&Path>) -> Result<()> {
        models::check_effort_login(
            &self.harness,
            self.effort.as_deref(),
            self.source_ref.as_ref(),
        )?;
        if self.source_ref.is_some() && self.profile.is_none() {
            return conflict("profile_binding_mismatch");
        }
        if let Some(binding) = &self.profile {
            if binding.resolve_in(db, state)? != *self {
                return conflict("profile_binding_mismatch");
            }
        }
        Ok(())
    }
}

fn active(db: &Connection, project: &str, agent: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT id FROM work_runs WHERE project=? AND owner=? AND ended_ms IS NULL",
            params![project, agent],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn selection(
    db: &Connection,
    uid: &str,
    role: &str,
    preferences: &BTreeMap<String, Seat>,
    item: &Value,
) -> Result<(Seat, &'static str)> {
    if item.get("profile_id").is_some() {
        models::check_fields(item, &["agent", "profile_id", "revision"])?;
        return Ok((models::Binding::from_request(item)?.resolve(db)?, "profile"));
    }
    models::check_fields(
        item,
        &[
            "agent",
            "harness",
            "model",
            "effort",
            "host_login",
            "inherit",
        ],
    )?;
    if item.get("host_login").is_some()
        && (!flag(item, "host_login")? || item.get("effort").is_none())
    {
        return invalid("ambiguous_model_setting");
    }
    let h = models::harness(item)?;
    if item.get("model").is_some() {
        if item.get("inherit").is_some() {
            return invalid("ambiguous_model_setting");
        }
        return Ok((Seat::explicit(&h, item, preferences.get(&h))?, "explicit"));
    }
    if item.get("effort").is_some() {
        return invalid("ambiguous_model_setting");
    }
    if !flag(item, "inherit")? {
        if let Some(prior) = preferences.get(&h) {
            prior.available(db)?;
            return Ok((prior.clone(), "preference"));
        }
    }
    models::default_seat(db, uid, role, &h)
}

// Executable discovery is done by the daemon, outside the transaction.
// Keep only the last observation on this connection. Offline library users
// and upgrade tools have no scheduler and must not invent host availability.
pub(super) fn observe_installed(db: &Connection, installed: &[&str]) -> Result<()> {
    db.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS work_execution_hosts(
        slot INTEGER PRIMARY KEY, names BLOB NOT NULL)",
    )?;
    let changed = db.execute(
        "INSERT INTO temp.work_execution_hosts VALUES(1,?1)
        ON CONFLICT(slot) DO UPDATE SET names=excluded.names WHERE names<>excluded.names",
        [json!(installed).to_string()],
    )?;
    if changed != 0 {
        db.execute("DELETE FROM temp.overview_cache", [])?;
    }
    Ok(())
}

pub(super) fn installed_hosts(db: &Connection) -> Result<Option<Vec<String>>> {
    let observed = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_schema
            WHERE name='work_execution_hosts')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if observed {
        Ok(Some(decode(db.query_row(
            "SELECT names FROM temp.work_execution_hosts WHERE slot=1",
            [],
            |r| r.get(0),
        )?)?))
    } else {
        Ok(None)
    }
}

impl Board {
    pub(super) fn hydrate_runtimes(
        &mut self,
        db: &Connection,
        project: &str,
        state: Option<&Path>,
        installed: Option<&[&str]>,
    ) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let installed = match installed {
            Some(hosts) => Some(hosts.iter().map(|s| (*s).to_owned()).collect()),
            None => installed_hosts(db)?,
        };
        for (agent, seat) in &self.seats {
            if let Some(hosts) = &installed {
                if !hosts.contains(&seat.harness) {
                    self.runtime_errors
                        .insert(agent.clone(), "host_unavailable".into());
                } else if seat
                    .source_ref
                    .as_ref()
                    .is_some_and(|source| state.is_none_or(|path| !source.installed(path)))
                {
                    self.runtime_errors
                        .insert(agent.clone(), "model_source_unavailable".into());
                }
            }
            self.preferences
                .entry(agent.clone())
                .or_default()
                .insert(seat.harness.clone(), seat.clone());
            if let Err(e) = seat.available_in(db, state) {
                if matches!(e, Error::Storage(_)) {
                    return Err(e);
                }
                self.runtime_errors.insert(agent.clone(), e.code().into());
            }
        }
        // A v0.2.0 pending setting belonged to the only active Run on that seat.
        for agent in self.pending_runtimes.keys() {
            if !self.pending_after.contains_key(agent) {
                if let Some(run) = active(db, project, agent)? {
                    self.pending_after.insert(agent.clone(), run);
                }
            }
        }
        Ok(())
    }

    pub(super) fn activate(&mut self, agent: &str, seat: Seat) {
        self.preferences
            .entry(agent.into())
            .or_default()
            .insert(seat.harness.clone(), seat.clone());
        self.seats.insert(agent.into(), seat);
        self.runtime_errors.remove(agent);
    }

    fn schedule(&mut self, agent: &str, seat: Seat, run: Option<&str>) {
        if let Some(run) = run {
            self.pending_after.insert(agent.into(), run.into());
            self.pending_runtimes.insert(agent.into(), seat);
        } else {
            self.activate(agent, seat);
        }
    }

    pub(super) fn promote_runtime(&mut self, actor: &str, run: &str, res: &mut Value) {
        if self.pending_after.get(actor).is_none_or(|r| r != run) {
            return;
        }
        self.pending_after.remove(actor);
        if let Some(seat) = self.pending_runtimes.remove(actor) {
            if self.seats.contains_key(actor) {
                res["runtime"] = json!(seat);
                self.activate(actor, seat);
            }
        }
    }

    pub(super) fn set_runtime(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        req: &Value,
    ) -> Result<Value> {
        if !self.enabled || !matches!(p.status.as_str(), "active" | "paused") {
            return conflict("requires_work_project");
        }
        models::check_fields(
            req,
            &[
                "action",
                "agent",
                "harness",
                "model",
                "effort",
                "expected_instance",
                "version",
                "request_id",
            ],
        )?;
        let agent = field(req, "agent")?;
        if !self.seats.contains_key(agent) {
            return invalid("agent_not_in_project");
        }
        let seat = Seat::explicit(&models::harness(req)?, req, self.seats.get(agent))?;
        let run = active(db, &p.name, agent)?;
        self.schedule(agent, seat.clone(), run.as_deref());
        Ok(json!({"agent":agent,"after_run":run,"runtime":seat}))
    }

    pub(super) fn join_runtime(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        r: &Value,
    ) -> Result<Value> {
        if r.get("source_ref").is_some() {
            return invalid("source_requires_profile");
        }
        let agent = field(r, "agent")?;
        let h = models::harness(r)?;
        let (seat, source) = if r.get("profile_id").is_some() || r.get("revision").is_some() {
            if r.get("model").is_some() || r.get("effort").is_some() || r.get("inherit").is_some() {
                return invalid("ambiguous_model_setting");
            }
            let seat = models::Binding::from_request(r)?.resolve(db)?;
            if seat.harness != h {
                return invalid("profile_harness_mismatch");
            }
            (seat, "profile")
        } else if flag(r, "inherit")?
            || (!self.seats.contains_key(agent) && r.get("model").is_none())
        {
            if r.get("model").is_some() || r.get("effort").is_some() {
                return invalid("ambiguous_model_setting");
            }
            let role = if self.leader(agent) || r["role"] == "leader" {
                "leader"
            } else {
                "member"
            };
            let resolved = models::default_seat(db, &knowledge::uid(db, &p.name)?, role, &h)?;
            if r.get("expected_default")
                .is_some_and(|d| d != &json!({"runtime":resolved.0,"source":resolved.1}))
            {
                return conflict("default_changed");
            }
            resolved
        } else {
            // Preserve the original join override, including a missing model.
            (
                if r.get("model").is_some() || r.get("effort").is_some() {
                    Seat::explicit(&h, r, self.seats.get(agent))?
                } else {
                    Seat::native(&h, None)
                },
                "explicit",
            )
        };
        self.apply(
            p,
            "0",
            &json!({"action":"join","agent":agent,"harness":h,"model":seat.model}),
        )?;
        self.activate(agent, seat.clone());
        Ok(json!({"agent":agent,"runtime":seat,"source":source}))
    }

    pub(super) fn forget_runtime(&mut self, req: &Value) -> Result<Value> {
        models::check_fields(
            req,
            &[
                "action",
                "agent",
                "harness",
                "expected_instance",
                "expected_appointment",
                "version",
                "request_id",
            ],
        )?;
        let agent = field(req, "agent")?;
        let h = models::harness(req)?;
        if !self.enabled || !self.seats.contains_key(agent) {
            return invalid("agent_not_in_project");
        }
        if self.seats[agent].harness == h
            || self
                .pending_runtimes
                .get(agent)
                .is_some_and(|v| v.harness == h)
        {
            return conflict("replace_active_binding_first");
        }
        let removed = self
            .preferences
            .get_mut(agent)
            .and_then(|slots| slots.remove(&h));
        Ok(json!({"agent":agent,"forgotten":removed}))
    }

    pub(super) fn runtime_batch(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        req: &Value,
        apply: bool,
        installed: Option<&[&str]>,
    ) -> Result<Value> {
        if !self.enabled || !matches!(p.status.as_str(), "active" | "paused") {
            return conflict("requires_work_project");
        }
        if req.to_string().len() > 65536 {
            return invalid("request_too_large");
        }
        models::check_fields(
            req,
            &[
                "action",
                "changes",
                "expected_instance",
                "expected_appointment",
                "version",
                "request_id",
                "preview",
            ],
        )?;
        if req["version"] != self.version {
            return conflict("stale_work_version");
        }
        let uid = knowledge::uid(db, &p.name)?;
        workspace::check_appointment(db, req, Some(("on_demand", &uid)))?;
        let changes = req["changes"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 256)
            .ok_or_else(|| Error::Request("invalid_runtime_changes".into()))?;
        let mut seen = BTreeSet::new();
        let mut effects = Vec::new();
        let mut updates = Vec::new();
        for item in changes {
            let agent = field(item, "agent")?;
            if !seen.insert(agent) {
                return invalid("duplicate_agent");
            }
            let old = self
                .seats
                .get(agent)
                .ok_or_else(|| Error::Request("agent_not_in_project".into()))?;
            let run = active(db, &p.name, agent)?;
            let pending = self.pending_runtimes.get(agent);
            let cancel = flag(item, "cancel_pending")?;
            let (new, source) = if cancel {
                models::check_fields(item, &["agent", "cancel_pending"])?;
                if pending.is_none()
                    || run.is_none()
                    || self.pending_after.get(agent) != run.as_ref()
                {
                    return conflict("pending_runtime_changed");
                }
                (old.clone(), "cancel_pending")
            } else {
                selection(
                    db,
                    &uid,
                    if self.leader(agent) {
                        "leader"
                    } else {
                        "member"
                    },
                    self.preferences.get(agent).unwrap_or(&BTreeMap::new()),
                    item,
                )?
            };
            if !cancel && installed.is_some_and(|hosts| !hosts.contains(&new.harness.as_str())) {
                return invalid("harness_not_installed");
            }
            if !cancel && p.snapshot_id.is_some() && !new.snapshot_allowed() {
                return invalid("snapshot_harness_unverified");
            }
            let latest = new.profile.as_ref().map(|b| b.latest(db)).transpose()?;
            effects.push(
                json!({"agent":agent,"old":old,"pending":pending,"new":new,"source":source,
                "after_run":run,"latest_revision":latest}),
            );
            updates.push((agent, new, run, cancel));
        }
        let mut result =
            json!({"instance":uid,"version":self.version,"changes":changes,"effects":effects});
        if let Some(expected) = req.get("expected_appointment") {
            result["expected_appointment"] = expected.clone();
        }
        let digest = sha256_hex(&result.to_string());
        result["preview"] = json!(digest);
        if apply {
            if req["preview"] != digest {
                return conflict("runtime_preview_changed");
            }
            for (agent, seat, run, cancel) in updates {
                if cancel {
                    self.pending_runtimes.remove(agent);
                    self.pending_after.remove(agent);
                } else {
                    self.schedule(agent, seat, run.as_deref());
                }
            }
            result["batch_id"] = req["request_id"].clone();
        }
        Ok(result)
    }
}
