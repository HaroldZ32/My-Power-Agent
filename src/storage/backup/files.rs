//! Traverse only managed trees, relative to open directory descriptors. No
//! symlink is followed, including during enumeration of the second copy.
use super::*;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::storage) enum Root {
    State,
    Data,
    Memory,
}

impl Root {
    pub(in crate::storage) const ALL: [Self; 3] = [Self::State, Self::Data, Self::Memory];

    pub(in crate::storage) fn path(self, roots: &Roots) -> &Path {
        match self {
            Self::State => &roots.state,
            Self::Data => &roots.data,
            Self::Memory => &roots.memory,
        }
    }

    pub(super) fn managed(self) -> &'static [&'static str] {
        match self {
            Self::State => &[
                "mailbox.sqlite3",
                "mailbox.sqlite3-wal",
                "memory-config.json",
                "artifacts",
            ],
            Self::Data => &["workspaces", "snapshots", "artifacts"],
            Self::Memory => &["agents", "shared", "work", "artifacts"],
        }
    }

    fn excluded(self, path: &str) -> bool {
        match self {
            Self::State => false,
            Self::Data => path == "workspaces/.mpa-maintenance",
            // SHM is a transient WAL index, not a recovery input.
            Self::Memory => {
                path == "shared/kb.sqlite3-shm"
                    || ((path.starts_with("agents/") || path.starts_with("work/"))
                        && path.ends_with("/memory.sqlite3-shm"))
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::storage) struct Entry {
    pub(in crate::storage) root: Root,
    pub(in crate::storage) path: String,
    pub(in crate::storage) mode: u32,
    pub(in crate::storage) node: Node,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(in crate::storage) enum Node {
    Directory,
    File { size: u64, sha256: String },
    Link { target: String },
}

fn safe_link(root: Root, path: &str, target: &str) -> bool {
    if path.split('/').any(|s| s.ends_with(".git")) || target.is_empty() || target.contains('\0') {
        return false;
    }
    // Parent hops are allowed only at the start. Resolving a symlink before
    // a '..' could give a lexical path a different meaning on disk.
    let parts: Vec<_> = path.split('/').collect();
    let floor = match (root, parts.as_slice()) {
        (Root::Data, ["workspaces", _, "agents", _, _, ..])
        | (Root::Data, ["snapshots", "runs", _, _, _, ..]) => 4,
        (_, ["artifacts", _, ..]) => 1,
        _ => return false,
    };
    let mut depth = parts.len() - 1;
    let mut named = false;
    for part in target.split('/') {
        match part {
            "" => return false,
            "." => {}
            ".." if !named && depth > floor => depth -= 1,
            ".." => return false,
            _ => named = true,
        }
    }
    true
}

pub(super) fn validate(entries: &[Entry]) -> Result<()> {
    let mut seen = BTreeMap::new();
    for Entry {
        root,
        path,
        mode,
        node,
    } in entries
    {
        let mut parts = path.split('/');
        let top = parts.next().ok_or("unsafe_backup_path")?;
        let state_file = *root == Root::State && top != "artifacts";
        if !root.managed().contains(&top)
            || root.excluded(path)
            || *mode > 0o777
            || path.contains('\0')
            || path.len() > 4096
            || path.matches('/').count() > 128
            || parts.any(|p| matches!(p, "" | "." | ".."))
            || path
                .rsplit_once('/')
                .is_some_and(|(parent, _)| seen.get(&(*root, parent)) != Some(&true))
            || seen
                .insert((*root, path.as_str()), matches!(node, Node::Directory))
                .is_some()
            || (!path.contains('/')
                && (state_file != matches!(node, Node::File { .. })
                    || matches!(node, Node::Link { .. })))
        {
            return Err("unsafe_backup_path".into());
        }
        match node {
            Node::Link { target } if !safe_link(*root, path, target) => {
                return Err(format!("unsafe_backup_link: {path}").into())
            }
            Node::File { sha256, .. }
                if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                return Err("invalid_backup_hash".into())
            }
            _ => {}
        }
    }
    if !seen.contains_key(&(Root::State, "mailbox.sqlite3"))
        || !seen.contains_key(&(Root::Memory, "shared/kb.sqlite3"))
    {
        return Err("backup_missing_database".into());
    }
    Ok(())
}

pub(in crate::storage) fn transfer(
    source: &mut dyn Read,
    out: &mut dyn Write,
) -> Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut size = 0;
    let mut buf = [0; 65536];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex::encode(hasher.finalize())))
}

