//! Local Git adapter. A user grant authorizes one new ref in a specific bare
//! repository. There is no push transport, merge or worktree update here.
mod candidate;
mod drift;
pub(super) mod github;
use super::{local, Archive, Report};
use crate::orchestrator::git::{
    delivery::{commit, no_linked_checkouts, require_history, symref},
    local::{Repo, Transaction},
    validate_git_branch_name,
};
use crate::snapshot::{source, tree};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use tokio::sync::Mutex;

/// Git also locks the base for a verify command. Keep same-repository
/// writers from contending with each other even for different targets.
/// Git's own atomic comparisons still protect against external writers.
#[derive(Default)]
pub(crate) struct GitLocks(Mutex<BTreeMap<String, Weak<Mutex<()>>>>);

impl GitLocks {
    async fn acquire(&self, repo: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.0.lock().await;
            locks.retain(|_, lock| lock.strong_count() != 0);
            locks.get(repo).and_then(Weak::upgrade).unwrap_or_else(|| {
                let lock = Arc::new(Mutex::new(()));
                locks.insert(repo.into(), Arc::downgrade(&lock));
                lock
            })
        };
        lock.lock_owned().await
    }
}

#[derive(Debug)]
pub(super) enum Error {
    Invalid(&'static str),
    Drift(String),
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<&'static str> for Error {
    fn from(msg: &'static str) -> Self {
        Self::Invalid(msg)
    }
}

impl Error {
    pub(super) fn reason(&self) -> String {
        match self {
            Self::Invalid(e) => e.to_string(),
            Self::Drift(_) => "git_baseline_changed".into(),
            Self::Io(e) => e.to_string(),
        }
    }
    pub(super) fn report(self) -> Report {
        if let Self::Drift(oid) = self {
            Report::Drifted(oid)
        } else {
            Report::Failed(self.reason())
        }
    }
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    repository: String,
    base_ref: String,
    target_ref: String,
    pull_request: Option<github::PullRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Baseline {
    revision: Option<u64>,
    delivery_id: Option<String>,
    snapshot_id: String,
    commit: String,
}

fn valid_hash(v: &str) -> bool {
    matches!(v.len(), 40 | 64) && tree::is_hex(v, v.len())
}

impl Destination {
    fn parse(r: &Value) -> Result<Self> {
        let d: Self = serde_json::from_value(r["destination"].clone())
            .map_err(|_| "invalid_git_destination")?;
        if r["method"] == "github" {
            github::validate(&d, r)?;
        } else if !local::destination(&d.repository, "git")
            || r["destination"].get("pull_request").is_some()
        {
            return Err("invalid_git_destination".into());
        }
        if d.base_ref.eq_ignore_ascii_case(&d.target_ref) {
            return Err("invalid_git_destination".into());
        }
        for name in [&d.base_ref, &d.target_ref] {
            let short = name
                .strip_prefix("refs/heads/")
                .ok_or("git_invalid_target_ref")?;
            validate_git_branch_name(short).map_err(|_| "git_invalid_target_ref")?;
        }
        Ok(d)
    }

    fn check_paths(&self, repo: &Repo, protected: &[PathBuf]) -> Result<()> {
        let path = Path::new(&self.repository);
        if path.canonicalize()? != path
            || repo.path()? != self.repository
            || protected
                .iter()
                .any(|root| path.starts_with(root) || root.starts_with(path))
            || !source::is_bare(path)
        {
            return Err("git_unavailable_destination".into());
        }
        source::check_location(path)?;
        repo.still_here()?;
        no_linked_checkouts(repo)?;
        for name in [&self.base_ref, &self.target_ref] {
            repo.local_paths(name)?;
        }
        for name in [
            "shallow",
            "commondir",
            "objects/info/alternates",
            "objects/info/http-alternates",
            "config.worktree",
        ] {
            repo.local_paths(name)?;
            if path.join(name).try_exists()? {
                return Err("git_unsupported_repository".into());
            }
        }
        Ok(())
    }

