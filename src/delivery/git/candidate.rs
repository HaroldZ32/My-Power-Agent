//! Construct a deterministic commit in an isolated, disposable bare repo.
//! Never checkout a user's files or consult their index, filters or ignore rules.
use super::*;
use crate::snapshot::tree::Entry;
use crate::store::sha256_hex;
use std::io::{BufWriter, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use tokio::time::{timeout, Duration};
use tokio_util::io::SyncIoBridge;

async fn pack(repo: &Repo, revisions: &str, root: &Path) -> Result<File> {
    let file = tempfile::NamedTempFile::new_in(root)?;
    repo.pack(revisions, file.reopen()?).await?;
    Ok(file.reopen()?)
}

fn file(item: Option<&Entry>) -> bool {
    matches!(item, Some(Entry('f' | 'x' | 'l', _)))
}

pub(super) fn changed(base: &Archive, source: &Archive) -> Vec<String> {
    base.diff(source)
        .into_iter()
        .filter(|path| file(base.tree.get(path)) || file(source.tree.get(path)))
        .collect()
}

struct Changes {
    source: Archive,
    deletes: Vec<String>,
    paths: Vec<String>,
    root: String,
    bytes: u64,
}

impl Changes {
    fn collect(base: &Archive, source: Archive) -> Result<Self> {
        local::validate(&source)?;
        let root = source.root()?;
        let mut bytes = 0_u64;
        for (path, Entry(kind, value)) in &source.tree {
            if *kind == 'd' {
                let prefix = format!("{path}/");
                if !source
                    .tree
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|(p, _)| p.starts_with(&prefix))
                {
                    return Err("git_empty_directory".into());
                }
            } else if matches!(kind, 'f' | 'x') {
                bytes += source.blobs[value].size;
            }
        }
        let paths = changed(base, &source);
        let mut deletes = Vec::new();
        for path in &paths {
            if !file(source.tree.get(path)) {
                deletes.push(path.clone());
            }
            if path.chars().any(char::is_control) {
                return Err("invalid_export_name".into());
            }
        }
        if paths.is_empty() {
            return Err("git_no_changes".into());
        }
        Ok(Self {
            source,
            root,
            paths,
            deletes,
            bytes,
        })
    }

    fn write(
        &self,
        mut out: impl Write,
        base: &str,
        message: &str,
        seconds: u64,
    ) -> io::Result<()> {
        writeln!(out,"commit refs/heads/candidate\ncommitter MPA Delivery <delivery@mpa.invalid> {seconds} +0000\ndata {}\n{message}\nfrom {base}",message.len())?;
        // Delete leaves before adding replacements for file/directory transitions.
        // Names have already passed the portable manifest and control checks.
        for path in &self.deletes {
            writeln!(out, "D \"{path}\"")?;
        }
        for path in &self.paths {
            match self.source.tree.get(path) {
                Some(Entry('l', target)) => {
                    writeln!(
                        out,
                        "M 120000 inline \"{path}\"\ndata {}\n{target}",
                        target.len()
                    )?;
                }
                Some(Entry(kind @ ('f' | 'x'), key)) => {
                    let mode = if *kind == 'x' { "100755" } else { "100644" };
                    let blob = &self.source.blobs[key];
                    writeln!(out, "M {mode} inline \"{path}\"\ndata {}", blob.size)?;
                    blob.write_to(&mut out)?;
                    writeln!(out)?;
                }
                _ => {}
            }
        }
        writeln!(out, "done")?;
        out.flush()
    }
}

