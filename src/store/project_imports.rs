//! A creation request starts without a UID. Once bound, its receipt survives
//! project deletion, and can never be rebound to another incarnation.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportRequest {
    pub request_id: String,
    pub name: String,
    pub location: String,
    #[serde(default)]
    pub snapshot: bool,
}

#[derive(Debug, Clone)]
pub enum ImportCommand {
    Outstanding,
    Check {
        name: String,
        location: String,
    },
    Lookup(ImportRequest),
    Begin {
        request: ImportRequest,
        source_id: String,
        hub: String,
        source_commit: Option<String>,
    },
    Capture {
        id: String,
        source_id: String,
        source_commit: String,
    },
    Finish(String),
}

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS project_imports(
        id TEXT PRIMARY KEY, actor TEXT NOT NULL, location TEXT NOT NULL,
        request_id TEXT NOT NULL, digest TEXT NOT NULL, name TEXT NOT NULL,
        source_id TEXT NOT NULL, hub TEXT NOT NULL, source_commit TEXT, snapshot INTEGER NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('initializing','ready','created')),
        created_ms INTEGER NOT NULL, uid TEXT, response TEXT,
        UNIQUE(actor,location,request_id)
    );
    CREATE UNIQUE INDEX IF NOT EXISTS importing_name ON project_imports(name) WHERE state!='created';
    CREATE UNIQUE INDEX IF NOT EXISTS importing_source ON project_imports(location) WHERE state!='created';")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::IMPORT_WRITER],
    )?;
    tx.commit()
}

fn digest(r: &ImportRequest) -> String {
    sha256_hex(&json!({"name":r.name,"location":r.location,"snapshot":r.snapshot}).to_string())
}

pub(super) fn available(db: &Connection, name: &str, location: &str) -> Result<()> {
    available_except_snapshot(db, name, location, None)
}

pub(super) fn available_except_snapshot(
    db: &Connection,
    name: &str,
    location: &str,
    own_request: Option<&str>,
) -> Result<()> {
    validate_project_name(name)?;
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_imports
        WHERE (name=?1 OR location=?2) AND state!='created')
        OR EXISTS(SELECT 1 FROM snapshot_imports i WHERE (i.name=?1 OR i.location=?2) AND i.state='pending'
          AND NOT EXISTS(SELECT 1 FROM snapshot_import_requests r
                         WHERE r.name=?1 AND r.id=i.id AND r.request_id=?3))",
        params![name, location, own_request],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("project_import_in_flight");
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE name=?)",
        [name],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("project_already_exists");
    }
    Ok(())
}

fn read(db: &Connection, id: &str) -> Result<Value> {
    let (operation,response,live): (Value,Option<String>,bool) = db.query_row(
        "SELECT name,location,request_id,digest,state,source_id,hub,source_commit,response,
         EXISTS(SELECT 1 FROM project_instances i WHERE i.uid=p.uid AND i.project=p.name)
         FROM project_imports p WHERE id=? AND actor='0'",
        [id],|r|Ok((json!({
            "operation_id":id,"name":r.get::<_,String>(0)?,"location":r.get::<_,String>(1)?,
            "request_id":r.get::<_,String>(2)?,"digest":r.get::<_,String>(3)?,
            "state":r.get::<_,String>(4)?,"source_id":r.get::<_,String>(5)?,
            "hub":r.get::<_,String>(6)?,"source_commit":r.get::<_,Option<String>>(7)?,
        }),r.get(8)?,r.get(9)?))
    ).optional()?.ok_or_else(||Error::NotFound("project_import_not_found".into()))?;
    if operation["state"] == "created" {
        if !live {
            return conflict("stale_project_instance");
        }
        return Ok(stored_json(response.ok_or_else(|| {
            Error::Conflict("missing_import_receipt".into())
        })?)?);
    }
    Ok(operation)
}