    async fn open(&self, protected: &[PathBuf]) -> Result<Repo> {
        let path = Path::new(&self.repository);
        let repo = source::repository(path)?;
        self.check_paths(&repo, protected)?;
        let keys = repo
            .git(&[
                "config",
                "--local",
                "--no-includes",
                "--name-only",
                "--list",
                "-z",
            ])
            .await?;
        if keys.split('\0').any(|k| {
            let k = k.to_ascii_lowercase();
            k.starts_with("include.")
                || k.starts_with("includeif.")
                || k.ends_with(".promisor")
                || matches!(
                    k.as_str(),
                    "core.worktree"
                        | "log.showsignature"
                        | "core.sshcommand"
                        | "core.alternaterefscommand"
                        | "extensions.partialclone"
                        | "extensions.worktreeconfig"
                        | "extensions.refstorage"
                )
        }) || repo.git(&["rev-parse", "--is-bare-repository"]).await? != "true"
        {
            return Err("git_unsupported_repository".into());
        }
        Ok(repo)
    }

    async fn compare(&self, repo: &Repo, base: &str, protected: &[PathBuf]) -> Result<()> {
        self.check_paths(repo, protected)?;
        if symref(repo, "HEAD")
            .await?
            .is_some_and(|h| h.eq_ignore_ascii_case(&self.target_ref))
        {
            return Err("git_target_checked_out".into());
        }
        let current = commit(repo, &self.base_ref)
            .await?
            .ok_or("git_base_missing")?;
        if current != base {
            return Err(Error::Drift(current));
        }
        if commit(repo, &self.target_ref).await?.is_some() {
            return Err("git_target_exists".into());
        }
        Ok(())
    }
}

pub(super) fn spec(r: &Value) -> std::result::Result<(Value, Value, Value), String> {
    let dest = Destination::parse(r).map_err(|e| e.reason())?;
    let b: Baseline =
        serde_json::from_value(r["baseline"].clone()).map_err(|_| "invalid_git_baseline")?;
    let valid = match (b.revision, b.delivery_id.as_deref()) {
        (Some(n), None) => n > 0 && r["baseline"].get("delivery_id").is_none(),
        (None, Some(d)) => {
            d.strip_prefix("D-").is_some_and(|s| tree::is_hex(s, 32))
                && r["baseline"].get("revision").is_none()
        }
        _ => false,
    };
    if !valid || !tree::is_hex(&b.snapshot_id, 32) || !valid_hash(&b.commit) {
        return Err("invalid_git_baseline".into());
    }
    let actions = if r["method"] == "github" {
        if dest.pull_request.is_some() {
            json!(["create_branch", "push", "open_pr"])
        } else {
            json!(["create_branch", "push"])
        }
    } else {
        json!(["create_branch"])
    };
    Ok((r["destination"].clone(), actions, r["baseline"].clone()))
}

pub(super) struct Staged {
    dest: Destination,
    repo: Repo,
    pack: File,
    pub seal: Value,
}

pub(super) async fn prepare(
    order: &Value,
    source: Archive,
    scratch: &Path,
    protected: &[PathBuf],
) -> Result<Staged> {
    let dest = Destination::parse(order)?;
    let base = order["baseline"]["commit"]
        .as_str()
        .filter(|v| valid_hash(v))
        .ok_or("invalid_git_baseline")?;
    let repo = dest.open(protected).await?;
    if order["baseline"]["repository_id"]
        .as_str()
        .is_some_and(|id| repo.id != id)
    {
        return Err("git_repository_changed".into());
    }
    if let Some(id) = order["authorization"]["plan"]["repository_id"].as_str() {
        if order["state"] == "PREPARING" && repo.id != id {
            return Err("git_repository_changed".into());
        }
    }
    dest.compare(&repo, base, protected).await?;
    require_history(&repo, base).await?;
    let (pack, proof) = candidate::build(order, &repo, base, source, scratch).await?;
    dest.compare(&repo, base, protected).await?;
    let mut plan = proof;
    plan["method"] = json!("git");
    plan["destination"] = order["destination"].clone();
    plan["repository_id"] = json!(repo.id);
    plan["base_ref"] = json!(dest.base_ref);
    plan["target_ref"] = json!(dest.target_ref);
    plan["expected_old"] = Value::Null;
    let seal = json!({"identity":repo.id,"plan":plan});
    Ok(Staged {
        dest,
        repo,
        pack,
        seal,
    })
}

impl Staged {
    /// Installation adds only verified objects, before any ref transaction.
    /// It is safe to repeat if interrupted. A commit requires another gate
    /// while Git holds both the base and the absent target in one transaction.
    async fn ready(self, order: &Value, protected: &[PathBuf]) -> Result<Ready> {
        let plan = &self.seal["plan"];
        if *plan != order["authorization"]["plan"] {
            return Err("delivery_preview_changed".into());
        }
        let base = plan["base_commit"].as_str().ok_or("git_base_missing")?;
        let oid = plan["commit"]
            .as_str()
            .ok_or("git_delivery_missing_commit")?;
        let op = order["operation_id"]
            .as_str()
            .ok_or("missing_operation_id")?;
        let d = self.dest;
        let repo = self.repo;
        // The full compare immediately preceded the authority check. Do
        // not run slow Git subprocesses between that check and installation.
        d.check_paths(&repo, protected)?;
        repo.install(self.pack).await?;
        require_history(&repo, oid).await?;
        d.compare(&repo, base, protected).await?;
        let cmd = format!(
            "verify {} {base}\ncreate {} {oid}\n",
            d.base_ref, d.target_ref
        );
        let transaction = repo.lock(&cmd, &format!("mpa:{op}")).await;
        // Also surface drift when Git rejected the compare-and-swap.
        d.compare(&repo, base, protected).await?;
        Ok(Ready {
            cas: transaction?,
            repo,
            dest: d,
            seal: self.seal,
        })
    }
}

struct Ready {
    cas: Transaction,
    repo: Repo,
    dest: Destination,
    seal: Value,
}

pub(super) async fn observe(
    order: &Value,
    seal: &Value,
    protected: &[PathBuf],
    scratch: &Path,
) -> Result<()> {
    let d = Destination::parse(order)?;
    let repo = d.open(protected).await?;
    let plan = &seal["plan"];
    let oid = plan["commit"]
        .as_str()
        .filter(|v| valid_hash(v))
        .ok_or("git_invalid_commit")?;
    let id = order["operation_id"]
        .as_str()
        .ok_or("invalid_operation_id")?;
    if repo.id != seal["identity"]
        || repo.id != plan["repository_id"]
        || plan["target_ref"] != d.target_ref
        || plan["destination"] != order["destination"]
    {
        return Err("git_repository_changed".into());
    }
    let proof = || async {
        d.check_paths(&repo, protected)?;
        if commit(&repo, &d.target_ref).await?.as_deref() != Some(oid)
            || repo
                .git(&[
                    "reflog",
                    "show",
                    "-n",
                    "1",
                    "--format=%H%x00%gs",
                    &d.target_ref,
                    "--",
                ])
                .await?
                != format!("{oid}\0mpa:{id}")
        {
            return Err(Error::Invalid("git_receipt_unconfirmed"));
        }
        Ok(())
    };
    proof().await?;
    let scan = source::commit(&repo, oid, scratch).await?;
    if !scan.issues.is_empty()
        || scan.archive.root()? != order["source"]["root"]
        || repo.git(&["rev-parse", &format!("{oid}^{{tree}}")]).await? != plan["tree"]
        || repo
            .git(&["rev-list", "--parents", "-n", "1", oid, "--"])
            .await?
            != format!(
                "{oid} {}",
                plan["base_commit"].as_str().ok_or("git_base_missing")?
            )
    {
        return Err("git_receipt_content_changed".into());
    }
    proof().await
}

// Adapter failures before sending commit are definite. A lost commit reply
// requires the same ref, commit and reflog evidence as a restart.
impl Ready {
    async fn publish(
        self,
        o: &Value,
        protected: &[PathBuf],
        scratch: &Path,
        lock: tokio::sync::OwnedMutexGuard<()>,
    ) -> Report {
        if let Err(e) = self.dest.check_paths(&self.repo, protected) {
            let _ = self.cas.abort().await;
            return Report::Failed(e.reason());
        }
        let _outcome = self.cas.commit().await;
        drop(lock);
        match observe(o, &self.seal, protected, scratch).await {
            Ok(()) => Report::Confirmed(self.seal),
            Err(e) => Report::Unknown(e.reason()),
        }
    }
}

impl super::ControlPlaneHandle {
    pub(super) async fn delivery_changes(&self, o: &Value, r: &Value) -> super::Result<Value> {
        use super::field;
        let project = field(o, "project")?;
        let uid = field(o, "uid")?;
        let (base, _) = self
            .delivery_snapshot(project, uid, field(&o["baseline"], "snapshot_id")?)
            .await?;
        let (source, _) = self
            .delivery_snapshot(project, uid, field(&o["source"], "snapshot_id")?)
            .await?;
        let offset = r["offset"].as_u64().unwrap_or_default() as usize;
        super::blocking(move || {
            let paths = candidate::changed(&base, &source);
            let items=paths.iter().skip(offset).take(128).map(|path| {
                json!({"path":path,"before":base.tree.get(path),"after":source.tree.get(path)})
            }).collect::<Vec<_>>();
            let end = offset + items.len();
            Ok(
                json!({"items":items,"next":(end<paths.len()).then_some(end),
               "changes_sha256":crate::store::sha256_hex(&json!(paths).to_string())}),
            )
        })
        .await
    }

