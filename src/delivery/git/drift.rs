//! Inspect a changed external base as untrusted input. The captured delta
//! can be integrated and tested but carries no publication authority.
use super::*;
use crate::control_plane::{ControlError, ControlPlaneHandle};
use crate::delivery::{field, Event};
use crate::snapshot::{External, Snapshot, Source, FORMAT};
use crate::store::sha256_hex;

struct Input {
    snapshot: Snapshot,
    archive: Archive,
    preview: Value,
}

async fn remote(o: &Value, scratch: &Path, offset: usize, state: &Path) -> Result<Input> {
    let remote = github::Remote::open(o, state).await?;
    let tip = remote
        .tip(&remote.dest.base_ref)
        .await?
        .ok_or("git_base_missing")?;
    let old = o["baseline"]["commit"]
        .as_str()
        .ok_or("invalid_git_baseline")?;
    let mirror = remote.mirror(scratch, old, &tip).await?;
    let input = compare(o, scratch, offset, &mirror.repo, &remote.id, &tip).await?;
    remote.identify().await?;
    remote.base(&tip).await?;
    Ok(input)
}

async fn inspect(o: &Value, scratch: &Path, protected: &[PathBuf], offset: usize) -> Result<Input> {
    let dest = Destination::parse(o)?;
    let repo = dest.open(protected).await?;
    for previous in [&o["authorization"]["plan"], &o["baseline"], &o["external"]] {
        if previous["repository_id"]
            .as_str()
            .is_some_and(|id| repo.id != id)
        {
            return Err("git_repository_changed".into());
        }
    }
    let tip = commit(&repo, &dest.base_ref)
        .await?
        .ok_or("git_base_missing")?;
    let input = compare(o, scratch, offset, &repo, &repo.id, &tip).await?;
    dest.check_paths(&repo, protected)?;
    if commit(&repo, &dest.base_ref).await?.as_ref() != Some(&tip) {
        return Err("git_baseline_changed".into());
    }
    Ok(input)
}

async fn compare(
    o: &Value,
    scratch: &Path,
    offset: usize,
    repo: &Repo,
    identity: &str,
    tip: &str,
) -> Result<Input> {
    let dest = Destination::parse(o)?;
    let old = o["baseline"]["commit"]
        .as_str()
        .filter(|s| valid_hash(s))
        .ok_or("invalid_git_baseline")?;
    if tip == old {
        return Err("git_baseline_unchanged".into());
    }
    // A rewritten history is displayed as a full three-way input too.
    // The user can explicitly decide whether to integrate it.
    require_history(repo, tip).await?;
    let base = source::commit(repo, old, scratch).await?;
    if !base.issues.is_empty() || base.archive.root()? != o["baseline"]["root"] {
        return Err("git_baseline_content_mismatch".into());
    }
    let current = source::commit(repo, tip, scratch).await?;
    if !current.issues.is_empty() {
        return Err("git_external_tree_rejected".into());
    }
    let excluded = current.excluded.len();
    let (archive, root, paths, items) = tokio::task::spawn_blocking(move || {
        local::validate(&current.archive)?;
        let root = current.archive.root()?;
        let paths = candidate::changed(&base.archive, &current.archive);
        let items=paths.iter().skip(offset).take(128).map(|path|json!({
            "path":path,"before":base.archive.tree.get(path),"after":current.archive.tree.get(path)
        })).collect::<Vec<_>>();
        Ok::<_, io::Error>((current.archive, root, paths, items))
    })
    .await
    .map_err(|_| "git_manifest_worker")??;
    let ff = repo.run(&["merge-base", "--is-ancestor", old, tip]).await?;
    if !matches!(ff.status.code(), Some(0 | 1)) {
        return Err("git_history_unavailable".into());
    }
    let mut len = 0;
    let sample = paths
        .iter()
        .take(128)
        .take_while(|p| {
            len += p.len();
            len <= 8192
        })
        .collect::<Vec<_>>();
    let plan = json!({"delivery_id":o["id"],"operation_id":o["operation_id"],"base":o["baseline"]["snapshot_id"],
        "base_commit":old,"commit":tip,"root":root,"repository_id":identity,
        "base_ref":dest.base_ref,"repository":dest.repository,"fast_forward":ff.status.success(),
        "changed_paths":sample,"changed_count":paths.len(),"truncated":sample.len()!=paths.len(),
        "changes_sha256":sha256_hex(&json!(paths).to_string()),"excluded_count":excluded});
    let digest = sha256_hex(&json!(["delivery-drift-v1", o["uid"], o["serial"], plan]).to_string());
    let end = offset + items.len();
    let preview =
        json!({"plan":plan,"digest":digest,"items":items,"next":(end<paths.len()).then_some(end)});
    let snapshot = Snapshot {
        id: String::new(),
        uid: o["uid"].as_str().ok_or("invalid_project")?.into(),
        format: FORMAT.into(),
        root,
        parents: vec![o["baseline"]["snapshot_id"]
            .as_str()
            .ok_or("invalid_git_baseline")?
            .into()],
        purpose: "external".into(),
        created_ms: 0,
        source: Source {
            external: Some(External {
                kind: "git_delivery".into(),
                identity: identity.into(),
                path: dest.repository,
                version: tip.into(),
            }),
            evidence: plan,
            ..Default::default()
        },
    };
    Ok(Input {
        snapshot,
        archive,
        preview,
    })
}

impl ControlPlaneHandle {
    pub(in crate::delivery) async fn read_drift(
        &self,
        project: &str,
        uid: &str,
        r: &Value,
        automatic: bool,
    ) -> crate::delivery::Result<Value> {
        let event = |snapshot| {
            self.delivery_event(
                project,
                uid,
                Event::Drift {
                    request: r.clone(),
                    automatic,
                    snapshot,
                },
            )
        };
        let before = event(None).await?;
        if let Some(replay) = before.get("replay") {
            return Ok(replay.clone());
        }
        let order = &before["order"];
        let mut input = {
            let scratch = self.orchestrator().paths.data_root.join("snapshots");
            let offset = r["offset"].as_u64().unwrap_or_default() as usize;
            if order["method"] == "github" {
                remote(order, &scratch, offset, self.state_dir()).await
            } else {
                let _permit = self.snapshot_lock.read().await;
                let roots = self.delivery_roots(order).await?;
                inspect(order, &scratch, &roots, offset).await
            }
            .map_err(|e| ControlError::Conflict(e.reason()))?
        };
        if field(r, "action")? == "delivery.drift" {
            input.preview["version"] = before["version"].clone();
            return Ok(input.preview);
        }
        if automatic && input.preview["plan"]["commit"] != order["observed_commit"]
            || !automatic && input.preview["digest"] != r["digest"]
        {
            return Err(ControlError::Conflict("delivery_drift_changed".into()));
        }
        // Another controller may have withdrawn permission while the
        // source was being read. Never attach a superseded delivery.
        if let Some(replay) = event(None).await?.get("replay") {
            return Ok(replay.clone());
        }
        let id = self
            .save_external_input(project, input.snapshot, input.archive)
            .await?;
        let result = event(Some(id)).await?;
        Ok(result.get("replay").cloned().unwrap_or(result))
    }
}