async fn import(
    repo: &Repo,
    changes: Changes,
    base: String,
    msg: String,
    seconds: u64,
) -> Result<Changes> {
    let mut child = repo
        .command(&["fast-import", "--quiet", "--done"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let stream = SyncIoBridge::new(child.stdin.take().ok_or("git_import_failed")?);
    let worker = tokio::task::spawn_blocking(move || {
        changes.write(BufWriter::new(stream), &base, &msg, seconds)?;
        Ok::<_, io::Error>(changes)
    });
    timeout(Duration::from_secs(180), async {
        let result = worker.await.map_err(|_| "git_import_failed")??;
        if !child.wait().await?.success() {
            return Err(Error::Invalid("git_import_failed"));
        }
        Ok(result)
    })
    .await
    .map_err(|_| "git_import_timeout")?
}

pub(super) fn message(order: &Value) -> Result<String> {
    let op = order["operation_id"]
        .as_str()
        .filter(|s| tree::is_hex(s, 32))
        .ok_or("invalid_operation_id")?;
    let version = order["source"]["revision"]
        .as_u64()
        .ok_or("invalid_revision")?;
    Ok(format!("Deliver approved version {version} (MPA {op})"))
}

pub(super) async fn build(
    order: &Value,
    repo: &Repo,
    base: &str,
    source: Archive,
    scratch: &Path,
) -> Result<(File, Value)> {
    let tmp = tempfile::Builder::new()
        .prefix(".git-delivery-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(scratch)?;
    let isolated = Repo::open(tmp.path())?;
    let format = if base.len() == 40 {
        "--object-format=sha1"
    } else {
        "--object-format=sha256"
    };
    isolated
        .git(&[
            "init",
            "--bare",
            "--template=",
            "--initial-branch=candidate",
            format,
        ])
        .await?;
    isolated
        .install(pack(repo, &format!("{base}\n"), tmp.path()).await?)
        .await?;
    let before = source::commit(&isolated, base, scratch).await?;
    if !before.issues.is_empty() || before.archive.root()? != order["baseline"]["root"] {
        return Err("git_baseline_content_mismatch".into());
    }
    let changes = tokio::task::spawn_blocking(move || Changes::collect(&before.archive, source))
        .await
        .map_err(|_| "git_manifest_worker")??;
    if changes.root != order["source"]["root"] {
        return Err("delivery_source_changed".into());
    }
    let msg = message(order)?;
    let seconds = order["created_ms"]
        .as_u64()
        .ok_or("invalid_delivery_order")?
        / 1000;
    let changes = import(&isolated, changes, base.to_owned(), msg, seconds).await?;
    let oid = commit(&isolated, "refs/heads/candidate")
        .await?
        .ok_or("git_candidate_missing")?;
    let tree = isolated
        .git(&["rev-parse", &format!("{oid}^{{tree}}")])
        .await?;
    // Validate the full round trip and the *actual Git delta*. A path
    // excluded from the internal snapshot must never be silently removed.
    let check = source::commit(&isolated, &oid, scratch).await?;
    let diff = isolated
        .git(&[
            "diff-tree",
            "-r",
            "--no-renames",
            "--no-commit-id",
            "--no-ext-diff",
            "--name-only",
            "-z",
            base,
            &oid,
            "--",
        ])
        .await?;
    let mut paths = diff.split_terminator('\0').collect::<Vec<_>>();
    paths.sort_unstable();
    if !check.issues.is_empty()
        || check.archive.root()? != changes.root
        || check.excluded != before.excluded
        || paths != changes.paths
    {
        return Err("git_candidate_mismatch".into());
    }
    let outgoing = pack(&isolated, &format!("{oid}\n^{base}\n"), tmp.path()).await?;
    let mut bytes = 0;
    let preview = paths
        .iter()
        .take(128)
        .take_while(|p| {
            bytes += p.len();
            bytes <= 8192
        })
        .collect::<Vec<_>>();
    let plan = json!({"commit":oid,"base_commit":base,"tree":tree,"digest":changes.root,
        "changed_count":paths.len(),"changed_paths":preview,"truncated":preview.len()!=paths.len(),
        "changes_sha256":sha256_hex(&json!(paths).to_string()),"excluded_count":check.excluded.len(),
        "entry_count":changes.source.tree.len(),"bytes":changes.bytes});
    Ok((outgoing, plan))
}