pub(in crate::storage) fn unpack(
    source: &mut dyn Read,
    out: &mut dyn Write,
    size: u64,
    sha256: &str,
    path: &str,
) -> Result<()> {
    let (len, digest) = transfer(&mut source.take(size), out)?;
    if len != size {
        return Err(format!("backup_truncated: {path}").into());
    }
    if digest != sha256 {
        return Err(format!("backup_file_digest: {path}").into());
    }
    Ok(())
}

const FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

struct Writer<'a> {
    out: &'a mut dyn Write,
    facts: &'a mut Facts,
    entries: Vec<Entry>,
}

impl Writer<'_> {
    fn file(&mut self, root: Root, path: &str, mut file: File) -> Result<Node> {
        let m = file.metadata()?;
        let git = if root == Root::Data {
            inventory::git_path(path)
        } else {
            None
        };
        if !m.is_file()
            || (m.nlink() != 1 && !git.is_some_and(|(_, part)| part.starts_with("objects/")))
        {
            return Err(format!("unsafe_backup_file: {path}").into());
        }
        let (size, sha256) = if root == Root::State && path == "memory-config.json" {
            let body = self.facts.config(file)?;
            transfer(&mut body.as_slice(), self.out)?
        } else {
            if let Some((base, name)) = git {
                self.facts.git(base, name, &mut file)?;
            }
            let (size, digest) = transfer(&mut file, self.out)?;
            if size != m.len() {
                return Err("backup_source_changed".into());
            }
            (size, digest)
        };
        Ok(Node::File { size, sha256 })
    }

    fn visit(
        &mut self,
        parent: &File,
        root: Root,
        name: &str,
        path: String,
        depth: usize,
    ) -> Result<()> {
        if depth > 128 || path.len() > 4096 {
            return Err("unsafe_backup_path".into());
        }
        if root.excluded(&path) {
            return Ok(());
        }
        let st = match at::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(rustix::io::Errno::NOENT) if depth == 0 => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let mode = (st.st_mode & 0o777) as u32;
        let kind = FileType::from_raw_mode(st.st_mode);
        if root == Root::Data && name == ".git" && kind != FileType::Directory {
            return Err(format!("external_git_storage: {path}").into());
        }
        let node = match kind {
            FileType::Directory => {
                let dir = File::from(at::openat(
                    parent,
                    name,
                    FLAGS | OFlags::DIRECTORY,
                    Mode::empty(),
                )?);
                self.entries.push(Entry {
                    root,
                    path: path.clone(),
                    mode,
                    node: Node::Directory,
                });
                let mut children = vec![];
                for entry in at::Dir::read_from(&dir)? {
                    let entry = entry?;
                    let child = entry
                        .file_name()
                        .to_str()
                        .map_err(|_| "non_utf8_backup_path")?;
                    if !matches!(child, "." | "..") {
                        children.push(child.to_string());
                    }
                }
                children.sort_unstable();
                for child in children {
                    self.visit(&dir, root, &child, format!("{path}/{child}"), depth + 1)?;
                }
                return Ok(());
            }
            FileType::Symlink => {
                let target = at::readlinkat(parent, name, Vec::new())?
                    .into_string()
                    .map_err(|_| "unsafe_backup_link")?;
                if depth == 0 || !safe_link(root, &path, &target) {
                    return Err(format!("unsafe_backup_link: {path}").into());
                }
                Node::Link { target }
            }
            FileType::RegularFile => self.file(
                root,
                &path,
                File::from(at::openat(parent, name, FLAGS, Mode::empty())?),
            )?,
            _ => return Err(format!("unsupported_backup_entry: {path}").into()),
        };
        self.entries.push(Entry {
            root,
            path,
            mode,
            node,
        });
        Ok(())
    }
}

pub(in crate::storage) fn capture(
    roots: &Roots,
    out: &mut dyn Write,
    facts: &mut Facts,
) -> Result<Vec<Entry>> {
    let mut writer = Writer {
        out,
        facts,
        entries: vec![],
    };
    for root in Root::ALL {
        let p = root.path(roots);
        if !directory(p)? {
            continue;
        }
        let dir = File::from(at::open(p, FLAGS | OFlags::DIRECTORY, Mode::empty())?);
        for name in root.managed() {
            writer.visit(&dir, root, name, (*name).into(), 0)?;
        }
    }
    validate(&writer.entries)?;
    Ok(writer.entries)
}
