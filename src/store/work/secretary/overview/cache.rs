//! A disposable per-connection read model. Invalidations share the writer's
//! transaction, including rollback. No persistent schema or old writer changes.
use super::*;
use crate::orchestrator::sources::SourceRef;

pub(in crate::store) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TEMP TABLE overview_cache(
            uid TEXT PRIMARY KEY, project TEXT UNIQUE NOT NULL, version INTEGER NOT NULL,
            generation INTEGER NOT NULL, deadline INTEGER NOT NULL, body TEXT NOT NULL,
            sources TEXT NOT NULL, executor INTEGER NOT NULL,
            CHECK(version=body->>'version' AND uid=body->>'instance')) WITHOUT ROWID;
         CREATE TEMP TABLE overview_ready_owners(
            uid TEXT NOT NULL REFERENCES overview_cache(uid) ON DELETE CASCADE,
            owner TEXT NOT NULL, PRIMARY KEY(uid,owner)) WITHOUT ROWID;
         CREATE INDEX temp.overview_by_owner ON overview_ready_owners(owner);",
    )?;
    // A board write always invalidates even if a caller reuses its version.
    // Other projections (e.g. a session joining a Run) can change without
    // a board write. SQL triggers also cover local imports and nested writes.
    for (table, predicate) in [
        ("projects", "project=@.name"),
        ("project_instances", "uid=@.uid"),
        ("project_members", "project=@.project_name"),
        ("work_boards", "project=@.project"),
        ("work_log", "project=@.project"),
        // Activity::phase checks occupancy across projects. A reassignment
        // affects both the former and the new owner of an active Run.
        ("work_runs", "project=@.project OR (@.ended_ms IS NULL AND uid IN
            (SELECT uid FROM overview_ready_owners WHERE owner=@.owner))"),
        ("run_environments", "project=(SELECT project FROM work_runs WHERE id=@.run)"),
        ("meeting_runs", "uid=@.uid"),
        ("human_questions", "project=@.project_name"),
        ("director_entries", "project=@.project"),
        ("requirement_meetings", "uid=@.uid"),
        ("staffing_needs", "uid=@.uid"),
        ("order_dispatch", "uid=@.uid"),
        ("secretary_service","1"),
        ("project_pauses", "uid=@.uid"),
        ("snapshot_projects", "uid=@.uid"),
        ("snapshot_migrations", "uid=@.uid"),
        ("delivery_integrations", "uid=@.uid"),
        ("delivery_events", "uid=@.uid"),
        ("project_links", "uid=@.caller"),
        ("project_issues", "uid IN (@.caller,@.provider)"),
        ("person_profiles", "1"),
        ("model_profiles", "1"),
        // The caller can be verifying a provider's external delivery proof.
        ("issue_deliveries", "uid IN (SELECT caller FROM project_issues WHERE id=@.issue)"),
    ].into_iter().chain(
        ["snapshots","snapshot_operations","snapshot_versions","delivery_orders","delivery_steps","delivery_publications"]
            .into_iter().map(|name| (name, "uid=@.uid OR uid IN (SELECT caller FROM project_issues WHERE provider=@.uid AND body->>'state'='VERIFYING')"))
    ) {
        let old = predicate.replace('@', "OLD");
        let new = predicate.replace('@', "NEW");
        for (event, scope) in [("INSERT", &new), ("DELETE", &old), ("UPDATE", &format!("{old} OR {new}"))] {
            db.execute_batch(&format!(
                "CREATE TEMP TRIGGER overview_{table}_{event} AFTER {event} ON main.{table}
                 BEGIN DELETE FROM overview_cache WHERE {scope}; END;"
            ))?;
        }
    }
    Ok(())
}

struct Row {
    name: String,
    uid: String,
    status: String,
    updated: i64,
    leader: Option<String>,
    leader_profile: Option<(String, String)>,
    members: usize,
    stored: bool,
    summary: Option<Value>,
}

// An account can disappear outside SQLite. Save only its local reference
// and availability, never the credentials or provider payload.
fn installed(db: &Connection, source: &SourceRef) -> bool {
    crate::orchestrator::sources::supports_private_sources()
        && db
            .path()
            .and_then(|p| Path::new(p).parent())
            .is_some_and(|p| source.installed(p))
}

