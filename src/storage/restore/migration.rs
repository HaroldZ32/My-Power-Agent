//! Upgrade one database at a time in a private scratch directory. Publish the
//! checkpointed single file by digest, then commit the step in the journal.
use super::*;
use rusqlite::{params, types::ValueRef, OpenFlags};

struct Part<'a> {
    offset: u64,
    size: u64,
    sha256: &'a str,
}

impl Part<'_> {
    fn extract(&self, payload: &mut File, path: &Path) -> Result<()> {
        payload.seek(SeekFrom::Start(self.offset))?;
        let mut out = backup::new_file(path)?;
        files::unpack(payload, &mut out, self.size, self.sha256, "database")?;
        Ok(())
    }
}

fn index(entries: &[Entry]) -> Result<BTreeMap<(Root, String), Part<'_>>> {
    let mut files = BTreeMap::new();
    let mut offset = 0u64;
    for e in entries {
        if let Node::File { size, sha256 } = &e.node {
            if e.root != Root::Data
                && (e.path.ends_with(".sqlite3") || e.path.ends_with(".sqlite3-wal"))
            {
                files.insert(
                    (e.root, e.path.clone()),
                    Part {
                        offset,
                        size: *size,
                        sha256,
                    },
                );
            }
            offset = offset
                .checked_add(*size)
                .ok_or("restore_payload_overflow")?;
        }
    }
    Ok(files)
}

pub(super) fn binding<'a>(db: &'a Database, roots: &Roots) -> Result<(Root, &'a str)> {
    let root = if db.kind == Kind::Mailbox {
        Root::State
    } else {
        Root::Memory
    };
    let rel = db
        .path
        .strip_prefix(root.path(roots))?
        .to_str()
        .ok_or("restore_database_path")?;
    match (db.kind, rel.split('/').collect::<Vec<_>>().as_slice()) {
        (Kind::Mailbox, ["mailbox.sqlite3"]) | (Kind::Knowledge, ["shared", "kb.sqlite3"]) => {}
        (Kind::Memory, ["agents", id, AGENT_DB_FILE] | ["work", _, _, id, AGENT_DB_FILE]) => {
            validate_agent_id_segment(id)?
        }
        _ => return Err("restore_database_path".into()),
    }
    Ok((root, rel))
}

impl Session {
    pub(super) fn migrate(&mut self, package: &mut Package) -> Result<()> {
        let dir = self.dir.join("steps");
        let steps = StorageGuard::state_file(&dir)?;
        let databases: Vec<Database> =
            serde_json::from_value(package.manifest.source["databases"].clone())?;
        let mut files = index(&package.manifest.entries)?;
        if databases.len() < self.record.steps.len()
            || databases.first().is_none_or(|d| d.kind != Kind::Mailbox)
            || !databases.iter().any(|d| d.kind == Kind::Knowledge)
        {
            return Err("restore_database_list".into());
        }
        for (i, from) in databases.into_iter().enumerate() {
            let (root, rel) = binding(&from, &self.record.source)?;
            let input = files
                .remove(&(root, rel.to_owned()))
                .ok_or("restore_database_missing")?;
            let wal = files.remove(&(root, format!("{rel}-wal")));
            let target = root.path(&self.record.target).join(rel);
            if let Some(step) = self.record.steps.get(i) {
                if from != step.from
                    || step.source_sha256 != input.sha256
                    || step.wal_sha256.as_deref() != wal.as_ref().map(|w| w.sha256)
                    || step.to.kind != from.kind
                    || step.to.path != target
                    || !step.to.current()
                {
                    return Err("restore_step_mismatch".into());
                }
                let mut file = backup::private_file(&steps, &step.sha256, step.bytes)?;
                files::unpack(&mut file, &mut io::sink(), step.bytes, &step.sha256, rel)?;
                continue;
            }
            let stage = private_stage(&self.dir, ".mpa-upgrade-")?;
            // Even before its fence exists the scratch mailbox has no live name.
            let path = stage.path().join(if from.kind == Kind::Memory {
                AGENT_DB_FILE
            } else {
                "input.sqlite3"
            });
            input.extract(&mut package.payload, &path)?;
            if let Some(wal) = &wal {
                wal.extract(&mut package.payload, &path.with_extension("sqlite3-wal"))?;
            }
            let (to, records_sha256) = self.record.upgrade(&path, &from, target)?;
            let mut file = File::open(&path)?;
            file.sync_all()?;
            let (bytes, sha256) = files::transfer(&mut file, &mut io::sink())?;
            // A crash after rename may leave this exact object unreferenced.
            let dest = dir.join(&sha256);
            if dest.try_exists()? {
                let mut existing = backup::private_file(&steps, &sha256, bytes)?;
                files::unpack(&mut existing, &mut io::sink(), bytes, &sha256, rel)?;
            } else {
                backup::publish(&path, &dest)?;
            }
            self.record.steps.push(Step {
                from,
                to,
                source_sha256: input.sha256.into(),
                wal_sha256: wal.map(|w| w.sha256.into()),
                records_sha256,
                bytes,
                sha256,
            });
            self.save()?;
        }
        if files.keys().any(|(_, rel)| !rel.starts_with("artifacts/")) {
            return Err("restore_unlisted_database".into());
        }
        Ok(())
    }
}

