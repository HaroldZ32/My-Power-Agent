//! Exclusive startup and offline inspection of the mailbox, workspaces and MemOS.
//! The inspection phase must not initialize schemas or trigger Run recovery.
mod assignments;
pub mod backup;
pub(crate) mod database;
pub mod maintenance;
pub mod restore;

use crate::memory::config::{ensure_private_dir, validate_agent_id_segment, MemoryConfig};
use crate::memory::store::{AgentMemoryStore, SharedKbStore, AGENT_DB_FILE, SHARED_KB_DB_FILE};
use crate::orchestrator::ManagedPaths;
use crate::store::Store;
use database::{has_table, inspect, Database, Kind};
use rusqlite::Connection;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const FORMAT: i64 = 1;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Serialize)]
pub struct Report {
    state: PathBuf,
    data: PathBuf,
    memory: PathBuf,
    databases: Vec<Database>,
    counts: BTreeMap<&'static str, i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dispatch_inventory: Vec<serde_json::Value>,
    workspace_errors: Vec<PathBuf>,
    missing: Vec<PathBuf>,
    writable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    maintenance: Option<maintenance::Pause>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    protected_roots: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restored_host_mode_off: Option<bool>,
}

pub(crate) fn resolve(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut base = path.as_path();
    while !base.try_exists()? {
        if base.file_name().is_none() || fs::symlink_metadata(base).is_ok() {
            return Err(format!("invalid_storage_path: {}", path.display()).into());
        }
        base = base.parent().ok_or("missing storage parent")?;
    }
    let mut resolved = base.canonicalize()?;
    if !resolved.is_dir() {
        return Err(format!("not a storage directory: {}", path.display()).into());
    }
    if base != path {
        resolved.push(path.strip_prefix(base)?);
    }
    Ok(resolved)
}

fn lock(file: File, path: &Path) -> Result<File> {
    file.try_lock()
        .map_err(|e| format!("storage_busy: {} ({e})", path.display()))?;
    Ok(file)
}

/// Close-on-exec still leaves the open file description shared from fork
/// until exec. Release the advisory lock as soon as its last *owner* leaves.
/// Do not clone this owner. Workspaces share it via Arc and memory moves it.
pub(crate) struct StorageLease(File);

impl StorageLease {
    fn acquire(file: File, path: &Path) -> Result<Self> {
        lock(file, path).map(Self)
    }

    pub(crate) fn metadata(&self) -> io::Result<fs::Metadata> {
        self.0.metadata()
    }
}

impl Drop for StorageLease {
    fn drop(&mut self) {
        // Closing the descriptor remains the fallback on an unlock error.
        let _ = self.0.unlock();
    }
}

