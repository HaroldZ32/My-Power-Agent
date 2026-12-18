//! Descriptor-relative, exclusive publication in the approved parent.
//! A moved parent, edited staging file or unexpected existing name fails closed.
use super::{archive, Archive, Report};
use crate::snapshot::tree::{self, Entry};
use rustix::fs::{self as at, AtFlags, Mode, OFlags, RenameFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Error, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(super) fn destination(path: &str, method: &str) -> bool {
    let p = Path::new(path);
    p.is_absolute()
        && !path.chars().any(char::is_control)
        && path.len() <= 4096
        && !path.contains("//")
        && !path
            .split('/')
            .skip(1)
            .any(|n| matches!(n, "" | "." | "..") || tree::protected_ancestor(n))
        && p.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
            tree::safe_name(s)
                && !s.starts_with('.')
                && (method != "archive" || s.ends_with(".tar"))
        })
}

fn child(dir: &File, name: &str) -> io::Result<File> {
    Ok(File::from(at::openat(
        dir,
        name,
        OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY,
        Mode::empty(),
    )?))
}

fn parent<'a>(root: &File, name: &'a str) -> io::Result<(File, &'a str)> {
    let mut dir = root.try_clone()?;
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return Ok((dir, part));
        }
        dir = child(&dir, part)?;
    }
    Err(Error::other("invalid_delivery_destination"))
}

