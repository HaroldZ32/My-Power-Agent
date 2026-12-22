//! Tool requests cross the same isolated Run channel as candidate inspection.
//! The caller cannot author the source observation or select another order.
use super::*;

pub(super) const INSTRUCTIONS: &str = r#"Use project_context to recover continuation, skills or authorized recall; project_kb_search for project knowledge. Checkpoints, remaining and handoff are private to your work identity. Use project_handoff only for explicit public coordination. Only when the goal assistant_limit is positive, you may request a read-only reader or reviewer for one authorized source page. The helper cannot verify independently or act. Prefer project_work for interactive work. Use action read for the current board. The source input remains fixed. Progress is visible to your team: action progress with request_id and text, no private material. To submit or ask for help use action preview with result set to the complete work-result object described above (including any Leader actions as an atomic batch). Correct any errors now. A preview has no effect. Then action confirm with a fresh request_id, the exact same result and review_id from preview. Accepted means queued; give only the ticket and stop. Do not edit, call other tools or send another result. Receipts are in the next session or action receipt with ticket. Alternatively, without any project_work writes, use the legacy final JSON protocol. Never combine the two writing paths. Plain prose cannot submit or approve."#;

impl ControlPlaneHandle {
    pub(super) async fn interact(&self, job: &Value, r: &Value) -> Result<Value, String> {
        let action = r["action"].as_str().ok_or("missing_action")?;
        let invoke = |observed| W::Interact {
            run: job["run"].as_str().unwrap_or_default().into(),
            actor: job["owner"].as_str().unwrap_or_default().into(),
            request: r.clone(),
            observed,
        };
        if action == "confirm" {
            let saved = self
                .work(invoke(json!({"retry_only":true})))
                .await
                .map_err(|e| e.code().to_string())?;
            if !saved.is_null() {
                return Ok(saved);
            }
        }
        let mut observed = Value::Null;
        if matches!(action, "preview" | "confirm") {
            let result = &r["result"];
            if !result.is_object() {
                return Err("invalid_work_result".into());
            }
            if job["snapshot"].is_object() {
                observed = self
                    .preview_snapshot_run(job, result)
                    .await
                    .map_err(|e| e.code().to_string())?;
            } else if job["leader"] == false {
                let paths = &self.orchestrator().paths;
                let project = job["project"].as_str().ok_or("missing_project")?;
                let id = job["owner"].as_str().ok_or("missing_owner")?;
                if result["action"] == "scope.request" {
                    if let Some(base) = job["workspace_commit"].as_str() {
                        let workspace = paths.agent_workspace_dir(project, id)?;
                        observed["_scope_head"] =
                            json!(scope::checkpoint(job, &workspace.join(".git"), base).await?);
                    }
                }
                if let Some(sha) = result["commit"].as_str() {
                    let base = job["workspace_commit"]
                        .as_str()
                        .ok_or("missing_work_baseline")?;
                    let files = scope::delivered(
                        job,
                        &paths.hub_git_dir(project)?,
                        base,
                        sha,
                        &ManagedPaths::agent_branch_name(id),
                    )
                    .await?;
                    observed["changed"] = json!(files.as_array().map(Vec::len));
                    if files.to_string().len() <= 32768 {
                        observed["_changed_paths"] = files;
                    }
                }
            }
        }
        self.work(invoke(observed))
            .await
            .map_err(|e| e.code().to_string())
    }

    pub(super) async fn selected_result(
        &self,
        job: &Value,
        host: &mut Option<Arc<dyn HarnessHost>>,
        prior: Result<Value, String>,
    ) -> Result<Value, String> {
        let run = job["run"].as_str().ok_or("invalid_run")?;
        let mut choice = self
            .work(W::InteractionDecision { run: run.into() })
            .await
            .map_err(|e| e.code().to_string())?;
        if choice.is_null() {
            return prior;
        }
        let result = choice["result"].take();
        if choice["confirmed"] == true && !job["snapshot"].is_object() {
            if let Some(writer) = host.take() {
                if !stop_writer(&writer).await {
                    return Err("run_shutdown_not_confirmed".into());
                }
            }
            if job["leader"] == false && result["commit"].is_string() {
                let base = &choice["workspace_commit"];
                scope::delivered(
                    job,
                    Path::new(job["hub"].as_str().ok_or("missing_hub")?),
                    base.as_str().ok_or("missing_work_baseline")?,
                    result["commit"].as_str().unwrap(),
                    &ManagedPaths::agent_branch_name(job["owner"].as_str().ok_or("invalid_owner")?),
                )
                .await?;
            }
        }
        Ok(result)
    }
}
