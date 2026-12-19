//! Only publish a new branch and optionally open a same-repository PR.
//! The authenticated transport has no update, merge, close or deploy operation.
mod client;
use super::*;
use crate::delivery::{field, Event};
pub(super) use client::Remote;
use std::os::unix::fs::PermissionsExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PullRequest {
    title: String,
}

pub(super) fn validate(d: &Destination, r: &Value) -> Result<()> {
    let valid = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && !part.starts_with('.')
            && !part.ends_with('.')
            && !part.ends_with(".git")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let (owner, repo) = d
        .repository
        .split_once('/')
        .ok_or("invalid_github_repository")?;
    if !valid(owner)
        || !valid(repo)
        || !tree::is_hex(r["baseline"]["commit"].as_str().unwrap_or_default(), 40)
        || [&d.base_ref, &d.target_ref].iter().any(|name| {
            !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
        })
    {
        return Err("invalid_github_destination".into());
    }
    match &d.pull_request {
        Some(pr)
            if pr.title.trim().is_empty()
                || pr.title.trim() != pr.title
                || pr.title.len() > 240
                || pr.title.chars().any(char::is_control) =>
        {
            Err("invalid_pull_request".into())
        }
        None if r["destination"].get("pull_request").is_some() => {
            Err("invalid_pull_request".into())
        }
        _ => Ok(()),
    }
}

// Fetch just the approved ref with no checkout. The caller verifies the
// commit and the snapshot bytes before using any object as a base.
pub(super) struct Mirror {
    pub repo: Repo,
    _dir: tempfile::TempDir,
}

impl Remote {
    pub(super) async fn mirror(&self, scratch: &Path, base: &str, tip: &str) -> Result<Mirror> {
        let dir = tempfile::Builder::new()
            .prefix(".github-delivery-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(scratch)?;
        let repo = Repo::open(dir.path())?;
        repo.git(&[
            "init",
            "--bare",
            "--template=",
            "--initial-branch=base",
            "--object-format=sha1",
        ])
        .await?;
        let mirror = Mirror { repo, _dir: dir };
        let fetch = [
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
        ];
        let target = format!("{}:refs/heads/base", self.dest.base_ref);
        if !self
            .transport(&mirror, &fetch, &[&target])
            .await?
            .status
            .success()
        {
            return Err("github_fetch_failed".into());
        }
        let current = commit(&mirror.repo, "refs/heads/base")
            .await?
            .ok_or("git_base_missing")?;
        if current != tip {
            return Err(Error::Drift(current));
        }
        if base != tip
            && !mirror
                .repo
                .run(&["cat-file", "-e", base])
                .await?
                .status
                .success()
            && !self
                .transport(&mirror, &fetch, &[base])
                .await?
                .status
                .success()
        {
            return Err("git_history_unavailable".into());
        }
        require_history(&mirror.repo, base).await?;
        Ok(mirror)
    }

    async fn plan(&self, o: &Value, source: Archive, scratch: &Path) -> Result<(Mirror, Value)> {
        let base = o["baseline"]["commit"]
            .as_str()
            .ok_or("invalid_git_baseline")?;
        self.base(base).await?;
        let mirror = self.mirror(scratch, base, base).await?;
        let (pack, mut plan) = candidate::build(o, &mirror.repo, base, source, scratch).await?;
        mirror.repo.install(pack).await?;
        let oid = plan["commit"].as_str().ok_or("git_candidate_missing")?;
        require_history(&mirror.repo, oid).await?;
        plan["method"] = json!("github");
        plan["required_actions"] = if o["step"] == "open_pr" {
            json!(["open_pr"])
        } else {
            o["actions"].clone()
        };
        plan["repository_id"] = json!(self.id);
        plan["destination"] = o["destination"].clone();
        plan["target_ref"] = json!(self.dest.target_ref);
        plan["base_ref"] = json!(self.dest.base_ref);
        plan["expected_old"] = Value::Null;
        plan["operation_id"] = o["operation_id"].clone();
        if let Some(pr) = &self.dest.pull_request {
            let id = o["pr_operation_id"]
                .as_str()
                .filter(|s| tree::is_hex(s, 32))
                .ok_or("invalid_operation_id")?;
            plan["pr_operation_id"] = json!(id);
            plan["pull_request"] = json!({"title":pr.title,
                "head":self.dest.target_ref.strip_prefix("refs/heads/").ok_or("git_invalid_target_ref")?,
                "base":self.dest.base_ref.strip_prefix("refs/heads/").ok_or("git_invalid_target_ref")?,
                "body":format!("Deliver approved version {}.\n\n<!-- mpa:{id} -->",o["source"]["revision"]),
                "maintainer_can_modify":false});
        }
        Ok((mirror, plan))
    }

    async fn check(&self, o: &Value, plan: &Value) -> Result<()> {
        self.identify().await?;
        if o["step"] == "push" {
            self.absent().await?;
        } else {
            if o["pushed"]["commit"] != plan["commit"]
                || o["pushed"]["identity"] != self.id
                || o["pushed"]["operation_id"] != o["operation_id"]
            {
                return Err("delivery_push_unconfirmed".into());
            }
            if self.search(o, plan).await?.is_some() {
                return Err("github_pr_exists".into());
            }
            self.branch(o, plan).await?;
        }
        self.base(
            o["baseline"]["commit"]
                .as_str()
                .ok_or("invalid_git_baseline")?,
        )
        .await
    }

    async fn issue(&self, o: &Value, mirror: Option<Mirror>, mut seal: Value) -> Report {
        let plan = &seal["plan"];
        if let Some(mirror) = mirror {
            // An empty explicit lease is create-only. Never update the
            // target even if it would have been a fast-forward.
            let lease = format!("--force-with-lease={}:", self.dest.target_ref);
            let spec = format!(
                "{}:{}",
                plan["commit"].as_str().unwrap_or_default(),
                self.dest.target_ref
            );
            let sent = self
                .transport(
                    &mirror,
                    &[
                        "push",
                        "--porcelain",
                        "--no-verify",
                        "--recurse-submodules=no",
                        &lease,
                    ],
                    &[&spec],
                )
                .await;
            if let Ok(result) = sent {
                if !result.status.success()
                    && result.stdout.split(|b| *b == b'\n').any(|line| {
                        line.starts_with(b"!\t")
                            && line.split(|b| *b == b'\t').nth(2).is_some_and(|status| {
                                status.starts_with(b"[rejected]")
                                    || status.starts_with(b"[remote rejected]")
                            })
                    })
                {
                    return Report::Failed("github_push_rejected".into());
                }
            }
        } else {
            match self.create(o, plan).await {
                Ok(pr) => seal["pull_request"] = pr,
                Err(r) => return r,
            }
        }
        if self.identify().await.is_err() || self.branch(o, &seal["plan"]).await.is_err() {
            return Report::Unknown("github_delivery_unconfirmed".into());
        }
        Report::Confirmed(seal)
    }
}

pub(in crate::delivery) async fn preview(
    o: &Value,
    source: Archive,
    scratch: &Path,
    state: &Path,
) -> Result<Value> {
    let remote = Remote::open(o, state).await?;
    let (_mirror, plan) = remote.plan(o, source, scratch).await?;
    remote.check(o, &plan).await?;
    Ok(plan)
}

pub(in crate::delivery) async fn observe(o: &Value, state: &Path) -> Result<Value> {
    let mut seal = o["issued"]["seal"].clone();
    let plan = &seal["plan"];
    let remote = Remote::open(o, state).await?;
    if plan != &o["authorization"]["plan"] || seal["identity"] != remote.id {
        return Err("github_evidence_mismatch".into());
    }
    remote.branch(o, plan).await?;
    if o["step"] == "open_pr" {
        let pr = remote
            .search(o, plan)
            .await?
            .ok_or("github_pr_unconfirmed")?;
        if o["receipt"]["pull_request"].is_object() && o["receipt"]["pull_request"] != pr {
            return Err("github_pr_mismatch".into());
        }
        seal["pull_request"] = pr;
    }
    remote.identify().await?;
    Ok(seal)
}

impl crate::control_plane::ControlPlaneHandle {
    pub(super) async fn publish_github(&self, o: &Value) -> crate::delivery::Result<Value> {
        let result = self.github_step(o).await?;
        if o["step"] != "push" || result["state"] != "QUEUED" || result["step"] != "open_pr" {
            return Ok(result);
        }
        // The first receipt is durable before attempting to claim a PR.
        // Another scheduler may already own the next step.
        let next = self
            .delivery_event(field(o, "project")?, field(o, "uid")?, Event::Claim(result))
            .await?;
        if let Some(claimed) = next.get("delivery") {
            return self.github_step(claimed).await;
        }
        Ok(next)
    }