fn rebuild(
    db: &Connection,
    row: &Row,
    pending: usize,
    latest: i64,
    dependencies: &mut Vec<Value>,
) -> Result<(Value, Value, i64)> {
    let mut profiles = People::new();
    let mut deadline = i64::MAX;
    let mut sources = vec![];
    let (board, activity) = if row.stored {
        let p = Store::query_project(db, &row.name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let observed_ms = now_ms();
        let board = Board::load(db, &p)?;
        if board.enabled {
            let owners = board
                .orders
                .iter()
                .filter(|o| o.state == "READY")
                .map(|o| &o.owner)
                .collect::<BTreeSet<_>>();
            dependencies.extend(owners.into_iter().map(|owner| json!([row.uid, owner])));
        }
        for seat in board.seats.values() {
            if let Some(source) = &seat.source_ref {
                let entry = (source.clone(), installed(db, source));
                if !sources.contains(&entry) {
                    sources.push(entry);
                }
            }
        }
        if board.orders.iter().any(|o| o.verifying.is_some()) {
            deadline = db.query_row(
                "SELECT coalesce(min(expires),?3) FROM project_links WHERE caller=?1 AND expires>?2",
                params![&row.uid,observed_ms,i64::MAX], |r|r.get(0))?;
        }
        // A provider's revision or status can change without a consumer
        // board write. Recheck only consumers with open prerequisites.
        if board.orders.iter().any(|o| {
            board.required_inputs.contains_key(&o.id)
                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
        }) {
            deadline = observed_ms;
        }
        let mut stmt = db.prepare_cached(
            "SELECT agent,display_name,identity FROM person_profiles
             WHERE agent IN (SELECT value FROM json_each(?1))",
        )?;
        let ids = board
            .orders
            .iter()
            .map(|o| &o.owner)
            .chain(board.leader.iter())
            .collect::<BTreeSet<_>>();
        for entry in stmt.query_map([json!(ids).to_string()], |r| {
            Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))
        })? {
            let (id, person) = entry?;
            profiles.insert(id, person);
        }
        let activity = Activity::current(db, &row.name, &board)?;
        (board, activity)
    } else {
        // A resident project with no stored work board cannot have orders.
        // Its member count and leader were fetched with the page.
        if let (Some(id), Some(profile)) = (&row.leader, &row.leader_profile) {
            profiles.insert(id.clone(), profile.clone());
        }
        (
            Board {
                leader: row.leader.clone(),
                ..Default::default()
            },
            Activity::default(),
        )
    };
    let project = stages::Project {
        board: &board,
        activity: &activity,
        profiles: &profiles,
        status: &row.status,
        updated: row.updated,
    };
    let mut summary = project.summary(&row.name, &row.uid, pending, latest);
    if !row.stored {
        summary["members"] = json!(row.members);
    }
    Ok((summary, json!(sources), deadline))
}

