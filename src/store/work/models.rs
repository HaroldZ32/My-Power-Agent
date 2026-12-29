//! Local model directory. Revisions and receipts are immutable. Runtime
//! choices in the project board always contain the resolved harness/model,
//! so upgrading never reinterprets an old null or explicit model string.
use super::*;
use crate::orchestrator::{sources::SourceRef, HarnessKind};

pub(in crate::store) fn initialize_models(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "model_profiles")? {
        return initialize_sources(db);
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE model_profiles(
            id TEXT NOT NULL,revision INTEGER NOT NULL,body TEXT NOT NULL,
            PRIMARY KEY(id,revision));
         CREATE TABLE model_defaults(
            scope TEXT NOT NULL,role TEXT NOT NULL,harness TEXT NOT NULL,
            profile_id TEXT NOT NULL,revision INTEGER NOT NULL,PRIMARY KEY(scope,role,harness),
            FOREIGN KEY(profile_id,revision) REFERENCES model_profiles(id,revision));
         CREATE TRIGGER model_default_cleanup AFTER DELETE ON project_instances BEGIN
            DELETE FROM model_defaults WHERE scope=old.uid;
         END;
         CREATE TABLE model_receipts(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,scope TEXT NOT NULL,request_id TEXT NOT NULL,
            digest TEXT NOT NULL,response TEXT NOT NULL,created_ms INTEGER NOT NULL,
            UNIQUE(scope,request_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::MODEL_WRITER; 2],
    )?;
    tx.commit()?;
    initialize_sources(db)
}

fn initialize_sources(db: &mut Connection) -> rusqlite::Result<()> {
    if db.query_row("SELECT min_writer FROM mpa_format WHERE slot=1", [], |r| {
        r.get::<_, i64>(0)
    })? >= database::SOURCE_WRITER
    {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE INDEX model_profile_sources ON model_profiles(
        json_extract(body,'$.source_ref.source_id'),json_extract(body,'$.source_ref.revision'))
        WHERE json_type(body,'$.source_ref')='object';",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1",
        [database::SOURCE_WRITER],
    )?;
    tx.commit()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Binding {
    pub profile_id: String,
    pub revision: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Profile {
    #[serde(flatten)]
    pub binding: Binding,
    pub name: String,
    pub harness: String,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<SourceRef>,
    pub disabled: bool,
    pub deleted: bool,
}

pub(super) fn check_fields(r: &Value, fields: &[&str]) -> Result<()> {
    if r.as_object()
        .is_none_or(|obj| obj.keys().any(|k| !fields.contains(&k.as_str())))
    {
        return invalid("invalid_model_setting");
    }
    Ok(())
}

fn identifier(r: &Value) -> Result<&str> {
    let id = field(r, "profile_id")?;
    if id.len() > 80
        || !id.as_bytes()[0].is_ascii_alphanumeric()
        || !id
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"_-.".contains(&v))
        || crate::orchestrator::environment::model(id).is_none()
    {
        return invalid("invalid_profile_id");
    }
    Ok(id)
}

pub(super) fn harness(r: &Value) -> Result<String> {
    HarnessKind::parse(field(r, "harness")?)
        .map(|v| v.as_str().to_string())
        .map_err(|_| Error::Request("invalid_harness".into()))
}

pub(super) fn model(r: &Value) -> Result<Option<String>> {
    match r.get("model") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => crate::orchestrator::environment::model(s)
            .map(Some)
            .ok_or_else(|| Error::Request("invalid_model".into())),
        _ => invalid("invalid_model"),
    }
}

