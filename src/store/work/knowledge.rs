//! Per-incarnation knowledge. Only explicitly authored fields cross the Run boundary.
use super::*;

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("
    CREATE TABLE IF NOT EXISTS project_instances(
        project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,
        uid TEXT UNIQUE NOT NULL, memory_key TEXT NOT NULL);
    INSERT OR IGNORE INTO project_instances SELECT name,lower(hex(randomblob(16))),CAST(created_ms AS TEXT) FROM projects;
    UPDATE director_manager SET policy=json_set(policy,'$.projects',(
        SELECT json_group_object(j.key,i.uid) FROM json_each(policy,'$.projects') j
        JOIN projects p ON p.name=j.key AND p.created_ms=j.value
        JOIN project_instances i ON i.project=p.name))
        WHERE EXISTS(SELECT 1 FROM json_each(policy,'$.projects') WHERE type='integer');
    CREATE TRIGGER IF NOT EXISTS new_instance AFTER INSERT ON projects BEGIN
        INSERT INTO project_instances VALUES(new.name,lower(hex(randomblob(16))),lower(hex(randomblob(16))));
    END;
    CREATE TABLE IF NOT EXISTS project_knowledge(
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
        id TEXT NOT NULL, revision INTEGER NOT NULL, state TEXT NOT NULL,
        author TEXT NOT NULL, doc TEXT NOT NULL, UNIQUE(uid,id,revision));
    CREATE UNIQUE INDEX IF NOT EXISTS kb_current ON project_knowledge(uid,id)
        WHERE state IN ('ACTIVE','NEEDS_REVIEW');
    CREATE INDEX IF NOT EXISTS kb_scope ON project_knowledge(uid,state);
    CREATE TABLE IF NOT EXISTS kb_seen(uid TEXT REFERENCES project_instances(uid) ON DELETE CASCADE,
        owner TEXT, id TEXT, revision INTEGER, PRIMARY KEY(uid,owner,id));
    CREATE TABLE IF NOT EXISTS kb_pending_index(seq INTEGER PRIMARY KEY);
    CREATE TRIGGER IF NOT EXISTS kb_insert AFTER INSERT ON project_knowledge BEGIN
        INSERT INTO kb_pending_index VALUES(new.seq);
    END;
    CREATE TRIGGER IF NOT EXISTS kb_delete AFTER DELETE ON project_knowledge BEGIN
        INSERT OR IGNORE INTO kb_pending_index VALUES(old.seq);
    END;")?;
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='project_index')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        db.execute(
            "INSERT OR IGNORE INTO kb_pending_index SELECT seq FROM project_knowledge",
            [],
        )?;
        db.execute_batch("CREATE VIRTUAL TABLE IF NOT EXISTS project_index USING fts5(content,tokenize='trigram');")?;
    }
    flush_index(db);
    Ok(())
}

/// Only committed entries reach FTS. A failed update leaves durable work for
/// startup recovery and the query path can still search canonical documents.
pub(in crate::store) fn flush_index(db: &Connection) {
    fn flush(db: &Connection) -> rusqlite::Result<()> {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM kb_pending_index)", [], |row| {
            row.get::<_, bool>(0)
        })? {
            return Ok(());
        }
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM project_index WHERE rowid IN (SELECT seq FROM kb_pending_index)",
            [],
        )?;
        tx.execute("INSERT INTO project_index(rowid,content) SELECT seq,json_extract(doc,'$.entry') FROM project_knowledge WHERE seq IN (SELECT seq FROM kb_pending_index)",[])?;
        tx.execute("DELETE FROM kb_pending_index", [])?;
        tx.commit()
    }
    if let Err(err) = flush(db) {
        eprintln!("project index pending recovery: {err}");
    }
}

pub(super) fn uid(db: &Connection, project: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT uid FROM project_instances WHERE project=?",
        [project],
        |r| r.get(0),
    )?)
}