fn batch(
    db: &Connection,
    after: &str,
    exact: bool,
    limit: usize,
    needle: &str,
    filter: &str,
) -> Result<(Vec<Row>, Option<String>)> {
    // Writes by another SQLite connection do not fire TEMP triggers. Its
    // commit changes main.data_version; stale rows then miss lazily.
    let generation: i64 = db.query_row("PRAGMA main.data_version", [], |r| r.get(0))?;
    let executor = !crate::orchestrator::is_host_mode_off_env();
    let mut stmt = db.prepare_cached(
        "SELECT p.name,i.uid,p.status,p.updated_ms,c.body,c.sources,
                b.project IS NOT NULL,p.leader_id,pr.display_name,pr.identity,
                CASE WHEN b.project IS NULL AND c.uid IS NULL THEN
                    (SELECT count(*) FROM project_members m WHERE m.project_name=p.name) ELSE 0 END
         FROM projects p JOIN project_instances i ON i.project=p.name
         LEFT JOIN temp.overview_cache c ON c.uid=i.uid AND c.project=p.name
            AND c.generation=?3 AND c.deadline>?4 AND c.executor=?5
         LEFT JOIN work_boards b ON b.project=p.name
         LEFT JOIN person_profiles pr ON pr.agent=p.leader_id
         WHERE p.name>=?1 AND (p.name=?1)=?2 AND p.status IN ('active','paused')
           AND (?7='all' OR c.uid IS NULL OR c.sources!='[]' OR (c.body->>?7)>0)
           AND (?8='' OR instr(lower(p.name),?8)>0 OR length(p.name)!=length(cast(p.name AS BLOB)))
         ORDER BY p.name LIMIT ?6",
    )?;
    let mut rows = stmt.query(params![
        after,
        exact,
        generation,
        now_ms(),
        executor,
        limit as i64,
        filter,
        needle,
    ])?;
    let mut result = vec![];
    let mut missing = vec![];
    let mut last = None;
    let mut scanned = 0;
    while let Some(r) = rows.next()? {
        let name: String = r.get(0)?;
        last = Some(name.clone());
        scanned += 1;
        if !needle.is_empty() && !name.to_lowercase().contains(needle) {
            continue;
        }
        let uid: String = r.get(1)?;
        let cached = match r.get::<_, Option<String>>(5)? {
            Some(raw)
                if decode::<Vec<(SourceRef, bool)>>(raw.clone())?
                    .iter()
                    .all(|(s, v)| installed(db, s) == *v) =>
            {
                Some(stored_json(r.get(4)?)?)
            }
            _ => None,
        };
        if cached.is_none() {
            missing.push(json!([name, uid]));
        }
        result.push(Row {
            name,
            uid,
            status: r.get(2)?,
            updated: r.get(3)?,
            summary: cached,
            stored: r.get(6)?,
            leader: r.get(7)?,
            leader_profile: r.get::<_, Option<_>>(8)?.zip(r.get(9)?),
            members: r.get::<_, u32>(10)? as usize,
        });
    }
    drop(rows);
    if !missing.is_empty() {
        let stats = records::statistics(db, &missing)?;
        let mut updates = vec![];
        let mut dependencies = vec![];
        for row in result.iter_mut().filter(|row| row.summary.is_none()) {
            let counts = &stats[&row.uid];
            let (mut summary, sources, deadline) =
                rebuild(db, row, counts.pending, counts.latest, &mut dependencies)?;
            // As with the phase counts, omit empty buckets. Projects without
            // a pending delivery keep the existing summary and cache shape.
            if counts.deliveries > 0 {
                summary["pending_deliveries"] = json!(counts.deliveries);
            }
            updates.push(json!([summary, sources, deadline]));
            row.summary = Some(summary);
        }
        db.execute("INSERT OR REPLACE INTO temp.overview_cache(uid,project,version,generation,deadline,body,sources,executor)
            SELECT value->>'$[0].instance',value->>'$[0].project',value->>'$[0].version',?2,
                   value->>2,value->0,value->1,?3 FROM json_each(?1)",
            params![json!(updates).to_string(),generation,executor])?;
        if !dependencies.is_empty() {
            db.execute(
                "INSERT INTO temp.overview_ready_owners(uid,owner)
                 SELECT value->>0,value->>1 FROM json_each(?1)",
                [json!(dependencies).to_string()],
            )?;
        }
    }
    Ok((result, if scanned == limit { last } else { None }))
}

pub(super) fn single(db: &Connection, name: &str, uid: &str) -> Result<Value> {
    let (mut rows, _) = batch(db, name, true, 1, "", "all")?;
    match rows.pop() {
        Some(row) if row.uid == uid => Ok(row.summary.unwrap()),
        None if Store::query_project(db, name)?.is_none() => {
            Err(Error::NotFound("project_not_found".into()))
        }
        _ => conflict("stale_project_instance"),
    }
}

fn cursor(context: &str, name: &str, uid: &str) -> String {
    sha256_hex(&json!([context, name, uid]).to_string())
}

pub(super) fn projects(db: &Connection, page: &mut Page<'_>) -> Result<()> {
    if !page.after.is_empty() {
        let uid: Option<String> = db
            .query_row(
                "SELECT uid FROM project_instances WHERE project=?",
                [page.after],
                |r| r.get(0),
            )
            .optional()?;
        if uid.is_none_or(|uid| {
            page.req["cursor"]["context"] != cursor(&page.context, page.after, &uid)
        }) {
            return conflict("work_cursor_expired");
        }
    }
    let mut after = page.after.to_owned();
    loop {
        let (rows, next) = batch(
            db,
            &after,
            false,
            page.limit + 1,
            &page.needle,
            page.req["filter"].as_str().unwrap_or("all"),
        )?;
        for row in rows {
            let summary = row.summary.unwrap();
            match page.req["filter"].as_str() {
                Some("decisions") if summary["decisions"] == 0 => continue,
                Some("attention") if summary["attention"] == 0 => continue,
                _ => (),
            }
            if !page.push(&row.name, || summary) {
                let last = page.items.last().unwrap();
                page.context = cursor(&page.context, &page.last, field(last, "instance")?);
                return Ok(());
            }
        }
        let Some(end) = next else {
            return Ok(());
        };
        after = end;
    }
}
