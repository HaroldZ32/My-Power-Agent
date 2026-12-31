//! Wire types shared by the secretary store and clients. The existence of a
//! type does not enable a tool or grant the ability to perform the action.
use serde::{Deserialize, Serialize};

pub const FORMAT: &str = "staffing.seats.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    #[default]
    Host,
    Platform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    #[default]
    Leaf,
    Repreview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftPhase {
    Editing,
    Collecting,
    NeedsInput,
    NeedsReview,
    Blocked,
    Obsolete,
    Applied,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityPhase {
    Queued,
    Running,
    Stopping,
    Stopped,
    Finished,
    Reconcile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Stop,
    Withdraw,
    ResumeDraft,
    Repreview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    ActivityChanged,
    RequestIdConflict,
    ResumeItemForbidden,
    ResumeOperationMismatch,
    ChoiceConflict,
    UpgradeClientToReviewPlan,
}

/// The store constructs this binding after checking the original call and
/// decision. It is neither an input type nor part of the model's context.
#[derive(Debug)]
pub struct ResumeBinding {
    pub parent_turn: String,
    pub root_question_id: String,
    pub operation_id: String,
    pub trigger_kind: TriggerKind,
    pub decision_id: String,
    pub resume_id: String,
    pub round: u64,
    pub attempt: u64,
    pub runner: Runner,
    pub queue_seq: i64,
}

/// Renderable fields for one seat. Never attach a provider record, credential
/// source, filesystem path or the original tool input to this projection.
#[derive(Debug, Serialize)]
pub struct SeatView {
    pub seat_ref: String,
    pub name: Option<String>,
    pub person_ref: Option<String>,
    pub source: String,
    pub role: String,
    pub title: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub account_alias: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MissingField {
    pub seat_ref: String,
    pub field: String,
}

#[derive(Debug, Serialize)]
pub struct DraftView {
    pub draft_ref: String,
    pub draft_revision: u64,
    pub format: &'static str,
    pub phase: DraftPhase,
    pub seats: Vec<SeatView>,
    /// None means the draft has not yet been checked. Some([]) is complete.
    pub missing: Option<Vec<MissingField>>,
}

/// Public activity fields only. Internal attempts, process references and
/// the raw business effect must never be copied into this view.
#[derive(Debug, Serialize)]
pub struct Activity {
    pub activity_ref: String,
    pub version: u64,
    pub parent_turn: String,
    pub phase: ActivityPhase,
    pub since_ms: i64,
    pub actions: Vec<Action>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<Runner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<String>,
}

/// Decode the action payload after routing the authenticated personal.control
/// envelope. Each variant admits only its own versioned references.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action_kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    Stop {
        activity_ref: String,
        version: u64,
        request_id: String,
    },
    Withdraw {
        activity_ref: String,
        version: u64,
        request_id: String,
    },
    ResumeDraft {
        activity_ref: String,
        version: u64,
        request_id: String,
        draft_ref: String,
        draft_revision: u64,
    },
    Repreview {
        activity_ref: String,
        version: u64,
        request_id: String,
        draft_ref: String,
        draft_revision: u64,
        card_ref: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeDone {
    pub request: String,
    pub revision: u64,
    pub attempt: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Monitor {
    pub advanced: bool,
    pub stage: String,
    pub write_rejections: u64,
}

use serde_json::Value;

/// Shared by the service token and by the transaction that re-derives the
/// binding. Neither the tool list nor an environment variable grants access.
pub(crate) fn check_resume(scope: &Value, tool: &str, args: &Value) -> Result<(), &'static str> {
    if args.get("item").is_some() || args.get("items").is_some() {
        return Err("resume_item_forbidden");
    }
    let Some(fields) = args.as_object() else {
        return Err("invalid_tool_arguments");
    };
    let only = |allowed: &[&str]| fields.keys().all(|k| allowed.contains(&k.as_str()));
    let same_project = scope["project"].is_string() && args["project"] == scope["project"];
    let same_draft = scope["draft_ref"].is_string() && args["draft_ref"] == scope["draft_ref"];
    let allowed = match tool {
        "chat_staffing" => {
            (args.get("draft_ref").is_none() || same_draft)
                && (args.get("project_ref").is_none()
                    || args["project_ref"] == scope["project_ref"])
                && (if scope["project"].is_string() {
                    (same_project || (same_draft && args["project"].is_null()))
                        && args["standalone"] != true
                } else {
                    args["project"].is_null()
                        && (scope["standalone"] != true || args["standalone"] == true || same_draft)
                })
        }
        "chat_question" => only(&[
            "question",
            "choices",
            "recommended",
            "multiple",
            "allow_text",
        ]),
        "chat_follow" => args["action"] == "status" && only(&["action"]),
        "chat_lookup" => match args["view"].as_str() {
            Some("staffing") => {
                same_draft && only(&["view", "draft_ref", "draft_revision", "offset"])
            }
            Some("candidates") => same_project && only(&["view", "project", "cursor"]),
            _ => false,
        },
        _ => false,
    };
    allowed.then_some(()).ok_or("resume_operation_mismatch")
}

/// A roster approval never implies authorization to issue a root order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionChoice {
    #[default]
    TeamOnly,
    Record,
    Defer,
    Execute,
}

/// Reconstruct the choice from the exact card. Only the choice is supplied
/// by the user. Neither client nor model can add scope, people or authority.
pub fn appointment_decision(
    card: &serde_json::Value,
    choice: ExecutionChoice,
) -> Option<serde_json::Value> {
    use serde_json::{json, Value};
    let effect = &card["effect"];
    let p = &effect["proposal"];
    let x = &p["execution"];
    let mut leaders = effect["people"]
        .as_array()?
        .iter()
        .filter(|row| row["role"] == "leader");
    let leader = leaders.next()?;
    let valid = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
    (x["format"] == super::APPOINTMENT_CONSENT_FORMAT
        && x["source"] == "local_human_composer"
        && x["inbound"]
            .as_array()
            .is_some_and(|paths| paths.iter().all(valid))
        && x["goal_only"].is_boolean()
        && valid(&x["operation_id"])
        && valid(&x["origin_turn"])
        && valid(&p["turn"])
        && valid(&p["goal"])
        && matches!(
            p["limits"]["work_kind"].as_str(),
            Some("read_only" | "change")
        )
        && p["leader"].is_null()
        && p["appointment"].is_null()
        && leaders.next().is_none()
        && valid(&leader["seat_ref"])
        && valid(&leader["id"])
        && leader["id"] == effect["target"]["leader"]
        && valid(&card["operation_id"])
        && valid(&card["review_id"])
        && valid(&card["id"])
        && card["revision"] == card["draft_revision"]
        && card["operation_id"] != x["operation_id"])
        .then(|| {
            json!({"format":x["format"],"choice":choice,"operation_id":x["operation_id"],
            "staffing_operation":card["operation_id"],"leader_seat":leader["seat_ref"],
            "review_id":card["review_id"]})
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json};

    #[test]
    fn control_rejects_internal_bindings_and_missing_target_versions() {
        let mut c = json!({"activity_ref":"a","version":1,"action_kind":"repreview","request_id":"t",
            "draft_ref":"d","draft_revision":2,"card_ref":"q"});
        assert!(matches!(
            from_value::<Control>(c.clone()),
            Ok(Control::Repreview { .. })
        ));
        for key in [
            "runner",
            "attempt",
            "identity",
            "resume_id",
            "queue_seq",
            "operation_id",
            "parent_turn",
        ] {
            let mut forged = c.clone();
            forged[key] = json!("x");
            assert!(from_value::<Control>(forged).is_err());
        }
        c.as_object_mut().unwrap().remove("card_ref");
        assert!(from_value::<Control>(c.clone()).is_err());
        c["action_kind"] = json!("resume_draft");
        assert!(from_value::<Control>(c.clone()).is_ok());
        c["action_kind"] = json!("withdraw");
        assert!(from_value::<Control>(c).is_err());
    }
}
