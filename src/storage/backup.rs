//! Offline backup only. A package has no daemon-readable tree. The manifest
//! authenticates the order, size and content of each file when checked against
//! an independently retained digest. Restores consume the same verified stream.
use super::{maintenance::Roots, *};
use crate::memory::store::now_ms;
use rustix::fs as at;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;

pub(super) mod files;
pub(super) mod inventory;
use files::{Entry, Node, Root};
use inventory::Facts;

const VERSION: u32 = 1;
const MAX_MANIFEST: u64 = 256 << 20;
const FILES: [&str; 3] = ["manifest.json", "payload", "SHA256"];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub(super) version: u32,
    pub(super) created_ms: i64,
    pub(super) source: Value,
    pub(super) facts: Facts,
    pub(super) entries: Vec<Entry>,
    pub(super) bytes: u64,
}

impl Manifest {
    fn report(&self, digest: &str) -> Result<Value> {
        let mut report = serde_json::to_value(&self.facts)?;
        report["version"] = json!(self.version);
        report["created_ms"] = json!(self.created_ms);
        report["source"] = self.source.clone();
        report["entries"] = json!(self.entries.len());
        report["bytes"] = json!(self.bytes);
        report["sha256"] = json!(digest);
        report["verified"] = json!(true);
        Ok(report)
    }
}

pub(super) fn new_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?)
}