fn directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(format!("unsafe_storage_directory: {}", path.display()).into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

// A work repair opens only an existing database, via a project instance key
// from the mailbox. Recheck each component on both sides of the provider call.
pub(crate) fn work_memory_database(
    base: &Path,
    project: &str,
    key: &str,
    agent: &str,
    write: bool,
) -> Result<Connection> {
    use rusqlite::OpenFlags;
    crate::orchestrator::validate_project_segment(project)?;
    crate::memory::config::validate_ai_agent_id(agent)?;
    if key.is_empty() || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid work memory identity".into());
    }
    let mut dir = base.canonicalize()?;
    for name in ["work", project, key, agent] {
        dir.push(name);
        if !directory(&dir)? {
            return Err("missing work memory".into());
        }
    }
    let path = dir.join(AGENT_DB_FILE);
    if !database::regular_file(&path)? {
        return Err("missing work memory".into());
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        database::regular_file(&dir.join(format!("{AGENT_DB_FILE}{suffix}")))?;
    }
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(&path, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    if !Database::inspect(&db, &path, Kind::Memory)?.current() {
        return Err("run storage-migrate before repairing work memory".into());
    }
    Ok(db)
}

fn collect_memory(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) -> Result<()> {
    if !directory(dir)? {
        return Ok(());
    }
    if depth == 0 {
        files.push(dir.join(AGENT_DB_FILE));
    } else {
        for item in fs::read_dir(dir)? {
            let item = item?;
            if !item.file_type()?.is_file() {
                collect_memory(&item.path(), depth - 1, files)?;
            }
        }
    }
    Ok(())
}

fn inspect_memory(root: &Path) -> Result<Vec<Database>> {
    let mut dbs = vec![];
    let shared = root.join("shared");
    if directory(&shared)? {
        let path = shared.join(SHARED_KB_DB_FILE);
        if let Some(db) = inspect(&path, |db| {
            Ok(Database::inspect(db, &path, Kind::Knowledge)?)
        })? {
            dbs.push(db);
        }
    }
    let mut files = vec![];
    collect_memory(&root.join("agents"), 1, &mut files)?;
    collect_memory(&root.join("work"), 3, &mut files)?;
    files.sort();
    for path in files {
        if let Some(db) = inspect(&path, |db| Ok(Database::inspect(db, &path, Kind::Memory)?))? {
            let owner = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .ok_or("invalid memory owner")?;
            validate_agent_id_segment(owner)?;
            dbs.push(db);
        }
    }
    Ok(dbs)
}

pub(crate) fn lock_memory(root: &Path) -> Result<StorageLease> {
    ensure_private_dir(root)?;
    let guard = StorageLease::acquire(File::open(root)?, root)?;
    maintenance::ensure_unmarked(root)?;
    if !inspect_memory(root)?.iter().all(Database::writable) {
        return Err("unsupported_storage_format: newer memory writer required".into());
    }
    Ok(guard)
}

impl Report {
    fn mailbox(&mut self, db: &Connection, full: bool) -> Result<()> {
        self.databases.push(Database::inspect(
            db,
            &self.state.join("mailbox.sqlite3"),
            Kind::Mailbox,
        )?);
        if full && self.databases.last().is_some_and(Database::writable) {
            self.dispatch_inventory = Store::dispatch_inventory(db, &self.state)?;
        }
        if has_table(db, "maintenance")? {
            self.maintenance = maintenance::active(db)?;
            self.restored_host_mode_off = restore::handover::launch_policy(db)?;
        }
        if has_table(db, "projects")? {
            let paths = ManagedPaths {
                data_root: self.data.clone(),
            };
            let mut stmt = db.prepare(
                "SELECT name,hub_git_path FROM projects WHERE status!='deleted' ORDER BY name",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                let actual = PathBuf::from(row.get::<_, String>(1)?);
                let snapshot: Option<(String, String)> = if has_table(db, "snapshot_projects")? {
                    use rusqlite::OptionalExtension;
                    db.query_row("SELECT s.uid,s.data FROM snapshot_projects s JOIN project_instances i USING(uid) WHERE i.project=?",
                        [&name],|r|Ok((r.get(0)?,r.get(1)?))).optional()?
                } else {
                    None
                };
                if let Some((uid, data)) = snapshot {
                    if uid.len() != 32 || !uid.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("invalid_snapshot_uid".into());
                    }
                    let dir = self.data.join("snapshots").join(format!("{uid}.git"));
                    let marker = dir.join("mpa-uid");
                    if Path::new(&data) != self.data {
                        self.workspace_errors.push(dir);
                    } else if !directory(dir.parent().unwrap())?
                        || !directory(&dir)?
                        || !marker.try_exists()?
                    {
                        self.missing.push(dir);
                    } else {
                        let m = marker.symlink_metadata()?;
                        if !m.is_file() || m.len() != 32 || fs::read(&marker)? != uid.as_bytes() {
                            self.workspace_errors.push(dir);
                        }
                    }
                    // Migrated projects keep the legacy Hub for audit and
                    // rollback. Validate both roots while that binding exists.
                    if actual.as_os_str().is_empty() {
                        continue;
                    }
                }
                let expected = paths.hub_git_dir(&name)?;
                if actual.canonicalize().ok().as_ref() != Some(&expected)
                    || !expected.join("HEAD").is_file()
                {
                    self.workspace_errors.push(expected);
                }
            }
        }
        if full {
            self.counts = Self::counts(db)?;
        }
        Ok(())
    }

    fn counts(db: &Connection) -> Result<BTreeMap<&'static str, i64>> {
        let mut counts = BTreeMap::new();
        let queries = [
            ("projects", "projects", "SELECT count(*) FROM projects"),
            (
                "orders",
                "work_boards",
                "SELECT coalesce(sum(json_array_length(body,'$.orders')),0) FROM work_boards",
            ),
            (
                "pending_proposals",
                "director_entries",
                "SELECT count(*) FROM director_entries WHERE status='pending'",
            ),
            ("person_profiles", "person_profiles", "SELECT count(*) FROM person_profiles"),
            (
                "unfinished_runs",
                "work_runs",
                "SELECT count(*) FROM work_runs WHERE ended_ms IS NULL",
            ),
            (
                "open_issues",
                "project_issues",
                "SELECT count(*) FROM project_issues
                 WHERE json_extract(body,'$.state') NOT IN ('RESOLVED','RISK_ACCEPTED','CANCELLED')",
            ),
        ];
        for (label, table, query) in queries {
            if has_table(db, table)? {
                counts.insert(label, db.query_row(query, [], |r| r.get(0))?);
            }
        }
        for (key, table, sql) in [
            ("paused_migrations","snapshot_migrations","SELECT count(*) FROM snapshot_migrations WHERE state IN ('paused','prepared')"),
            ("pending_snapshot_runs","snapshot_runs","SELECT count(*) FROM snapshot_runs WHERE phase IN ('claimed','prepared','sealed','captured','finished')"),
            ("retained_snapshot_runs","snapshot_runs","SELECT count(*) FROM snapshot_runs WHERE phase='retained'"),
            ("pending_compositions","snapshot_compositions","SELECT count(*) FROM snapshot_compositions WHERE state IN ('queued','building','conflict','failed')"),
            ("conflict_orders","snapshot_resolutions","SELECT count(*) FROM snapshot_resolutions"),
            ("version_receipts","snapshot_versions","SELECT count(*) FROM snapshot_versions"),
            ("run_environments","run_environments","SELECT count(*) FROM run_environments"),
            ("secretary_snapshot_goals","secretary_snapshot_goals","SELECT count(*) FROM secretary_snapshot_goals"),
            ("secretary_followups","secretary_followups","SELECT count(*) FROM secretary_followups"),
            ("model_profiles","model_profiles","SELECT count(DISTINCT id) FROM model_profiles"),
            ("model_receipts","model_receipts","SELECT count(*) FROM model_receipts"),
            ("role_preferences","role_preferences","SELECT count(*) FROM role_preferences"),
            ("meeting_policy","meeting_policy","SELECT count(*) FROM meeting_policy"),
            ("requirement_meetings","requirement_meetings","SELECT count(*) FROM requirement_meetings"),
            ("person_signatures", "person_signatures", "SELECT count(*) FROM person_signatures"),
            ("staffing_delegations","staffing_delegations","SELECT count(*) FROM staffing_delegations"),
            ("secretary_drafts","secretary_drafts","SELECT count(*) FROM secretary_drafts"),
            ("secretary_deferred_drafts","secretary_deferred_drafts","SELECT count(*) FROM secretary_deferred_drafts"),
            ("secretary_draft_receipts","secretary_draft_receipts","SELECT count(*) FROM secretary_draft_receipts"),
            ("work_groups","work_groups","SELECT count(*) FROM work_groups"),
            ("work_group_members","work_group_members","SELECT count(*) FROM work_group_members"),
            ("work_group_orders","work_group_orders","SELECT count(*) FROM work_group_orders"),
            ("plan_deliveries","plan_deliveries","SELECT count(*) FROM plan_deliveries"),
            ("direct_envelopes","direct_envelopes","SELECT count(*) FROM direct_envelopes"),
            ("direct_parties","direct_parties","SELECT count(*) FROM direct_parties"),
            ("direct_receipts","direct_receipts","SELECT count(*) FROM direct_receipts"),
            ("direct_permissions","direct_permissions","SELECT count(*) FROM direct_permissions"),
            ("direct_turns","direct_turns","SELECT count(*) FROM direct_turns"),
            ("direct_reply_scopes","direct_reply_scopes","SELECT count(*) FROM direct_reply_scopes"),
            ("work_interactions","work_interactions","SELECT count(*) FROM work_interactions"),
            ("work_captures","work_captures","SELECT count(*) FROM work_captures"),
            ("briefing_settings","briefing_settings","SELECT count(*) FROM briefing_settings"),
            ("briefing_sources","briefing_sources","SELECT count(*) FROM briefing_sources"),
            ("presence_sessions","presence_sessions","SELECT count(*) FROM presence_sessions"),
            ("presence_state","presence_state","SELECT count(*) FROM presence_state"),
            ("briefings","briefings","SELECT count(*) FROM briefings"),
            ("briefing_entries","briefing_entries","SELECT count(*) FROM briefing_entries"),
            ("chat_profiles","chat_profiles","SELECT count(*) FROM chat_profiles"),
            ("chat_requests","chat_requests","SELECT count(*) FROM chat_requests"),
            ("chat_calls","chat_calls","SELECT count(*) FROM chat_calls"),
            ("chat_sessions","chat_sessions","SELECT count(*) FROM chat_sessions"),
            ("chat_plan_steps","chat_plan_steps","SELECT count(*) FROM chat_plan_steps"),
            ("chat_inquiries","chat_inquiries","SELECT count(*) FROM chat_inquiries"),
            ("chat_budgets","chat_budgets","SELECT count(*) FROM chat_budgets"),
            ("chat_open_matters","chat_open_matters","SELECT count(*) FROM chat_open_matters"),
            ("chat_progress_facts","chat_progress_facts","SELECT count(*) FROM chat_progress_facts"),
            ("personal_turns","personal_turns","SELECT count(*) FROM personal_turns"),
            ("manager_reviews","manager_reviews","SELECT count(*) FROM manager_reviews"),
            ("work_group_receipts","work_group_receipts","SELECT count(*) FROM work_group_receipts"),
            ("resident_sub_preferences","resident_sub_preferences","SELECT count(*) FROM resident_sub_preferences"),
            ("staffing_decisions","staffing_decisions","SELECT count(*) FROM staffing_decisions"),
            ("goal_grants","goal_grants","SELECT count(*) FROM goal_grants"),
            ("staffing_needs","staffing_needs","SELECT count(*) FROM staffing_needs"),
            ("staffing_steps", "staffing_steps", "SELECT count(*) FROM staffing_steps"),
            ("intake_drafts","intake_drafts","SELECT count(*) FROM intake_drafts"),
            ("intake_receipts","intake_receipts","SELECT count(*) FROM intake_receipts"),
            ("person_receipts", "person_receipts", "SELECT count(*) FROM person_receipts"),
            ("meeting_runs","meeting_runs","SELECT count(*) FROM meeting_runs"),
            ("meeting_events","meeting_events","SELECT count(*) FROM meeting_events"),
            ("meeting_receipts","meeting_receipts","SELECT count(*) FROM meeting_receipts"),
            ("meeting_minutes","meeting_minutes","SELECT count(*) FROM meeting_minutes"),
            ("role_receipts","role_receipts","SELECT count(*) FROM role_receipts"),
            ("resident_restarts_pending","role_receipts","SELECT coalesce(sum(pending),0) FROM role_receipts"),
            ("delivery_plans","delivery_plans","SELECT count(*) FROM delivery_plans"),
            ("deliveries","delivery_orders","SELECT count(*) FROM delivery_orders"),
            ("deliveries_pending","delivery_orders","SELECT count(*) FROM delivery_orders WHERE state IN ('QUEUED','PREPARING','ISSUED','UNCERTAIN')"),
            ("delivery_receipts","delivery_orders","SELECT count(*) FROM delivery_orders WHERE state='SUCCEEDED'"),
            ("delivery_steps","delivery_steps","SELECT count(*) FROM delivery_steps"),
            ("delivery_publications","delivery_publications","SELECT count(*) FROM delivery_publications"),
            ("issue_deliveries","issue_deliveries","SELECT count(*) FROM issue_deliveries"),
            ("delivery_reviews","delivery_reviews","SELECT count(*) FROM delivery_reviews"),
            ("delivery_integrations","delivery_integrations","SELECT count(*) FROM delivery_integrations"),
            ("external_inputs","snapshots","SELECT count(*) FROM snapshots WHERE purpose='external'"),
            ("delivery_drift","delivery_orders","SELECT count(*) FROM delivery_orders WHERE state='DRIFTED'"),
            ("snapshot_projects","snapshot_projects","SELECT count(*) FROM snapshot_projects"),
            ("pending_baselines","snapshot_imports","SELECT count(*) FROM snapshot_imports WHERE state='pending'"),
            (
                "snapshots",
                "snapshot_operations",
                "SELECT count(*) FROM snapshot_operations WHERE state='available'",
            ),
            (
                "snapshot_attention",
                "snapshot_operations",
                "SELECT count(*) FROM snapshot_operations WHERE state IN ('writing','quarantined','collecting')",
            ),
            (
                "git_operations",
                "git_operations",
                "SELECT count(*) FROM git_operations",
            ),
            (
                "git_in_flight",
                "git_operations",
                "SELECT count(*) FROM git_operations WHERE state IN ('reserved','issued')",
            ),
            (
                "project_imports",
                "project_imports",
                "SELECT count(*) FROM project_imports",
            ),
            (
                "imports_in_flight",
                "project_imports",
                "SELECT count(*) FROM project_imports WHERE state!='created'",
            ),
        ] {
            let count = if has_table(db, table)? {
                db.query_row(sql, [], |r| r.get(0))?
            } else {
                0
            };
            counts.insert(key, count);
        }
        // Count original business receipts before and after migration.
        // The physical row counts (including migration-only records) are
        // independently bound by the backup inventory.
        for &table in database::dispatch::TABLES
            .iter()
            .chain(["dispatch_call_items"].iter())
            .chain(database::staffing::TABLES)
            .chain(database::assignments::TABLES)
            .chain(database::retries::TABLES)
            .chain(database::arrangements::TABLES)
            .chain(database::evidence::TABLES)
            .chain(database::joint_members::TABLES)
        {
            let count = if has_table(db, table)? {
                let filter = if matches!(table, "order_dispatch" | "project_pauses") {
                    " WHERE reason IS NULL OR reason NOT GLOB 'backfill:*'"
                } else {
                    ""
                };
                db.query_row(&format!("SELECT count(*) FROM {table}{filter}"), [], |r| {
                    r.get(0)
                })?
            } else {
                0
            };
            // A new clock always has one reserved row, including on empty mailboxes.
            counts.insert(
                table,
                if table == "personal_queue_clock" {
                    1
                } else {
                    count
                },
            );
        }
        // Count the same logical identities on both sides of the upgrade.
        // Every state database also owns one reserved secretary identity.
        if !counts.contains_key("person_profiles") {
            let agents = if has_table(db, "agents")? {
                db.query_row("SELECT count(*) FROM agents", [], |r| r.get::<_, i64>(0))?
            } else {
                0
            };
            counts.insert("person_profiles", agents + 1);
        }
        // Writer 14 stored the one external step inline in each local order.
        // Count those operations on both sides of the upgrade.
        if !has_table(db, "delivery_steps")? {
            counts.insert("delivery_steps", counts["deliveries"]);
        }
        Ok(counts)
    }

    fn require_write(&self, workspaces: bool) -> Result<()> {
        self.require_format()?;
        if self.maintenance.is_some() || !self.protected_roots.is_empty() {
            return Err("maintenance_active: inspect with mpa doctor --storage".into());
        }
        if workspaces {
            self.require_workspaces()?;
        }
        Ok(())
    }

    fn require_format(&self) -> Result<()> {
        if let Some(reason) = self.databases.iter().find_map(Database::write_blocker) {
            return Err(format!("unsupported_storage_format: {reason}").into());
        }
        Ok(())
    }

    fn require_workspaces(&self) -> Result<()> {
        if !self.workspace_errors.is_empty() {
            return Err(format!(
                "workspace_mismatch: verify --data-dir and restore the recorded hub at {}",
                self.workspace_errors[0].display()
            )
            .into());
        }
        Ok(())
    }
}