    async fn github_step(&self, o: &Value) -> crate::delivery::Result<Value> {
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
        let input = if o["step"] == "push" {
            match self
                .delivery_snapshot(project, uid, field(&o["source"], "snapshot_id")?)
                .await
            {
                Ok(input) => Some(input),
                Err(e) => return finish(Report::Failed(e.to_string())).await,
            }
        } else {
            None
        };
        let prepare = async {
            let remote = Remote::open(o, self.state_dir()).await?;
            let (mirror, plan) = if let Some((source, scratch)) = input {
                let (mirror, plan) = remote.plan(o, source, &scratch).await?;
                (Some(mirror), plan)
            } else {
                (None, o["authorization"]["plan"].clone())
            };
            if plan != o["authorization"]["plan"] {
                return Err(Error::Invalid("delivery_preview_changed"));
            }
            let lock = self.git_publications.acquire(&remote.id).await;
            remote.check(o, &plan).await?;
            remote.recheck_credential(self.state_dir())?;
            let seal = json!({"plan":plan,"identity":remote.id});
            Ok((remote, mirror, seal, lock))
        }
        .await;
        let (remote, mirror, seal, _lock) = match prepare {
            Ok(staged) => staged,
            Err(e) => return finish(e.report()).await,
        };
        let result = self
            .delivery_event(
                project,
                uid,
                Event::Fence {
                    order: o.clone(),
                    seal: Some(seal.clone()),
                },
            )
            .await?;
        if let Some(stop) = result.get("stopped") {
            return Ok(stop.clone());
        }
        finish(remote.issue(o, mirror, seal).await).await
    }
}
