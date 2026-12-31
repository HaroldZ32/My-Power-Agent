//! Local delegation. Only the authenticated user can supply the original
//! message or change the policy. A model may never construct a command.
mod assistant;
mod continuity;
mod conversation;
pub const DIRECT_REVIEW_FORMAT: &str = "secretary.direct.manager.v1";
pub(crate) const MAX_DRAFT_BYTES: usize = 512 * 1024;
mod drafts;
mod manager_queue;
mod person;
mod personal;
mod project;
mod routing;
mod service;
mod staffing;
pub mod staffing_protocol;
use crate::control_plane::{ControlError, ControlPlaneHandle};
use crate::orchestrator::{git::import::Source, HarnessKind};
use crate::store::{validate_ai_agent_id, validate_project_name, ImportRequest, WorkCommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
pub use service::ServiceReceipt;
pub(crate) use service::Services;

pub const ASSIGNMENT_DIRECT_FORMAT: &str = "assignment_direct_review_v1";
pub const ASSIGNMENT_REVIEW_FORMAT: &str = "assignment_dispatch_v1";
pub const SUPPLEMENT_REVIEW_FORMAT: &str = "assignment_execution_review_v1";
pub const ASSIGNMENT_PROJECT_FORMAT: &str = "assignment_project_v1";
pub const APPOINTMENT_CONSENT_FORMAT: &str = "appointment_consent_v1";

/// Shared by the service deadline and the home screen's local countdown.
pub const PROBE_AFTER: std::time::Duration = std::time::Duration::from_secs(120);
pub const STALL_AFTER: std::time::Duration = std::time::Duration::from_secs(300);
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    pub harness: String,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherit: bool,
    pub harness: String,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SnapshotGrant {
    pub digest: String,
    pub commit: Option<String>,
    #[serde(default)]
    pub write_paths: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Policy {
    pub roots: BTreeMap<String, PathBuf>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub snapshots: BTreeMap<String, SnapshotGrant>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub team: Vec<Member>,
    pub allow: BTreeSet<String>,
    pub secretary: Option<Profile>,
    pub manager: Option<Profile>,
}

#[derive(Deserialize)]
enum RequiredCapability {
    #[serde(rename = "secretary.followups.v1")]
    FollowUps,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status {},
    Configure {
        version: u64,
        policy: Policy,
    },
    Profile {
        version: u64,
        role: String,
        profile: Option<Profile>,
    },
    Access {
        version: u64,
        project: String,
        instance: String,
        enabled: bool,
    },
    Receipt {
        request_id: String,
    },
    Interrupt {
        request_id: String,
    },
    Delegate {
        request_id: String,
        project: String,
        expected_policy_version: u64,
        operation: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default)]
        use_host: bool,
    },
    Resume {
        operation_id: String,
        request_id: String,
    },
    Preview {
        project: Option<String>,
        request_id: String,
        text: String,
    },
    Send {
        #[serde(rename = "requires", skip_serializing)]
        _requires: Option<RequiredCapability>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reply_to: Option<u64>,
        request_id: String,
        text: String,
        project: Option<String>,
        #[serde(default)]
        use_host: bool,
    },
    Confirm {
        operation_id: String,
        version: u64,
        approve: bool,
    },
    Chat {
        #[serde(skip_serializing_if = "Option::is_none")]
        reply_to: Option<u64>,
        request_id: String,
        text: String,
        project: Option<String>,
        matter_id: Option<String>,
        #[serde(default)]
        use_host: bool,
    },
    Track {
        request_id: String,
        text: String,
        project: Option<String>,
        order_id: Option<String>,
        waiting_for: Option<String>,
        next: Option<String>,
        due_ms: Option<i64>,
        timezone: Option<String>,
    },
    Revise {
        request_id: String,
        matter_id: String,
        revision: u64,
        text: Option<String>,
        waiting_for: Option<String>,
        next: Option<String>,
        due_ms: Option<i64>,
        timezone: Option<String>,
        #[serde(default)]
        clear_due: bool,
    },
    Cancel {
        request_id: String,
        matter_id: String,
        revision: u64,
    },
    Finish {
        request_id: String,
        matter_id: String,
        revision: u64,
    },
    Messages {
        after: Option<u64>,
        project: Option<String>,
        matter_id: Option<String>,
        message_id: Option<u64>,
    },
    Matters {
        state: Option<String>,
        project: Option<String>,
        matter_id: Option<String>,
        offset: Option<u32>,
    },
    Context {
        #[serde(skip_serializing_if = "Option::is_none")]
        reply_to: Option<u64>,
        project: Option<String>,
        matter_id: Option<String>,
        budget: Option<u32>,
    },
    Subscribe {
        request_id: String,
        project: String,
        kind: String,
        enabled: bool,
        minute: Option<u16>,
        timezone: Option<String>,
    },
    Subscriptions {
        project: String,
    },
    Remember {
        request_id: String,
        project: Option<String>,
        kind: String,
        text: String,
    },
}