/// Two state directories may resolve to the same managed workspaces. The
/// daemon shares this handle between preflight and its first project creation.
/// State-only channel servers never need to create a workspace directory.
#[derive(Clone, Default)]
pub(crate) struct WorkspaceLease(Arc<Mutex<Option<StorageLease>>>);

impl WorkspaceLease {
    pub(crate) fn claim(&self, data: &Path, create: bool) -> Result<()> {
        let path = data.join("workspaces");
        let mut held = self.0.lock().map_err(|_| "workspace lock poisoned")?;
        if let Some(current) = held.as_ref() {
            let saved = current.metadata()?;
            let actual = fs::symlink_metadata(&path)?;
            if !actual.is_dir() || saved.dev() != actual.dev() || saved.ino() != actual.ino() {
                return Err("workspace_directory_changed".into());
            }
            return Ok(());
        }
        if !directory(&path)? {
            if !create {
                return Ok(());
            }
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&path)?;
        }
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&path)?;
        let guard = StorageLease::acquire(dir, &path)?;
        if create {
            maintenance::ensure_unmarked(&path)?;
        }
        *held = Some(guard);
        Ok(())
    }
}

/// Hold the directory lock throughout startup and operation. The additional
/// channel.lock interoperates with pre-M17 daemons on an existing state tree.
pub struct StorageGuard {
    pub(crate) workspaces: WorkspaceLease,
    _channel: Option<StorageLease>,
    memory_lock: Option<StorageLease>,
    report: Report,
    // Drop the state lease last. It also signals that readers may now
    // acquire the channel and both data leases.
    _state: StorageLease,
}

