//! Platform-neutral manifest. Only the aggregate index is resident. Byte
//! ranges point into unlinked scratch files, including after a three-way merge.
use super::FORMAT;
use rustix::fs::{self as at, AtFlags, Dir, FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Error, Read, Write};
use std::os::unix::fs::{symlink, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;
mod combine;

pub(super) const MAX_FILES: usize = 50_000;
pub(super) const MAX_FILE: u64 = 256 << 20;
pub(super) const MAX_TOTAL: u64 = 1 << 30;
pub(super) const MAX_INDEX: usize = 24 << 20;
const MAX_DEPTH: usize = 64;
pub(super) const MAX_PATH: usize = 3072;
const CHUNK: usize = 64 << 10;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Entry(pub char, pub String);
pub(crate) type Tree = BTreeMap<String, Entry>;

#[derive(Clone)]
pub(crate) struct Blob {
    file: Arc<File>,
    offset: u64,
    pub size: u64,
}

impl Blob {
    pub fn range(&self, start: u64, limit: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; self.size.saturating_sub(start).min(limit as u64) as usize];
        if !bytes.is_empty() {
            self.file.read_exact_at(&mut bytes, self.offset + start)?;
        }
        Ok(bytes)
    }

    pub fn write_to(&self, mut out: impl Write) -> io::Result<()> {
        let mut buf = [0; CHUNK];
        let mut pos = 0;
        while pos < self.size {
            let n = (self.size - pos).min(CHUNK as u64) as usize;
            self.file.read_exact_at(&mut buf[..n], self.offset + pos)?;
            out.write_all(&buf[..n])?;
            pos += n as u64;
        }
        Ok(())
    }
}

#[derive(Default, Clone)]
pub(crate) struct Archive {
    pub tree: Tree,
    pub blobs: BTreeMap<String, Blob>,
}

pub(super) struct Spool {
    file: Arc<File>,
    size: u64,
}
impl Spool {
    pub fn new(dir: &Path) -> io::Result<Self> {
        Ok(Self {
            file: Arc::new(tempfile::tempfile_in(dir)?),
            size: 0,
        })
    }

    pub fn append(&mut self, mut input: impl Read, size: u64) -> io::Result<(String, Blob)> {
        if size > MAX_FILE || self.size + size > MAX_TOTAL {
            return Err(Error::other("snapshot_byte_limit"));
        }
        let start = self.size;
        let mut hash = Sha256::new();
        let mut buf = [0; CHUNK];
        while self.size - start < size {
            let n = (size - (self.size - start)).min(CHUNK as u64) as usize;
            input.read_exact(&mut buf[..n])?;
            hash.update(&buf[..n]);
            self.file.write_all_at(&buf[..n], self.size)?;
            self.size += n as u64;
        }
        Ok((
            hex::encode(hash.finalize()),
            Blob {
                file: self.file.clone(),
                offset: start,
                size,
            },
        ))
    }
}

pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn fold(s: &str) -> String {
    unicase::UniCase::new(s).to_folded_case().nfc().collect()
}

pub(crate) fn excluded(name: &str) -> bool {
    let n = fold(name);
    let n = n.trim_end_matches([' ', '.']);
    protected(n)
        || matches!(
            n,
            ".cache" | ".venv" | "__pycache__" | "node_modules" | "target" | ".ds_store"
        )
}

pub(crate) fn protected_ancestor(name: &str) -> bool {
    protected(fold(name).trim_end_matches([' ', '.']))
}

