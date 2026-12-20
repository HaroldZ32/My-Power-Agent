//! Drain through the mailbox actor, then hold a persistent fence while offline.
//! Normal signals still cancel work. Only a fully joined drain can mark a pause complete.
use super::*;
use crate::memory::store::now_ms;
use crate::store::{self, mint_random_hex};
use rusqlite::OpenFlags;
use serde::Deserialize;
use std::io::Write;

const MARKER: &str = ".mpa-maintenance";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Roots {
    pub(crate) state: PathBuf,
    pub(crate) data: PathBuf,
    pub(crate) memory: PathBuf,
}

impl From<&Report> for Roots {
    fn from(r: &Report) -> Self {
        Self {
            state: r.state.clone(),
            data: r.data.clone(),
            memory: r.memory.clone(),
        }
    }
}

impl Roots {
    pub fn resolve(state: &Path, data: Option<&Path>, memory: Option<&Path>) -> Result<Self> {
        let config = MemoryConfig::load_or_default(state)?;
        Ok(Self {
            state: state.canonicalize()?,
            data: resolve(&ManagedPaths::resolve(state, data).data_root)?,
            memory: resolve(&config.resolve_data_dir(memory).0)?,
        })
    }

    pub(super) fn directories(&self) -> [PathBuf; 3] {
        [
            self.state.clone(),
            self.data.join("workspaces"),
            self.memory.clone(),
        ]
    }

    pub fn pause_id(&self) -> Result<Option<String>> {
        let path = self.state.join(MARKER);
        if !database::regular_file(&path)? {
            return Ok(None);
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let mut bytes = [0; 32];
        std::io::Read::read_exact(&mut file, &mut bytes)?;
        if !bytes.iter().all(u8::is_ascii_hexdigit) {
            return Err("maintenance_invalid_id".into());
        }
        Ok(Some(String::from_utf8(bytes.to_vec())?))
    }

    pub(super) fn protected(&self) -> Result<Vec<PathBuf>> {
        let mut paths = vec![];
        for dir in self.directories() {
            if directory(&dir)? && database::regular_file(&dir.join(MARKER))? {
                paths.push(dir);
            }
        }
        Ok(paths)
    }
}

pub(crate) fn ensure_unmarked(path: &Path) -> Result<()> {
    if database::regular_file(&path.join(MARKER))? {
        return Err(format!("maintenance_active: {}", path.display()).into());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Policy {
    uid: Option<String>,
    status: String,
    enabled: bool,
    automatic: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pause {
    #[serde(skip)]
    pub(crate) upgrade: bool,
    pub(crate) id: String,
    pub(super) phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) transfer_key: Option<String>,
    #[serde(flatten)]
    roots: Roots,
    started_ms: i64,
    stopped_ms: Option<i64>,
    pub(super) host_mode_off: bool,
    memory_scheduler: bool,
    projects: BTreeMap<String, Policy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at_stop: Option<BTreeMap<String, Policy>>,
}

impl Report {
    #[cfg(target_os = "linux")]
    pub(crate) fn paused_host_mode_off(&self) -> bool {
        self.maintenance.as_ref().is_none_or(|p| p.host_mode_off)
    }
}

impl Pause {
    pub(super) fn require_paused(&self, roots: &Roots) -> Result<()> {
        if self.phase != "paused" || self.stopped_ms.is_none() {
            return Err("maintenance_incomplete: inspect with mpa doctor --storage".into());
        }
        self.check(roots, false)
    }
    pub(crate) fn new(roots: Roots, memory_scheduler: bool) -> store::Result<Self> {
        Ok(Self {
            upgrade: false,
            id: mint_random_hex(16)?,
            phase: "draining".into(),
            transfer_key: None,
            roots,
            started_ms: now_ms(),
            stopped_ms: None,
            host_mode_off: crate::orchestrator::is_host_mode_off_env(),
            memory_scheduler,
            projects: BTreeMap::new(),
            at_stop: None,
        })
    }

    pub(crate) fn protect(&self) -> Result<()> {
        Self::protect_at(&self.roots, &self.id)
    }

    pub(super) fn protect_at(roots: &Roots, id: &str) -> Result<()> {
        for dir in roots.directories() {
            let mut file = tempfile::NamedTempFile::new_in(&dir)?;
            file.write_all(id.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist_noclobber(dir.join(MARKER))?;
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    }

    pub(super) fn check(&self, roots: &Roots, allow_partial: bool) -> Result<()> {
        if &self.roots != roots {
            return Err("maintenance_root_mismatch".into());
        }
        for dir in roots.directories() {
            let marker = dir.join(MARKER);
            if !directory(&dir)? {
                return Err("maintenance_root_missing".into());
            }
            if !database::regular_file(&marker)? {
                if allow_partial {
                    continue;
                }
                return Err(format!("maintenance_marker_missing: {}", dir.display()).into());
            }
            let meta = marker.symlink_metadata()?;
            if meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o077 != 0
                || meta.len() != 32
                || fs::read(&marker)? != self.id.as_bytes()
            {
                return Err(format!("maintenance_marker_mismatch: {}", dir.display()).into());
            }
        }
        Ok(())
    }
}

pub(crate) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if has_table(db, "maintenance")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE maintenance(
        id TEXT PRIMARY KEY,phase TEXT NOT NULL,body TEXT NOT NULL,released_ms INTEGER);
        CREATE UNIQUE INDEX active_maintenance ON maintenance((1)) WHERE phase!='released';",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::MAINTENANCE_WRITER],
    )?;
    tx.commit()
}

pub(crate) fn blocked(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM maintenance WHERE phase!='released')",
        [],
        |r| r.get(0),
    )
}

pub(super) fn active(db: &Connection) -> Result<Option<Pause>> {
    let mut stmt = db.prepare("SELECT id,phase,body FROM maintenance WHERE phase!='released'")?;
    let mut rows = stmt.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut p: Pause = serde_json::from_str(&row.get::<_, String>(2)?)?;
    if p.id != row.get::<_, String>(0)?
        || p.id.len() != 32
        || !p.id.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err("maintenance_invalid_id".into());
    }
    p.phase = row.get(1)?;
    if rows.next()?.is_some() {
        return Err("maintenance_duplicate".into());
    }
    Ok(Some(p))
}