pub(super) fn memory_key(db: &Connection, project: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT memory_key FROM project_instances WHERE project=?",
        [project],
        |r| r.get(0),
    )?)
}

fn validate(e: &Value) -> Result<()> {
    let kind = field(e, "kind")?;
    if !matches!(
        kind,
        "overview"
            | "architecture"
            | "decision"
            | "module"
            | "contract"
            | "development"
            | "issue"
            | "lesson"
            | "handover"
    ) || e.to_string().len() > 16384
        || field(e, "title")?.len() > 256
    {
        return invalid("invalid_knowledge_entry");
    }
    for k in ["content", "basis"] {
        field(e, k)?;
    }
    if kind == "decision" {
        field(e, "alternatives")?;
    }
    for k in e.as_object().unwrap().keys() {
        match k.as_str() {
            "title" | "kind" | "content" | "basis" | "alternatives" | "tests" | "applies_to"
            | "source" => {
                field(e, k)?;
            }
            "paths" | "modules" => {
                let Some(items) = e[k].as_array().filter(|v| v.len() <= 32) else {
                    return invalid("invalid_knowledge_scope");
                };
                for item in items {
                    let s = name(Some(item), "invalid_knowledge_scope")?;
                    if k == "paths"
                        && (s.contains('\\')
                            || s.split('/').any(|part| matches!(part, "" | "." | "..")))
                    {
                        return invalid("invalid_project_path");
                    }
                }
            }
            _ => return invalid("unknown_knowledge_field"),
        }
    }
    Ok(())
}

fn store(db: &Connection, uid: &str, doc: &Value) -> Result<()> {
    db.execute(
        "UPDATE project_knowledge SET doc=?,state=? WHERE uid=? AND id=? AND revision=?",
        params![
            doc.to_string(),
            doc["state"].as_str(),
            uid,
            doc["id"].as_str(),
            doc["revision"].as_i64()
        ],
    )?;
    Ok(())
}
// Preview and publication must select the same contracts. A new revision of
// the same document supersedes its predecessor before this rule runs.
const CONTRACT_CHANGE: &str = "uid=?1 AND state='ACTIVE' AND json_extract(doc,'$.entry.kind')='contract'
    AND json_extract(doc,'$.entry.title')=?2 AND json_extract(doc,'$.entry.applies_to') IS NOT ?3
    AND EXISTS(SELECT 1 FROM json_each(doc,'$.entry.modules') a JOIN json_each(?4) b ON a.value=b.value)";

