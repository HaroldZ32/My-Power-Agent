//! Bare Git as a private blob index. Never expose a Git name as a snapshot ID.
//! The Git tree contains only fixed ASCII paths and digests. No checkout,
//! Git attributes, user config, external object pools or remote transports.
use super::tree::{self, digest, is_hex, Archive, Manifests, Spool, MAX_FILES, MAX_INDEX};
use super::Snapshot;
use crate::orchestrator::git::local::Repo;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Error, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::spawn_blocking;
use tokio::time::{timeout, Duration};
use tokio_util::io::SyncIoBridge;

const DEADLINE: Duration = Duration::from_secs(180);
const CONFIG: &str =
    "[core]\n\trepositoryformatversion = 0\n\tbare = true\n\tlogallrefupdates = false\n";
const HEAD: &str = "ref: refs/heads/unused\n";
const CORRUPT: &str = "snapshot_object_missing_or_corrupt";
const UNSAFE: &str = "snapshot_unsafe_repository";
const META: &str = "snapshot.json";

pub(super) fn private(dir: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => File::open(dir.parent().ok_or_else(|| Error::other(UNSAFE))?)?.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir()
        || meta.mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(Error::other(UNSAFE));
    }
    Ok(())
}

fn inspect(path: &Path, sync: bool, depth: usize) -> io::Result<()> {
    if depth > 8 {
        return Err(Error::other(UNSAFE));
    }
    for child in fs::read_dir(path)? {
        let child = child?.path();
        let meta = child.symlink_metadata()?;
        if meta.is_dir() {
            inspect(&child, sync, depth + 1)?;
        } else if !meta.is_file()
            || meta.nlink() != 1
            || matches!(
                child.file_name().and_then(|s| s.to_str()),
                Some(
                    "alternates"
                        | "http-alternates"
                        | "commondir"
                        | "config.worktree"
                        | "shallow"
                        | "grafts"
                )
            )
        {
            return Err(Error::other(UNSAFE));
        } else if sync {
            File::open(child)?.sync_all()?;
        }
    }
    if sync {
        File::open(path)?.sync_all()?;
    }
    Ok(())
}

pub(super) struct BareGit {
    repo: Repo,
    path: PathBuf,
    uid: String,
}

fn reference(id: &str) -> io::Result<String> {
    if !is_hex(id, 32) {
        return Err(Error::other("invalid_snapshot_id"));
    }
    Ok(format!("refs/mpa/snapshots/{id}"))
}

impl BareGit {
    pub async fn open(dir: &Path, uid: &str, create: bool) -> io::Result<Self> {
        if !is_hex(uid, 32) {
            return Err(Error::other("invalid_project_uid"));
        }
        let path = dir.join(format!("{uid}.git"));
        let uid = uid.to_owned();
        spawn_blocking(move || {
            if create && !path.try_exists()? {
                let stage = tempfile::Builder::new()
                    .permissions(fs::Permissions::from_mode(0o700))
                    .prefix(".new-")
                    .tempdir_in(dir_for(&path)?)?;
                for name in [
                    "objects/pack",
                    "objects/info",
                    "refs/heads",
                    "refs/mpa/snapshots",
                ] {
                    fs::create_dir_all(stage.path().join(name))?;
                }
                for (file, body) in [
                    ("HEAD", HEAD),
                    ("config", CONFIG),
                    ("mpa-uid", uid.as_str()),
                ] {
                    fs::write(stage.path().join(file), body)?;
                }
                inspect(stage.path(), true, 0)?;
                tree::install_new(stage.path(), &path)?;
            }
            if !path.symlink_metadata()?.is_dir() {
                return Err(Error::other(UNSAFE));
            }
            private(&path)?;
            inspect(&path, false, 0)?;
            for (file, body) in [
                ("HEAD", HEAD),
                ("config", CONFIG),
                ("mpa-uid", uid.as_str()),
            ] {
                let file = path.join(file);
                if file.metadata()?.len() != body.len() as u64
                    || fs::read(&file)? != body.as_bytes()
                {
                    return Err(Error::other(UNSAFE));
                }
            }
            let repo = Repo::open(&path).map_err(Error::other)?;
            Ok(Self { repo, path, uid })
        })
        .await
        .map_err(Error::other)?
    }

