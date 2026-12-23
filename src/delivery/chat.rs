//! Read-only checks for a proposed delivery. Only locations from immutable
//! project mappings or local user input reach these functions. No repository
//! or filesystem inspection takes place on the mailbox worker.
use super::*;
use crate::orchestrator::git::{local::Repo, validate_git_branch_name};
use crate::snapshot::source;
use std::path::Path;

fn github_name(value: &str) -> Option<&str> {
    let path = value
        .strip_prefix("https://github.com/")
        .or_else(|| value.strip_prefix("git@github.com:"))?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    [owner, name]
        .into_iter()
        .all(|s| {
            !s.is_empty()
                && !s.starts_with('.')
                && !s.ends_with('.')
                && s.len() <= 100
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        .then_some(path)
}

// The repository and commit come from the same imported tree. Never
// substitute today's tip for the baseline the user actually approved.
async fn git_target(request: &Value) -> std::result::Result<Value, &'static str> {
    let m = &request["mapping"];
    let path = Path::new(m["location"].as_str().ok_or("missing_source_mapping")?);
    let outer = Repo::open(path)?;
    let bare = source::is_bare(path);
    let dir = if bare {
        path.to_path_buf()
    } else {
        path.join(".git")
    };
    let repo = source::repository(&dir).map_err(|_| "missing_source_mapping")?;
    if outer.path()? != path.to_str().unwrap_or_default()
        || (m["kind"] == "git" && m["identity"] != format!("{}/{}", outer.id, repo.id))
        || (m["kind"] == "git_delivery" && m["identity"] != repo.id)
    {
        return Err("git_repository_changed");
    }
    let base = if let Some(name) = request["base"].as_str() {
        format!("refs/heads/{name}")
    } else {
        repo.git(&["symbolic-ref", "--quiet", "HEAD"])
            .await
            .map_err(|_| "choose_base_branch")?
    };
    validate_git_branch_name(
        base.strip_prefix("refs/heads/")
            .ok_or("choose_base_branch")?,
    )
    .map_err(|_| "choose_base_branch")?;
    repo.local_paths(&base)?;
    let tip = repo
        .git(&["rev-parse", "--verify", &format!("{base}^{{commit}}")])
        .await
        .map_err(|_| "git_baseline_changed")?;
    if m["commit"] != tip {
        return Err("git_baseline_changed");
    }
    let repository = if request["method"] == "github" {
        let raw = repo
            .git(&[
                "config",
                "--local",
                "--no-includes",
                "--get-all",
                "remote.origin.url",
            ])
            .await
            .map_err(|_| "missing_github_mapping")?;
        github_name(&raw)
            .ok_or("missing_github_mapping")?
            .to_owned()
    } else {
        if !bare {
            return Err("requires_bare_repository");
        }
        outer.path()?.to_owned()
    };
    repo.still_here()?;
    outer.still_here()?;
    Ok(json!({"repository":repository,"base_ref":base}))
}

impl ControlPlaneHandle {
    pub(crate) async fn chat_delivery_inspection(&self, request: &Value) -> Result<Value> {
        let project = field(request, "project")?;
        let uid = field(request, "instance")?;
        let result = match request["operation"].as_str() {
            Some("delivery_mapping") => match git_target(request).await {
                Ok(target) => json!({"target":target}),
                Err(reason) => json!({"unavailable":reason}),
            },
            Some("delivery_local") => {
                let order = request["order"].clone();
                let (source, _) = self
                    .delivery_snapshot(project, uid, field(&order["source"], "snapshot_id")?)
                    .await?;
                let protected = self.delivery_roots(&order).await?;
                match blocking(move || local::plan(&order, &source, &protected)).await {
                    Ok(plan) => json!({"plan":plan}),
                    Err(_) => json!({"unavailable":"delivery_destination_unavailable"}),
                }
            }
            Some("delivery_review") => {
                let input = &request["reference"];
                if input["action"] != "delivery.preview" || input["expected_instance"] != uid {
                    return Err(Error::Invalid("invalid_delivery_request".into()));
                }
                match self.delivery_request(project, input).await {
                    Ok(preview) => json!({"review":preview}),
                    Err(Error::Conflict(reason)) if reason == "git_baseline_changed" => {
                        json!({"unavailable":"git_baseline_changed"})
                    }
                    Err(_) => json!({"unavailable":"delivery_preview_unavailable"}),
                }
            }
            _ => return Err(Error::Invalid("invalid_delivery_inspection".into())),
        };
        Ok(json!({"request":request,"result":result}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_one_uncredentialed_github_origin_can_seed_a_destination() {
        for remote in [
            "git@github.com:team/repo.git",
            "https://github.com/team/repo",
        ] {
            assert_eq!(github_name(remote), Some("team/repo"));
        }
        for remote in [
            "https://example.org/team/repo",
            "https://me@github.com/team/repo",
            "https://github.com/team/repo?key=abc",
            "https://github.com/team/repo\nhttps://github.com/a/b",
            "git@github.com:../a",
        ] {
            assert_eq!(github_name(remote), None);
        }
    }
}
