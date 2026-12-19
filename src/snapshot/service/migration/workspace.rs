//! Never run checkout, status, hooks or worktree filters in an old workspace.
//! Inspect the index and the actual files independently, even on detached HEAD.
use super::*;
use std::collections::BTreeSet;

pub(super) async fn head(git: &Repo) -> Result<String> {
    git.git(&["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .map_err(problem)
}

pub(super) async fn branches(git: &Repo, extras: bool) -> Result<BTreeMap<String, String>> {
    let mut args = vec![
        "for-each-ref",
        "--format=%(objectname)%09%(refname)",
        "refs/heads",
    ];
    if extras {
        args.extend(["refs/stash", "refs/tags"]);
    }
    let result = git.git(&args).await.map_err(problem)?;
    let mut out = BTreeMap::new();
    for line in result.lines() {
        let (oid, name) = line.split_once('\t').ok_or_else(invalid)?;
        if !matches!(oid.len(), 40 | 64) || !tree::is_hex(oid, oid.len()) {
            return Err(invalid());
        }
        let sha = if name.starts_with("refs/tags/") {
            git.git(&["rev-parse", "--verify", &format!("{oid}^{{commit}}")])
                .await
                .map_err(problem)?
        } else {
            oid.to_owned()
        };
        out.insert(name.to_owned(), sha);
    }
    Ok(out)
}

fn agent_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match dir.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Ok(m) if m.is_dir() => {}
        _ => return Err(io::Error::other("unsafe_legacy_agents")),
    }
    let mut dirs = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    dirs.sort();
    Ok(dirs)
}

async fn changes(
    dir: &Path,
    scratch: &Path,
    git: &Repo,
    sha: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    let cached = git
        .run(&[
            "diff-index",
            "--cached",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--name-only",
            "-z",
            sha,
            "--",
        ])
        .await
        .map_err(problem)?;
    if !cached.status.success() {
        return Err(problem("migration_index_unreadable"));
    }
    let mut changed = BTreeSet::new();
    for path in cached.stdout.split(|c| *c == 0).filter(|s| !s.is_empty()) {
        changed.insert(std::str::from_utf8(path).map_err(|_| invalid())?.to_owned());
    }
    let committed = source::commit(git, sha, scratch).await.map_err(io_err)?;
    let path = dir.to_owned();
    let scratch = scratch.to_owned();
    let working = blocking(move || tree::scan_source(&path, &scratch)).await?;
    changed.extend(working.archive.diff(&committed.archive));
    changed.extend(committed.issues);
    changed.extend(working.issues);
    let excluded = working
        .excluded
        .into_iter()
        .filter(|p| p != ".git")
        .collect();
    Ok((changed.into_iter().collect(), excluded))
}

pub(super) async fn inspect(
    store: &SnapshotStore<'_>,
    hub: &Repo,
    report: &mut Value,
) -> Result<()> {
    let agents = Path::new(hub.path().map_err(problem)?)
        .parent()
        .ok_or_else(invalid)?
        .join("agents");
    let dirs = blocking(move || agent_dirs(&agents)).await?;
    for dir in dirs {
        let name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        let check = async {
            if !dir.symlink_metadata().map_err(io_err)?.is_dir()
                || dir.canonicalize().map_err(io_err)? != dir
            {
                return Err(problem("unsafe_legacy_workspace"));
            }
            let opened = Repo::open(&dir).map_err(problem)?;
            let git = source::repository(&dir.join(".git")).map_err(io_err)?;
            let tip = head(&git).await?;
            let mut refs = branches(&git, true).await?;
            refs.insert("HEAD".into(), tip.clone());
            for sha in refs.values().collect::<BTreeSet<_>>() {
                if report["baseline"] == *sha {
                    continue;
                }
                let visible = hub
                    .run(&[
                        "for-each-ref",
                        "--count=1",
                        "--format=%(objectname)",
                        "--contains",
                        sha,
                        "refs/heads",
                    ])
                    .await
                    .map_err(problem)?;
                if !visible.status.success() || visible.stdout.is_empty() {
                    report["unsynced"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"agent":name,"commit":sha}));
                }
            }
            let (changed, excluded) = changes(&dir, &store.dir, &git, &tip).await?;
            if !changed.is_empty() {
                report["dirty"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"agent":name,"paths":changed}));
            }
            git.still_here().map_err(problem)?;
            opened.still_here().map_err(problem)?;
            if head(&git).await? != tip {
                return Err(problem("migration_changed"));
            }
            report["workspaces"][name] =
                json!({"identity":opened.id,"repository":git.id,"refs":refs,"excluded":excluded});
            Ok(())
        }
        .await;
        if let Err(e) = check {
            report["missing"]
                .as_array_mut()
                .unwrap()
                .push(json!({"agent":name,"error":e.to_string()}));
        }
    }
    Ok(())
}
