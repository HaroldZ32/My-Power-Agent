//! Tool requests cross the same isolated Run channel as candidate inspection.
//! The caller cannot author the source observation or select another order.
use super::*;

pub(super) fn confirmation(by_reference: bool) -> &'static str {
    if by_reference {
        "After a project_work preview with confirm_preview true, confirm that exact result using only action confirm, its top-level review_id and a fresh request_id. Omit result. If the preview lacks this flag, include the identical complete result. Retry a lost confirmation with the identical request."
    } else {
        "After preflight use action confirm with the identical complete result, top-level review_id from preview and a fresh request_id. Retry a lost confirmation with the identical request."
    }
}

pub(super) fn instructions(by_reference: bool) -> String {
    let confirm = confirmation(by_reference);
    format!(
        r#"Use project_context to recover continuation, skills or authorized recall. Use project_kb_search for project knowledge. Checkpoints, remaining and handoff are private to your work identity. Use project_handoff only for explicit public coordination. You may request a read-only reader or reviewer for one authorized source page. The helper cannot verify independently or act. If still running, repeat the exact request including request_id to wait for the same ticket. To pause for an answer, use project_question with a question, optional choices, a 1-based recommended index and multiple if needed. Preview and then confirm the same question with review_id and a fresh request_id. Members ask the responsible leader. For other interactive work use project_work. Use action read for the current board. The source input remains fixed. Progress is visible to your team: action progress with request_id and text, no private material. To propose work use action preview. Put the business action inside result.action. Pass result as the complete object, including any Leader actions as one atomic batch. A preview has no effect. Correct invalid fields before confirming. {confirm} After an accepted response, give only the ticket and stop. The service will verify the work after shutdown. Do not edit, call other tools or send a second result. Check receipts in a later session with action receipt and the ticket. Recording progress commits this run to the tool protocol. The legacy alternative is available only if you have neither recorded progress nor confirmed. In that case the final message must be the result object alone, without commentary or Markdown fences. Plain prose cannot submit or approve."#
    )
}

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
    // Invoked only by project_work. A project_question or an internal
    // submit_once preview can neither populate nor consume this slot.
    pub(super) async fn preview_or_confirm(
        &self,
        lease: &WorkLease,
        mut request: Value,
        slot: Option<&mut Option<(String, Value)>>,
    ) -> Result<Value, String> {
        let Some(current) = slot else {
            return self.interact(&lease.job, &request).await;
        };
        // The caller retains this Run's lock through the store decision so
        // another preview cannot discard the result of a lost confirmation.
        if !lease.live() {
            return Err("stale_run".into());
        }
        if request["action"] == "preview" {
            let fields = request.as_object_mut().ok_or("invalid_work_preview")?;
            if fields
                .keys()
                .any(|k| !matches!(k.as_str(), "action" | "result" | "request_id"))
            {
                return Err("invalid_work_preview".into());
            }
            // Some clients attach a request ID to every tool call. A preview
            // never consumes a receipt key or binds that ID to confirmation.
            if let Some(id) = fields.remove("request_id") {
                crate::store::validate_request_id(id.as_str().ok_or("invalid_request_id")?)
                    .map_err(|e| e.code().to_string())?;
            }
            let mut preview = self.interact(&lease.job, &request).await?;
            if preview["status"] == "preflight" {
                let id = preview["review_id"]
                    .as_str()
                    .ok_or("missing_workspace_preview")?;
                *current = Some((id.to_owned(), request["result"].take()));
                preview["confirm_preview"] = json!(true);
            }
            return Ok(preview);
        }
        resolve_confirmation(&mut request, current.as_ref())?;
        // Canonicalize before the existing receipt lookup. A compact retry
        // after a lost reply must not need another scan of the workspace.
        self.interact(&lease.job, &request).await
    }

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

fn resolve_confirmation(
    request: &mut Value,
    current: Option<&(String, Value)>,
) -> Result<(), &'static str> {
    if request["action"] != "confirm"
        || request.as_object().is_none_or(|fields| {
            fields
                .keys()
                .any(|k| !matches!(k.as_str(), "action" | "request_id" | "review_id" | "result"))
        })
    {
        return Err("invalid_work_confirmation");
    }
    // Even an explicit null or a partial result belongs to the caller.
    // Leave all validation of a supplied result to the original path.
    if request.get("result").is_none() {
        let (id, result) = current.ok_or("work_preview_changed")?;
        if request["review_id"].as_str() != Some(id.as_str()) {
            return Err("work_preview_changed");
        }
        request["result"] = result.clone();
    }
    Ok(())
}

#[test]
fn confirm_preview_only_resolves_an_exact_reference_with_an_absent_result() {
    let key = mint_random_hex(16).unwrap();
    let id = mint_random_hex(32).unwrap();
    let action = json!({"action":"confirm","request_id":key,"review_id":id});
    let value =
        json!({"action":"wait","note":key,"actions":[{"action":"rework","id":key,"note":id}]});
    let current = (id.clone(), value.clone());
    let mut request = action.clone();
    assert!(resolve_confirmation(&mut request, None).is_err());
    let another = (mint_random_hex(32).unwrap(), value.clone());
    assert!(resolve_confirmation(&mut request, Some(&another)).is_err());
    assert_eq!(request, action);
    resolve_confirmation(&mut request, Some(&current)).unwrap();
    assert_eq!(request["result"], value);
    for explicit in [Value::Null, json!({}), json!({"action":"wait"})] {
        request["result"] = explicit.clone();
        resolve_confirmation(&mut request, Some(&current)).unwrap();
        assert_eq!(request["result"], explicit);
    }
    request["extra"] = Value::Null;
    assert!(resolve_confirmation(&mut request, Some(&current)).is_err());
    let mut missing = action;
    missing["review_id"] = Value::Null;
    assert!(resolve_confirmation(&mut missing, Some(&current)).is_err());
}
