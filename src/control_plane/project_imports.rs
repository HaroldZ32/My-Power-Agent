use super::{ControlCommand, ControlError, ControlPlaneHandle};
use crate::orchestrator::git::import::Source;
use crate::store::{validate_project_name, ImportCommand, ImportRequest};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn conflict(code: &str) -> ControlError {
    ControlError::Conflict(code.to_owned())
}

fn field<'a>(op: &'a Value, name: &str) -> Result<&'a str, ControlError> {
    op[name]
        .as_str()
        .ok_or_else(|| conflict("invalid_import_record"))
}

impl ControlPlaneHandle {
    pub async fn outstanding_imports(&self) -> Result<Value, ControlError> {
        self.import_step(ImportCommand::Outstanding).await
    }

    async fn import_step(&self, command: ImportCommand) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::ProjectImport(command))
            .await
    }

    pub(super) async fn check_project_available(
        &self,
        name: &str,
        path: &Path,
    ) -> Result<(), ControlError> {
        let location = path
            .canonicalize()
            .unwrap_or_else(|_| path.to_path_buf())
            .display()
            .to_string();
        self.import_step(ImportCommand::Check {
            name: name.to_owned(),
            location,
        })
        .await?;
        self.orchestrator
            .claim_workspaces()
            .map_err(ControlError::Conflict)
    }

    pub async fn import_project(&self, mut request: ImportRequest) -> Result<Value, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        if request.request_id.starts_with("internal:") {
            return Err(ControlError::Invalid("reserved_request_id".into()));
        }
        self.import_locked(&mut request, None).await
    }

    // Secretary imports have no authority to create a repository, take a
    // dirty snapshot or initialize commits. Check this on the pinned Source.
    pub(crate) async fn import_locked(
        &self,
        request: &mut ImportRequest,
        source_binding: Option<&str>,
    ) -> Result<Value, ControlError> {
        validate_project_name(&request.name)?;
        let location = Path::new(&request.location);
        if !location.is_absolute() {
            return Err(ControlError::Invalid("absolute_source_required".into()));
        }
        let location = location
            .canonicalize()
            .map_err(|_| conflict("invalid_project_source"))?;
        request.location = location
            .to_str()
            .ok_or_else(|| conflict("invalid_project_source"))?
            .to_owned();
        let mut op = self
            .import_step(ImportCommand::Lookup(request.clone()))
            .await?;
        if op["state"] == "created" {
            return Ok(op);
        }
        self.orchestrator
            .claim_workspaces()
            .map_err(ControlError::Conflict)?;
        let hub = self
            .orchestrator
            .paths
            .hub_git_dir(&request.name)
            .map_err(ControlError::Invalid)?;
        let hub_text = hub
            .to_str()
            .ok_or_else(|| conflict("invalid_project_workspace"))?;
        let source = Source::open(&location).map_err(conflict)?;
        let source_id = source.identity().map_err(conflict)?;
        if source_binding.is_some_and(|id| id != source_id || request.snapshot) {
            return Err(conflict("secretary_source_changed"));
        }
        if op.is_null() {
            if fs::symlink_metadata(&hub).is_ok() {
                return Err(conflict("unclaimed_project_hub"));
            }
            let source_commit = source.inspect(request.snapshot).await.map_err(conflict)?;
            if source_binding.is_some() && source_commit.is_none() {
                return Err(conflict("secretary_requires_committed_source"));
            }
            op = self
                .import_step(ImportCommand::Begin {
                    request: request.clone(),
                    source_id: source_id.clone(),
                    hub: hub_text.to_owned(),
                    source_commit,
                })
                .await?;
        }
        if op["state"] == "created" {
            return Ok(op);
        }
        // Initializing a plain directory creates its first .git. Only an
        // interrupted first commit may add that identity, and initialize()
        // still has to find the corresponding commit marker.
        let recovering_init = op["state"] == "initializing"
            && op["fresh"] != true
            && op["source_id"] == source.directory_id();
        if (op["source_id"] != source_id && !recovering_init)
            || source.identity().map_err(conflict)? != source_id
            || op["hub"] != hub_text
        {
            return Err(conflict("project_import_source_changed"));
        }
        let id = field(&op, "operation_id")?.to_owned();
        if op["state"] == "initializing" {
            if source_binding.is_some() {
                return Err(conflict("secretary_requires_committed_source"));
            }
            let source_commit = source
                .initialize(&id, op["fresh"] == true, request.snapshot)
                .await
                .map_err(conflict)?;
            op = self
                .import_step(ImportCommand::Capture {
                    id: id.clone(),
                    source_id: source.identity().map_err(conflict)?,
                    source_commit,
                })
                .await?;
        }
        source
            .publish(&hub, &id, field(&op, "source_commit")?)
            .await
            .map_err(conflict)?;
        if source.identity().map_err(conflict)? != op["source_id"] {
            return Err(conflict("project_import_source_changed"));
        }
        // Keep a published hub on a failed SQLite commit. The next identical
        // request verifies ownership and only retries the local transaction.
        self.import_step(ImportCommand::Finish(id)).await
    }
}