/// Check the native encoding without consulting a host while holding a
/// write transaction. Discovery narrows these sets per login and model.
/// A worker must still verify the actual session before starting work.
pub(super) fn effort(harness: &str, model: Option<&str>, value: &Value) -> Result<Option<String>> {
    use crate::orchestrator::discovery::effort::{family, CODEX, DSH, PI};
    if value.is_null() {
        return Ok(None);
    }
    let (Some(model), Some(level)) = (model, value.as_str()) else {
        return invalid("invalid_effort");
    };
    let supported = match harness {
        "codex" => CODEX.contains(&level),
        "dsh" => DSH.contains(&level),
        "pi" => {
            if let Some((_, old)) = model.rsplit_once(':') {
                if PI.contains(&old) && old != level {
                    return invalid("conflicting_effort");
                }
            }
            PI.contains(&level)
        }
        // A variant is always the complete native ID. No suffix synthesis.
        "agy" => family(model).is_some_and(|(_, variant)| variant == Some(level)),
        _ => false,
    };
    if !supported {
        return invalid("invalid_effort");
    }
    Ok(Some(level.into()))
}

// A native AGY model ID (including a "-high" suffix) works on its own.
// A separate effort contract requires Gemini ACP, just like AGY snapshots.
// Check the selected login mode only. Never read credentials on this worker.
pub(super) fn check_effort_login(
    harness: &str,
    effort: Option<&str>,
    source: Option<&SourceRef>,
) -> Result<()> {
    if harness == "agy" && effort.is_some() && !crate::orchestrator::agy::snapshot_enabled(source) {
        return invalid("agy_effort_requires_gemini");
    }
    Ok(())
}

pub(super) fn version(db: &Connection) -> Result<i64> {
    Ok(
        db.query_row("SELECT coalesce(max(seq),0) FROM model_receipts", [], |r| {
            r.get(0)
        })?,
    )
}

pub(in crate::store::work) fn lookup_profile(
    db: &Connection,
    id: &str,
    revision: Option<i64>,
) -> Result<Option<Profile>> {
    lookup(db, id, revision)
}

pub(in crate::store::work) fn profile_references(db: &Connection, id: &str) -> Result<Vec<Value>> {
    references(db, id)
}

fn lookup(db: &Connection, id: &str, revision: Option<i64>) -> Result<Option<Profile>> {
    db.query_row("SELECT body FROM model_profiles WHERE id=?1 AND (?2 IS NULL OR revision=?2) ORDER BY revision DESC LIMIT 1",params![id,revision],|r|r.get(0)).optional()?.map(decode).transpose()
}

impl Binding {
    pub(super) fn latest(&self, db: &Connection) -> Result<i64> {
        Ok(db.query_row(
            "SELECT max(revision) FROM model_profiles WHERE id=?",
            [&self.profile_id],
            |r| r.get(0),
        )?)
    }
    pub(super) fn from_request(r: &Value) -> Result<Self> {
        Ok(Self {
            profile_id: identifier(r)?.into(),
            revision: integer(r.get("revision"), 1, i64::MAX, "invalid_model_revision")?,
        })
    }

    pub(super) fn resolve(&self, db: &Connection) -> Result<Seat> {
        self.resolve_in(db, mailbox_state(db))
    }

    pub(super) fn resolve_in(&self, db: &Connection, state: Option<&Path>) -> Result<Seat> {
        let head = lookup(db, &self.profile_id, None)?
            .filter(|p| !p.deleted)
            .ok_or_else(|| Error::NotFound("profile_not_found".into()))?;
        if head.disabled {
            return conflict("profile_disabled");
        }
        let revision = if self == &head.binding {
            head
        } else {
            lookup(db, &self.profile_id, Some(self.revision))?
                .filter(|p| !p.deleted && !p.disabled)
                .ok_or_else(|| Error::NotFound("profile_revision_not_found".into()))?
        };
        revision.check_source(state)?;
        Ok(Seat {
            harness: revision.harness,
            model: revision.model,
            effort: revision.effort,
            source_ref: revision.source_ref,
            profile: Some(self.clone()),
        })
    }
}

impl Profile {
    fn check_source(&self, state: Option<&Path>) -> Result<()> {
        check_effort_login(
            &self.harness,
            self.effort.as_deref(),
            self.source_ref.as_ref(),
        )?;
        if let Some(s) = &self.source_ref {
            if !crate::orchestrator::sources::supports_private_sources() {
                return conflict("model_source_requires_managed_session");
            }
            s.validate(HarnessKind::parse(&self.harness).map_err(Error::Request)?)
                .map_err(|_| Error::Request("invalid_source_ref".into()))?;
            if !state.is_some_and(|state| s.installed(state)) {
                return conflict("model_source_unavailable");
            }
        }
        Ok(())
    }
}