fn invalid(code: &str) -> ControlError {
    ControlError::Invalid(code.into())
}

impl Policy {
    fn validate(&mut self) -> Result<Value, ControlError> {
        if self.roots.len() > 128
            || self.allow.iter().any(|a| {
                !matches!(
                    a.as_str(),
                    "import" | "team" | "create" | "answer" | "move" | "rework" | "automatic"
                )
            })
        {
            return Err(invalid("invalid_secretary_grant"));
        }
        let mut sources = json!({});
        for (name, grant) in &self.snapshots {
            use crate::snapshot::{tree::is_hex, writable_path};
            if !self.roots.contains_key(name)
                || !is_hex(&grant.digest, 64)
                || grant
                    .commit
                    .as_deref()
                    .is_some_and(|c| !is_hex(c, 40) && !is_hex(c, 64))
                || grant.write_paths.len() > 128
                || grant.write_paths.iter().any(|p| !writable_path(p))
            {
                return Err(invalid("invalid_secretary_snapshot_grant"));
            }
        }
        for (name, path) in &mut self.roots {
            validate_project_name(name)?;
            if !path.is_absolute() || !path.is_dir() {
                return Err(invalid("absolute_source_required"));
            }
            if self.snapshots.contains_key(name)
                && !path.symlink_metadata().is_ok_and(|m| m.is_dir())
            {
                return Err(invalid("invalid_project_source"));
            }
            *path = path
                .canonicalize()
                .map_err(|_| invalid("invalid_project_source"))?;
            if let Some(grant) = self.snapshots.get(name) {
                sources[name] = json!(crate::snapshot::import_input(
                    name,
                    path,
                    grant.commit.as_deref(),
                    &grant.digest
                ));
                continue;
            }
            let source = Source::open(path).map_err(invalid)?;
            sources[name] = json!(source.identity().map_err(invalid)?);
        }
        let mut seen = BTreeSet::new();
        for member in &self.team {
            validate_ai_agent_id(&member.agent)?;
            if !seen.insert(&member.agent) {
                return Err(invalid("duplicate_agent"));
            }
        }
        for (harness, model) in self.team.iter().map(|m| (&m.harness, &m.model)).chain(
            self.secretary
                .iter()
                .chain(&self.manager)
                .map(|m| (&m.harness, &m.model)),
        ) {
            HarnessKind::parse(harness).map_err(ControlError::Invalid)?;
            if model.as_ref().is_some_and(|m| {
                m.trim().is_empty()
                    || m.len() > 256
                    || m.starts_with('-')
                    || m.chars().any(char::is_control)
            }) {
                return Err(invalid("invalid_model"));
            }
        }
        Ok(sources)
    }
}

impl ControlPlaneHandle {
    pub(crate) async fn secretary_store(&self, request: Value) -> Result<Value, ControlError> {
        self.work(WorkCommand::Secretary { request }).await
    }