impl Progress {
    fn upgrade(
        &mut self,
        path: &Path,
        from: &Database,
        target: PathBuf,
    ) -> Result<(Database, String)> {
        let migrating_dispatch = from.kind == Kind::Mailbox
            && (database::DISPATCH_WRITER..database::AUTONOMY_WRITER).contains(&from.min_writer);
        let before = inspect(path, |db| {
            if &Database::inspect(db, &from.path, from.kind)? != from || !from.writable() {
                return Err("restore_source_version".into());
            }
            fingerprints(db, from.kind, migrating_dispatch)
        })?
        .ok_or("restore_database_missing")?;
        if !from.current() {
            match from.kind {
                Kind::Mailbox => {
                    Store::migrate_offline(path)?;
                }
                Kind::Knowledge => {
                    SharedKbStore::open(path)?;
                }
                Kind::Memory => {
                    let owner = from
                        .path
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|s| s.to_str())
                        .ok_or("restore_memory_owner")?;
                    AgentMemoryStore::open(owner.into(), path.parent().unwrap().into())?;
                }
            }
        }
        let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        database::before_write(&db, from.kind)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        if from.kind == Kind::Mailbox {
            let tx = db.transaction()?;
            self.remap(&tx)?;
            Pause::isolate(&tx, &self.source, &self.target, &self.id)?;
            tx.commit()?;
        }
        if db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i64>(0)
        })? != 0
        {
            return Err("restore_checkpoint_busy".into());
        }
        db.close().map_err(|(_, e)| e)?;
        let wal = path.with_extension("sqlite3-wal");
        if wal.try_exists()? && wal.metadata()?.len() > 0 {
            return Err("restore_checkpoint_incomplete".into());
        }
        let to = inspect(path, |db| {
            let to = Database::inspect(db, &target, from.kind)?;
            if !to.current()
                || db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok"
            {
                return Err("restore_database_invalid".into());
            }
            for (&table, (width, expected)) in &before {
                if &fingerprint(db, table, *width, migrating_dispatch, None)? != expected {
                    return Err(format!("restore_record_changed: {table}").into());
                }
            }
            Ok(to)
        })?
        .ok_or("restore_database_missing")?;
        Ok((to, hash(&before)?))
    }

    fn remap(&mut self, db: &Connection) -> Result<()> {
        // Backup preflight checked the canonical Hub and member paths. The
        // recorded root may have been mounted through an alias on that host.
        // Only derive target paths from validated project and Agent segments.
        let relative = ManagedPaths {
            data_root: PathBuf::new(),
        };
        let new = ManagedPaths {
            data_root: self.target.data.clone(),
        };
        for (table, key, col) in [
            ("projects", "name", "hub_git_path"),
            ("project_imports", "name", "hub"),
        ] {
            let mut stmt = db.prepare(&format!(
                "SELECT rowid,{key},{col} FROM {table} WHERE {col}!=''"
            ))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(1)?;
                let hub = PathBuf::from(row.get::<_, String>(2)?);
                let suffix = relative.hub_git_dir(&name)?;
                if !hub.ends_with(&suffix) {
                    return Err("restore_hub_mismatch".into());
                }
                if table == "projects" && hub != self.source.data.join(suffix) {
                    self.hub_aliases.insert(name.clone(), hub);
                }
                db.execute(
                    &format!("UPDATE {table} SET {col}=? WHERE rowid=?"),
                    params![
                        new.hub_git_dir(&name)?.to_str().ok_or("restore_path")?,
                        row.get::<_, i64>(0)?
                    ],
                )?;
            }
        }
        let mut stmt=db.prepare("SELECT agent_id,project_name,workspace_path FROM project_members WHERE workspace_path!=''")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let name: String = row.get(1)?;
            if !Path::new(&row.get::<_, String>(2)?)
                .ends_with(relative.agent_workspace_dir(&name, &id)?)
            {
                return Err("restore_workspace_mismatch".into());
            }
            db.execute(
                "UPDATE project_members SET workspace_path=? WHERE agent_id=?",
                params![
                    new.agent_workspace_dir(&name, &id)?
                        .to_str()
                        .ok_or("restore_path")?,
                    id
                ],
            )?;
        }
        for table in ["snapshot_projects", "snapshot_imports"] {
            if db.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE data!=?)"),
                [self.source.data.to_str().ok_or("restore_path")?],
                |r| r.get::<_, bool>(0),
            )? {
                return Err("restore_snapshot_root_mismatch".into());
            }
            db.execute(
                &format!("UPDATE {table} SET data=?"),
                [self.target.data.to_str().ok_or("restore_path")?],
            )?;
        }
        db.execute("UPDATE agents SET pid=NULL,host_session_id=NULL,credentials_path=?||'/credentials/agent-'||id||'.json'",
            [self.target.state.to_str().ok_or("restore_path")?])?;
        db.execute_batch(
            "UPDATE subagents SET host_session_id=NULL;
            UPDATE exec_jobs SET pid=NULL,pgid=NULL WHERE status='running';",
        )?;
        Ok(())
    }
}

