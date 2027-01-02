//! Inventory of data the package must preserve, and references whose contents
//! remain under the operator's control. Never contact a provider or a remote.
use super::*;
use std::collections::BTreeSet;
use std::io::Seek;

#[derive(Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::storage) struct Facts {
    pub(in crate::storage) projects: BTreeMap<String, Value>,
    pub(in crate::storage) records: BTreeMap<String, BTreeMap<String, i64>>,
    pub(in crate::storage) git_refs: BTreeMap<String, String>,
    pub(in crate::storage) snapshots: BTreeMap<String, BTreeMap<String, String>>,
    pub(in crate::storage) rebind: BTreeSet<String>,
    pub(in crate::storage) external: Vec<Value>,
    pub(in crate::storage) overlaps: Vec<Value>,
}

pub(in crate::storage) fn git_path(path: &str) -> Option<(&str, &str)> {
    for (index, _) in path.match_indices('/') {
        let (base, name) = path.split_at(index);
        if base.ends_with("/.git")
            || base.ends_with("/hub.git")
            || (base.starts_with("snapshots/")
                && base.matches('/').count() == 1
                && base.ends_with(".git"))
        {
            return Some((base, &name[1..]));
        }
    }
    None
}

// These tables also have same-named preflight counts. Before migration the
// counts describe what the upgrade would create, even when the table is absent.
const MIGRATION_TABLES: &[&str] = &[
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
    "secretary_draft_receipts",
    "resident_sub_preferences",
    "work_groups",
    "work_group_members",
    "work_group_orders",
    "work_group_receipts",
];

// v0.4.0 verifies both counts and migration_counts by name, even for
// absent tables. Keep newer projections in a section that it ignores.
const MIGRATION_TABLES_V47: &[&str] = &[
    "plan_deliveries",
    "direct_envelopes",
    "direct_parties",
    "direct_receipts",
    "direct_permissions",
    "direct_turns",
    "work_interactions",
    "work_captures",
    "briefing_settings",
    "briefing_sources",
    "presence_sessions",
    "presence_state",
    "briefings",
    "briefing_entries",
    "manager_reviews",
];

const MIGRATION_SECTIONS: &[(&str, &[&str])] = &[
    ("migration_counts", MIGRATION_TABLES),
    ("migration_counts_v47", MIGRATION_TABLES_V47),
    // Older restore tools check every projection they recognize, including v47.
    ("migration_counts_v48", &["personal_turns"]),
    ("migration_counts_v49", &["chat_profiles"]),
    (
        "migration_counts_v50",
        &["chat_requests", "chat_calls", "chat_sessions"],
    ),
    ("migration_counts_v51", &["chat_plan_steps"]),
    ("migration_counts_v52", &["chat_inquiries"]),
    ("migration_counts_v53", &["chat_budgets"]),
    ("migration_counts_v54", &["chat_open_matters"]),
    ("migration_counts_v55", &["chat_progress_facts"]),
    ("migration_counts_v56", database::dispatch::TABLES),
    ("migration_counts_v57", &["direct_reply_scopes"]),
    ("migration_counts_v59", &["dispatch_call_items"]),
    ("migration_counts_v60", database::staffing::TABLES),
    ("migration_counts_v61", database::assignments::TABLES),
    ("migration_counts_v64", database::retries::TABLES),
    ("migration_counts_v65", database::arrangements::TABLES),
    ("migration_counts_v66", database::evidence::TABLES),
    ("migration_counts_v68", database::joint_members::TABLES),
];

impl Facts {
    pub(in crate::storage) fn backup_source(&self, report: &Report) -> Result<Value> {
        let mut source = serde_json::to_value(report)?;
        let Some(tables) = self.records.get("mailbox.sqlite3") else {
            return Ok(source);
        };
        // Older restore tools require every source count to exist by name.
        // Keep projections separately so the new restore still checks them.
        for &(section, names) in MIGRATION_SECTIONS {
            let counts = source["counts"]
                .as_object_mut()
                .ok_or("backup_missing_counts")?;
            let mut projected = serde_json::Map::new();
            for &name in names {
                if !tables.contains_key(name) {
                    if let Some(value) = counts.remove(name) {
                        projected.insert(name.to_owned(), value);
                    }
                }
            }
            if !projected.is_empty() {
                source[section] = Value::Object(projected);
            }
        }
        // Writer 54 accepts the extra table but its restore tool rejects
        // unknown tables in records or counts. Project non-empty ledgers in
        // their own section. A v0.7 source without one keeps its exact manifest.
        let count = source["counts"]
            .as_object_mut()
            .and_then(|counts| counts.remove("secretary_deferred_drafts"))
            .ok_or("backup_missing_counts")?;
        if count != 0 {
            source["optional_draft_counts"] = json!({"secretary_deferred_drafts":count});
        }
        Ok(source)
    }