    pub async fn secretary_request(&self, request: Value) -> Result<Value, ControlError> {
        if request.to_string().len() > 65536 {
            return Err(invalid("request_too_large"));
        }
        if request["action"]
            .as_str()
            .is_some_and(|s| s.starts_with("personal."))
        {
            let cp = self.clone();
            // Finish the reservation even if the client drops the response.
            return tokio::spawn(async move { cp.personal_request(request).await })
                .await
                .map_err(|_| invalid("personal_request_interrupted"))?;
        }
        if matches!(
            request["action"].as_str(),
            Some(
                "presence.open"
                    | "presence.pulse"
                    | "presence.close"
                    | "briefing.get"
                    | "briefing.read"
                    | "briefing.received"
            )
        ) {
            let result = self.secretary_store(request).await?;
            if result["issued"].is_string() {
                self.event_bus().briefing_changed();
            }
            return Ok(result);
        }
        if matches!(
            request["action"].as_str(),
            Some(
                "work.overview"
                    | "work.answer"
                    | "inquiry.preview"
                    | "inquiry.send"
                    | "inquiry.recover"
                    | "briefing.settings"
                    | "briefing.set"
                    | "briefing.track"
                    | "briefing.sources"
            )
        ) {
            // The local secretary route excludes remote bearers and devices.
            // The store checks the closed view schema before reading any rows.
            return self.secretary_store(request).await;
        }
        // Old interpretation tickets remain readable and interruptible via
        // the ordinary draft controls. They cannot authorize a new model turn.
        if request["action"] == "draft" && request["step"] == "interpret" {
            return Err(invalid("use_project_assistant_v2"));
        }
        if request["action"] == "staffing" || request["action"] == "draft" {
            if request["step"] == "apply"
                && (request["plan"]["kind"] == "person" || request["action"] == "draft")
            {
                // Finish installing the credential even if the response channel is gone.
                let handle = self.clone();
                return tokio::spawn(async move { handle.staffing_request(request).await })
                    .await
                    .map_err(|_| ControlError::Internal("staffing_request_interrupted".into()))?;
            }
            return self.staffing_request(request).await;
        }
        if matches!(
            request["action"].as_str(),
            Some(
                "people.list"
                    | "people.workspace"
                    | "groups.list"
                    | "groups.detail"
                    | "groups.preview"
                    | "groups.apply"
                    | "groups.receipt"
            )
        ) {
            return self.secretary_store(request).await;
        }
        if request["action"] == "intake" {
            return self.intake_request(request).await;
        }
        // A typed Option cannot distinguish an old client omitting a field
        // from an explicit reset. Preserve nulls only on these local writes.
        let reset = request["profile"].get("effort").is_some_and(Value::is_null);
        let reset_roles: Vec<_> = ["secretary", "manager"]
            .into_iter()
            .filter(|role| {
                request["policy"][role]
                    .get("effort")
                    .is_some_and(Value::is_null)
            })
            .collect();
        let reset_members: Vec<_> = request["policy"]["team"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, m)| m.get("effort").is_some_and(Value::is_null))
            .map(|(i, _)| i)
            .collect();
        let input: Request =
            serde_json::from_value(request).map_err(|_| invalid("invalid_secretary_request"))?;
        let mut hosted = matches!(input, Request::Delegate { use_host: true, .. });
        let confirming = matches!(input, Request::Confirm { approve: true, .. });
        let mut original = json!(input);
        if reset {
            original["profile"]["effort"] = Value::Null;
        }
        let mut response = match input {
            Request::Interrupt { request_id } => {
                let _guard = self.lifecycle_lock.lock().await;
                let interrupted = self.services.interrupt(&request_id);
                return Ok(json!({"request_id":request_id,"interrupted":interrupted}));
            }
            Request::Configure {
                version,
                mut policy,
            } => {
                let _guard = self.lifecycle_lock.lock().await;
                let sources = policy.validate()?;
                let mut policy = json!(policy);
                for role in reset_roles {
                    policy[role]["effort"] = Value::Null;
                }
                for i in reset_members {
                    policy["team"][i]["effort"] = Value::Null;
                }
                let result=self.secretary_store(json!({"action":"configure","version":version,"policy":policy,"sources":sources})).await?;
                self.event_bus().personal_event(json!({"recover":true}));
                return Ok(result);
            }
            Request::Profile { role, profile, .. } => {
                if !matches!(role.as_str(), "secretary" | "manager") {
                    return Err(invalid("invalid_service_role"));
                }
                Policy {
                    secretary: profile,
                    ..Policy::default()
                }
                .validate()?;
                let _guard = self.lifecycle_lock.lock().await;
                let result = self.secretary_store(original).await?;
                self.event_bus().personal_event(json!({"recover":true}));
                return Ok(result);
            }
            Request::Access { .. } => {
                let _guard = self.lifecycle_lock.lock().await;
                return self.secretary_store(original).await;
            }
            Request::Resume { .. } => {
                let resumed = self.secretary_store(original).await?;
                original = resumed["input"].clone();
                hosted = original["use_host"] == true;
                resumed["receipt"].clone()
            }
            // A legacy text retry reads only its exact receipt. Even if
            // running, it must never enter the host or advancement loop.
            Request::Send { .. }
            | Request::Preview { .. }
            | Request::Status { .. }
            | Request::Receipt { .. } => return self.secretary_store(json!(input)).await,
            Request::Revise { .. } | Request::Cancel { .. } | Request::Finish { .. } => {
                // Serialize revocation with a filesystem import's preflight and
                // receipt. Before and after this boundary edits are atomic.
                let _guard = self.lifecycle_lock.lock().await;
                return self.secretary_store(original).await;
            }
            Request::Context { .. } => return self.secretary_context(original, true).await,
            Request::Remember { .. } => return self.remember_note(original).await,
            Request::Chat { use_host: true, .. } => {
                let cp = self.clone();
                return tokio::spawn(async move { cp.secretary_chat(original).await })
                    .await
                    .map_err(|_| invalid("secretary_turn_interrupted"))?;
            }
            _ => self.secretary_store(json!(input)).await?,
        };
        if confirming
            && response["status"] == "running"
            && (response["personnel_changes"].is_array() || response["next"]["action"] == "create")
        {
            original = self
                .secretary_store(
                    json!({"action":"confirmed_input","operation_id":response["operation_id"]}),
                )
                .await?;
            hosted = original["use_host"] == true;
        }
        if hosted && response["status"] == "running" {
            let cp = self.clone();
            return tokio::spawn(async move { cp.hosted_delegation(original, response).await })
                .await
                .map_err(|_| invalid("secretary_turn_interrupted"))?;
        }
        // Every advance is a distinct commit. Let a concurrent revocation or
        // change of appointment take effect before the next step.
        let mut completed = std::collections::BTreeSet::new();
        while response["status"] == "running" {
            if !completed.insert(
                response["next"]["id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_secretary_step"))?
                    .to_owned(),
            ) {
                return self
                    .secretary_wait(&response, "secretary_step_unchanged")
                    .await;
            }
            match self.secretary_advance_for(&response, None).await {
                Ok(next) => response = next,
                Err(e) => return self.secretary_wait(&response, e.code()).await,
            }
        }
        Ok(response)
    }

    async fn secretary_wait(&self, plan: &Value, reason: &str) -> Result<Value, ControlError> {
        self.secretary_store(json!({"action":"wait","operation_id":plan["operation_id"],"step":plan["next"]["id"],"reason":reason})).await
    }

    async fn secretary_advance_for(
        &self,
        plan: &Value,
        token: Option<&crate::control_plane::TokenDigest>,
    ) -> Result<Value, ControlError> {
        self.advance_workbench(plan, token, None).await
    }

    async fn advance_locked_step(
        &self,
        plan: &Value,
        token: Option<&crate::control_plane::TokenDigest>,
    ) -> Result<Value, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        if token.is_some_and(|token| !self.services.live(token)) {
            return Err(invalid("service_operation_denied"));
        }
        let mut request = json!({"action":"advance","operation_id":plan["operation_id"],"step":plan["next"]["id"]});
        let step = self.secretary_store(request.clone()).await?;
        if step["action"] != "import" {
            return Ok(step);
        }
        let read = |key: &str| {
            step[key]
                .as_str()
                .ok_or_else(|| invalid("invalid_import_record"))
        };
        let receipt = if step["snapshot"].is_object() {
            self.import_snapshot_locked(
                read("project")?,
                json!({
                    "action":"import","location":read("path")?,
                    "digest":step["snapshot"]["digest"],"commit":step["snapshot"]["commit"],
                    "request_id":format!("internal:secretary:{}",read("id")?)
                }),
            )
            .await?
        } else {
            self.import_locked(
                &mut ImportRequest {
                    request_id: format!("internal:{}", read("id")?),
                    name: read("project")?.into(),
                    location: read("path")?.into(),
                    snapshot: false,
                },
                Some(read("source")?),
            )
            .await?
        };
        request["receipt"] = receipt["operation_id"].clone();
        self.secretary_store(request).await
    }
}
