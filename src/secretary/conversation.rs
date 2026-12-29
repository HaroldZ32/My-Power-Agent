//! The shared transport accepts a typed subset of the local secretary API.
//! Authorization for a device is repeated on the mailbox actor at commit.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum DeviceRequest {
    #[serde(rename = "briefing.get")]
    BriefingGet {
        project: String,
        briefing_id: Option<String>,
        offset: Option<u64>,
        limit: Option<u64>,
    },
    Capabilities {
        project: Option<String>,
    },
    Progress {
        project: String,
    },
    Private {
        project: String,
        request_id: String,
        text: String,
    },
    Preview {
        project: String,
        request_id: String,
        text: String,
    },
    Pair {
        project: String,
        label: String,
        permissions: BTreeSet<String>,
        expires_ms: Option<i64>,
    },
    Unpair {
        project: String,
        device_id: String,
    },
    Devices {
        project: String,
    },
    #[serde(rename = "meeting.list")]
    MeetingList {
        project: String,
        after: Option<i64>,
        search: Option<String>,
        goal: Option<String>,
        meeting_id: Option<String>,
        question_id: Option<String>,
        message_id: Option<i64>,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    },
    #[serde(rename = "meeting.get")]
    MeetingGet {
        project: String,
        meeting_id: String,
    },
    #[serde(rename = "meeting.events")]
    MeetingEvents {
        project: String,
        meeting_id: String,
        after: Option<i64>,
        source: Option<i64>,
        message_id: Option<i64>,
    },
    #[serde(rename = "meeting.minutes")]
    MeetingMinutes {
        project: String,
        meeting_id: String,
        revision: Option<i64>,
    },
    #[serde(rename = "meeting.speak")]
    MeetingSpeak {
        project: String,
        meeting_id: String,
        question_id: String,
        revision: u64,
        request_id: String,
        kind: Option<String>,
        text: String,
    },
    #[serde(rename = "meeting.decide")]
    MeetingDecide {
        project: String,
        meeting_id: String,
        question_id: String,
        revision: u64,
        request_id: String,
        choice: String,
        text: Option<String>,
    },
    DeliveryPreview {
        project: String,
        operation_id: String,
        version: u64,
    },
    DeliveryDecide {
        project: String,
        operation_id: String,
        version: u64,
        review_id: String,
        approve: bool,
    },
}

fn normalize(mut input: Value) -> Result<Value, ControlError> {
    let error = || invalid("invalid_conversation_request");
    let action = input["action"].as_str().ok_or_else(error)?.to_owned();
    if action.starts_with("meeting.") || action == "briefing.get" {
        let typed: DeviceRequest = serde_json::from_value(input).map_err(|_| error())?;
        let mut out = json!(typed);
        out.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        return Ok(out);
    }
    if matches!(
        action.as_str(),
        "capabilities"
            | "pair"
            | "unpair"
            | "devices"
            | "preview"
            | "progress"
            | "private"
            | "delivery_preview"
            | "delivery_decide"
    ) {
        let typed: DeviceRequest = serde_json::from_value(input).map_err(|_| error())?;
        return Ok(json!(typed));
    }
    if matches!(
        action.as_str(),
        "configure" | "profile" | "access" | "remember" | "status" | "delegate" | "resume"
    ) {
        return Err(error());
    }
    if action == "follow_up" {
        if !input["reply_to"].is_u64() {
            return Err(error());
        }
        input["action"] = json!("chat");
    }
    // Parse the same key as a receipt. Only the local conversation API
    // accepts this explicit recovery operation.
    if action == "recover_dialogue" {
        input["action"] = json!("receipt");
    }
    let scoped = matches!(
        action.as_str(),
        "receipt" | "recover_dialogue" | "interrupt" | "confirm" | "cancel" | "revise" | "finish"
    );
    let project = if scoped {
        input.as_object_mut().unwrap().remove("project")
    } else {
        None
    };
    let req: Request = serde_json::from_value(input).map_err(|_| error())?;
    let mut out = json!(req);
    if action == "recover_dialogue" {
        out["action"] = json!(action);
    }
    if let Some(p) = project.filter(|p| !p.is_null()) {
        if !p.is_string() {
            return Err(error());
        }
        out["project"] = p;
    }
    Ok(out)
}

impl ControlPlaneHandle {
    pub(crate) async fn conversation_store(
        &self,
        request: Value,
        device: Option<&str>,
    ) -> Result<Value, ControlError> {
        self.work(WorkCommand::Conversation {
            request,
            device: device.map(str::to_owned),
        })
        .await
    }