impl StorageGuard {
    pub(crate) fn managed_paths(&self) -> ManagedPaths {
        ManagedPaths {
            data_root: self.report.data.clone(),
        }
    }

    pub fn start(
        state: &Path,
        data: Option<&Path>,
        memory: Option<&Path>,
        workspaces: bool,
    ) -> Result<Self> {
        ensure_private_dir(state)?;
        let mut guard = Self::acquire(state, data, memory, false, workspaces)?;
        guard.report.require_write(workspaces)?;
        if guard.memory_lock.is_none() {
            guard.memory_lock = Some(lock_memory(&guard.report.memory)?);
        }
        Ok(guard)
    }

    pub(crate) fn take_memory_lock(&mut self, path: &Path) -> Result<StorageLease> {
        if resolve(path)? != self.report.memory {
            return Err("memory directory changed during preflight".into());
        }
        self.memory_lock
            .take()
            .ok_or_else(|| "missing memory lock".into())
    }

    fn acquire(
        state: &Path,
        data: Option<&Path>,
        memory: Option<&Path>,
        offline: bool,
        manage_workspaces: bool,
    ) -> Result<Self> {
        let state_lock = lock(Self::state_file(state)?, state)?;
        Self::acquire_locked(state_lock, state, data, memory, offline, manage_workspaces)
    }