    pub(in crate::storage) fn check_refs(&self, entries: &[Entry]) -> Result<()> {
        let files: BTreeSet<_> = entries
            .iter()
            .filter(|e| e.root == Root::Data && matches!(e.node, Node::File { .. }))
            .map(|e| e.path.as_str())
            .collect();
        for (uid, ids) in &self.snapshots {
            let repo = format!("snapshots/{uid}.git");
            for name in ["config", "mpa-uid", "HEAD"] {
                let path = format!("{repo}/{name}");
                if !files.contains(path.as_str()) {
                    return Err(format!("backup_missing_snapshot: {path}").into());
                }
            }
            for id in ids.keys() {
                let key = format!("{repo}/refs/mpa/snapshots/{id}");
                if !self.git_refs.contains_key(&key) {
                    return Err(format!("backup_missing_snapshot: {key}").into());
                }
            }
        }
        Ok(())
    }

    pub(in crate::storage) fn config(&mut self, file: File) -> Result<Vec<u8>> {
        if file.metadata()?.mode() & 0o077 != 0 {
            return Err("unsafe_backup_config".into());
        }
        let mut cfg: MemoryConfig = serde_json::from_reader(file)?;
        cfg.validate()?;
        if !cfg.llm.extra_body.is_empty() {
            self.rebind.insert("llm".into());
            cfg.llm.extra_body.clear();
        }
        for (name, key, url, on) in [
            (
                "llm",
                &mut cfg.llm.api_key,
                &mut cfg.llm.base_url,
                &mut cfg.llm.enabled,
            ),
            (
                "embedding",
                &mut cfg.embedding.api_key,
                &mut cfg.embedding.base_url,
                &mut cfg.embedding.enabled,
            ),
            (
                "rerank",
                &mut cfg.rerank.api_key,
                &mut cfg.rerank.base_url,
                &mut cfg.rerank.enabled,
            ),
        ] {
            if !key.is_empty() || *on {
                self.rebind.insert(name.into());
            }
            key.clear();
            *on = false;
            // A provider URL can itself contain a credential. Never export
            // userinfo, query credentials, or private endpoint paths.
            if !url.is_empty() {
                url.clear();
                self.rebind.insert(name.into());
            }
        }
        Ok(serde_json::to_vec_pretty(&cfg)?)
    }

    pub(super) fn git(&mut self, base: &str, name: &str, file: &mut File) -> Result<()> {
        if matches!(
            name,
            "objects/info/alternates"
                | "objects/info/http-alternates"
                | "commondir"
                | "gitdir"
                | "config.worktree"
        ) {
            return Err(format!("external_git_storage: {base}/{name}").into());
        }
        if !matches!(name, "HEAD" | "packed-refs" | "config") && !name.starts_with("refs/") {
            return Ok(());
        }
        if file.metadata()?.len() > 64 << 20 {
            return Err("backup_git_metadata_too_large".into());
        }
        let mut content = String::new();
        file.read_to_string(&mut content)?;
        file.rewind()?;
        if name == "config" {
            for line in content.lines() {
                let line = line.trim().to_ascii_lowercase();
                if line.starts_with("[include")
                    || line.starts_with("[credential")
                    || line.contains("extraheader")
                    || line.contains("://") && (line.contains('@') || line.contains('?'))
                {
                    return Err(format!("backup_requires_git_rebind: {base}").into());
                }
            }
        } else if name == "packed-refs" {
            for line in content.lines().filter(|l| !l.starts_with(['#', '^'])) {
                let (oid, reference) = line.split_once(' ').ok_or("backup_invalid_packed_refs")?;
                if !object_id(oid) || !reference.starts_with("refs/") {
                    return Err("backup_invalid_packed_refs".into());
                }
                self.git_refs
                    .entry(format!("{base}/{reference}"))
                    .or_insert_with(|| oid.into());
            }
        } else {
            let reference = content.trim();
            if !object_id(reference)
                && !(reference.starts_with("ref: refs/") && reference.lines().count() == 1)
            {
                return Err(format!("backup_invalid_ref: {base}/{name}").into());
            }
            self.git_refs
                .insert(format!("{base}/{name}"), reference.to_string());
        }
        Ok(())
    }

