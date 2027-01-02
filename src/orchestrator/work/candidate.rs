//! Only object identifiers selected by the mailbox actor reach storage.
//! In particular no model input is used as a Git revision or filesystem path.
use super::{ControlPlaneHandle, W};
use crate::snapshot::tree::{self, Archive};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncReadExt, time::timeout};
mod lines;

const MAX_FILE: usize = 512 * 1024;
const MAX_INDEX: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Page(usize, usize);
impl Page {
    fn parse(r: &Value) -> Result<Self, String> {
        let num = |key: &str, default| match r.get(key) {
            None => Ok(default),
            Some(v) => v
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .ok_or("invalid_candidate_page".to_owned()),
        };
        let limit = num("limit", 40)?;
        if !(1..=100).contains(&limit) {
            return Err("invalid_candidate_page".into());
        }
        Ok(Self(num("offset", 0)?, limit))
    }
    fn output(self, items: Vec<Value>, total: usize) -> Value {
        let end = self.0.saturating_add(items.len());
        json!({"items":items,"offset":self.0,"total":total,"next":(end<total).then_some(end),
            "truncated":end<total || items.iter().any(|r|r["truncated"]==true)})
    }
}

fn path_allowed(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 3072
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
        && name
            .split('/')
            .all(|s| !matches!(s, "" | "." | "..") && !tree::excluded(s))
}

pub(super) fn oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(super) async fn git(hub: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>, String> {
    let read = async {
        let repo =
            crate::snapshot::source::repository(hub).map_err(|_| "candidate_git_unavailable")?;
        let mut child = repo
            .command(args)
            .spawn()
            .map_err(|_| "candidate_git_unavailable")?;
        let mut out = vec![];
        child
            .stdout
            .take()
            .ok_or("missing_git_output")?
            .take(limit as u64 + 1)
            .read_to_end(&mut out)
            .await
            .map_err(|_| "candidate_read_failed")?;
        if out.len() > limit {
            return Err("candidate_size_limit");
        }
        if !child.wait().await.is_ok_and(|s| s.success()) {
            return Err("candidate_object_unavailable");
        }
        Ok(out)
    };
    timeout(Duration::from_secs(15), read)
        .await
        .map_err(|_| "candidate_timeout")?
        .map_err(str::to_owned)
}

enum Source {
    Git(PathBuf),
    Snapshot(Archive),
}
struct Index {
    files: BTreeMap<String, (bool, String)>,
    source: Source,
}
impl Index {
    async fn open(cp: &ControlPlaneHandle, job: &Value, id: &Value) -> Result<Self, String> {
        let id = id.as_str().ok_or("missing_candidate_version")?;
        if job["snapshot"].is_object() {
            let archive = cp
                .read_candidate_archive(job, id)
                .await
                .map_err(|e| e.code().to_owned())?;
            let files = archive
                .tree
                .iter()
                .filter(|(path, e)| matches!(e.0, 'f' | 'x') && path_allowed(path))
                .map(|(path, e)| (path.clone(), (e.0 == 'x', e.1.clone())))
                .collect();
            Ok(Self {
                files,
                source: Source::Snapshot(archive),
            })
        } else {
            if !oid(id) {
                return Err("invalid_candidate_version".into());
            }
            let hub = cp
                .orchestrator()
                .paths
                .hub_git_dir(job["project"].as_str().ok_or("missing_project")?)?;
            let listing = git(&hub, &["ls-tree", "-r", "--full-tree", "-z", id], MAX_INDEX).await?;
            let mut files = BTreeMap::new();
            for entry in listing.split(|&b| b == 0).filter(|s| !s.is_empty()) {
                let Ok(s) = std::str::from_utf8(entry) else {
                    return Err("unsupported_candidate_filename".into());
                };
                let (metadata, path) = s.split_once('\t').ok_or("invalid_git_tree")?;
                let mut parts = metadata.split_ascii_whitespace();
                let mode = parts.next().ok_or("invalid_git_tree")?;
                if !matches!(mode, "100644" | "100755")
                    || parts.next() != Some("blob")
                    || !path_allowed(path)
                {
                    continue;
                }
                let blob = parts.next().filter(|s| oid(s)).ok_or("invalid_git_tree")?;
                files.insert(path.into(), (mode == "100755", blob.into()));
                if files.len() > 50_000 {
                    return Err("candidate_size_limit".into());
                }
            }
            Ok(Self {
                files,
                source: Source::Git(hub),
            })
        }
    }
    async fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        let Some((_, blob)) = self.files.get(path) else {
            return Ok(vec![]);
        };
        match &self.source {
            Source::Git(hub) => git(hub, &["cat-file", "blob", blob], MAX_FILE).await,
            Source::Snapshot(a) => {
                let b = a.blobs.get(blob).ok_or("missing_candidate_blob")?.clone();
                if b.size > MAX_FILE as u64 {
                    return Err("candidate_size_limit".into());
                }
                tokio::task::spawn_blocking(move || b.range(0, MAX_FILE))
                    .await
                    .map_err(|_| "candidate_read_failed")?
                    .map_err(|_| "candidate_read_failed".into())
            }
        }
    }
}