    pub async fn conversation_request(
        &self,
        mut input: Value,
        device: Option<String>,
    ) -> Result<Value, ControlError> {
        if input.to_string().len() > 65536 {
            return Err(invalid("request_too_large"));
        }
        // Internal check, lookup and finish phases are never client actions.
        if input["action"]
            .as_str()
            .is_some_and(|a| a.starts_with("assist."))
        {
            return self.project_assist(input, device).await;
        }
        if matches!(
            input["action"].as_str(),
            Some("work.preview" | "work.submit")
        ) {
            // Preserve the closed envelope for mailbox validation. These
            // requests cannot enter the hosted dialogue or advance loops.
            return self.conversation_store(input, device.as_deref()).await;
        }
        let project_read = input.as_object_mut().and_then(|v| v.remove("project_read"));
        let team_read = input.as_object_mut().and_then(|v| v.remove("team_read"));
        let policy = input
            .as_object_mut()
            .and_then(|v| v.remove("expected_policy_version"));
        let expected = input
            .as_object_mut()
            .and_then(|v| v.remove("expected_instance"));
        let review = if input["action"] == "send" {
            input.as_object_mut().and_then(|m| m.remove("review_id"))
        } else {
            None
        };
        let mut req = normalize(input)?;
        if let Some(permit) = team_read {
            if permit != true
                || device.is_some()
                || req["action"] != "chat"
                || req["use_host"] != true
                || !req["project"].is_string()
                || expected.is_none()
                || policy.is_none()
            {
                return Err(invalid("invalid_team_permission"));
            }
            req["_team_read"] = json!(true);
        }
        if let Some(permit) = project_read {
            if permit != true || req["_team_read"] != true {
                return Err(invalid("invalid_project_permission"));
            }
            req["_project_read"] = json!(true);
        }
        if let Some(review) = review {
            if !review.is_string() || req["use_host"] == true || req["reply_to"].is_number() {
                return Err(invalid("invalid_action_review"));
            }
            req["review_id"] = review;
        }
        if let Some(version) = policy {
            if !version.is_u64()
                || !matches!(req["action"].as_str(), Some("send" | "chat" | "preview"))
            {
                return Err(invalid("invalid_policy_version"));
            }
            req["expected_policy_version"] = version;
        }
        if let Some(instance) = expected {
            if !instance.is_string() || !req["project"].is_string() {
                return Err(invalid("invalid_project_instance"));
            }
            req["expected_instance"] = instance;
        }
        let op = req["action"].as_str().unwrap().to_owned();
        let scoped = device.as_deref();
        let caller_key = scoped.and_then(|_| req.get("request_id").cloned());
        let mut result = if matches!(
            op.as_str(),
            "interrupt" | "cancel" | "revise" | "finish" | "pair" | "unpair"
        ) {
            let _guard = self.lifecycle_lock.lock().await;
            let v = self.conversation_store(req.clone(), scoped).await?;
            if op == "interrupt" {
                let interrupted = self
                    .services
                    .interrupt(v["request_id"].as_str().unwrap_or_default())
                    || v["interrupted"] == true;
                return Ok(json!({"interrupted":interrupted,"operation_id":v["operation_id"]}));
            }
            v
        } else {
            self.conversation_store(req.clone(), scoped).await?
        };
        if matches!(op.as_str(), "delivery_preview" | "delivery_decide") {
            if let Some(inspect) = result.get("inspect_delivery") {
                let project = req["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                // Never hold the mailbox writer or the device lifecycle lock
                // while checking the actual path, Git base or remote target.
                result = match self.delivery_request(project, inspect).await {
                    Ok(preview) => {
                        req["_preview"] = preview;
                        self.conversation_store(req, scoped).await?
                    }
                    Err(e) => {
                        // A concurrent answer may have made the preview stale.
                        let latest = self.conversation_store(req, scoped).await?;
                        if latest.get("inspect_delivery").is_some() {
                            return Err(e);
                        }
                        latest
                    }
                };
            }
        } else if op == "chat" && result["status"] == "generating" {
            req["_shared"] = json!(true);
            let cp = self.clone();
            let work = req.clone();
            result = tokio::spawn(async move { cp.complete_chat(work, result).await })
                .await
                .map_err(|_| invalid("secretary_turn_interrupted"))??;
            if scoped.is_some() {
                result = self
                    .conversation_store(
                        json!({"action":"receipt","project":req["project"],
                    "request_id":req["request_id"]}),
                        scoped,
                    )
                    .await?;
            }
        } else if op == "confirm" && result["status"] == "running" {
            let mut completed = std::collections::BTreeSet::new();
            while result["status"] == "running" {
                if !completed.insert(
                    result["next"]["id"]
                        .as_str()
                        .ok_or_else(|| invalid("invalid_secretary_step"))?
                        .to_owned(),
                ) {
                    result = self
                        .secretary_wait(&result, "secretary_step_unchanged")
                        .await?;
                    break;
                }
                let next = self.advance_workbench(&result, None, scoped).await;
                match next {
                    Ok(after) => result = after,
                    Err(e)
                        if matches!(
                            e.code(),
                            "device_not_authorized" | "conversation_action_denied"
                        ) =>
                    {
                        return Err(e)
                    }
                    Err(e) => {
                        result = self.secretary_wait(&result, e.code()).await?;
                        if matches!(e, ControlError::Conflict(_)) {
                            return Err(e);
                        }
                        break;
                    }
                }
            }
        }
        if result["message_id"].is_number() {
            result["cursor"] = result["message_id"].clone();
        }
        if let Some(key) = caller_key.filter(|_| !op.starts_with("meeting.")) {
            result["request_id"] = key;
        }
        Ok(result)
    }
}
