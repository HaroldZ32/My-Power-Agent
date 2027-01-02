//! Tool requests cross the same isolated Run channel as candidate inspection.
//! The caller cannot author the source observation or select another order.
use super::*;

pub(super) const INSTRUCTIONS: &str = r#"Use project_context to recover continuation, skills or authorized recall. Use project_kb_search for project knowledge. Checkpoints, remaining and handoff are private to your work identity. Use project_handoff only for explicit public coordination. You may request a read-only reader or reviewer for one authorized source page. The helper cannot verify independently or act. If still running, repeat the exact request including request_id to wait for the same ticket. To pause for an answer, use project_question with a question, optional choices, a 1-based recommended index and multiple if needed. Preview and then confirm as below. Members ask the responsible leader. For other interactive work use project_work. Use action read for the current board. The source input remains fixed. Progress is visible to your team: action progress with request_id and text, no private material. To propose work use action preview. Put the business action inside result.action. Pass result as the complete object, including any Leader actions as one atomic batch. A preview has no effect. Correct invalid fields before confirming. Then use action confirm with a fresh request_id, the exact same result and review_id from preview. After an accepted response, give only the ticket and stop. The service will verify the work after shutdown. Do not edit, call other tools or send a second result. Check receipts in a later session with action receipt and the ticket. Recording progress commits this run to the tool protocol. The legacy alternative is available only if you have neither recorded progress nor confirmed. In that case the final message must be the result object alone, without commentary or Markdown fences. Plain prose cannot submit or approve."#;

/// A question is a typed pause of this Run. Use the normal preview and
/// confirmation machinery so it cannot race a second work submission.
pub(super) fn question(req: &Value) -> Result<Value, &'static str> {
    let Some(fields) = req.as_object() else {
        return Err("invalid_work_question");
    };
    if fields.keys().any(|k| {
        !matches!(
            k.as_str(),
            "op" | "agent_id"
                | "token"
                | "action"
                | "question"
                | "choices"
                | "recommended"
                | "multiple"
                | "request_id"
                | "review_id"
        )
    }) || !matches!(req["action"].as_str(), Some("preview" | "confirm"))
        || req["question"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 1024)
        || req
            .get("choices")
            .is_some_and(|v| v.as_array().is_none_or(|a| a.len() > 8))
    {
        return Err("invalid_work_question");
    }
    let mut r = json!({"action":req["action"],"result":{"action":"wait","note":req["question"],
        "options":req.get("choices").cloned().unwrap_or_else(||json!([]))}});
    for key in ["recommended", "multiple"] {
        if let Some(v) = req.get(key) {
            r["result"][key] = v.clone()
        }
    }
    for key in ["request_id", "review_id"] {
        if let Some(v) = req.get(key) {
            r[key] = v.clone()
        }
    }
    Ok(r)
}

impl ControlPlaneHandle {
    // The caller explicitly chose one exact submission. Keep the original
    // request stable for replay, even when a lost reply is followed by edits.
    // Only the daemon supplies the preview reference and second observation.
    pub(super) async fn member_submit_once(
        &self,
        lease: &WorkLease,
        request: &Value,
    ) -> Result<Value, String> {
        let job = &lease.job;
        let invoke = |observed| W::Interact {
            run: job["run"].as_str().unwrap_or_default().into(),
            actor: job["owner"].as_str().unwrap_or_default().into(),
            request: request.clone(),
            observed,
        };
        let saved = self
            .work(invoke(json!({"retry_only":true})))
            .await
            .map_err(|e| e.code().to_string())?;
        if !saved.is_null() {
            return Ok(saved);
        }
        let preview = self
            .interact(job, &json!({"action":"preview","result":request["result"]}))
            .await?;
        if preview["status"] != "preflight" || !preview["review_id"].is_string() {
            return Err("missing_workspace_preview".into());
        }
        let snapshot = self
            .preview_snapshot_run(job, &request["result"])
            .await
            .map_err(|e| e.code().to_string())?;
        if !lease.live() {
            return Err("stale_run".into());
        }
        self.work(invoke(
            json!({"snapshot":snapshot,"review_id":preview["review_id"]}),
        ))
        .await
        .map_err(|e| e.code().to_string())
    }

    pub(super) async fn interact(&self, job: &Value, r: &Value) -> Result<Value, String> {
        let action = r["action"].as_str().ok_or("missing_action")?;
        let invoke = |observed| W::Interact {
            run: job["run"].as_str().unwrap_or_default().into(),
            actor: job["owner"].as_str().unwrap_or_default().into(),
            request: r.clone(),
            observed,
        };
        if matches!(action, "confirm" | "checkpoint") {
            let saved = self
                .work(invoke(json!({"retry_only":true})))
                .await
                .map_err(|e| e.code().to_string())?;
            if !saved.is_null() {
                return Ok(saved);
            }
        }
        // Protect both the staged bytes and the transaction that takes the
        // pin. An older, unpinned copy can already be eligible for GC.
        let _draft = if action == "checkpoint" {
            Some(self.snapshot_lock.read().await)
        } else {
            None
        };
        let mut observed = Value::Null;
        if action == "checkpoint" {
            observed = self
                .stage_checkpoint(job)
                .await
                .map_err(|e| e.code().to_string())?;
        }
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
}