// Hash original typed fields, including full order JSON (dependencies,
// acceptance and approval), independently of new tables and appended columns.
fn fingerprints(
    db: &Connection,
    kind: Kind,
    migrating_dispatch: bool,
) -> Result<BTreeMap<&'static str, (usize, String)>> {
    let tables: &[_] = match kind {
        Kind::Mailbox => &[
            "submissions",
            "messages",
            "meetings",
            "attendees",
            "project_instances",
            "work_boards",
            "work_runs",
            "run_environments",
            "model_profiles",
            "model_defaults",
            "model_receipts",
            "role_preferences",
            "role_observations",
            "role_receipts",
            "intake_drafts",
            "intake_receipts",
            "person_profiles",
            "person_signatures",
            "person_receipts",
            "staffing_delegations",
            "staffing_decisions",
            "goal_grants",
            "staffing_needs",
            "staffing_steps",
            "secretary_drafts",
            "secretary_deferred_drafts",
            "secretary_draft_receipts",
            "resident_sub_preferences",
            "work_groups",
            "work_group_members",
            "work_group_orders",
            "plan_deliveries",
            "direct_envelopes",
            "direct_parties",
            "direct_receipts",
            "direct_permissions",
            "direct_turns",
            "direct_reply_scopes",
            "work_interactions",
            "work_captures",
            "briefing_settings",
            "briefing_sources",
            "presence_sessions",
            "presence_state",
            "briefings",
            "briefing_entries",
            "manager_reviews",
            "chat_profiles",
            "chat_requests",
            "chat_calls",
            "chat_sessions",
            "chat_plan_steps",
            "chat_inquiries",
            "chat_budgets",
            "chat_open_matters",
            "chat_progress_facts",
            "dispatch_call_items",
            "personal_queue_clock",
            "personal_control_receipts",
            "personal_host_slots",
            "staffing_drafts",
            "personal_turns",
            "work_group_receipts",
            "meeting_policy",
            "requirement_meetings",
            "meeting_events",
            "meeting_runs",
            "meeting_minutes",
            "meeting_receipts",
            "director_entries",
            "project_issues",
            "project_knowledge",
            "secretary_requests",
            "secretary_snapshot_goals",
            "secretary_followups",
            "delivery_plans",
            "secretary_matters",
            "snapshots",
            "snapshot_pins",
            "snapshot_versions",
            "git_operations",
            "delivery_orders",
            "delivery_steps",
        ],
        Kind::Knowledge => &["kb_documents", "kb_chunks"],
        Kind::Memory => &[
            "memories",
            "skills",
            "tasks",
            "llm_batches",
            "llm_batch_retries",
        ],
    };
    let mut result = BTreeMap::new();
    let dispatch = if kind == Kind::Mailbox {
        database::dispatch::TABLES
    } else {
        &[]
    };
    let assignments = if kind == Kind::Mailbox {
        database::assignments::TABLES
    } else {
        &[]
    };
    let retries = if kind == Kind::Mailbox {
        database::retries::TABLES
    } else {
        &[]
    };
    let arrangements = if kind == Kind::Mailbox {
        database::arrangements::TABLES
    } else {
        &[]
    };
    let evidence = if kind == Kind::Mailbox {
        database::evidence::TABLES
    } else {
        &[]
    };
    let joint_members = if kind == Kind::Mailbox {
        database::joint_members::TABLES
    } else {
        &[]
    };
    for &table in tables
        .iter()
        .chain(dispatch)
        .chain(assignments)
        .chain(retries)
        .chain(arrangements)
        .chain(evidence)
        .chain(joint_members)
    {
        if has_table(db, table)? {
            let width = db
                .prepare(&format!("SELECT * FROM {table}"))?
                .column_count();
            let expected = (migrating_dispatch && table == "order_dispatch")
                .then(|| Store::registered_intents(db))
                .transpose()?;
            result.insert(
                table,
                (
                    width,
                    fingerprint(db, table, width, false, expected.as_ref())?,
                ),
            );
        }
    }
    Ok(result)
}