fn identity(file: &File) -> io::Result<String> {
    let metadata = file.metadata()?;
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

fn at_id(dir: &File, name: &str) -> io::Result<Option<String>> {
    match at::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => Ok(Some(format!("{}:{}", s.st_dev, s.st_ino))),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn create_file(dir: &File, name: &str) -> io::Result<File> {
    Ok(File::from(at::openat(
        dir,
        name,
        OFlags::CLOEXEC | OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    )?))
}

struct Target {
    dir: File,
    name: String,
    path: PathBuf,
}

impl Target {
    fn open(order: &Value, protected: &[PathBuf]) -> io::Result<Self> {
        let path = order["destination"]
            .as_str()
            .ok_or_else(|| Error::other("invalid_delivery_destination"))?;
        if !destination(path, order["method"].as_str().unwrap_or_default()) {
            return Err(Error::other("invalid_delivery_destination"));
        }
        let (dir, leaf) = parent(&File::open("/")?, &path[1..])?;
        let path = PathBuf::from(path);
        let canonical = path
            .parent()
            .ok_or_else(|| Error::other("delivery_parent"))?
            .canonicalize()?
            .join(leaf);
        if canonical != path
            || protected
                .iter()
                .any(|root| path.starts_with(root) || root.starts_with(&path))
            || path.ancestors().skip(1).any(|p| {
                p.join("HEAD").is_file() && p.join("objects").is_dir() && p.join("refs").is_dir()
            })
        {
            return Err(Error::other("protected_delivery_destination"));
        }
        Ok(Self {
            dir,
            name: leaf.into(),
            path,
        })
    }

    fn absent(&self) -> io::Result<()> {
        if at_id(&self.dir, &self.name)?.is_some() {
            return Err(Error::other("delivery_destination_exists"));
        }
        Ok(())
    }

    fn live(&self, plan: &Value) -> io::Result<()> {
        let path = self
            .path
            .to_str()
            .ok_or_else(|| Error::other("invalid_delivery_destination"))?;
        let (dir, _) = parent(&File::open("/")?, &path[1..])?;
        if identity(&dir)? != plan["parent"]
            || identity(&self.dir)? != plan["parent"]
            || path != plan["destination"]
        {
            return Err(Error::other("delivery_parent_changed"));
        }
        Ok(())
    }
}

fn private_key(bytes: &[u8]) -> bool {
    const BEGIN: &[u8] = b"-----BEGIN ";
    bytes.windows(BEGIN.len()).enumerate().any(|(i, w)| {
        if w != BEGIN {
            return false;
        }
        let suffix = &bytes[i + BEGIN.len()..];
        let kind = &suffix[..suffix.len().min(96)];
        let Some(end) = kind.windows(5).position(|w| w == b"-----") else {
            return false;
        };
        let header = &kind[..end];
        header.iter().all(|b| b.is_ascii_uppercase() || *b == b' ')
            && (header.ends_with(b"PRIVATE KEY") || header == b"PGP PRIVATE KEY BLOCK")
    })
}

pub(super) fn validate(source: &Archive) -> io::Result<()> {
    let mut checked = std::collections::HashSet::new();
    for (name, Entry(kind, digest)) in &source.tree {
        if name.chars().any(char::is_control)
            || (*kind == 'l' && digest.chars().any(char::is_control))
        {
            return Err(Error::other("invalid_export_name"));
        }
        if matches!(kind, 'f' | 'x') {
            if let Some(prefix) = name
                .strip_suffix("HEAD")
                .filter(|p| p.is_empty() || p.ends_with('/'))
            {
                if source.tree.contains_key(&format!("{prefix}objects"))
                    && source.tree.contains_key(&format!("{prefix}refs"))
                {
                    return Err(Error::other("delivery_repository"));
                }
            }
            if !checked.insert(digest) {
                continue;
            }
            let blob = &source.blobs[digest];
            for i in (0..blob.size).step_by(65536) {
                let bytes = blob.range(i, 65536 + 128)?;
                if private_key(&bytes) {
                    return Err(Error::other("private_key_in_source"));
                }
            }
        }
    }
    Ok(())
}

fn size(source: &Archive) -> u64 {
    source
        .tree
        .values()
        .filter(|e| matches!(e.0, 'x' | 'f'))
        .map(|e| source.blobs[&e.1].size)
        .sum()
}

pub(super) fn plan(order: &Value, source: &Archive, protected: &[PathBuf]) -> io::Result<Value> {
    let dest = Target::open(order, protected)?;
    dest.absent()?;
    let root = source.root()?;
    if root != order["source"]["root"] {
        return Err(Error::other("delivery_source_changed"));
    }
    validate(source)?;
    let (digest, bytes) = if order["method"] == "archive" {
        archive::write(source, io::sink())?
    } else {
        (root, size(source))
    };
    Ok(
        json!({"destination":dest.path,"method":order["method"],"parent":identity(&dest.dir)?,
        "baseline":"absent","digest":digest,"bytes":bytes,"entry_count":source.tree.len()}),
    )
}

fn read_digest(file: &File, bytes: u64) -> io::Result<String> {
    let m = file.metadata()?;
    if !m.is_file()
        || m.nlink() != 1
        || m.len() != bytes
        || m.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(Error::other("archive_identity_changed"));
    }
    let mut hash = Sha256::new();
    let mut stream = file.take(bytes + 1);
    if io::copy(&mut stream, &mut hash)? != bytes {
        return Err(Error::other("archive_length_changed"));
    }
    let after = file.metadata()?;
    if (m.ctime(), m.ctime_nsec()) != (after.ctime(), after.ctime_nsec()) {
        return Err(Error::other("archive_changed"));
    }
    Ok(hex::encode(hash.finalize()))
}

fn verify(dir: &File, name: &str, scratch: &Path, seal: &Value) -> io::Result<()> {
    let plan = &seal["plan"];
    let directory = plan["method"] == "directory";
    let file = if directory {
        child(dir, name)?
    } else {
        let entry = at::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if at::FileType::from_raw_mode(entry.st_mode) != at::FileType::RegularFile {
            return Err(Error::other("archive_identity_changed"));
        }
        File::from(at::openat(
            dir,
            name,
            OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::RDONLY,
            Mode::empty(),
        )?)
    };
    let id = identity(&file)?;
    if id != seal["identity"] {
        return Err(Error::other("delivery_identity_changed"));
    }
    let digest = if directory {
        tree::delivery_root(&file, scratch)?
    } else {
        read_digest(
            &file,
            plan["bytes"]
                .as_u64()
                .ok_or_else(|| Error::other("invalid_archive_length"))?,
        )?
    };
    if digest != plan["digest"] || at_id(dir, name)?.as_deref() != Some(&id) {
        return Err(Error::other("delivery_content_changed"));
    }
    Ok(())
}

pub(super) fn observe(order: &Value, scratch: &Path, protected: &[PathBuf]) -> io::Result<Value> {
    let target = Target::open(order, protected)?;
    let seal = &order["issued"]["seal"];
    target.live(&seal["plan"])?;
    verify(&target.dir, &target.name, scratch, seal)?;
    target.live(&seal["plan"])?;
    Ok(seal.clone())
}

struct StagedEntry {
    path: String,
    identity: Option<String>,
    directory: bool,
}

pub(super) struct Staged {
    dest: Target,
    name: String,
    file: File,
    directory: bool,
    entries: Vec<StagedEntry>,
    pub seal: Value,
}

fn remove_own(dir: &File, name: &str, id: &str, directory: bool) -> io::Result<()> {
    if at_id(dir, name)?.as_deref() == Some(id) {
        at::unlinkat(
            dir,
            name,
            if directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )?;
    }
    Ok(())
}

impl Drop for Staged {
    fn drop(&mut self) {
        if self.name.is_empty() {
            return;
        }
        for entry in self.entries.iter().rev() {
            let Some(id) = &entry.identity else { continue };
            if let Ok((dir, leaf)) = parent(&self.file, &entry.path) {
                let _ = remove_own(&dir, leaf, id, entry.directory);
            }
        }
        if let Ok(id) = identity(&self.file) {
            let _ = remove_own(&self.dest.dir, &self.name, &id, self.directory);
        }
    }
}

impl Staged {
    fn populate_directory(&mut self, source: &Archive) -> io::Result<()> {
        for (name, entry) in &source.tree {
            if entry.0 == 'd' {
                let (dir, leaf) = parent(&self.file, name)?;
                at::mkdirat(&dir, leaf, Mode::from_raw_mode(0o700))?;
                self.entries.push(StagedEntry {
                    path: name.clone(),
                    identity: Some(identity(&child(&dir, leaf)?)?),
                    directory: true,
                });
            }
        }
        let directories = self.entries.len();
        for (name, entry) in &source.tree {
            if matches!(entry.0, 'f' | 'x') {
                self.entries.push(StagedEntry {
                    path: name.clone(),
                    identity: None,
                    directory: false,
                });
            }
        }
        tree::write_files(&mut self.entries[directories..], |entry| {
            let (dir, leaf) = parent(&self.file, &entry.path)?;
            let file = create_file(&dir, leaf)?;
            entry.identity = Some(identity(&file)?);
            let Entry(kind, value) = &source.tree[&entry.path];
            source.blobs[value].write_to(&file)?;
            if *kind == 'x' {
                at::fchmod(&file, Mode::from_raw_mode(0o700))?;
            }
            file.sync_all()
        })?;
        for (name, entry) in &source.tree {
            if let Entry('l', target) = entry {
                let (dir, leaf) = parent(&self.file, name)?;
                at::symlinkat(target.as_str(), &dir, leaf)?;
                let id = at_id(&dir, leaf)?.ok_or_else(|| Error::other("staging_file_lost"))?;
                self.entries.push(StagedEntry {
                    path: name.clone(),
                    identity: Some(id),
                    directory: false,
                });
            }
        }
        for entry in self.entries[..directories].iter().rev() {
            let (dir, leaf) = parent(&self.file, &entry.path)?;
            child(&dir, leaf)?.sync_all()?;
        }
        Ok(())
    }
    fn populate(&mut self, source: &Archive) -> io::Result<()> {
        if !self.directory {
            let (digest, bytes) = archive::write(source, &mut self.file)?;
            if self.seal["plan"]["digest"] != digest || self.seal["plan"]["bytes"] != bytes {
                return Err(Error::other("archive_content_changed"));
            }
        } else {
            self.populate_directory(source)?;
        }
        self.file.sync_all()?;
        self.dest.dir.sync_all()
    }

    pub fn publish(mut self, scratch: &Path) -> Report {
        let preflight = || -> io::Result<()> {
            if at_id(&self.dest.dir, &self.name)?.as_deref() != self.seal["identity"].as_str() {
                return Err(Error::other("delivery_identity_changed"));
            }
            self.dest.live(&self.seal["plan"])?;
            self.dest.absent()
        };
        if let Err(e) = preflight() {
            return Report::Failed(e.to_string());
        }
        let result = at::renameat_with(
            &self.dest.dir,
            self.name.as_str(),
            &self.dest.dir,
            self.dest.name.as_str(),
            RenameFlags::NOREPLACE,
        );
        if let Err(err) = result {
            if err == rustix::io::Errno::EXIST {
                return Report::Failed("delivery_destination_exists".into());
            }
            // Network filesystems can lose the reply to a successful rename.
            // Leave the evidence untouched until the original ID is observed.
            self.name.clear();
            return Report::Unknown(err.to_string());
        }
        self.name.clear();
        let observed = self
            .dest
            .dir
            .sync_all()
            .and_then(|_| self.dest.live(&self.seal["plan"]))
            .and_then(|_| verify(&self.dest.dir, &self.dest.name, scratch, &self.seal));
        match observed {
            Ok(()) => Report::Confirmed(self.seal.clone()),
            Err(e) => Report::Unknown(e.to_string()),
        }
    }
}

pub(super) fn stage(
    order: &Value,
    source: &Archive,
    scratch: &Path,
    protected: &[PathBuf],
    plan: Value,
) -> io::Result<Staged> {
    if plan != order["authorization"]["plan"] {
        return Err(Error::other("delivery_preview_changed"));
    }
    let dest = Target::open(order, protected)?;
    dest.live(&plan)?;
    dest.absent()?;
    let name = format!(
        ".mpa-delivery-{}-{}",
        order["operation_id"].as_str().unwrap(),
        order["attempt"]
    );
    let directory = order["method"] == "directory";
    let file = if directory {
        at::mkdirat(&dest.dir, name.as_str(), Mode::from_raw_mode(0o700))?;
        child(&dest.dir, &name)?
    } else {
        create_file(&dest.dir, &name)?
    };
    let seal = json!({"identity":identity(&file)?,"plan":plan,"stage":name});
    let mut staged = Staged {
        dest,
        name,
        file,
        directory,
        entries: vec![],
        seal,
    };
    staged.populate(source)?;
    verify(&staged.dest.dir, &staged.name, scratch, &staged.seal)?;
    Ok(staged)
}

impl Staged {
    pub fn check_parent(&self, order: &Value, protected: &[PathBuf]) -> io::Result<()> {
        let target = Target::open(order, protected)?;
        target.live(&self.seal["plan"])?;
        target.absent()
    }
}