pub(super) fn publication_changes(
    db: &Connection,
    uid: &str,
    id: Option<&str>,
    entry: &Value,
) -> Result<Vec<Value>> {
    if id.is_none() && entry["kind"] != "contract" {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(&format!(
        "SELECT id,revision,state,
           (SELECT count(*) FROM project_links l JOIN project_exports x ON x.link=l.id
             WHERE l.provider=k.uid AND l.expires>?7 AND x.entry=k.id AND x.revision=k.revision
             AND k.state='ACTIVE')
         FROM project_knowledge k WHERE (uid=?1 AND id=?5 AND state IN ('ACTIVE','NEEDS_REVIEW'))
           OR (?6='contract' AND {CONTRACT_CHANGE}) ORDER BY id,revision"
    ))?;
    let rows = stmt.query_map(
        params![
            uid,
            entry["title"].as_str(),
            entry["applies_to"].as_str(),
            entry["modules"].to_string(),
            id,
            entry["kind"].as_str(),
            now_ms()
        ],
        |row| {
            let key: String = row.get(0)?;
            let next = if Some(key.as_str()) == id {
                "SUPERSEDED"
            } else {
                "NEEDS_REVIEW"
            };
            Ok(
                json!({"id":key,"revision":row.get::<_,i64>(1)?,"from":row.get::<_,String>(2)?,
            "to":next,"exports_unavailable":row.get::<_,i64>(3)?}),
            )
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn publish(db: &Connection, uid: &str, doc: &mut Value, actor: &str) -> Result<()> {
    let old:Option<Value>=db.query_row("SELECT doc FROM project_knowledge WHERE uid=? AND id=? AND state IN ('ACTIVE','NEEDS_REVIEW')",
        params![uid,doc["id"].as_str()],|r|stored_json(r.get(0)?)).optional()?;
    if let Some(mut old) = old {
        if old["revision"] != doc["base"] {
            return conflict("stale_knowledge_revision");
        }
        old["state"] = json!("SUPERSEDED");
        store(db, uid, &old)?;
    } else if doc["base"] != 0 {
        return conflict("stale_knowledge_revision");
    }
    if doc["entry"]["kind"] == "contract" {
        db.execute(&format!("UPDATE project_knowledge SET state='NEEDS_REVIEW',doc=json_set(doc,'$.state','NEEDS_REVIEW','$.reason','contract_version_changed')
            WHERE {CONTRACT_CHANGE}"),
            params![uid,doc["entry"]["title"].as_str(),doc["entry"]["applies_to"].as_str(),doc["entry"]["modules"].to_string()])?;
    }
    doc["state"] = json!("ACTIVE");
    doc["reviewer"] = json!(actor);
    doc["verified_ms"] = json!(now_ms());
    store(db, uid, doc)
}

fn insert(db: &Connection, uid: &str, actor: &str, r: &Value, source: Value) -> Result<Value> {
    validate(&r["entry"])?;
    let (id, base, revision) = if r.get("id").is_some() {
        let id = field(r, "id")?;
        let base = integer(r.get("base"), 1, i64::MAX, "base_revision_required")?;
        let (current,last):(Option<i64>,i64)=db.query_row("SELECT max(CASE WHEN state IN ('ACTIVE','NEEDS_REVIEW') THEN revision END),coalesce(max(revision),0) FROM project_knowledge WHERE uid=? AND id=?",params![uid,id],|row|Ok((row.get(0)?,row.get(1)?)))?;
        if current != Some(base) {
            return conflict("stale_knowledge_revision");
        }
        (id.to_owned(), base, last + 1)
    } else {
        (format!("K-{}", mint_random_hex(12)?), 0, 1)
    };
    let state = if flag(r, "draft")? {
        "DRAFT"
    } else {
        "PENDING"
    };
    let mut doc = json!({"id":id,"revision":revision,"base":base,"author":actor,"state":state,"entry":r["entry"],"origin":source,"created_ms":now_ms()});
    db.execute(
        "INSERT INTO project_knowledge(uid,id,revision,state,author,doc) VALUES(?,?,?,?,?,?)",
        params![uid, id, revision, state, actor, doc.to_string()],
    )?;
    if actor == "0" {
        publish(db, uid, &mut doc, actor)?;
    }
    Ok(doc)
}

pub(super) fn edit(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
    r: &Value,
) -> Result<Value> {
    let uid = uid(db, &p.name)?;
    let op = field(r, "action")?;
    if op == "knowledge.seed" && actor == "0" {
        return insert(db, &uid, actor, r, Value::Null);
    }
    if op == "knowledge.reindex" && actor == "0" {
        db.execute_batch("CREATE VIRTUAL TABLE IF NOT EXISTS project_index USING fts5(content,tokenize='trigram');")?;
        db.execute("DELETE FROM project_index WHERE rowid IN (SELECT rowid FROM project_knowledge WHERE uid=?)",[&uid])?;
        let count=db.execute("INSERT INTO project_index(rowid,content) SELECT rowid,json_extract(doc,'$.entry') FROM project_knowledge WHERE uid=?",[&uid])?;
        return Ok(json!({"indexed":count}));
    }
    let mut doc: Value = db
        .query_row(
            "SELECT doc FROM project_knowledge WHERE uid=? AND id=? AND revision=?",
            params![
                uid,
                field(r, "id")?,
                integer(r.get("revision"), 1, i64::MAX, "invalid_revision")?
            ],
            |row| stored_json(row.get(0)?),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound("unknown_knowledge".into()))?;
    let reviewer = actor == "0" || b.leader(actor) && doc["author"] != actor;
    let note = field(r, "note")?;
    match op {
        "knowledge.submit" if doc["author"] == actor && doc["state"] == "DRAFT" => {
            doc["state"] = json!("PENDING")
        }
        "knowledge.flag" if doc["state"] == "ACTIVE" => doc["state"] = json!("NEEDS_REVIEW"),
        "knowledge.return" if reviewer && doc["state"] == "PENDING" => {
            doc["state"] = json!("DRAFT")
        }
        "knowledge.archive" if reviewer && doc["state"] != "SUPERSEDED" => {
            doc["state"] = json!("ARCHIVED")
        }
        "knowledge.approve" if reviewer && doc["state"] == "PENDING" => {
            let origin = &doc["origin"];
            if origin["delivery"] == true {
                let order = b
                    .orders
                    .iter()
                    .find(|o| {
                        origin["order"] == o.id
                            && o.state == "ACCEPTED"
                            && origin["run"].as_str() == o.delivery_run.as_deref()
                    })
                    .ok_or_else(|| Error::Conflict("unaccepted_knowledge_evidence".into()))?;
                b.require_input(order)?;
            }
            publish(db, &uid, &mut doc, actor)?;
        }
        _ => return invalid("invalid_knowledge_review"),
    }
    doc["review"] = json!({"by":actor,"note":note,"ms":now_ms()});
    store(db, &uid, &doc)?;
    Ok(doc)
}

pub(super) fn read(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
    r: &Value,
) -> Result<Value> {
    let uid = uid(db, &p.name)?;
    let op = field(r, "action")?;

    let history = op == "knowledge.history";
    let id = if op == "knowledge.search" {
        None
    } else {
        Some(field(r, "id")?)
    };
    if r.get("relation").is_some() {
        return relation::read(db, &uid, r);
    }
    let query = r["query"].as_str().unwrap_or_default().trim();
    if query.len() > 1024 || query.contains('\0') {
        return invalid("invalid_query");
    }
    let limit = r["limit"].as_i64().unwrap_or(12).clamp(1, 32);
    let reviewer = actor == "0" || b.leader(actor);
    let state = r["state"].as_str().unwrap_or("ACTIVE");
    // Trigram MATCH handles contiguous CJK and partial identifiers. Short terms
    // and an unavailable index use the same authorized, literal substring scan.
    let sql="SELECT doc FROM project_knowledge k WHERE uid=?1 AND (?2 IS NULL OR id=?2)
        AND (?3 OR state=?4) AND (state IN ('ACTIVE','SUPERSEDED','NEEDS_REVIEW') OR ?5 OR author=?6)
        AND (?7 IS NULL OR json_extract(doc,'$.entry.kind')=?7)
        AND (?8 IS NULL OR EXISTS(SELECT 1 FROM json_each(doc,'$.entry.modules') WHERE value=?8))
        AND (?9 IS NULL OR EXISTS(SELECT 1 FROM json_each(doc,'$.entry.paths') WHERE value=?9))
        AND (?10 IS NULL OR instr(lower(json_extract(doc,'$.entry')),lower(?10))>0)
        AND (?11 IS NULL OR revision=?11)
        ORDER BY (instr(lower(json_extract(doc,'$.entry.title')),lower(?12))>0) DESC,k.rowid DESC LIMIT ?13 OFFSET ?14";
    let search = |indexed: bool| -> rusqlite::Result<Vec<Value>> {
        let indexed_sql;
        let (stmt, term) = if indexed {
            indexed_sql = sql.replace(
                "instr(lower(json_extract(doc,'$.entry')),lower(?10))>0",
                "k.rowid IN (SELECT rowid FROM project_index WHERE project_index MATCH ?10)",
            );
            (
                indexed_sql.as_str(),
                format!("\"{}\"", query.replace('"', "\"\"")),
            )
        } else {
            (sql, query.to_owned())
        };
        let mut st = db.prepare(stmt)?;
        let rows = st.query_map(
            params![
                uid,
                id,
                history,
                state,
                reviewer,
                actor,
                r["kind"].as_str(),
                r["module"].as_str(),
                r["path"].as_str(),
                term,
                r["revision"].as_i64(),
                query,
                limit,
                r["offset"].as_i64().unwrap_or(0).max(0)
            ],
            |row| stored_json(row.get(0)?),
        )?;
        rows.collect()
    };
    let items = if query.chars().count() >= 3 && !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM kb_pending_index q JOIN project_knowledge k ON k.seq=q.seq WHERE uid=?)",[&uid],|row|row.get::<_,bool>(0))? {
        search(true).or_else(|_| search(false))?
    } else {
        search(false)?
    };
    Ok(json!({"items":items,"version":b.version}))
}

// Project handovers contain only the explicitly shared report and attachments
// recorded by the store. Do not project a run's private "handoff" or raw reply.
fn shared_handover(o: &Order, run: Option<&str>) -> Value {
    let evidence = o
        .result
        .as_ref()
        .filter(|_| run == o.delivery_run.as_deref());
    let mut h = json!({"order_version":o.version,"author":o.owner,"run":run,"delivery_run":o.delivery_run,
        "evidence":evidence,"progress":evidence,"commit":o.commit,"snapshot_id":o.snapshot_id,
        "artifact_id":o.artifact_id,"integration":o.integration,"integration_check":o.integration_check,
        "remaining":"Unknown. Check the attached version and any unsynced changes before resuming.",
        "verify":"Unknown. Repeat the checks against this version."});
    if o.state == "WAITING" {
        h["blocker"] = json!(o.note);
    }
    // Reassignment clears the current worker's result and commit. A new
    // progress report on a Git wait still refers to the inherited delivery.
    if o.snapshot_id.is_none() && run != o.delivery_run.as_deref() && o.delivery_run.is_some() {
        if let Some(old) = &o.handover {
            let source = old.get("delivery_run").unwrap_or(&old["run"]);
            if source.as_str() == o.delivery_run.as_deref() {
                for key in ["commit", "evidence"] {
                    if h[key].is_null() {
                        h[key] = old[key].clone();
                    }
                }
                h["delivery_author"] = old.get("delivery_author").unwrap_or(&old["author"]).clone();
                h["delivery_version"] = old
                    .get("delivery_version")
                    .unwrap_or(&old["order_version"])
                    .clone();
            }
        }
    }
    // Keep one prior public explanation, without recursively embedding history.
    if let Some(old) = &o.handover {
        let mut previous = json!({"historical":true});
        for key in [
            "author",
            "order_version",
            "run",
            "progress",
            "remaining",
            "verify",
            "commit",
            "snapshot_id",
            "artifact_id",
        ] {
            if let Some(value) = old.get(key) {
                previous[key] = value.clone();
            }
        }
        h["previous"] = previous;
    }
    h
}

pub(super) fn prepare_handover(o: &mut Order) {
    // A pre-upgrade order can still pair an earlier report with a later
    // submission. Repair it while the delivery's author and evidence are known.
    let stale = o.handover.as_ref().is_none_or(|h| {
        let delivery = h.get("delivery_run").unwrap_or(&h["run"]);
        (o.result.is_some()
            && (delivery.as_str() != o.delivery_run.as_deref()
                || h["commit"].as_str() != o.commit.as_deref()))
            || (o.snapshot_id.is_some() && h["snapshot_id"].as_str() != o.snapshot_id.as_deref())
    });
    if stale {
        o.handover = Some(shared_handover(o, o.delivery_run.as_deref()));
    }
}

pub(super) fn capture(
    db: &Connection,
    p: &ProjectRecord,
    o: &mut Order,
    run: &str,
    reply: &Value,
) -> Result<()> {
    // An in-flight reply that predates a meeting lock isn't a delivery.
    // An after-work hold is acquired by the successful submission itself,
    // so its run and handover must survive both preview and final capture.
    let post_work = o.meeting_after
        && o.parent.is_none()
        && o.state == "SUBMITTED"
        && reply["action"] == "submit";
    if !o.meeting_waits.is_empty() && !post_work {
        return Ok(());
    }
    if reply["action"] == "submit" {
        o.delivery_run = Some(run.into());
    }
    if let Some(h) = reply.get("project_handoff") {
        let mut report = shared_handover(o, Some(run));
        for key in ["progress", "remaining", "verify"] {
            report[key] = json!(field(h, key)?);
        }
        for key in ["unsynced", "blocker"] {
            report[key] = json!(h[key].as_str());
        }
        o.handover = Some(report);
    } else if (o.handover.is_some() && reply["action"] == "submit")
        || (o.parent.is_some()
            && reply["action"] == "wait"
            && (o.handover.is_none() || o.snapshot_id.is_some()))
    {
        o.handover = Some(shared_handover(o, Some(run)));
    }
    if let Some(items) = reply.get("knowledge") {
        let uid = uid(db, &p.name)?;
        for (slot, item) in items
            .as_array()
            .filter(|a| a.len() <= 8)
            .ok_or_else(|| Error::Request("invalid_knowledge_batch".into()))?
            .iter()
            .enumerate()
        {
            let origin = json!({"order":o.id,"order_version":o.version,"run":run,"slot":slot,"commit":o.commit,
                "snapshot_id":o.snapshot_id,"integration":o.integration,"integration_check":o.integration_check,"delivery":reply["action"]=="submit"});
            insert(db, &uid, &o.owner, item, origin)?;
        }
    }
    Ok(())
}

pub(super) fn briefing(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    o: &Order,
    claim: bool,
) -> Result<Value> {
    let uid = uid(db, &p.name)?;
    let mut st=db.prepare("SELECT k.doc,s.revision FROM project_knowledge k LEFT JOIN kb_seen s ON s.uid=k.uid AND s.id=k.id AND s.owner=?2
        WHERE k.uid=?1 AND k.state='ACTIVE' ORDER BY
        (EXISTS(SELECT 1 FROM json_each(k.doc,'$.entry.modules') WHERE instr(?3,value)>0)
        OR EXISTS(SELECT 1 FROM json_each(k.doc,'$.entry.paths') WHERE instr(?3,value)>0)) DESC,
        (json_extract(k.doc,'$.entry.kind')='overview') DESC,k.rowid DESC LIMIT 24")?;
    let mut items = vec![];
    let mut remaining = 8192;
    let rows = st.query_map(
        params![uid, o.owner, format!("{} {}", o.scope, o.outcome)],
        |row| Ok((stored_json(row.get(0)?)?, row.get::<_, Option<i64>>(1)?)),
    )?;
    for row in rows {
        let (mut doc, seen) = row?;
        doc["changed"] = json!(doc["revision"].as_i64() != seen);
        let size = doc.to_string().len();
        if size > remaining {
            doc = json!({"id":doc["id"],"revision":doc["revision"],"title":doc["entry"]["title"],"changed":doc["changed"]});
            if doc.to_string().len() > remaining {
                break;
            }
        } else if claim {
            db.execute(
                "INSERT OR REPLACE INTO kb_seen VALUES(?,?,?,?)",
                params![uid, o.owner, doc["id"].as_str(), doc["revision"].as_i64()],
            )?;
        }
        remaining -= doc.to_string().len();
        items.push(doc);
    }
    let mut result = json!({"items":items});
    result["relations"] = json!(relation::list(db, &uid)?);
    if b.leader(&o.owner) {
        let mut issues = issue::list(db, &uid)?;
        issues.retain(|v| v["next"] != "closed");
        let mut remaining = 16384;
        for v in &mut issues {
            let size = v.to_string().len();
            if size > remaining {
                *v = json!({"id":v["id"],"state":v["state"],"next":v["next"],"truncated":true});
            } else {
                remaining -= size;
            }
        }
        result["issues"] = json!(issues);
        let reviews = review_queue(db, p, b, &o.owner)?;
        let mut budget = 16384;
        for state in ["PENDING", "NEEDS_REVIEW"] {
            let mut items = vec![];
            for doc in reviews[state].as_array().unwrap() {
                let size = doc.to_string().len();
                if size <= budget {
                    items.push(doc.clone());
                    budget -= size;
                } else {
                    items.push(json!({"id":doc["id"],"revision":doc["revision"],"title":doc["entry"]["title"]}));
                }
            }
            result[state] = json!(items);
        }
    }
    Ok(result)
}

/// Only the daemon writes _changed_paths, after checking the delivered commit.
/// Missing or truncated diffs are explicitly marked for manual inspection.
pub(super) fn after_action(db: &Connection, p: &ProjectRecord, b: &Board, r: &Value) -> Result<()> {
    if !b.enabled || !matches!(r["action"].as_str(), Some("accept" | "revise")) {
        return Ok(());
    }
    let o = &b.orders[b.index(field(r, "id")?)?];
    let uid = uid(db, &p.name)?;
    if r["action"] == "revise" {
        db.execute(
            "UPDATE project_knowledge SET state='NEEDS_REVIEW',
            doc=json_set(doc,'$.state','NEEDS_REVIEW','$.reason','origin_revised')
            WHERE uid=? AND state='ACTIVE' AND json_extract(doc,'$.origin.order')=?",
            params![uid, o.id],
        )?;
    } else if o.parent.is_some() && (o.commit.is_some() || o.snapshot_id.is_some()) {
        let paths: Option<String> = db
            .query_row(
                "SELECT json_extract(result,'$._changed_paths') FROM work_runs WHERE id=?",
                [o.delivery_run.as_deref()],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        review_paths(db, &uid, paths, "accepted_path_change", &o.id)?;
    }
    Ok(())
}

pub(super) fn review_paths(
    db: &Connection,
    uid: &str,
    paths: Option<String>,
    reason: &str,
    source: &str,
) -> Result<()> {
    let reason = if paths.is_some() {
        reason
    } else {
        "diff_unavailable"
    };
    db.execute(
            "UPDATE project_knowledge SET state='NEEDS_REVIEW',
            doc=json_set(doc,'$.state','NEEDS_REVIEW','$.reason',?3,'$.changed_by',?4)
            WHERE uid=?1 AND state='ACTIVE' AND EXISTS(
                SELECT 1 FROM json_each(doc,'$.entry.paths') path
                WHERE ?2 IS NULL OR EXISTS(SELECT 1 FROM json_each(?2) delta
                  WHERE path.value='.' OR path.value=delta.value
                    OR instr(delta.value,path.value||'/')=1 OR instr(path.value,delta.value||'/')=1))",
            params![uid, paths, reason, source],
        )?;
    Ok(())
}

pub(super) fn review_queue(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
) -> Result<Value> {
    let mut queue = json!({});
    for state in ["PENDING", "NEEDS_REVIEW"] {
        let mut reviews = read(
            db,
            p,
            b,
            actor,
            &json!({"action":"knowledge.search","state":state,"limit":6}),
        )?["items"]
            .take();
        for doc in reviews.as_array_mut().unwrap() {
            if doc["base"] != 0 && state == "PENDING" {
                doc["current"] = read(
                    db,
                    p,
                    b,
                    actor,
                    &json!({"action":"knowledge.history","id":doc["id"],"revision":doc["base"]}),
                )?["items"][0]["entry"]
                    .clone();
            }
        }
        queue[state] = reviews;
    }
    Ok(queue)
}