fn fingerprint(
    db: &Connection,
    table: &str,
    width: usize,
    skip_backfill: bool,
    expected: Option<&BTreeMap<(String, String), String>>,
) -> Result<String> {
    // The progress index is a WITHOUT ROWID table. Hash its rows in the
    // same stable primary-key order on both sides of a migration.
    let order = if table == "chat_progress_facts" {
        "turn,digest"
    } else {
        "rowid"
    };
    // Only a pre-59 restore may add tagged rows. A 59-to-59 restore hashes
    // the entire table including any historical migration records.
    let filter = if skip_backfill && matches!(table, "order_dispatch" | "project_pauses") {
        "WHERE reason IS NULL OR reason NOT GLOB 'backfill:*'"
    } else {
        ""
    };
    let columns = if table == "dispatch_call_items" {
        "rowid,*"
    } else {
        "*"
    };
    let mut stmt = db.prepare(&format!(
        "SELECT {columns} FROM {table} {filter} ORDER BY {order}"
    ))?;
    let intent = expected.map(|_| stmt.column_index("intent")).transpose()?;
    let mut rows = stmt.query([])?;
    let mut digest = Sha256::new();
    let width = width + usize::from(table == "dispatch_call_items");
    while let Some(row) = rows.next()? {
        for i in 0..width {
            let replacement = match expected {
                Some(changes) if intent == Some(i) => {
                    changes.get(&(row.get("uid")?, row.get("order_id")?))
                }
                _ => None,
            };
            let value = match replacement {
                Some(text) => ValueRef::Text(text.as_bytes()),
                None => row.get_ref(i)?,
            };
            digest.update([value.data_type() as u8]);
            match value {
                ValueRef::Null => {}
                ValueRef::Integer(n) => digest.update(n.to_le_bytes()),
                ValueRef::Real(n) => digest.update(n.to_le_bytes()),
                ValueRef::Text(b) | ValueRef::Blob(b) => {
                    digest.update((b.len() as u64).to_le_bytes());
                    digest.update(b);
                }
            }
        }
    }
    Ok(hex::encode(digest.finalize()))
}