fn lookup(db: &Connection, r: &ImportRequest) -> Result<Option<Value>> {
    validate_request_id(&r.request_id)?;
    validate_project_name(&r.name)?;
    let prior: Option<(String, String)> = db
        .query_row(
            "SELECT id,digest FROM project_imports WHERE actor='0' AND location=? AND request_id=?",
            params![r.location, r.request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((id, hash)) = prior {
        check_request_match(&hash, &digest(r))?;
        return read(db, &id).map(Some);
    }
    available(db, &r.name, &r.location)?;
    Ok(None)
}

pub(super) fn insert_project(
    db: &Connection,
    name: &str,
    location: &str,
    hub: &str,
) -> Result<ControlOutcome> {
    let now = now_ms();
    db.execute(
        "INSERT INTO projects(name,location,hub_git_path,status,created_ms,updated_ms)
         VALUES(?1,?2,?3,'active',?4,?4)",
        params![name, location, hub, now],
    )?;
    let project = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    Ok(ControlOutcome {
        value: json!(project),
        wake: None,
        events: vec![StoreEvent {
            project_name: name.to_owned(),
            kind: "project_created".into(),
            agent_id: None,
            payload: json!({"location":location}),
        }],
    })
}

pub(super) fn execute(db: &mut Connection, cmd: ImportCommand) -> Result<ControlOutcome> {
    let tx = db.transaction()?;
    let out = match cmd {
        ImportCommand::Outstanding => {
            let mut stmt = tx.prepare(
                "SELECT id,request_id,state,name,location,snapshot,source_commit,created_ms
                 FROM project_imports WHERE actor='0' AND state!='created' ORDER BY created_ms,id",
            )?;
            let rows=stmt.query_map([],|r|Ok(json!({
                "operation_id":r.get::<_,String>(0)?,"request_id":r.get::<_,String>(1)?,
                "state":r.get::<_,String>(2)?,"name":r.get::<_,String>(3)?,
                "location":r.get::<_,String>(4)?,"snapshot":r.get::<_,bool>(5)?,
                "source_commit":r.get::<_,Option<String>>(6)?,"created_ms":r.get::<_,i64>(7)?,
            })))?.collect::<rusqlite::Result<Vec<_>>>()?;
            ControlOutcome::plain(json!({"imports":rows}))
        }

        ImportCommand::Check { name, location } => {
            available(&tx, &name, &location)?;
            ControlOutcome::plain(Value::Null)
        }
        ImportCommand::Lookup(r) => ControlOutcome::plain(lookup(&tx, &r)?.unwrap_or(Value::Null)),
        ImportCommand::Begin {
            request: r,
            source_id,
            hub,
            source_commit,
        } => {
            if let Some(op) = lookup(&tx, &r)? {
                return Ok(ControlOutcome::plain(op));
            }
            let id = mint_random_hex(16)?;
            let state = if source_commit.is_some() {
                "ready"
            } else {
                "initializing"
            };
            tx.execute(
                "INSERT INTO project_imports(id,actor,location,request_id,digest,name,source_id,hub,source_commit,snapshot,state,created_ms)
                 VALUES(?,'0',?,?,?,?,?,?,?,?,?,?)",
                params![id,r.location,r.request_id,digest(&r),r.name,source_id,hub,source_commit,r.snapshot,state,now_ms()]
            )?;
            let mut op = read(&tx, &id)?;
            // Only the inserter is allowed to initialize or snapshot the source.
            op["fresh"] = json!(true);
            ControlOutcome::plain(op)
        }
        ImportCommand::Capture {
            id,
            source_id,
            source_commit,
        } => {
            let changed = tx.execute(
                "UPDATE project_imports SET state='ready',source_commit=?,source_id=?
                 WHERE id=? AND actor='0' AND state='initializing'",
                params![source_commit, source_id, id],
            )?;
            if changed != 1 {
                return conflict("project_import_not_initializing");
            }
            ControlOutcome::plain(read(&tx, &id)?)
        }
        ImportCommand::Finish(id) => {
            let op = read(&tx, &id)?;
            if op["state"] == "created" {
                return Ok(ControlOutcome::plain(op));
            }
            if op["state"] != "ready" {
                return conflict("project_import_not_ready");
            }
            let get = |field: &str| {
                op[field]
                    .as_str()
                    .ok_or_else(|| Error::Conflict("invalid_import_record".into()))
            };
            let name = get("name")?;
            let mut outcome = insert_project(&tx, name, get("location")?, get("hub")?)?;
            let uid: String = tx.query_row(
                "SELECT uid FROM project_instances WHERE project=?",
                [name],
                |r| r.get(0),
            )?;
            let receipt = work::record_receipt(
                &tx,
                name,
                "project.import",
                get("request_id")?,
                json!({"project_uid":uid,"operation_id":id,"digest":get("digest")?,
                    "source_commit":get("source_commit")?,"source_id":get("source_id")?}),
            )?;
            outcome.value = json!({"state":"created","actor":"0","project":outcome.value,"operation_id":id,
                "request_id":get("request_id")?,"digest":get("digest")?,"project_uid":uid,"receipt":receipt});
            outcome.events[0].payload["receipt"] = receipt;
            tx.execute(
                "UPDATE project_imports SET state='created',uid=?,response=? WHERE id=?",
                params![uid, outcome.value.to_string(), id],
            )?;
            outcome
        }
    };
    tx.commit()?;
    Ok(out)
}