    pub async fn sync(&self) -> io::Result<()> {
        self.repo.still_here().map_err(Error::other)?;
        let path = self.path.clone();
        spawn_blocking(move || inspect(&path, true, 0))
            .await
            .map_err(Error::other)??;
        self.repo.still_here().map_err(Error::other)
    }

    fn check(&self, snap: &Snapshot) -> io::Result<String> {
        if self.uid != snap.uid || snap.format != super::FORMAT || !is_hex(&snap.root, 64) {
            return Err(Error::other(CORRUPT));
        }
        self.repo.still_here().map_err(Error::other)?;
        reference(&snap.id)
    }

    pub async fn store(&self, snap: &Snapshot, archive: Archive) -> io::Result<()> {
        let name = self.check(snap)?;
        let probe = self
            .repo
            .run(&["show-ref", "--verify", "--quiet", &name])
            .await
            .map_err(Error::other)?;
        match probe.status.code() {
            Some(1) => {} // Only a missing ref permits the import.
            Some(0) => return Err(Error::other("snapshot_ref_exists")),
            _ => return Err(Error::other("snapshot_ref_probe_failed")),
        }
        let record = serde_json::to_vec(snap)?;
        let root = snap.root.clone();
        let mut child = self
            .repo
            .command(&["-c", "core.fsync=all", "fast-import", "--quiet", "--done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let input = SyncIoBridge::new(child.stdin.take().unwrap());
        let stream = spawn_blocking(move || -> io::Result<()> {
            let (actual, dirs) = archive.manifests()?;
            if actual != root {
                return Err(Error::other("snapshot_source_changed"));
            }
            let mut sink = BufWriter::with_capacity(65536, input);
            writeln!(sink,"commit {name}\ncommitter MPA <snapshot@mpa.invalid> 1 +0000\ndata 2\nv1\nM 100644 inline {META}\ndata {}",record.len())?;
            sink.write_all(&record)?;
            writeln!(sink)?;
            for (key, bytes) in dirs {
                writeln!(sink, "M 100644 inline trees/{key}\ndata {}", bytes.len())?;
                sink.write_all(&bytes)?;
                writeln!(sink)?;
            }
            for (key, blob) in archive.blobs {
                writeln!(
                    sink,
                    "M 100644 inline objects/{}/{}\ndata {}",
                    &key[..2],
                    &key[2..],
                    blob.size
                )?;
                blob.write_to(&mut sink)?;
                writeln!(sink)?;
            }
            writeln!(sink, "done")?;
            sink.flush()
        });
        timeout(DEADLINE, async {
            stream.await.map_err(Error::other)??;
            if !child.wait().await?.success() {
                return Err(Error::other("snapshot_git_write"));
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::other("snapshot_timeout"))?
    }

    async fn entries(&self, name: &str) -> io::Result<Vec<(String, String)>> {
        let mut child = self.repo.command(&["ls-tree", "-rz", name]).spawn()?;
        let mut out = Vec::new();
        let bound = 256 * (MAX_FILES + 2);
        child
            .stdout
            .take()
            .unwrap()
            .take(bound as u64 + 1)
            .read_to_end(&mut out)
            .await?;
        if out.len() > bound || !child.wait().await?.success() {
            return Err(Error::other(CORRUPT));
        }
        let mut items = Vec::new();
        for record in std::str::from_utf8(&out)
            .map_err(Error::other)?
            .split_terminator('\0')
        {
            let (oid, path) = record
                .strip_prefix("100644 blob ")
                .and_then(|s| s.split_once('\t'))
                .ok_or_else(|| Error::other(CORRUPT))?;
            if !is_hex(oid, 40) || items.len() > MAX_FILES + 1 {
                return Err(Error::other(CORRUPT));
            }
            items.push((oid.to_owned(), path.to_owned()));
        }
        Ok(items)
    }

    pub async fn read(&self, snap: &Snapshot) -> io::Result<Archive> {
        let name = self.check(snap)?;
        timeout(DEADLINE, async {
            let objects = self.entries(&name).await?;
            let scratch = dir_for(&self.path)?.to_owned();
            let mut requests = Vec::new();
            for (oid, _) in &objects {
                writeln!(requests, "{oid}")?
            }
            let snapshot = snap.clone();
            batch(&self.repo, requests, move |reader| {
                decode(&snapshot, &scratch, objects, reader)
            })
            .await
        })
        .await
        .map_err(|_| Error::other("snapshot_timeout"))?
    }

    pub async fn remove(&self, ids: &[String]) -> io::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.repo.still_here().map_err(Error::other)?;
        let mut changes = Vec::new();
        for id in ids {
            writeln!(changes, "delete {}", reference(id)?)?;
        }
        let mut child = self
            .repo
            .command(&[
                "-c",
                "core.fsync=all",
                "update-ref",
                "--no-deref",
                "--stdin",
            ])
            .stdin(Stdio::piped())
            .spawn()?;
        timeout(DEADLINE, async {
            child.stdin.take().unwrap().write_all(&changes).await?;
            if !child.wait().await?.success() {
                return Err(Error::other("snapshot_ref_remove"));
            }
            self.repo
                .git(&["-c", "core.fsync=all", "repack", "-a", "-d"])
                .await
                .map_err(Error::other)?;
            self.repo
                .git(&["prune", "--expire=now"])
                .await
                .map_err(Error::other)?;
            self.sync().await
        })
        .await
        .map_err(|_| Error::other("snapshot_timeout"))?
    }
}

type Batch = BufReader<SyncIoBridge<tokio::process::ChildStdout>>;

pub(super) async fn batch<T: Send + 'static>(
    repo: &Repo,
    requests: Vec<u8>,
    read: impl FnOnce(Batch) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let mut child = repo
        .command(&["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let output = SyncIoBridge::new(child.stdout.take().unwrap());
    let reader = spawn_blocking(move || read(BufReader::with_capacity(65536, output)));
    let feed = async move { input.write_all(&requests).await };
    let ((), archive) = tokio::try_join!(feed, async { reader.await.map_err(Error::other)? })?;
    if !child.wait().await?.success() {
        return Err(Error::other(CORRUPT));
    }
    repo.still_here().map_err(Error::other)?;
    Ok(archive)
}

pub(super) fn header(input: &mut impl BufRead, oid: &str) -> io::Result<u64> {
    let mut header = String::new();
    input.take(128).read_line(&mut header)?;
    header
        .strip_prefix(&format!("{oid} blob "))
        .and_then(|s| s.strip_suffix('\n'))
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| Error::other(CORRUPT))
}

fn dir_for(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| Error::other(UNSAFE))
}

fn decode(
    snap: &Snapshot,
    scratch: &Path,
    objects: Vec<(String, String)>,
    mut input: impl BufRead,
) -> io::Result<Archive> {
    let mut spool = Spool::new(scratch)?;
    let mut archive = Archive::default();
    let mut meta = false;
    let mut dirs = Manifests::new();
    let mut index = 0;
    for (oid, path) in objects {
        let size = header(&mut input, &oid)?;
        if let Some((prefix, suffix)) = path
            .strip_prefix("objects/")
            .and_then(|s| s.split_once('/'))
        {
            let key = format!("{prefix}{suffix}");
            let (hash, blob) = spool.append(&mut input, size)?;
            if prefix.len() != 2 || key != hash || archive.blobs.insert(key, blob).is_some() {
                return Err(Error::other(CORRUPT));
            }
        } else {
            if size > MAX_INDEX as u64 {
                return Err(Error::other(CORRUPT));
            }
            index += size as usize;
            if index > MAX_INDEX + 262144 {
                return Err(Error::other(CORRUPT));
            }
            let mut data = vec![0; size as usize];
            input.read_exact(&mut data)?;
            if path == META && !meta && serde_json::to_vec(snap)? == data {
                meta = true;
            } else if let Some(key) = path.strip_prefix("trees/") {
                if key != digest(&data) || dirs.insert(key.to_owned(), data).is_some() {
                    return Err(Error::other(CORRUPT));
                }
            } else {
                return Err(Error::other(CORRUPT));
            }
        }
        let mut end = [0];
        input.read_exact(&mut end)?;
        if end != *b"\n" {
            return Err(Error::other(CORRUPT));
        }
    }
    archive.tree = tree::expand(&snap.root, &dirs)?;
    let (actual, expected) = archive.manifests()?;
    let count = archive
        .tree
        .values()
        .filter(|e| matches!(e.0, 'f' | 'x'))
        .map(|e| &e.1)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    if !meta || expected != dirs || actual != snap.root || count != archive.blobs.len() {
        return Err(Error::other(CORRUPT));
    }
    Ok(archive)
}