fn policies(db: &Connection) -> rusqlite::Result<BTreeMap<String, Policy>> {
    let mut stmt = db.prepare(
        "SELECT p.name,i.uid,p.status,
        coalesce(json_extract(b.body,'$.enabled'),0),coalesce(json_extract(b.body,'$.automatic'),0)
        FROM projects p LEFT JOIN project_instances i ON i.project=p.name
        LEFT JOIN work_boards b ON b.project=p.name WHERE p.status!='deleted'",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            Policy {
                uid: r.get(1)?,
                status: r.get(2)?,
                enabled: r.get(3)?,
                automatic: r.get(4)?,
            },
        ))
    })?;
    rows.collect()
}

// Serialized with WorkCommand::Next, including compositions and deliveries.
pub(crate) fn begin(db: &mut Connection, mut pause: Pause) -> store::Result<()> {
    let tx = db.transaction()?;
    if blocked(&tx)? {
        return store::conflict("maintenance_active");
    }
    // Check process-bound work in the same transaction as the claim fence.
    // Claimed work_runs continue through the regular drain path.
    if pause.upgrade
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM exec_jobs WHERE status='running')
             OR EXISTS(SELECT 1 FROM subagents WHERE status IN ('queued','running'))
             OR EXISTS(SELECT 1 FROM agents WHERE pid IS NOT NULL OR subagent_pid IS NOT NULL)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return store::conflict("upgrade_busy: retry after resident sessions and jobs finish");
    }
    pause.projects = policies(&tx)?;
    let body = serde_json::to_string(&pause)
        .map_err(|_| store::Error::Request("maintenance_invalid_path".into()))?;
    tx.execute(
        "INSERT INTO maintenance(id,phase,body) VALUES(?1,'draining',?2)",
        [pause.id, body],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn mailbox(roots: &Roots) -> Result<Connection> {
    let db = Connection::open_with_flags(
        roots.state.join("mailbox.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    database::before_write(&db, Kind::Mailbox)?;
    db.pragma_update(None, "synchronous", "FULL")?;
    Ok(db)
}

impl StorageGuard {
    /// Called after the mailbox worker has exited, still holding all leases.
    pub fn finish_pause(&self, current_memory: &Path) -> Result<()> {
        let mut roots = Roots::from(&self.report);
        roots.memory = resolve(current_memory)?;
        let mut db = mailbox(&roots)?;
        let tx = db.transaction()?;
        let mut p = active(&tx)?.ok_or("maintenance_missing")?;
        if p.phase != "draining" {
            return Err("maintenance_not_draining".into());
        }
        p.check(&roots, false)?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_runs WHERE ended_ms IS NULL)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Err("maintenance_unfinished_runs".into());
        }
        let current = policies(&tx)?;
        if current != p.projects {
            p.at_stop = Some(current);
        }
        p.transfer_key = Some(restore::handover::source_key(&roots, &p.id)?);
        p.stopped_ms = Some(now_ms());
        p.phase = "paused".into();
        tx.execute(
            "UPDATE maintenance SET phase='paused',body=? WHERE id=?",
            [serde_json::to_string(&p)?, p.id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub async fn wait_paused(roots: &Roots, id: &str) -> Result<Report> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(65 * 60);
        let mut delay = std::time::Duration::from_millis(25);
        loop {
            if let Some(report) = Self::try_paused(roots, id)? {
                return Ok(report);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("maintenance_timeout: inspect with mpa doctor --storage".into());
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(std::time::Duration::from_millis(500));
        }
    }

    pub fn try_paused(roots: &Roots, id: &str) -> Result<Option<Report>> {
        let state = Self::state_file(&roots.state)?;
        match state.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let guard = Self::acquire_locked(
            state,
            &roots.state,
            Some(&roots.data),
            Some(&roots.memory),
            true,
            true,
        )?;
        let p = guard
            .report
            .maintenance
            .as_ref()
            .ok_or("maintenance_missing")?;
        if id != p.id {
            return Err("maintenance_id_mismatch".into());
        }
        p.require_paused(roots)?;
        Ok(Some(guard.report))
    }

    /// Release no earlier than the last marker removal. Interrupted releases
    /// are retryable using the same ID. Never recover runs or change policy here.
    pub fn resume(roots: &Roots, id: &str, abort: bool) -> Result<Report> {
        let mut guard = Self::acquire(
            &roots.state,
            Some(&roots.data),
            Some(&roots.memory),
            true,
            true,
        )?;
        let p = guard
            .report
            .maintenance
            .as_ref()
            .ok_or("maintenance_missing")?;
        if p.id != id {
            return Err("maintenance_id_mismatch".into());
        }
        let expected = if abort { "draining" } else { "paused" };
        let releasing = if abort { "aborting" } else { "releasing" };
        if p.phase != expected && p.phase != releasing {
            return Err("maintenance_phase_mismatch".into());
        }
        p.check(roots, abort || p.phase == releasing)?;
        let db = mailbox(roots)?;
        if db.execute(
            "UPDATE maintenance SET phase=? WHERE id=? AND phase=?",
            [releasing, id, p.phase.as_str()],
        )? != 1
        {
            return Err("maintenance_changed".into());
        }
        restore::handover::forget_source_key(roots, id)?;
        remove_markers(roots)?;
        if db.execute(
            "UPDATE maintenance SET phase='released',released_ms=? WHERE id=? AND phase=?",
            rusqlite::params![now_ms(), id, releasing],
        )? != 1
        {
            return Err("maintenance_changed".into());
        }
        guard.report.maintenance = None;
        guard.report.protected_roots.clear();
        guard.report.writable = guard.report.require_write(true).is_ok();
        Ok(guard.report)
    }
}

// A restored copy has its own permanent fence until a separate handover.
// Never make a source pause ID or an ordinary resume valid on the target.
impl Pause {
    pub(super) fn isolate(db: &Connection, source: &Roots, target: &Roots, id: &str) -> Result<()> {
        let mut p = if let Some(p) = active(db)? {
            if p.phase != "paused"
                || p.stopped_ms.is_none()
                || &p.roots != source
                || p.at_stop.as_ref().unwrap_or(&p.projects) != &policies(db)?
            {
                return Err("restore_pause_mismatch".into());
            }
            db.execute(
                "UPDATE maintenance SET phase='released',released_ms=? WHERE id=?",
                rusqlite::params![now_ms(), p.id],
            )?;
            p
        } else {
            let mut p = Self::new(target.clone(), false)?;
            p.host_mode_off = true;
            p.projects = policies(db)?;
            p.stopped_ms = Some(now_ms());
            p
        };
        p.id = id.to_owned();
        p.phase = "isolated".into();
        p.roots = target.clone();
        db.execute(
            "INSERT INTO maintenance(id,phase,body) VALUES(?,'isolated',?)",
            rusqlite::params![id, serde_json::to_string(&p)?],
        )?;
        Ok(())
    }

    pub(super) fn require_isolated(&self, roots: &Roots, id: &str) -> Result<()> {
        if self.id != id || self.phase != "isolated" {
            return Err("restore_not_isolated".into());
        }
        self.check(roots, false)
    }
}

pub(super) fn remove_markers(roots: &Roots) -> Result<()> {
    for dir in roots.directories().into_iter().rev() {
        let marker = dir.join(MARKER);
        if database::regular_file(&marker)? {
            fs::remove_file(marker)?;
        }
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}
