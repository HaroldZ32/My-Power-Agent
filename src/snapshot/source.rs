//! Read one exact Git tree without checkout, archive attributes, filters,
//! index refresh or lazy fetch. Names are never sent back to Git as commands.
use super::git::{batch, header};
use super::tree::{self, Entry, Scan, Spool, MAX_FILE, MAX_FILES, MAX_INDEX, MAX_PATH};
use crate::orchestrator::git::local::Repo;
use std::io::{self, Error, Read, Write};
use std::path::Path;
use tokio::io::AsyncReadExt;
use tokio::time::{timeout, Duration};

const BAD: &str = "snapshot_invalid_git_source";
const MISSING: &str = "snapshot_missing_commit";

pub(super) fn is_bare(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

pub(super) fn check_location(path: &Path) -> io::Result<()> {
    if path.parent().is_none()
        || path.ancestors().skip(1).any(is_bare)
        || path.ancestors().any(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(tree::protected_ancestor)
        })
    {
        return Err(Error::other("snapshot_protected_source"));
    }
    Ok(())
}

pub(super) fn repository(path: &Path) -> io::Result<Repo> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(Error::other(BAD));
    }
    let repo = Repo::open(path).map_err(Error::other)?;
    for name in [
        "config",
        "objects/info/alternates",
        "objects/info/http-alternates",
        "commondir",
        "config.worktree",
    ] {
        repo.local_paths(name).map_err(Error::other)?;
        if name != "config" && path.join(name).try_exists()? {
            return Err(Error::other(BAD));
        }
    }
    Ok(repo)
}

pub(super) async fn commit(repo: &Repo, version: &str, scratch: &Path) -> io::Result<Scan> {
    if ![40, 64].contains(&version.len()) || !tree::is_hex(version, version.len()) {
        return Err(Error::other("snapshot_full_commit_required"));
    }
    repo.still_here().map_err(Error::other)?;
    let version = version.to_owned();
    let scratch = scratch.to_owned();
    timeout(Duration::from_secs(180), async {
        // Compare the full result as well: a 40-digit prefix is still an
        // abbreviation in a SHA-256 repository.
        if repo
            .git(&["rev-parse", "--verify", &format!("{version}^{{commit}}")])
            .await
            .map_err(|_| Error::other(MISSING))?
            != version
        {
            return Err(Error::other(MISSING));
        }
        let mut child = repo
            .command(&["ls-tree", "-rz", "-t", "-l", "--full-tree", &version])
            .spawn()?;
        let mut list = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .take(MAX_INDEX as u64 + 1)
            .read_to_end(&mut list)
            .await?;
        if list.len() > MAX_INDEX || !child.wait().await?.success() {
            return Err(Error::other(BAD));
        }
        let mut scan = Scan::default();
        let mut requests = Vec::new();
        let mut files = Vec::new();
        for (i, line) in list
            .split(|c| *c == 0)
            .filter(|s| !s.is_empty())
            .enumerate()
        {
            if i >= MAX_FILES {
                return Err(Error::other("snapshot_index_limit"));
            }
            let tab = line
                .iter()
                .position(|c| *c == b'\t')
                .ok_or_else(|| Error::other(BAD))?;
            let info = std::str::from_utf8(&line[..tab])
                .map_err(Error::other)?
                .split_ascii_whitespace()
                .collect::<Vec<_>>();
            let raw = &line[tab + 1..];
            let Ok(path) = std::str::from_utf8(raw) else {
                scan.issues
                    .push(format!("invalid path (hex {})", hex::encode(raw)));
                continue;
            };
            let [mode, ty, oid, len] = info.as_slice() else {
                return Err(Error::other(BAD));
            };
            if !tree::is_hex(oid, version.len()) {
                return Err(Error::other(BAD));
            }
            if path.split('/').any(tree::excluded) {
                scan.excluded.push(path.to_owned());
                continue;
            }
            if path.len() > MAX_PATH || !path.split('/').all(tree::safe_name) {
                scan.issues.push(format!("invalid path {path}"));
                continue;
            }
            let kind = match (*mode, *ty) {
                ("040000", "tree") => {
                    if scan
                        .archive
                        .tree
                        .insert(path.into(), Entry('d', String::new()))
                        .is_some()
                    {
                        return Err(Error::other(BAD));
                    }
                    continue;
                }
                ("100644", "blob") => 'f',
                ("100755", "blob") => 'x',
                ("120000", "blob") => 'l',
                _ => {
                    scan.issues.push(format!("unsupported Git entry {path}"));
                    continue;
                }
            };
            let size = len.parse::<u64>().map_err(|_| Error::other(BAD))?;
            if size > MAX_FILE || kind == 'l' && size > MAX_PATH as u64 {
                scan.issues.push(format!("large file {path}"));
                continue;
            }
            writeln!(requests, "{oid}")?;
            files.push((oid.to_string(), path.to_owned(), kind, size));
        }
        batch(repo, requests, move |mut input| {
            let mut spool = Spool::new(&scratch)?;
            for (oid, path, kind, size) in files {
                if header(&mut input, &oid)? != size {
                    return Err(Error::other(BAD));
                }
                let value = if kind == 'l' {
                    let mut bytes = vec![0; size as usize];
                    input.read_exact(&mut bytes)?;
                    String::from_utf8(bytes)
                        .map_err(|_| Error::other(format!("invalid link {path}")))?
                } else {
                    let (hash, blob) = spool.append(&mut input, size)?;
                    scan.archive.blobs.entry(hash.clone()).or_insert(blob);
                    hash
                };
                let mut end = [0];
                input.read_exact(&mut end)?;
                if end != *b"\n" || scan.archive.tree.insert(path, Entry(kind, value)).is_some() {
                    return Err(Error::other(BAD));
                }
            }
            scan.issues.extend(tree::issues(&scan.archive.tree));
            scan.issues.sort();
            scan.excluded.sort();
            Ok(scan)
        })
        .await
    })
    .await
    .map_err(|_| Error::other("snapshot_timeout"))?
}
