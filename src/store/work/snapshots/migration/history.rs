//! Collect only durable, structured legacy references. A free-form message,
//! a private handoff or an SHA-looking word grants no authority to read Git.
use super::*;

fn ids(db: &Connection, sql: &str, arg: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt
        .query_map([arg], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(rows)
}

fn waiting(db: &Connection, project: &str, uid: &str, board: &Board) -> Result<Value> {
    Ok(json!({
        "runs":ids(db,"SELECT id FROM work_runs WHERE project=? AND ended_ms IS NULL ORDER BY id",project)?,
        "orders":board.orders.iter().filter(|o|o.state=="RUNNING" || o.run.is_some()).map(|o|&o.id).collect::<Vec<_>>(),
        "git":ids(db,"SELECT id FROM git_operations WHERE uid=? AND state IN ('reserved','issued') ORDER BY id",uid)?,
        "exec":ids(db,"SELECT id FROM exec_jobs WHERE project_name=? AND status='running' ORDER BY id",project)?,
        "subagents":ids(db,"SELECT id FROM subagents WHERE project_name=? AND status IN ('queued','running') ORDER BY id",project)?
    }))
}

fn references(db: &Connection, project: &str, uid: &str, b: &Board) -> Result<Vec<Value>> {
    let mut refs = vec![];
    for o in &b.orders {
        if let Some(sha) = &o.commit {
            refs.push(json!({"kind":"order","commit":sha,"order":o.id,"version":o.version,"run":o.delivery_run,"state":o.state}));
        }
        if let Some(h) = &o.handover {
            if let Some(sha) = h["commit"].as_str() {
                refs.push(json!({"kind":"handover","order":o.id,"version":o.version,"commit":sha,"run":h["run"]}));
            }
        }
        for dep in &o.depends_on {
            let prior = &b.orders[b.index(dep)?];
            if let Some(sha) = &prior.commit {
                refs.push(
                    json!({"kind":"dependency","order":o.id,"version":o.version,"input":dep,
                    "input_version":prior.version,"run":prior.delivery_run,"commit":sha}),
                );
            }
        }
    }
    let mut runs=db.prepare("SELECT id,order_id,result FROM work_runs WHERE project=? AND ended_ms IS NOT NULL AND result IS NOT NULL ORDER BY id")?;
    let mut rows = runs.query([project])?;
    while let Some(row) = rows.next()? {
        let reply: Value = decode(row.get(2)?)?;
        if let Some(sha) = reply["commit"].as_str() {
            refs.push(
                json!({"kind":"run","run":row.get::<_,String>(0)?,"order":row.get::<_,String>(1)?,
                "commit":sha,"evidence_digest":sha256_hex(&reply["evidence"].to_string())}),
            );
        }
    }
    // The workflow log survives order revisions and records resident
    // submissions which may never have had a work_runs entry.
    let mut events=db.prepare("SELECT seq,request FROM work_log WHERE project=? AND json_extract(request,'$.action')='submit'
        AND json_type(request,'$.commit')='text' ORDER BY seq")?;
    let mut rows = events.query([project])?;
    while let Some(row) = rows.next()? {
        let r: Value = decode(row.get(1)?)?;
        refs.push(json!({"kind":"submission","seq":row.get::<_,i64>(0)?,"order":r["id"],"commit":r["commit"]}));
    }
    let mut entries=db.prepare("SELECT id,revision,doc FROM project_knowledge WHERE uid=? AND json_type(doc,'$.origin.commit')='text' ORDER BY seq")?;
    let mut rows = entries.query([uid])?;
    while let Some(row) = rows.next()? {
        let doc: Value = decode(row.get(2)?)?;
        let origin = &doc["origin"];
        refs.push(json!({"kind":"knowledge","entry":row.get::<_,String>(0)?,"revision":row.get::<_,i64>(1)?,
            "order":origin["order"],"version":origin["order_version"],"run":origin["run"],"commit":origin["commit"]}));
    }
    // A release belongs only to its provider, including previous rounds.
    let mut issues = db.prepare(
        "SELECT e.issue,e.seq,e.body FROM issue_events e JOIN project_issues i ON i.id=e.issue
        WHERE i.provider=? AND json_type(e.body,'$.release.commit')='text' ORDER BY e.seq",
    )?;
    let mut rows = issues.query([uid])?;
    while let Some(row) = rows.next()? {
        let e: Value = decode(row.get(2)?)?;
        refs.push(
            json!({"kind":"issue","issue":row.get::<_,String>(0)?,"seq":row.get::<_,i64>(1)?,
            "round":e["round"],"commit":e["release"]["commit"]}),
        );
    }
    let mut ops=db.prepare("SELECT id,binding,receipt,digest FROM git_operations WHERE uid=? AND state='applied' ORDER BY id")?;
    let mut rows = ops.query([uid])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let binding: Value = decode(row.get(1)?)?;
        let receipt: Value = decode(row.get(2)?)?;
        let digest: String = row.get(3)?;
        if binding["project_uid"] != uid
            || sha256_hex(&binding.to_string()) != digest
            || receipt["operation_id"] != id
            || receipt["project_uid"] != uid
            || receipt["digest"] != digest
            || receipt["source_commit"] != binding["source_commit"]
        {
            return conflict("git_invalid_binding");
        }
        let source = field(&receipt, "source_commit")?;
        let delivered = field(&receipt, "commit")?;
        refs.push(
            json!({"kind":"delivery","operation":id,"commit":source,"target_commit":delivered,
            "target_ref":receipt["target_ref"],"digest":digest}),
        );
        if delivered != source {
            refs.push(json!({"kind":"external","operation":id,"commit":delivered,
                "repository":binding["repository"],"identity":binding["repository_id"]}));
        }
    }
    for entry in &mut refs {
        entry["commit"] = json!(field(entry, "commit")?.to_ascii_lowercase());
    }
    Ok(refs)
}

pub(super) fn inputs(db: &Connection, p: &ProjectRecord, uid: &str) -> Result<Value> {
    let b = Board::load(db, p)?;
    if !p.members.is_empty() || !matches!(p.status.as_str(), "active" | "paused") {
        return conflict("migration_not_available");
    }
    let waiting = waiting(db, &p.name, uid, &b)?;
    let busy = waiting
        .as_object()
        .unwrap()
        .values()
        .any(|list| list != &json!([]));
    let refs = if busy {
        vec![]
    } else {
        references(db, &p.name, uid, &b)?
    };
    Ok(
        json!({"uid":uid,"project":p.name,"hub":p.hub_git_path,"status":p.status,
        "version":b.version,"enabled":b.enabled,"automatic":b.automatic,
        "waiting":waiting,"busy":busy,"references":refs}),
    )
}