async fn render(
    cp: &ControlPlaneHandle,
    job: &Value,
    view: &Value,
    r: &Value,
) -> Result<(Value, Option<String>), String> {
    let page = Page::parse(r)?;
    let side = match r.get("side") {
        None => "candidate",
        Some(v) if v == "candidate" => "candidate",
        Some(v) if v == "baseline" => "baseline",
        _ => return Err("invalid_candidate_side".into()),
    };
    let path = match r.get("path") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| path_allowed(s))
                .ok_or("invalid_candidate_path")?,
        ),
    };
    let action = r["action"].as_str().ok_or("invalid_candidate_action")?;
    if action == "evidence" && path.is_none() {
        return Ok((json!({}), None));
    }
    if action == "diff" && side != "candidate" {
        return Err("invalid_candidate_side".into());
    }
    let source = Index::open(cp, job, &view[side]).await?;
    let mut checkpoint = None;
    let mut result = match action {
        "tree" => {
            let paths: Vec<_> = source
                .files
                .iter()
                .filter(|(p, _)| {
                    path.is_none_or(|s| {
                        *p == s || p.strip_prefix(s).is_some_and(|v| v.starts_with('/'))
                    })
                })
                .collect();
            page.output(
                paths
                    .iter()
                    .skip(page.0)
                    .take(page.1)
                    .map(|(name, (executable, _))| json!({"path":name,"executable":executable}))
                    .collect(),
                paths.len(),
            )
        }
        "file" => {
            let name = path
                .filter(|s| source.files.contains_key(*s))
                .ok_or("candidate_file_not_found")?;
            let data = lines::file(&source.read(name).await?, page)?;
            // The opened immutable blob identifies the work. A new page,
            // path alias or review timestamp cannot renew it a second time.
            if data["items"].as_array().is_some_and(|v| !v.is_empty()) {
                checkpoint = Some(format!("candidate:{}", source.files[name].1));
            }
            data
        }
        "diff" => {
            let base = Index::open(cp, job, &view["baseline"]).await?;
            if let Some(name) = path {
                if !source.files.contains_key(name) && !base.files.contains_key(name) {
                    return Err("candidate_file_not_found".into());
                }
                lines::diff(&base.read(name).await?, &source.read(name).await?, page)?
            } else {
                let changes: BTreeSet<_> = base
                    .files
                    .keys()
                    .chain(source.files.keys())
                    .filter(|p| base.files.get(*p) != source.files.get(*p))
                    .collect();
                page.output(
                    changes
                        .iter()
                        .skip(page.0)
                        .take(page.1)
                        .map(|p| {
                            let kind = if !base.files.contains_key(*p) {
                                "add"
                            } else if !source.files.contains_key(*p) {
                                "remove"
                            } else {
                                "modify"
                            };
                            json!({"path":p,"kind":kind})
                        })
                        .collect(),
                    changes.len(),
                )
            }
        }
        _ => return Err("invalid_candidate_action".into()),
    };
    result["side"] = json!(side);
    result["path"] = json!(path);
    Ok((result, checkpoint))
}

impl ControlPlaneHandle {
    pub(super) async fn inspect_candidate(&self, job: &Value, r: &Value) -> Result<Value, String> {
        // Reader authorization and revalidation may both inspect a file.
        // Only a completed authorized answer advances that parent attempt.
        Ok(self.open_candidate(job, r, false).await?.0)
    }

    pub(super) async fn read_candidate(&self, job: &Value, r: &Value) -> Result<Value, String> {
        let (result, checkpoint) = self.open_candidate(job, r, true).await?;
        if let Some(key) = checkpoint {
            let run = job["run"].as_str().ok_or("missing_run")?;
            self.observe_attempt(run, super::AttemptUpdate::Evidence(key))
                .await?;
        }
        Ok(result)
    }