    fn reference(&mut self, roots: &Roots, kind: &str, id: String, location: String) {
        if location.is_empty() {
            return;
        }
        let path = Path::new(&location);
        if Root::ALL.iter().any(|r| {
            r.managed()
                .iter()
                .any(|top| path.starts_with(r.path(roots).join(top)))
        }) {
            return;
        }
        // External objects are never read based on a path found in a database.
        // Use record IDs for non-local targets, including credentialed URLs.
        self.external
            .push(json!({"kind":kind,"record":id,"path":path.is_absolute().then_some(path)}));
    }

    fn mailbox(&mut self, db: &Connection, roots: &Roots) -> Result<()> {
        if has_table(db, "projects")? {
            let uid = if has_table(db, "project_instances")? {
                "(SELECT uid FROM project_instances WHERE project=p.name)"
            } else {
                "NULL"
            };
            let board = if has_table(db, "work_boards")? {
                "(SELECT body FROM work_boards WHERE project=p.name)"
            } else {
                "NULL"
            };
            let mut st = db.prepare(&format!(
                "SELECT name,location,status,{uid},{board} FROM projects p ORDER BY name"
            ))?;
            let mut rows = st.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                let body: Value = serde_json::from_str(
                    &row.get::<_, Option<String>>(4)?
                        .unwrap_or_else(|| "null".into()),
                )?;
                self.reference(roots, "project", name.clone(), row.get(1)?);
                self.projects.insert(
                    name,
                    json!({"uid":row.get::<_,Option<String>>(3)?,"status":row.get::<_,String>(2)?,
                    "automatic":body["automatic"]==true,"enabled":body["enabled"]==true}),
                );
            }
        }
        if has_table(db, "snapshot_operations")? {
            let mut st = db.prepare(
                "SELECT o.uid,o.id,s.root FROM snapshot_operations o
                LEFT JOIN snapshots s USING(uid,id) WHERE o.state='available'",
            )?;
            let mut rows = st.query([])?;
            while let Some(row) = rows.next()? {
                let root = row
                    .get::<_, Option<String>>(2)?
                    .ok_or("backup_missing_snapshot")?;
                self.snapshots
                    .entry(row.get(0)?)
                    .or_default()
                    .insert(row.get(1)?, root);
            }
        }
        if has_table(db, "project_members")? {
            let paths = ManagedPaths {
                data_root: roots.data.clone(),
            };
            let mut st=db.prepare("SELECT project_name,agent_id,workspace_path FROM project_members WHERE workspace_path!=''")?;
            let mut rows = st.query([])?;
            while let Some(row) = rows.next()? {
                let expected = paths
                    .agent_workspace_dir(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?)?;
                let path: PathBuf = row.get::<_, String>(2)?.into();
                if path.canonicalize().ok().as_ref() != Some(&expected) || !directory(&expected)? {
                    return Err(format!("workspace_mismatch: {}", expected.display()).into());
                }
            }
        }
        for (table,sql) in [
            ("git_operations","SELECT id,repository FROM git_operations ORDER BY id"),
            ("project_imports","SELECT id,location FROM project_imports ORDER BY id"),
            ("snapshot_imports","SELECT id,location FROM snapshot_imports ORDER BY id"),
            ("snapshot_mappings","SELECT id,path FROM snapshot_mappings WHERE path IS NOT NULL ORDER BY id,path"),
            ("delivery_orders","SELECT id,COALESCE(json_extract(body,'$.destination.repository'),json_extract(body,'$.destination.path'),json_extract(body,'$.destination')) FROM delivery_orders ORDER BY id"),
        ] {
            if has_table(db,table)?{
                let mut st=db.prepare(sql)?;
                let mut rows=st.query([])?;
                while let Some(row)=rows.next()?{
                    self.reference(roots,table,row.get(0)?,row.get::<_,Option<String>>(1)?.unwrap_or_default());
                }
            }
        }
        Ok(())
    }
}

fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(in crate::storage) fn collect(report: &Report, roots: &Roots) -> Result<Facts> {
    let mut facts = Facts::default();
    for outer in Root::ALL {
        for inner in Root::ALL {
            if outer == inner {
                continue;
            }
            let base = outer.path(roots);
            let sub = inner.path(roots);
            if sub.starts_with(base) {
                if sub == base
                    || outer
                        .managed()
                        .iter()
                        .any(|d| sub.starts_with(base.join(d)))
                {
                    return Err(format!("backup_overlap: {}", sub.display()).into());
                }
                facts.overlaps.push(json!({"parent":outer,"nested":inner}));
            }
        }
    }
    facts
        .rebind
        .extend(["admin", "agents", "devices", "harnesses"].map(str::to_string));
    if roots
        .state
        .join("credentials.github.json")
        .symlink_metadata()
        .is_ok()
    {
        facts.rebind.insert("github".into());
    }
    for database in &report.databases {
        let (root, tables): (_, &[_]) = match database.kind {
            Kind::Mailbox => (
                &roots.state,
                &[
                    "agents",
                    "project_members",
                    "project_instances",
                    "work_runs",
                    "run_environments",
                    "secretary_messages",
                    "secretary_matters",
                    "secretary_snapshot_goals",
                    "secretary_followups",
                    "delivery_plans",
                    "model_profiles",
                    "model_defaults",
                    "model_receipts",
                    "role_preferences",
                    "role_receipts",
                    "role_observations",
                    "meeting_policy",
                    "requirement_meetings",
                    "meeting_runs",
                    "meeting_events",
                    "meeting_receipts",
                    "meeting_minutes",
                    "project_issues",
                    "project_knowledge",
                    "snapshots",
                    "snapshot_pins",
                    "snapshot_versions",
                    "delivery_steps",
                    "git_operations",
                    "project_imports",
                ],
            ),
            Kind::Knowledge => (&roots.memory, &["kb_documents", "kb_chunks"]),
            Kind::Memory => (
                &roots.memory,
                &[
                    "memories",
                    "skills",
                    "tasks",
                    "llm_batches",
                    "llm_batch_retries",
                ],
            ),
        };
        let key = database
            .path
            .strip_prefix(root)?
            .to_str()
            .ok_or("non_utf8_backup_path")?;
        inspect(&database.path, |db| {
            if db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok" {
                return Err(format!("backup_database_integrity: {key}").into());
            }
            let mut counts = BTreeMap::new();
            let sections = if database.kind == Kind::Mailbox { MIGRATION_SECTIONS } else { &[] };
            let extra = sections.iter().flat_map(|(_, names)| names.iter());
            for &table in tables.iter().chain(extra) {
                if has_table(db, table)? {
                    counts.insert(
                        table.to_owned(),
                        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
                            r.get::<_, i64>(0)
                        })?,
                    );
                }
            }
            facts.records.insert(key.to_owned(), counts);
            if database.kind == Kind::Mailbox {
                if Report::counts(db)?!=report.counts {return Err("backup_source_changed".into());}
                facts.mailbox(db, roots)?;
            }else if database.kind==Kind::Memory && has_table(db,"tasks")? &&
                db.prepare("SELECT task_id,artifacts FROM tasks LIMIT 0").is_ok(){
                let mut st=db.prepare("SELECT t.task_id,j.key FROM tasks t,json_each(t.artifacts) j
                    WHERE j.type='text' AND j.value LIKE '/%' ORDER BY t.task_id,j.key")?;
                let mut rows=st.query([])?;
                while let Some(r)=rows.next()?{
                    // A private task's original artifact path stays in its own database.
                    facts.external.push(json!({"kind":"task_artifact","database":key,
                        "record":crate::store::sha256_hex(&r.get::<_,String>(0)?),"index":r.get::<_,i64>(1)?}));
                }
            }
            Ok(())
        })?
        .ok_or("backup_database_missing")?;
    }
    Ok(facts)
}