fn protected(n: &str) -> bool {
    matches!(
        n,
        ".git"
            | ".hg"
            | ".svn"
            | ".bzr"
            | "_darcs"
            | ".jj"
            | ".mpa"
            | ".agent-channel"
            | ".mpd"
            | ".codegraph"
            | ".ssh"
            | ".aws"
            | ".config"
            | ".gnupg"
            | ".docker"
            | ".kube"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | ".git-credentials"
            | ".codex"
            | ".claude"
            | ".env"
            | "credentials"
            | "credentials.json"
            | "auth.json"
            | "secrets"
            | "secrets.json"
            | "token"
            | "token.json"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
    ) || n.starts_with(".env.")
        || n.starts_with("credentials.")
        || n.starts_with("secrets.")
        || [
            ".pem",
            ".key",
            ".p12",
            ".pfx",
            ".jks",
            ".keystore",
            ".kdbx",
            ".env",
        ]
        .iter()
        .any(|s| n.ends_with(s))
}

pub(crate) fn safe_name(name: &str) -> bool {
    let folded = fold(name);
    let stem = folded.split('.').next().unwrap_or("").trim_end();
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with([' ', '.'])
        && !name.contains(['\0', '/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !matches!(
            stem,
            "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "git~1"
        )
        && !(stem
            .strip_prefix("com")
            .or_else(|| stem.strip_prefix("lpt"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            }))
        && !excluded(name)
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

// Resolve using the virtual tree, never the host. A link such as dir/up/..
// can escape even when its purely lexical normalization looks harmless.
fn link_inside<'a>(
    tree: &'a Tree,
    folded: &BTreeMap<String, &str>,
    path: &'a str,
    target: &'a str,
) -> bool {
    let mut base: Vec<_> = path.split('/').collect();
    base.pop();
    let mut todo: VecDeque<_> = target.split('/').collect();
    let mut hops = 0;
    if target.is_empty() || target.starts_with('/') || target.len() > MAX_PATH {
        return false;
    }
    while let Some(part) = todo.pop_front() {
        match part {
            "" | "." => continue,
            ".." => {
                if base.pop().is_none() {
                    return false;
                }
                continue;
            }
            _ if !safe_name(part) => return false,
            _ => {}
        }
        base.push(part);
        if base.len() > MAX_DEPTH {
            return false;
        }
        let candidate = base.join("/");
        if folded
            .get(&fold(&candidate))
            .is_some_and(|s| *s != candidate)
        {
            return false;
        }
        if let Some(Entry('l', next)) = tree.get(&candidate) {
            base.pop();
            hops += 1;
            if hops > 40 || next.starts_with('/') || next.len() > MAX_PATH {
                return false;
            }
            for p in next.split('/').rev() {
                todo.push_front(p)
            }
        }
    }
    true
}

pub(super) fn issues(tree: &Tree) -> Vec<String> {
    let mut issues = Vec::new();
    let mut folded = BTreeMap::new();
    let mut bytes = 0usize;
    for (path, Entry(kind, value)) in tree {
        let (parent, name) = split(path);
        bytes += path.len() + value.len();
        if !safe_name(name)
            || path.starts_with('/')
            || path.len() > MAX_PATH
            || path.split('/').count() > MAX_DEPTH
            || (!parent.is_empty() && !matches!(tree.get(parent), Some(Entry('d', _))))
            || !match kind {
                'f' | 'x' => is_hex(value, 64),
                'd' => value.is_empty(),
                'l' => true,
                _ => false,
            }
        {
            issues.push(format!("invalid entry {path}"));
        }
        if let Some(old) = folded.insert(fold(path), path.as_str()) {
            issues.push(format!("name collision {old} and {path}"));
        }
    }
    if tree.len() > MAX_FILES || bytes > MAX_INDEX / 2 {
        issues.push("snapshot_index_limit".into())
    }
    for (p, entry) in tree {
        if let Entry('l', target) = entry {
            if !link_inside(tree, &folded, p, target) {
                issues.push(format!("unsafe link {p}"))
            }
        }
    }
    issues
}

impl Archive {
    // Called only on a fresh restore or on the stopped, verified cleanup
    // tree. Leave the workspace root available for temporary build outputs.
    pub(crate) fn review_permissions(&self, path: &Path, readonly: bool) -> io::Result<()> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let root = File::from(at::open(path, flags | OFlags::DIRECTORY, Mode::empty())?);
        for (name, entry) in &self.tree {
            if entry.0 == 'l' || (!readonly && entry.0 != 'd') {
                continue;
            }
            let mut parts = name.split('/').peekable();
            let mut parent = None;
            while let Some(part) = parts.next() {
                let dir = parent.as_ref().unwrap_or(&root);
                let f = File::from(at::openat(dir, part, flags, Mode::empty())?);
                if parts.peek().is_none() {
                    let mode = if !readonly {
                        0o700
                    } else if entry.0 == 'f' {
                        0o400
                    } else {
                        0o500
                    };
                    f.set_permissions(fs::Permissions::from_mode(mode))?;
                } else {
                    parent = Some(f)
                }
            }
        }
        Ok(())
    }

    pub fn root(&self) -> io::Result<String> {
        Ok(self.manifests()?.0)
    }

    pub fn manifests(&self) -> io::Result<(String, Manifests)> {
        if let Some(msg) = issues(&self.tree).first() {
            return Err(Error::other(msg.clone()));
        }
        let mut total = 0;
        let mut dirs = BTreeMap::from([("", Vec::new())]);
        for (path, Entry(kind, value)) in &self.tree {
            let (parent, name) = split(path);
            if *kind == 'd' {
                dirs.entry(path.as_str()).or_default();
            } else if matches!(kind, 'f' | 'x') {
                total += self
                    .blobs
                    .get(value)
                    .ok_or_else(|| Error::other("missing_blob"))?
                    .size;
                if total > MAX_TOTAL {
                    return Err(Error::other("snapshot_byte_limit"));
                }
            }
            dirs.entry(parent)
                .or_default()
                .push((name, *kind, value.as_str()));
        }
        let mut roots = BTreeMap::<String, String>::new();
        let mut manifests = BTreeMap::new();
        let mut bytes = 0;
        for (path, items) in dirs.into_iter().rev() {
            let children: Vec<_> = items
                .into_iter()
                .map(|(name, kind, v)| {
                    let value = if kind == 'd' {
                        &roots[&join(path, name)]
                    } else {
                        v
                    };
                    (name, kind, value)
                })
                .collect();
            let encoded = serde_json::to_vec(&(FORMAT, children))?;
            bytes += encoded.len();
            if bytes > MAX_INDEX {
                return Err(Error::other("snapshot_index_limit"));
            }
            let root = digest(&encoded);
            manifests.insert(root.clone(), encoded);
            roots.insert(path.to_owned(), root);
        }
        Ok((roots.remove("").expect("always a root"), manifests))
    }

    pub fn diff(&self, other: &Self) -> Vec<String> {
        self.tree
            .keys()
            .chain(other.tree.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|p| self.tree.get(*p) != other.tree.get(*p))
            .cloned()
            .collect()
    }

    pub fn merge(&self, left: &Self, right: &Self) -> Result<Self, Vec<String>> {
        let paths = self
            .tree
            .keys()
            .chain(left.tree.keys())
            .chain(right.tree.keys())
            .collect::<BTreeSet<_>>();
        let mut merged = Self::default();
        let mut conflicts = BTreeSet::new();
        for path in paths {
            let (base, a, b) = (
                self.tree.get(path),
                left.tree.get(path),
                right.tree.get(path),
            );
            let source = if a == b || b == base {
                left
            } else if a == base {
                right
            } else {
                conflicts.insert(path.clone());
                continue;
            };
            if let Some(e) = source.tree.get(path) {
                if matches!(e.0, 'f' | 'x') {
                    merged.blobs.insert(e.1.clone(), source.blobs[&e.1].clone());
                }
                let parent = split(path).0;
                if !parent.is_empty() && !matches!(merged.tree.get(parent), Some(Entry('d', _))) {
                    conflicts.insert(parent.to_owned());
                }
                merged.tree.insert(path.clone(), e.clone());
            }
        }
        if conflicts.is_empty() {
            conflicts.extend(issues(&merged.tree))
        }
        if conflicts.is_empty() {
            Ok(merged)
        } else {
            Err(conflicts.into_iter().collect())
        }
    }
}