pub(super) fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = new_file(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn private_file(dir: &File, name: &str, limit: u64) -> Result<File> {
    let file = File::from(at::openat(
        dir,
        name,
        at::OFlags::RDONLY | at::OFlags::NOFOLLOW | at::OFlags::CLOEXEC | at::OFlags::NONBLOCK,
        at::Mode::empty(),
    )?);
    let m = file.metadata()?;
    if !m.is_file()
        || m.mode() & 0o077 != 0
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 1
        || m.len() > limit
    {
        return Err(format!("unsafe_backup_file: {name}").into());
    }
    Ok(file)
}

pub(super) fn destination(dest: &Path, avoid: &[&Path]) -> Result<PathBuf> {
    let dest = std::path::absolute(dest)?;
    let name = dest.file_name().ok_or("invalid_backup_destination")?;
    let parent = dest
        .parent()
        .ok_or("invalid_backup_destination")?
        .canonicalize()?;
    let path = parent.join(name);
    if avoid
        .iter()
        .any(|root| path.starts_with(root) || root.starts_with(&path))
    {
        return Err("backup_overlap: choose a separate destination".into());
    }
    Ok(path)
}

pub(super) fn new_destination(dest: &Path, avoid: &[&Path]) -> Result<PathBuf> {
    let path = destination(dest, avoid)?;
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(path),
        Ok(_) => Err("backup_exists".into()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn publish(stage: &Path, dest: &Path) -> Result<()> {
    File::open(stage)?.sync_all()?;
    at::renameat_with(at::CWD, stage, at::CWD, dest, at::RenameFlags::NOREPLACE)?;
    File::open(dest.parent().ok_or("missing_destination_parent")?)?.sync_all()?;
    Ok(())
}

impl StorageGuard {
    fn backup_roots(&self) -> Result<Roots> {
        let roots = Roots::from(&self.report);
        if let Some(p) = &self.report.maintenance {
            p.require_paused(&roots)?;
            self.report.require_format()?;
            self.report.require_workspaces()?;
        } else {
            // A stopped legacy source can be archived before any migration.
            // Its package does not establish a live handover.
            self.report.require_write(true)?;
        }
        for missing in &self.report.missing {
            if missing != &roots.data.join("workspaces")
                || self.report.counts.get("projects").is_some_and(|c| *c > 0)
            {
                return Err(format!("backup_missing: {}", missing.display()).into());
            }
        }
        Ok(roots)
    }

    pub fn backup(
        state: &Path,
        data: Option<&Path>,
        memory: Option<&Path>,
        dest: &Path,
    ) -> Result<Value> {
        let guard = Self::acquire(state, data, memory, true, true)?;
        let roots = guard.backup_roots()?;
        let dest = new_destination(dest, &[&roots.state, &roots.data, &roots.memory])?;
        let mut facts = inventory::collect(&guard.report, &roots)?;
        let stage = tempfile::Builder::new()
            .prefix(".mpa-backup-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(dest.parent().unwrap())?;
        let path = stage.path();
        let mut output = io::BufWriter::new(new_file(&path.join("payload"))?);
        let entries = files::capture(&roots, &mut output, &mut facts)?;
        facts.check_refs(&entries)?;
        output.flush()?;
        let file = output.into_inner()?;
        file.sync_all()?;
        let bytes = file.metadata()?.len();
        drop(file);
        // The leases exclude other MPA writers. Detect non-cooperating
        // editors and incomplete copies before publishing this directory.
        let mut check = inventory::collect(&guard.report, &roots)?;
        if entries != files::capture(&roots, &mut io::sink(), &mut check)? || facts != check {
            return Err("backup_source_changed".into());
        }
        let manifest = Manifest {
            version: VERSION,
            created_ms: now_ms(),
            source: serde_json::to_value(&guard.report)?,
            facts,
            entries,
            bytes,
        };
        let serialized = serde_json::to_vec(&manifest)?;
        if serialized.len() as u64 > MAX_MANIFEST {
            return Err("backup_manifest_too_large".into());
        }
        let digest = hex::encode(Sha256::digest(&serialized));
        write_private(&path.join("manifest.json"), &serialized)?;
        write_private(&path.join("SHA256"), digest.as_bytes())?;
        drop(manifest);
        drop(serialized);
        let report = verify(path, Some(&digest))?;
        publish(path, &dest)?;
        Ok(report)
    }
}

pub(super) struct Package {
    pub(super) manifest: Manifest,
    pub(super) digest: String,
    pub(super) payload: File,
}

impl Package {
    pub(super) fn open(path: &Path, expected: Option<&str>) -> Result<Self> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let meta = dir.metadata()?;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err("unsafe_backup_directory".into());
        }
        for item in at::Dir::read_from(&dir)? {
            let item = item?;
            if !matches!(item.file_name().to_bytes(), b"." | b"..")
                && !FILES.contains(&item.file_name().to_str()?)
            {
                return Err("unexpected_backup_file".into());
            }
        }
        let mut digest = String::new();
        private_file(&dir, "SHA256", 64)?.read_to_string(&mut digest)?;
        let mut bytes = vec![];
        private_file(&dir, "manifest.json", MAX_MANIFEST)?
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST
            || digest != hex::encode(Sha256::digest(&bytes))
            || expected.is_some_and(|value| value != digest)
        {
            return Err("backup_digest_mismatch".into());
        }
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        if manifest.version != VERSION {
            return Err("unsupported_backup_version".into());
        }
        files::validate(&manifest.entries)?;
        manifest.facts.check_refs(&manifest.entries)?;
        let payload = private_file(&dir, "payload", u64::MAX)?;
        if payload.metadata()?.len() != manifest.bytes {
            return Err("backup_truncated_or_extended".into());
        }
        Ok(Self {
            manifest,
            digest,
            payload,
        })
    }

    pub(super) fn check(&mut self) -> Result<()> {
        let mut payload = io::BufReader::new(&mut self.payload);
        for entry in &self.manifest.entries {
            if let Node::File { size, sha256 } = &entry.node {
                files::unpack(&mut payload, &mut io::sink(), *size, sha256, &entry.path)?;
            }
        }
        if payload.read(&mut [0u8; 1])? != 0 {
            return Err("backup_trailing_bytes".into());
        }
        Ok(())
    }
}

pub fn verify(path: &Path, expected: Option<&str>) -> Result<Value> {
    let mut package = Package::open(path, expected)?;
    package.check()?;
    package.manifest.report(&package.digest)
}