    fn state_file(state: &Path) -> Result<File> {
        let meta = fs::symlink_metadata(state)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(
                "state directory must be owned by the current user and private (chmod 700)".into(),
            );
        }
        Ok(OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(state)?)
    }

    fn acquire_locked(
        state_lock: File,
        state: &Path,
        data: Option<&Path>,
        memory: Option<&Path>,
        offline: bool,
        manage_workspaces: bool,
    ) -> Result<Self> {
        let state_lock = StorageLease(state_lock);
        let channel = state.join("channel.lock");
        let legacy = if database::regular_file(&channel)? || !offline {
            let file = OpenOptions::new()
                .read(true)
                .write(!offline)
                .create(!offline)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&channel)?;
            Some(StorageLease::acquire(file, &channel)?)
        } else {
            None
        };
        let config = MemoryConfig::load_or_default(state)?;
        let memory_path = config.resolve_data_dir(memory).0;
        let memory_lock = if directory(&memory_path)? {
            let meta = fs::metadata(&memory_path)?;
            if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
                return Err(
                    "memory directory must be owned by the current user and private (chmod 700)"
                        .into(),
                );
            }
            Some(StorageLease::acquire(
                File::open(&memory_path)?,
                &memory_path,
            )?)
        } else {
            None
        };
        let mut report = Report {
            state: state.canonicalize()?,
            data: resolve(&ManagedPaths::resolve(state, data).data_root)?,
            memory: resolve(&memory_path)?,
            counts: BTreeMap::new(),
            databases: vec![],
            workspace_errors: vec![],
            missing: vec![],
            writable: false,
            maintenance: None,
            dispatch_inventory: Vec::new(),
            protected_roots: Vec::new(),
            restored_host_mode_off: None,
        };
        let mailbox = report.state.join("mailbox.sqlite3");
        let workspaces = WorkspaceLease::default();
        if offline {
            workspaces.claim(&report.data, false)?;
            for path in [
                &mailbox,
                &report.data.join("workspaces"),
                &report.memory.join("shared").join(SHARED_KB_DB_FILE),
            ] {
                if !path.try_exists()? {
                    report.missing.push(path.clone());
                }
            }
        }
        inspect(&mailbox, |db| {
            if manage_workspaces && !offline {
                let active = has_table(db, "projects")?
                    && db.query_row("SELECT EXISTS(SELECT 1 FROM projects)", [], |row| {
                        row.get::<_, bool>(0)
                    })?;
                let importing = has_table(db, "project_imports")?
                    && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM project_imports WHERE state!='created')",
                        [],
                        |row| row.get::<_, bool>(0),
                    )?;
                let baseline = has_table(db, "snapshot_imports")?
                    && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM snapshot_imports WHERE state='pending')",
                        [],
                        |r| r.get::<_, bool>(0),
                    )?;
                if active || importing || baseline {
                    workspaces.claim(&report.data, false)?;
                }
            }
            report.mailbox(db, offline)
        })?;
        report.protected_roots = maintenance::Roots::from(&report).protected()?;
        report.databases.extend(inspect_memory(&report.memory)?);
        report.writable = report.require_write(true).is_ok();
        Ok(Self {
            _state: state_lock,
            workspaces,
            _channel: legacy,
            memory_lock,
            report,
        })
    }

    pub fn offline(
        state: &Path,
        data: Option<&Path>,
        memory: Option<&Path>,
        migrate: bool,
    ) -> Result<Report> {
        let guard = Self::acquire(state, data, memory, true, true)?;
        let mut report = guard.report;
        if migrate {
            report.require_write(true)?;
            for db in &mut report.databases {
                if db.current() {
                    continue;
                }
                match db.kind {
                    Kind::Mailbox => {
                        Store::migrate_offline(&db.path)?;
                    }
                    Kind::Knowledge => {
                        SharedKbStore::open(&db.path)?;
                    }
                    Kind::Memory => {
                        let dir = db.path.parent().ok_or("missing memory parent")?;
                        let id = dir
                            .file_name()
                            .and_then(|s| s.to_str())
                            .ok_or("invalid memory owner")?;
                        AgentMemoryStore::open(id.to_owned(), dir.to_owned())?;
                    }
                }
                *db = inspect(&db.path, |c| Ok(Database::inspect(c, &db.path, db.kind)?))?
                    .ok_or("missing database after migration")?;
            }
            let mailbox = report.state.join("mailbox.sqlite3");
            if let Some(after) = inspect(&mailbox, Report::counts)? {
                if report.counts.iter().any(|(k, v)| after.get(k) != Some(v)) {
                    return Err("storage_migration_count_mismatch".into());
                }
                report.counts = after;
                report.dispatch_inventory = inspect(&mailbox, |db| {
                    Ok(Store::dispatch_inventory(db, &report.state)?)
                })?
                .ok_or("missing mailbox after migration")?;
            }
        }
        Ok(report)
    }
}