pub(super) fn default_seat(
    db: &Connection,
    scope: &str,
    role: &str,
    harness: &str,
) -> Result<(Seat, &'static str)> {
    let binding: Option<(Binding, bool)> = db
        .query_row(
            "SELECT profile_id,revision,scope!='' FROM model_defaults WHERE harness=?1 AND
         ((scope=?2 AND role=?3) OR (scope='' AND role='')) ORDER BY scope DESC LIMIT 1",
            params![harness, scope, role],
            |row| {
                Ok((
                    Binding {
                        profile_id: row.get(0)?,
                        revision: row.get(1)?,
                    },
                    row.get(2)?,
                ))
            },
        )
        .optional()?;
    match binding {
        Some((b, project)) => Ok((
            b.resolve(db)?,
            if project {
                "project_default"
            } else {
                "global_default"
            },
        )),
        None => Ok((Seat::native(harness, None), "host_default")),
    }
}

pub(super) fn defaults_preview(db: &Connection, scope: &str) -> Result<Value> {
    let mut defaults = json!({});
    for role in ["leader", "member"] {
        for h in ["codex", "dsh", "pi", "agy"] {
            defaults[role][h] = match default_seat(db, scope, role, h) {
                Ok((seat, source)) => json!({"runtime":seat,"source":source}),
                Err(e @ Error::Storage(_)) => return Err(e),
                Err(e) => json!({"error":e.code()}),
            };
        }
    }
    Ok(defaults)
}

fn references(db: &Connection, id: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut st=db.prepare("SELECT b.project,i.uid,b.body FROM work_boards b JOIN project_instances i ON i.project=b.project ORDER BY b.project")?;
    let mut rows = st.query([])?;
    while let Some(row) = rows.next()? {
        let board: Board = decode(row.get(2)?)?;
        let project: String = row.get(0)?;
        let uid: String = row.get(1)?;
        let mut add = |kind: &str, agent: &str, seat: &Seat| {
            if let Some(binding) = seat.profile.as_ref().filter(|p| p.profile_id == id) {
                out.push(json!({"kind":kind,"project":project,"instance":uid,"agent":agent,"harness":seat.harness,"revision":binding.revision}));
            }
        };
        for (agent, seat) in &board.seats {
            add("current", agent, seat)
        }
        for (agent, seat) in &board.pending_runtimes {
            add("pending", agent, seat)
        }
        for (agent, slots) in &board.preferences {
            for seat in slots.values() {
                if !board.seats.get(agent).is_some_and(|s| s == seat) {
                    add("preference", agent, seat)
                }
            }
        }
    }
    let mut st=db.prepare("SELECT scope,role,harness,revision FROM model_defaults WHERE profile_id=? ORDER BY scope,role,harness")?;
    let mut rows = st.query([id])?;
    while let Some(row) = rows.next()? {
        out.push(json!({"kind":"default","instance":row.get::<_,String>(0)?,"role":row.get::<_,String>(1)?,
            "harness":row.get::<_,String>(2)?,"revision":row.get::<_,i64>(3)?}));
    }
    roles::references(db, id, &mut out)?;
    personal::profile::references(db, id, &mut out)?;
    let policy: Value = db.query_row(
        "SELECT policy FROM secretary_service WHERE slot=1",
        [],
        |r| stored_json(r.get(0)?),
    )?;
    for m in policy["team"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["profile_id"] == id)
    {
        out.push(json!({"kind":"template","agent":m["agent"],"revision":m["revision"]}));
    }
    Ok(out)
}

