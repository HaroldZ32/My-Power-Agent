//! Only the local management socket may start intake. The mailbox actor
//! keeps revisions and receipts. Filesystem work stays outside SQLite.
use super::*;
use crate::orchestrator::git::local::Repo;
use std::path::Path;

type Result<T> = std::result::Result<T, ControlError>;

fn conflict(reason: &str) -> ControlError {
    ControlError::Conflict(reason.into())
}

fn value<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| invalid("invalid_intake_request"))
}

fn normalize(mut r: Value) -> Result<Value> {
    let allowed: &[_] = match value(&r, "step")? {
        "list" => &[],
        "get" => &["draft_id"],
        "preview" => &["project", "location", "write_paths"],
        "start" => &[
            "request_id",
            "text",
            "project",
            "location",
            "goal",
            "acceptance",
            "write_paths",
        ],
        "edit" => &[
            "request_id",
            "draft_id",
            "revision",
            "project",
            "location",
            "goal",
            "acceptance",
            "write_paths",
        ],
        "approve" => &["draft_id", "request_id", "revision", "review_id"],
        "cancel" => &["draft_id", "request_id", "revision"],
        _ => return Err(invalid("invalid_intake_step")),
    };
    for (k, v) in r
        .as_object_mut()
        .ok_or_else(|| invalid("invalid_intake_request"))?
    {
        if matches!(k.as_str(), "action" | "step") {
            continue;
        }
        if !allowed.contains(&k.as_str()) {
            return Err(invalid("invalid_intake_field"));
        }
        if k == "revision" {
            v.as_u64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("invalid_draft_revision"))?;
        } else if k == "write_paths" {
            let mut paths: Vec<String> =
                serde_json::from_value(v.clone()).map_err(|_| invalid("invalid_write_paths"))?;
            if paths.len() > 128 || paths.iter().any(|p| !crate::snapshot::writable_path(p)) {
                return Err(invalid("invalid_write_paths"));
            }
            paths.sort();
            paths.dedup();
            *v = json!(paths);
        } else {
            let s = v
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.contains('\0'))
                .ok_or_else(|| invalid("invalid_intake_field"))?;
            if k == "project" {
                validate_project_name(s)?;
            }
            if k == "location" && (!Path::new(s).is_absolute() || s.chars().any(char::is_control)) {
                return Err(invalid("absolute_source_required"));
            }
        }
    }
    Ok(r)
}

fn parent_of(path: &Path) -> Result<Repo> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("invalid_project_source"))?;
    Repo::open(parent).map_err(conflict)
}

impl ControlPlaneHandle {
    async fn intake_source(&self, draft: &Value) -> Result<Value> {
        let project = value(draft, "project")?;
        let path = Path::new(value(draft, "location")?);
        match path.symlink_metadata() {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let parent = parent_of(path)?;
                let name = path
                    .file_name()
                    .ok_or_else(|| invalid("invalid_project_source"))?;
                let location = Path::new(parent.path().map_err(conflict)?).join(name);
                self.check_snapshot_location(&location).await?;
                return Ok(
                    json!({"kind":"new","location":location,"parent_identity":parent.id,
                    "paths":[],"excluded":[],"issues":[],"working_changes":[],"creates_commit":false}),
                );
            }
            _ => return Err(invalid("invalid_project_source")),
        }
        let path = path
            .canonicalize()
            .map_err(|_| conflict("invalid_project_source"))?;
        self.check_snapshot_location(&path).await?;
        let commit = if path.join(".git").symlink_metadata().is_ok() {
            let repo = Source::open(&path).map_err(conflict)?;
            repo.identity().map_err(conflict)?;
            repo.head().await.map_err(conflict)?
        } else {
            None
        };
        let mut view = self
            .import_snapshot_locked(
                project,
                json!({"action":"preview_import","location":path,"commit":commit}),
            )
            .await?;
        // A dirty checkout can change bytes without changing its list of
        // modified paths. Bind the working tree independently of the commit.
        let kind = if commit.is_some() {
            let work = self
                .import_snapshot_locked(project, json!({"action":"preview_import","location":path}))
                .await?;
            view["working_digest"] = work["digest"].clone();
            view["working_excluded"] = work["excluded"].clone();
            "git"
        } else if view["paths"] == json!([]) && view["excluded"] == json!([]) {
            "empty"
        } else {
            "directory"
        };
        view["kind"] = json!(kind);
        view["commit"] = json!(commit);
        view["location"] = json!(path);
        view["creates_commit"] = json!(false);
        if view.to_string().len() > 512 * 1024 {
            return Err(invalid("intake_preview_too_large"));
        }
        Ok(view)
    }

    pub(super) async fn intake_request(&self, request: Value) -> Result<Value> {
        let input = normalize(request)?;
        let cp = self.clone();
        // A disconnect must not drop the lock between publishing the
        // baseline and recording the step receipt.
        tokio::spawn(async move { cp.intake_locked(input).await })
            .await
            .map_err(|_| conflict("intake_interrupted"))?
    }

    async fn intake_locked(&self, input: Value) -> Result<Value> {
        let _guard = self.lifecycle_lock.lock().await;
        if input["step"] == "preview" {
            let source = self.intake_source(&input).await?;
            return Ok(
                json!({"source":source,"write_paths":input.get("write_paths").cloned().unwrap_or(json!([]))}),
            );
        }
        let mut req = json!({"action":"intake","input":input,"phase":"check"});
        let mut result = self.secretary_store(req.clone()).await?;
        if let Some(d) = result.get("preview") {
            req["source"] = self.intake_source(d).await?;
            req["phase"] = json!(if input["step"] == "approve" {
                "reserve"
            } else {
                "save"
            });
            result = self.secretary_store(req.clone()).await?;
        }
        if let Some(work) = result.get("work") {
            let project = value(work, "project")?;
            let path = Path::new(value(work, "location")?);
            let pending = &work["pending"];
            let digest = if let Some(digest) = pending["digest"].as_str() {
                digest.to_owned()
            } else {
                if work["source"]["kind"] != "new" {
                    return Err(conflict("intake_source_changed"));
                }
                let parent = parent_of(path)?;
                if parent.id != work["source"]["parent_identity"] {
                    return Err(conflict("intake_parent_changed"));
                }
                self.check_snapshot_location(path).await?;
                parent
                    .create_private_child(
                        path.file_name()
                            .ok_or_else(|| invalid("invalid_project_source"))?,
                    )
                    .map_err(conflict)?;
                let created = self.intake_source(work).await?;
                if created["kind"] != "empty" {
                    return Err(conflict("intake_directory_changed"));
                }
                let digest = value(&created, "digest")?.to_owned();
                self.secretary_store(
                    json!({"action":"intake","input":input,"phase":"directory","digest":digest}),
                )
                .await?;
                digest
            };
            self.import_snapshot_locked(
                project,
                json!({"action":"import","location":path,
                    "commit":work["source"]["commit"],"digest":digest,"request_id":pending["key"]}),
            )
            .await?;
            result = self
                .secretary_store(json!({"action":"intake","input":input,"phase":"finish"}))
                .await?;
        }
        result
            .get_mut("reply")
            .map(Value::take)
            .ok_or_else(|| conflict("missing_intake_receipt"))
    }
}