    pub(super) async fn dispatch_git(&self, o: &Value) -> super::Result<Value> {
        let mut result = if o["method"] == "github" {
            self.publish_github(o).await?
        } else {
            self.publish_branch(o).await?
        };
        if result["state"] == "DRIFTED" {
            // The pause is durable even if the changed tree cannot be read.
            // Release the Git and snapshot read locks before saving input.
            let request = json!({"action":"delivery.capture","id":o["id"],"expected_instance":o["uid"],
                "operation_id":o["operation_id"],"serial":result["serial"]});
            match self
                .read_drift(
                    super::field(o, "project")?,
                    super::field(o, "uid")?,
                    &request,
                    true,
                )
                .await
            {
                Ok(saved) => return Ok(saved),
                Err(e) => result["capture_error"] = json!(e.to_string()),
            }
        }
        Ok(result)
    }

    async fn publish_branch(&self, o: &Value) -> super::Result<Value> {
        use super::{field, Event};
        let project = field(o, "project")?;
        let uid = field(o, "uid")?;
        let finish = |report| {
            self.delivery_event(
                project,
                uid,
                Event::Finish {
                    order: o.clone(),
                    report,
                    reconciled: false,
                },
            )
        };
        let gate = |seal| {
            self.delivery_event(
                project,
                uid,
                Event::Fence {
                    order: o.clone(),
                    seal,
                },
            )
        };
        let (source, scratch) = match self
            .delivery_snapshot(project, uid, field(&o["source"], "snapshot_id")?)
            .await
        {
            Ok(data) => data,
            Err(e) => return finish(Report::Failed(e.to_string())).await,
        };
        let permit = self.snapshot_lock.read().await;
        let roots = match self.delivery_roots(o).await {
            Ok(roots) => roots,
            Err(e) => return finish(Report::Failed(e.to_string())).await,
        };
        let staged = match prepare(o, source, &scratch, &roots).await {
            Ok(staged) => staged,
            Err(e) => return finish(e.report()).await,
        };
        // Do not block unrelated snapshots in the publication queue.
        drop(permit);
        let lock = self.git_publications.acquire(&staged.repo.id).await;
        let _permit = self.snapshot_lock.read().await;
        let roots = match self.delivery_roots(o).await {
            Ok(roots) => roots,
            Err(e) => return finish(Report::Failed(e.to_string())).await,
        };
        if let Err(e) = staged
            .dest
            .compare(
                &staged.repo,
                field(&staged.seal["plan"], "base_commit")?,
                &roots,
            )
            .await
        {
            return finish(e.report()).await;
        }
        if let Some(stopped) = gate(None).await?.get("stopped") {
            return Ok(stopped.clone());
        }
        let ready = match staged.ready(o, &roots).await {
            Ok(ready) => ready,
            Err(e) => return finish(e.report()).await,
        };
        let roots = match self.delivery_roots(o).await {
            Ok(roots) => roots,
            Err(e) => return finish(Report::Failed(e.to_string())).await,
        };
        if let Some(stopped) = gate(Some(ready.seal.clone())).await?.get("stopped") {
            let _ = ready.cas.abort().await;
            return Ok(stopped.clone());
        }
        finish(ready.publish(o, &roots, &scratch, lock).await).await
    }
}