pub(super) fn list(db: &Connection, version: i64) -> Result<Value> {
    let mut st=db.prepare("SELECT body FROM model_profiles m WHERE revision=(SELECT max(revision) FROM model_profiles WHERE id=m.id) AND NOT json_extract(body,'$.deleted') ORDER BY id")?;
    let profiles = st
        .query_map([], |r| stored_json(r.get(0)?))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut st=db.prepare("SELECT scope,role,harness,profile_id,revision FROM model_defaults ORDER BY scope,role,harness")?;
    let defaults=st.query_map([],|r|Ok(json!({"instance":r.get::<_,String>(0)?,"role":r.get::<_,String>(1)?,"harness":r.get::<_,String>(2)?,"profile_id":r.get::<_,String>(3)?,"revision":r.get::<_,i64>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"capabilities":["models.v1","models.discover.v1","models.effort.v1","runtime.effort.v1","runtime.batch.v1","model.sources.v1","resident.models.v1","service.models.v1","models.appointment.v1"],"version":version,"profiles":profiles,"defaults":defaults}),
    )
}

fn set_default(db: &Connection, scope: &str, r: &Value) -> Result<Value> {
    check_fields(
        r,
        &[
            "action",
            "request_id",
            "version",
            "project",
            "expected_instance",
            "role",
            "harness",
            "profile_id",
            "revision",
        ],
    )?;
    let h = harness(r)?;
    let role = if scope.is_empty() {
        if r.get("role").is_some() || r.get("expected_instance").is_some() {
            return invalid("invalid_default_scope");
        }
        ""
    } else {
        match field(r, "role")? {
            role @ ("leader" | "member") => role,
            _ => return invalid("invalid_default_role"),
        }
    };
    match r.get("profile_id") {
        Some(Value::Null) if r.get("revision").is_none() => {
            db.execute(
                "DELETE FROM model_defaults WHERE scope=? AND role=? AND harness=?",
                params![scope, role, h],
            )?;
        }
        _ => {
            let binding = Binding::from_request(r)?;
            if binding.resolve(db)?.harness != h {
                return invalid("profile_harness_mismatch");
            }
            db.execute("INSERT INTO model_defaults VALUES(?,?,?,?,?) ON CONFLICT(scope,role,harness) DO UPDATE SET profile_id=excluded.profile_id,revision=excluded.revision",
                params![scope,role,h,binding.profile_id,binding.revision])?;
        }
    }
    Ok(
        json!({"instance":scope,"role":role,"harness":h,"profile_id":r["profile_id"],"revision":r["revision"]}),
    )
}

fn revise(db: &Connection, r: &Value) -> Result<Value> {
    let action = field(r, "action")?;
    let id = identifier(r)?;
    let prior = lookup(db, id, None)?;
    let mut profile = if action == "create" {
        if prior.is_some() || r.get("revision").is_some() {
            return conflict("profile_exists");
        }
        Profile {
            binding: Binding {
                profile_id: id.into(),
                revision: 1,
            },
            harness: harness(r)?,
            model: None,
            effort: None,
            source_ref: None,
            name: String::new(),
            disabled: false,
            deleted: false,
        }
    } else {
        let mut p = prior
            .filter(|p| !p.deleted)
            .ok_or_else(|| Error::NotFound("profile_not_found".into()))?;
        if r["revision"] != p.binding.revision {
            return conflict("stale_profile_revision");
        }
        p.binding.revision += 1;
        p
    };
    if matches!(action, "create" | "edit") {
        check_fields(
            r,
            &[
                "action",
                "version",
                "request_id",
                "profile_id",
                "revision",
                "name",
                "harness",
                "model",
                "effort",
                "source_ref",
                "expected_appointment",
            ],
        )?;
        if harness(r)? != profile.harness {
            return invalid("profile_harness_mismatch");
        }
        let display = field(r, "name")?.trim();
        if display.len() > 160 || display.chars().any(char::is_control) {
            return invalid("invalid_display_name");
        }
        profile.name = display.into();
        let prior_source = profile.source_ref.clone();
        let next_model = model(r)?;
        if let Some(value) = r.get("source_ref") {
            profile.source_ref = serde_json::from_value(value.clone())
                .map_err(|_| Error::Request("invalid_source_ref".into()))?;
        }
        if let Some(value) = r.get("effort") {
            profile.effort = effort(&profile.harness, next_model.as_deref(), value)?;
        } else if profile.effort.is_some()
            && (next_model != profile.model || prior_source != profile.source_ref)
        {
            return conflict("reselect_effort");
        }
        profile.model = next_model;
        profile.check_source(mailbox_state(db))?;
    } else {
        check_fields(
            r,
            &["action", "version", "request_id", "profile_id", "revision"],
        )?;
        match action {
            "disable" => profile.disabled = true,
            "enable" => {
                profile.check_source(mailbox_state(db))?;
                profile.disabled = false;
            }
            "delete" => {
                if !references(db, id)?.is_empty() {
                    return conflict("profile_in_use");
                }
                profile.deleted = true;
            }
            _ => return invalid("invalid_model_action"),
        }
    }
    let mut reply = json!(profile);
    db.execute(
        "INSERT INTO model_profiles VALUES(?,?,?)",
        params![id, profile.binding.revision, reply.to_string()],
    )?;
    reply["references"] = json!(references(db, id)?);
    Ok(reply)
}

impl Store {
    pub(super) fn models(&mut self, r: &Value) -> Result<ControlOutcome> {
        if r.to_string().len() > 65536 {
            return invalid("request_too_large");
        }
        let tx = self.db.transaction()?;
        let action = field(r, "action")?;
        let current = version(&tx)?;
        match action {
            "list" => return Ok(ControlOutcome::plain(list(&tx, current)?)),
            "references" | "get" => {
                let id = identifier(r)?;
                let rev = r
                    .get("revision")
                    .map(|v| integer(Some(v), 1, i64::MAX, "invalid_model_revision"))
                    .transpose()?;
                let p = lookup(&tx, id, rev)?
                    .ok_or_else(|| Error::NotFound("profile_not_found".into()))?;
                return Ok(ControlOutcome::plain(
                    json!({"profile":p,"references":references(&tx,id)?,"version":current}),
                ));
            }
            _ => {}
        }
        let reply = write_model(&tx, r)?;
        tx.commit()?;
        let mut out = ControlOutcome::plain(reply);
        // An enabled profile may make a queued project runnable again.
        if action == "enable" {
            let projects: BTreeSet<_> = out.value["references"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["project"].as_str())
                .collect();
            for p in projects {
                out.events.extend(changed(p, Value::Null).events)
            }
        }
        Ok(out)
    }
}

/// Use the same catalog validation and durable receipt for manual edits
/// and a separately approved create step inside a staffing transaction.
pub(super) fn write_model(tx: &Connection, r: &Value) -> Result<Value> {
    let action = field(r, "action")?;
    let current = version(tx)?;
    let scope = if action == "default.set" && r.get("project").is_some() {
        let project = field(r, "project")?;
        let uid = knowledge::uid(tx, project)?;
        if r["expected_instance"] != uid {
            return conflict("stale_project_instance");
        }
        uid
    } else {
        String::new()
    };
    let key = field(r, "request_id")?;
    validate_request_id(key)?;
    let digest = sha256_hex(&r.to_string());
    if let Some((saved, reply)) = tx
        .query_row(
            "SELECT digest,response FROM model_receipts WHERE scope=? AND request_id=?",
            params![scope, key],
            |r| Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?)),
        )
        .optional()?
    {
        check_request_match(&saved, &digest)?;
        return Ok(reply);
    }
    if r["version"] != current {
        return conflict("stale_catalog_version");
    }
    if r.get("expected_appointment").is_some() {
        if action != "create" {
            return invalid("invalid_model_setting");
        }
        workspace::check_appointment(tx, r, None)?;
    }
    let mut reply = match action {
        "default.set" => set_default(tx, &scope, r)?,
        "create" | "edit" | "disable" | "enable" | "delete" => revise(tx, r)?,
        _ => return invalid("invalid_model_action"),
    };
    reply["version"] = json!(current + 1);
    reply["request_id"] = json!(key);
    tx.execute(
        "INSERT INTO model_receipts(scope,request_id,digest,response,created_ms) VALUES(?,?,?,?,?)",
        params![scope, key, digest, reply.to_string(), now_ms()],
    )?;
    Ok(reply)
}