    async fn open_candidate(
        &self,
        job: &Value,
        r: &Value,
        direct: bool,
    ) -> Result<(Value, Option<String>), String> {
        if r.as_object().is_none_or(|m| {
            m.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "op" | "token"
                        | "agent_id"
                        | "action"
                        | "path"
                        | "offset"
                        | "limit"
                        | "order_id"
                        | "side"
                        | "version"
                )
            })
        }) {
            return Err("invalid_candidate_request".into());
        }
        let order = r
            .get("order_id")
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or("invalid_order_id")
            })
            .transpose()?;
        let inspect = |opened| W::InspectCandidate {
            run: job["run"].as_str().unwrap_or_default().into(),
            actor: job["owner"].as_str().unwrap_or_default().into(),
            order: order.clone(),
            direct,
            opened,
        };
        let view = self
            .work(inspect(None))
            .await
            .map_err(|e| e.code().to_owned())?;
        if r.get("version").is_some_and(|v| v != &view["version"]) {
            return Err("stale_child_review".into());
        }
        let (data, checkpoint) = render(self, job, &view, r).await?;
        let mut result = self
            .work(inspect(Some(view)))
            .await
            .map_err(|e| e.code().to_owned())?;
        if result.get("joint_review").is_some() {
            if !direct || !result["review_ref"].is_string() {
                return Err("stale_child_review".into());
            }
            result["review_instructions"] = json!(concat!(
                "Review the authorized comparison by input index. It does not accept or publish another project. ",
                "Only when matches is true and the comparison meets the assignment, put this review_ref on the child's accept action. ",
                "For a failed comparison do not accept. Report the gap or request rework. Keep the checks private."
            ));
        }
        result["data"] = data;
        Ok((result, checkpoint))
    }
}

// A Git verification never touches a previous member checkout. The verifier
// sees the pinned committed tree, without a repository or push capability.
pub(super) struct Verification {
    dir: tempfile::TempDir,
    root: String,
}

impl Verification {
    pub(super) async fn prepare(hub: &Path, sha: &str, base: &Path) -> Result<Self, String> {
        let repo =
            crate::snapshot::source::repository(hub).map_err(|_| "invalid_verification_hub")?;
        let dir = tempfile::Builder::new()
            .prefix("verify-")
            .tempdir_in(base)
            .map_err(|_| "verification_workspace_unavailable")?;
        let files = crate::snapshot::source::commit(&repo, sha, dir.path())
            .await
            .map_err(|_| "missing_verification_commit")?;
        if !files.issues.is_empty() || !files.excluded.is_empty() {
            return Err("unsupported_verification_input".into());
        }
        tokio::task::spawn_blocking(move || {
            let root = files.archive.root()?;
            let workspace = dir.path().join("source");
            files.archive.restore(&workspace, dir.path())?;
            files.archive.review_permissions(&workspace, true)?;
            Ok::<_, std::io::Error>(Self { dir, root })
        })
        .await
        .map_err(|_| "verification_workspace_unavailable")?
        .map_err(|_| "verification_workspace_unavailable".into())
    }
    pub(super) fn workspace(&self) -> PathBuf {
        self.dir.path().join("source")
    }
    pub(super) async fn finish(self, stopped: bool) -> Result<(), String> {
        if !stopped {
            let _ = self.dir.keep();
            return Err("verification_host_not_stopped".into());
        }
        tokio::task::spawn_blocking(move || {
            let path = self.workspace();
            let scan = tree::scan_run(&path, self.dir.path());
            if let Ok(files) = scan {
                if files.issues.is_empty()
                    && files.excluded.iter().all(|p| p == "target")
                    && files.archive.root().ok().as_ref() == Some(&self.root)
                    && files.archive.review_permissions(&path, false).is_ok()
                {
                    return Ok(());
                }
            }
            let _ = self.dir.keep();
            Err("verification_tree_changed".into())
        })
        .await
        .map_err(|_| "verification_check_failed")?
    }
}

#[cfg(test)]
#[tokio::test]
async fn unconfirmed_verifier_retains_the_tree_for_recovery() {
    let parent = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir_in(parent.path()).unwrap();
    let verifier = Verification {
        dir,
        root: String::new(),
    };
    let path = verifier.workspace();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        verifier.finish(false).await.unwrap_err(),
        "verification_host_not_stopped"
    );
    assert!(path.is_dir());
}
