//! Publish a previously identified empty directory with no replacement.
//! After a crash the target must be the exact directory we prepared.
use super::*;
use rustix::fs::{self as at, Mode, OFlags, RenameFlags};
use std::ffi::OsStr;
use std::fs::File;
use std::os::unix::fs::MetadataExt;

fn changed() -> ControlError {
    conflict("intake_directory_changed")
}

fn identify(parent: &File, name: &OsStr) -> Result<String> {
    let fd = File::from(
        at::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|_| changed())?,
    );
    let m = fd.metadata().map_err(|_| changed())?;
    if m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(changed());
    }
    for entry in at::Dir::read_from(&fd).map_err(|_| changed())? {
        let entry = entry.map_err(|_| changed())?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Err(changed());
        }
    }
    let born = m
        .created()
        .ok()
        .and_then(|v| v.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |v| v.as_nanos());
    Ok(format!("{}:{}:{}", m.dev(), m.ino(), born))
}

impl ControlPlaneHandle {
    pub(super) async fn publish_intake_directory(
        &self,
        work: &Value,
        r: &Value,
        path: &Path,
    ) -> Result<String> {
        if work["source"]["kind"] != "new" {
            return Err(conflict("intake_source_changed"));
        }
        let parent = parent_of(path)?;
        if parent.id != work["source"]["parent_identity"] {
            return Err(conflict("intake_parent_changed"));
        }
        self.check_snapshot_location(path).await?;
        let name = path.file_name().ok_or_else(changed)?;
        let dir = parent.directory();
        let pending = &work["pending"];
        let stage = format!(
            ".mpa-intake-{}",
            crate::store::sha256_hex(value(pending, "key")?)
        );
        let stage = OsStr::new(&stage);
        parent.still_here().map_err(conflict)?;
        let id = if let Some(id) = pending["directory_id"].as_str() {
            if identify(dir, name).is_ok_and(|actual| actual == id) {
                return Ok(id.to_owned());
            }
            id.to_owned()
        } else {
            // The random operation key was committed with the approval.
            // A crash before the next commit can leave this private stage.
            match at::mkdirat(dir, stage, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(_) => return Err(changed()),
            }
            let id = identify(dir, stage)?;
            dir.sync_all().map_err(|_| changed())?;
            self.secretary_store(
                json!({"action":"intake","input":r,"phase":"prepared","directory_id":id}),
            )
            .await?;
            id
        };
        parent.still_here().map_err(conflict)?;
        if identify(dir, stage)? != id {
            return Err(changed());
        }
        at::renameat_with(dir, stage, dir, name, RenameFlags::NOREPLACE).map_err(|_| changed())?;
        dir.sync_all().map_err(|_| changed())?;
        if identify(dir, name)? != id {
            return Err(changed());
        }
        parent.still_here().map_err(conflict)?;
        Ok(id)
    }
}