#[derive(Default)]
pub(crate) struct Scan {
    pub archive: Archive,
    pub excluded: Vec<String>,
    pub issues: Vec<String>,
    seen: usize,
    bytes: usize,
}

fn identity(file: &File) -> io::Result<(u64, u64, i64, i64)> {
    let m = file.metadata()?;
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

pub(super) fn scan(source: &Path, scratch: &Path) -> io::Result<Scan> {
    scan_directory(source, scratch, false, false)
}

pub(super) fn scan_source(source: &Path, scratch: &Path) -> io::Result<Scan> {
    scan_directory(source, scratch, true, false)
}

pub(crate) fn scan_run(source: &Path, scratch: &Path) -> io::Result<Scan> {
    scan_directory(source, scratch, true, true)
}

/// Re-read the exact opened delivery directory without resolving its path
/// again. Exclusions and nested repositories invalidate the whole export.
pub(crate) fn delivery_root(dir: &File, scratch: &Path) -> io::Result<String> {
    if bare(dir)? {
        return Err(Error::other("delivery_repository"));
    }
    let mut scan = Scan::default();
    scan.walk(dir, "", 0, &mut Spool::new(scratch)?, true, true)?;
    if !scan.issues.is_empty() || !scan.excluded.is_empty() {
        return Err(Error::other("unsafe_delivery_contents"));
    }
    scan.archive.root()
}

fn bare(dir: &File) -> io::Result<bool> {
    for (name, ty) in [
        ("HEAD", FileType::RegularFile),
        ("objects", FileType::Directory),
        ("refs", FileType::Directory),
    ] {
        match at::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) if FileType::from_raw_mode(st.st_mode) == ty => {}
            Ok(_) | Err(rustix::io::Errno::NOENT) => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(true)
}

fn scan_directory(
    source: &Path,
    scratch: &Path,
    exclude_repos: bool,
    owned: bool,
) -> io::Result<Scan> {
    let dir = File::from(at::open(
        source,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    let before = identity(&dir)?;
    let mut scan = Scan::default();
    if exclude_repos && bare(&dir)? {
        return Err(Error::other("snapshot_bare_requires_commit"));
    }
    scan.walk(&dir, "", 0, &mut Spool::new(scratch)?, exclude_repos, owned)?;
    let after = source.symlink_metadata()?;
    if !after.is_dir() || (after.dev(), after.ino()) != (before.0, before.1) {
        return Err(Error::other("snapshot_source_changed"));
    }
    scan.issues.extend(issues(&scan.archive.tree));
    scan.issues.sort();
    scan.excluded.sort();
    Ok(scan)
}

impl Scan {
    fn walk(
        &mut self,
        dir: &File,
        parent: &str,
        depth: usize,
        spool: &mut Spool,
        exclude_repos: bool,
        owned: bool,
    ) -> io::Result<()> {
        let before = identity(dir)?;
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let raw = entry.file_name();
            if matches!(raw.to_bytes(), b"." | b"..") {
                continue;
            }
            self.seen += 1;
            self.bytes += parent.len() + raw.to_bytes().len() + 1;
            if self.seen > MAX_FILES || self.bytes > MAX_INDEX / 2 {
                return Err(Error::other("snapshot_index_limit"));
            }
            let Ok(name) = raw.to_str() else {
                self.issues.push(format!(
                    "invalid utf8 in {parent} (hex {})",
                    hex::encode(raw.to_bytes())
                ));
                continue;
            };
            let path = join(parent, name);
            if excluded(name) {
                self.excluded.push(path);
                continue;
            }
            if depth >= MAX_DEPTH || path.len() > MAX_PATH || !safe_name(name) {
                self.issues.push(format!("invalid path {path}"));
                continue;
            }
            let st = at::statat(dir, raw, AtFlags::SYMLINK_NOFOLLOW)?;
            if owned && st.st_uid != rustix::process::geteuid().as_raw() {
                return Err(Error::other("unowned_workspace_file"));
            }
            let ty = FileType::from_raw_mode(st.st_mode);
            let item = match ty {
                FileType::Symlink => {
                    let Ok(target) = at::readlinkat(dir, raw, Vec::new())?.into_string() else {
                        self.issues.push(format!("invalid link {path}"));
                        continue;
                    };
                    self.bytes += target.len();
                    Entry('l', target)
                }
                FileType::Directory | FileType::RegularFile => {
                    let mut flags = OFlags::CLOEXEC
                        | OFlags::NOFOLLOW
                        | OFlags::NONBLOCK
                        | OFlags::RDONLY
                        | OFlags::NOCTTY;
                    if ty == FileType::Directory {
                        flags |= OFlags::DIRECTORY
                    }
                    let file = File::from(at::openat(dir, raw, flags, Mode::empty())?);
                    let meta = file.metadata()?;
                    let old = identity(&file)?;
                    if (old.0, old.1) != (st.st_dev as u64, st.st_ino as u64) {
                        return Err(Error::other("snapshot_source_changed"));
                    }
                    if meta.is_dir() {
                        if exclude_repos && bare(&file)? {
                            self.excluded.push(path);
                            continue;
                        }
                        self.walk(&file, &path, depth + 1, spool, exclude_repos, owned)?;
                        Entry('d', String::new())
                    } else if meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o7000 == 0 {
                        if meta.len() > MAX_FILE {
                            self.issues.push(format!("large file {path}"));
                            continue;
                        }
                        let (hash, blob) = spool.append(&file, meta.len())?;
                        if identity(&file)? != old {
                            return Err(Error::other("snapshot_source_changed"));
                        }
                        self.archive.blobs.entry(hash.clone()).or_insert(blob);
                        Entry(if meta.mode() & 0o111 != 0 { 'x' } else { 'f' }, hash)
                    } else {
                        self.issues
                            .push(format!("unsupported file or hard link {path}"));
                        continue;
                    }
                }
                _ => {
                    self.issues.push(format!("unsupported entry {path}"));
                    continue;
                }
            };
            self.archive.tree.insert(path, item);
        }
        if before != identity(dir)? {
            return Err(Error::other("snapshot_source_changed"));
        }
        Ok(())
    }
}

pub(super) fn install_new(from: &Path, to: &Path) -> io::Result<()> {
    at::renameat_with(at::CWD, from, at::CWD, to, at::RenameFlags::NOREPLACE)?;
    File::open(to.parent().ok_or_else(|| Error::other("missing_parent"))?)?.sync_all()
}

/// Positioned reads are independent. All writers and fsyncs must finish
/// before symlinks, verification, publication or cleanup. Each worker owns a
/// disjoint slice so it can record the identities of files as it creates them.
pub(crate) fn write_files<T: Send>(
    files: &mut [T],
    write: impl Fn(&mut T) -> io::Result<()> + Sync,
) -> io::Result<()> {
    if files.len() <= 64 {
        return files.iter_mut().try_for_each(write);
    }
    std::thread::scope(|scope| -> io::Result<()> {
        let mut workers = Vec::new();
        let width = files.len().div_ceil(8);
        let write = &write;
        for chunk in files.chunks_mut(width) {
            workers.push(
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || chunk.iter_mut().try_for_each(write))?,
            );
        }
        for worker in workers {
            worker
                .join()
                .map_err(|_| Error::other("snapshot_restore_worker"))??;
        }
        Ok(())
    })
}

impl Archive {
    /// The parent is a trusted managed directory. The caller must authorize
    /// any external destination separately. Links are created last.
    pub fn restore(&self, dest: &Path, scratch: &Path) -> io::Result<()> {
        let root = self.root()?;
        let parent = dest
            .parent()
            .ok_or_else(|| Error::other("missing_parent"))?;
        let stage = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .prefix(".restore-")
            .tempdir_in(parent)?;
        let mut files = Vec::new();
        for (path, entry) in &self.tree {
            match entry.0 {
                'd' => fs::create_dir(stage.path().join(path))?,
                'x' | 'f' => files.push((path.as_str(), entry)),
                _ => {}
            }
        }
        write_files(&mut files, |(path, entry)| {
            let mut file = File::options()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(stage.path().join(*path))?;
            self.blobs[&entry.1].write_to(&mut file)?;
            file.set_permissions(fs::Permissions::from_mode(if entry.0 == 'x' {
                0o700
            } else {
                0o600
            }))?;
            file.sync_all()
        })?;
        for (path, entry) in &self.tree {
            if let Entry('l', target) = entry {
                symlink(target, stage.path().join(path))?;
            }
        }
        let actual = scan(stage.path(), scratch)?;
        if !actual.issues.is_empty()
            || !actual.excluded.is_empty()
            || actual.archive.root()? != root
        {
            return Err(Error::other("snapshot_restore_mismatch"));
        }
        for (path, entry) in self.tree.iter().rev() {
            if entry.0 == 'd' {
                File::open(stage.path().join(path))?.sync_all()?;
            }
        }
        File::open(stage.path())?.sync_all()?;
        install_new(stage.path(), dest)
    }
}

pub(super) type Manifests = BTreeMap<String, Vec<u8>>;

pub(super) fn expand(root: &str, dirs: &Manifests) -> io::Result<Tree> {
    let mut todo = vec![(String::new(), root.to_owned(), 0)];
    let mut tree = Tree::new();
    let mut bytes = 0;
    while let Some((parent, key, depth)) = todo.pop() {
        let data = dirs
            .get(&key)
            .ok_or_else(|| Error::other("snapshot_missing_tree"))?;
        bytes += data.len();
        if bytes > MAX_INDEX || depth > MAX_DEPTH {
            return Err(Error::other("snapshot_index_limit"));
        }
        let (format, items): (String, Vec<(String, char, String)>) = serde_json::from_slice(data)?;
        if format != FORMAT || tree.len() + items.len() > MAX_FILES {
            return Err(Error::other("snapshot_tree_invalid"));
        }
        for (name, kind, mut value) in items {
            let path = join(&parent, &name);
            if !safe_name(&name) || path.len() > MAX_PATH || tree.contains_key(&path) {
                return Err(Error::other("snapshot_path_invalid"));
            }
            if kind == 'd' {
                todo.push((path.clone(), std::mem::take(&mut value), depth + 1))
            }
            tree.insert(path, Entry(kind, value));
        }
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_format_including_empty_directories_and_unicode() {
        let mut a = Archive::default();
        assert_eq!(
            a.root().unwrap(),
            "b692c79af9a26316a92dcf816b4bb7cac28cd28bd4f68d44409d8c1d35ca7264"
        );
        a.tree.insert("空".into(), Entry('d', String::new()));
        a.tree.insert("alias".into(), Entry('l', "空".into()));
        let (root, dirs) = a.manifests().unwrap();
        assert_eq!(
            root,
            "f0c8a657c40d9daee0a24a1a820da29372ed4bf697ab07ff924e97796c8051ab"
        );
        assert_eq!(expand(&root, &dirs).unwrap(), a.tree);
    }

    #[test]
    fn reject_ambiguous_paths_escapes_cycles_and_unsupported_entries() {
        for name in [
            "/root",
            ".",
            "..",
            "a\\x",
            "AUX.txt",
            "GIT~1",
            "a:b",
            "com1 ",
            "Lpt8.h",
            ".Git",
            ".ENV.local",
            "test.key",
            "c.",
            "a\0b",
        ] {
            assert!(!safe_name(name), "{name}");
        }
        for (a, b) in [("é", "e\u{301}"), ("Straße", "STRASSE"), ("A", "a")] {
            let tree = Tree::from([
                (a.into(), Entry('d', String::new())),
                (b.into(), Entry('d', String::new())),
            ]);
            assert!(issues(&tree).iter().any(|s| s.contains("collision")), "{a}");
        }
        for target in [
            "/",
            "../outside",
            "dir/up/../outside",
            "dir/UP/../outside",
            "x",
            "dir/.git/config",
        ] {
            let tree = Tree::from([
                ("dir".into(), Entry('d', String::new())),
                ("dir/up".into(), Entry('l', "..".into())),
                ("x".into(), Entry('l', target.into())),
            ]);
            assert!(issues(&tree).contains(&"unsafe link x".into()), "{target}");
        }
        let home = tempfile::tempdir().unwrap();
        let source = home.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a"), b"hello").unwrap();
        fs::hard_link(source.join("a"), source.join("another")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(source.join("pipe")).unwrap();
        symlink("/etc", source.join("link")).unwrap();
        File::create(source.join("too-big"))
            .unwrap()
            .set_len(MAX_FILE + 1)
            .unwrap();
        let result = scan(&source, home.path()).unwrap();
        assert_eq!(result.issues.len(), 5, "{:?}", result.issues);
    }

    #[test]
    fn deletion_and_competing_additions_cannot_silently_create_orphans() {
        let mut base = Archive::default();
        base.tree.insert("gone".into(), Entry('d', String::new()));
        let mut right = base.clone();
        right
            .tree
            .insert("gone/new".into(), Entry('d', String::new()));
        assert_eq!(
            base.merge(&Archive::default(), &right).err().unwrap(),
            ["gone"]
        );
        let parent = tempfile::tempdir().unwrap();
        let existing = parent.path().join("existing");
        fs::create_dir(&existing).unwrap();
        assert!(right.restore(&existing, parent.path()).is_err());
        assert!(!existing.join("gone").exists());
    }
}

#[cfg(test)]
mod composition_tests {
    use super::*;

    fn archive(root: &Path, name: &str, files: &[(&str, &[u8])]) -> Archive {
        let path = root.join(name);
        fs::create_dir(&path).unwrap();
        for (p, data) in files {
            let file = path.join(p);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, data).unwrap();
        }
        scan(&path, root).unwrap().archive
    }
    #[test]
    fn snapshot_conflict_disjoint_text_edits_merge_and_overlaps_retain_each_side() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let base = archive(
            dir,
            "base",
            &[
                ("txt", b"a\nb\nc\n"),
                ("gone/file", b"base"),
                ("binary", b"\0a"),
            ],
        );
        let left = archive(
            dir,
            "left",
            &[
                ("txt", b"first\nb\nc\n"),
                ("binary", b"\0b"),
                ("other", b"kept"),
            ],
        );
        let right = archive(
            dir,
            "right",
            &[
                ("txt", b"a\nb\nlast\n"),
                ("gone/file", b"modified"),
                ("binary", b"\0c"),
                ("new", b"added"),
            ],
        );
        let (draft, conflicts) = base.combine(&left, &right, dir).unwrap();
        assert_eq!(draft.blobs.len(), 4);
        assert_eq!(conflicts, ["binary", "gone/file"]);
        let dest = dir.join("result");
        draft.restore(&dest, dir).unwrap();
        assert_eq!(fs::read(dest.join("txt")).unwrap(), b"first\nb\nlast\n");
        assert_eq!(fs::read(dest.join("new")).unwrap(), b"added");
        assert_eq!(fs::read(dest.join("other")).unwrap(), b"kept");
        assert!(!dest.join("gone").exists());
        let second = archive(dir, "second", &[("txt", b"second\nb\nc\n")]);
        let (_, paths) = base.combine(&left, &second, dir).unwrap();
        assert!(paths.contains(&"txt".to_string()));
    }
}
