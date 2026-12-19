//! Restore only to an isolated copy. A journal checkpoint follows each durable
//! database. Neither an interrupted migration nor a successful audit grants the
//! new instance permission to serve requests or contact external providers.
use super::{
    backup::{
        self,
        files::{self, Entry, Node, Root},
        inventory::{self, Facts},
        Manifest, Package,
    },
    maintenance::{Pause, Roots},
    *,
};
use crate::{memory::store::now_ms, store::mint_random_hex};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;

mod copy;
pub mod handover;
mod migration;
mod verify;

const JOURNAL: &str = "restore.json";
const MAX_JOURNAL: u64 = 256 << 20;

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Migrating,
    Verifying,
    Isolated,
    Activating,
    Active,
    Abandoned,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    from: Database,
    to: Database,
    source_sha256: String,
    wal_sha256: Option<String>,
    records_sha256: String,
    bytes: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    version: u32,
    id: String,
    created_ms: i64,
    digest: String,
    phase: Phase,
    source: Roots,
    target: Roots,
    hub_aliases: BTreeMap<String, PathBuf>,
    steps: Vec<Step>,
    copy_sha256: Option<String>,
    audit: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activation: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    return_proof: Option<String>,
}

fn private_stage(parent: &Path, prefix: &str) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(prefix)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?)
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}

fn layout(dir: &Path) -> Roots {
    Roots {
        state: dir.join("state"),
        data: dir.join("data"),
        memory: dir.join("memory"),
    }
}

fn hash(value: &impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}

fn valid_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// The destination is owned by this restore only after the initial journal
// and empty step directory have been published together without replacement.
struct Session {
    dir: PathBuf,
    lease: File,
    record: Progress,
}

impl Session {
    fn open(dir: PathBuf) -> Result<Self> {
        let lease = lock(StorageGuard::state_file(&dir)?, &dir)?;
        let file = backup::private_file(&lease, JOURNAL, MAX_JOURNAL)
            .map_err(|_| "restore_journal_missing_or_unsafe")?;
        let record: Progress = serde_json::from_reader(io::BufReader::new(file))
            .map_err(|_| "restore_journal_invalid")?;
        if record.version != 1
            || !valid_hex(&record.id, 32)
            || !valid_hex(&record.digest, 64)
            || record.target != layout(&dir.join("copy"))
            || record.steps.iter().any(|s| !valid_hex(&s.sha256, 64))
        {
            return Err("restore_journal_mismatch".into());
        }
        Ok(Self { dir, lease, record })
    }

    fn start(dest: &Path, bundle: &Path, package: &Package) -> Result<Self> {
        let source: Roots = serde_json::from_value(package.manifest.source.clone())?;
        let dir =
            backup::destination(dest, &[&source.state, &source.data, &source.memory, bundle])?;
        let target = layout(&dir.join("copy"));
        if !directory(&dir)? {
            let stage =
                private_stage(dir.parent().ok_or("invalid_restore_path")?, ".mpa-restore-")?;
            let record = Progress {
                version: 1,
                id: mint_random_hex(16)?,
                created_ms: now_ms(),
                digest: package.digest.clone(),
                phase: Phase::Migrating,
                source: source.clone(),
                target,
                hub_aliases: BTreeMap::new(),
                steps: vec![],
                copy_sha256: None,
                audit: None,
                recipient: None,
                activation: None,
                return_proof: None,
            };
            private_dir(&stage.path().join("steps"))?;
            backup::write_private(&stage.path().join(JOURNAL), &serde_json::to_vec(&record)?)?;
            backup::publish(stage.path(), &dir)?;
        }
        let session = Self::open(dir)?;
        if session.record.digest != package.digest || session.record.source != source {
            return Err("restore_journal_mismatch".into());
        }
        Ok(session)
    }

    fn save(&self) -> Result<()> {
        let meta = self.lease.metadata()?;
        let now = self.dir.symlink_metadata()?;
        if !now.is_dir() || meta.dev() != now.dev() || meta.ino() != now.ino() {
            return Err("restore_directory_changed".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(tmp.as_file_mut(), &self.record)?;
        if tmp.as_file().metadata()?.len() > MAX_JOURNAL {
            return Err("restore_journal_too_large".into());
        }
        tmp.as_file().sync_all()?;
        tmp.persist(self.dir.join(JOURNAL))?;
        self.lease.sync_all()?;
        Ok(())
    }

    async fn run(&mut self, package: &mut Package) -> Result<Value> {
        match self.record.phase {
            Phase::Migrating | Phase::Verifying | Phase::Isolated => {}
            Phase::Abandoned => return Err("handover_abandoned".into()),
            _ => return Err("handover_started".into()),
        }
        let copy = self.dir.join("copy");
        if !directory(&copy)? {
            if self.record.phase == Phase::Isolated {
                return Err("restore_copy_missing".into());
            }
            self.migrate(package)?;
            self.assemble(package, &copy).await?;
        } else if self.record.phase == Phase::Migrating {
            return Err("restore_unexpected_copy".into());
        }
        let audit = self.verify(&package.manifest).await?;
        match self.record.phase {
            Phase::Verifying => {
                if audit["maintenance"]["transfer_key"].is_string()
                    && audit["source_pause"].is_string()
                {
                    self.record.recipient = Some(self.receiver(true)?);
                }
                self.record.audit = Some(audit);
                self.record.phase = Phase::Isolated;
                self.save()?;
            }
            Phase::Isolated if self.record.audit.as_ref() == Some(&audit) => {
                if self.record.recipient.is_some() {
                    self.receiver(false)?;
                }
            }
            _ => return Err("restore_audit_changed".into()),
        }
        Ok(serde_json::to_value(&self.record)?)
    }
}

/// Return the last committed checkpoint. Use restore to repeat the full audit.
pub fn status(dest: &Path) -> Result<Value> {
    let session = Session::open(backup::destination(dest, &[])?)?;
    Ok(serde_json::to_value(session.record)?)
}

pub async fn restore(bundle: &Path, dest: &Path, digest: &str) -> Result<Value> {
    let mut package = Package::open(bundle, Some(digest))?;
    package.check()?;
    verify::git_layout(&package.manifest)?;
    let mut session = Session::start(dest, &bundle.canonicalize()?, &package)?;
    session.run(&mut package).await
}
