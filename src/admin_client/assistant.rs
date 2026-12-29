//! A single, explicitly reviewed transfer. Only the selected body and share
//! level are submitted. Receipt lookups and cancellation never repeat either.
use super::*;
use crate::store::action::api::Operation;

pub const CAPABILITY: &str = "conversation.assist.v2";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Share {
    Message,
    Project,
    History,
}

#[derive(Clone, Serialize, PartialEq, Eq)]
pub struct Ticket {
    project: String,
    expected_instance: String,
    expected_policy_version: u64,
    request_id: String,
}

fn has(caps: &Value, field: &str, required: &str) -> bool {
    caps[field]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == required))
}

fn present(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn active(review: &Value) -> bool {
    let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return false;
    };
    review["expires_ms"]
        .as_u64()
        .is_some_and(|expires| u128::from(expires) > now.as_millis())
}

pub(super) fn metadata_only(reply: &Value) -> bool {
    reply["reason"] == "secretary_policy_changed"
        && reply["summary"].is_null()
        && reply["recipient"].is_null()
        && reply["proposals"].as_array().is_some_and(Vec::is_empty)
}

pub fn supported(caps: &Value) -> bool {
    has(caps, "capabilities", CAPABILITY)
        && ["read", "chat", "model"]
            .iter()
            .all(|p| has(caps, "permissions", p))
        && present(&caps["project"])
        && present(&caps["instance"])
        && caps["policy_version"].is_u64()
}

impl Ticket {
    pub fn new(caps: &Value, request_id: String) -> Result<Self, String> {
        if !supported(caps) || request_id.trim().is_empty() {
            return Err("conversation.assist.v2 unavailable".into());
        }
        Ok(Self {
            project: caps["project"].as_str().unwrap().into(),
            expected_instance: caps["instance"].as_str().unwrap().into(),
            expected_policy_version: caps["policy_version"].as_u64().unwrap(),
            request_id,
        })
    }
    pub fn request_id(&self) -> &str {
        &self.request_id
    }
    pub fn current(&self, caps: &Value) -> bool {
        supported(caps)
            && caps["project"] == self.project
            && caps["instance"] == self.expected_instance
            && caps["policy_version"] == self.expected_policy_version
    }
    fn matches(&self, reply: &Value) -> bool {
        reply["request_id"] == self.request_id
            && reply["instance"] == self.expected_instance
            && reply["project"] == self.project
            && reply["policy_version"] == self.expected_policy_version
    }
    fn envelope(&self, action: &str) -> Value {
        let mut req = json!(self);
        req["requires"] = json!(CAPABILITY);
        req["action"] = json!(action);
        req
    }
    fn content(&self, action: &str, share: Share, text: &str) -> Value {
        let mut req = self.envelope(action);
        req["use_host"] = json!(true);
        req["text"] = json!(text);
        req["share"] = json!(share);
        req
    }
    fn check(&self, reply: Value) -> Result<Value, String> {
        if !self.matches(&reply)
            || !matches!(
                reply["status"].as_str(),
                Some("generating" | "done" | "cancelled" | "interrupted")
            )
        {
            return Err("invalid_assistant_receipt".into());
        }
        Ok(reply)
    }
}

/// Constructible only from a scoped assistant preview. Changing any content
/// or the level of information sharing requires a fresh ticket and preview.
pub struct Review {
    ticket: Ticket,
    text: String,
    share: Share,
    preview: Value,
}

impl Review {
    fn validated(
        ticket: Ticket,
        text: String,
        share: Share,
        preview: Value,
    ) -> Result<Self, String> {
        if !ticket.matches(&preview)
            || preview["status"] != "review"
            || preview["share"] != json!(share)
            || !present(&preview["review_id"])
            || !present(&preview["operation_id"])
            || preview["revision"].as_u64().is_none_or(|r| r == 0)
            || !active(&preview)
            || !present(&preview["recipient"]["harness"])
            || !present(&preview["recipient"]["model"])
        {
            return Err("invalid_assistant_review".into());
        }
        Ok(Self {
            ticket,
            text,
            share,
            preview,
        })
    }
    pub fn ticket(&self) -> &Ticket {
        &self.ticket
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn share(&self) -> Share {
        self.share
    }
    pub fn preview(&self) -> &Value {
        &self.preview
    }
    fn submission(&self) -> Value {
        let mut req = self.ticket.content("assist.submit", self.share, &self.text);
        for key in ["review_id", "operation_id", "revision"] {
            req[key] = self.preview[key].clone();
        }
        req["approve"] = json!(true);
        req
    }
    fn check(&self, reply: Value) -> Result<Value, String> {
        if ["operation_id", "revision"]
            .into_iter()
            .any(|key| self.preview[key] != reply[key])
            || !metadata_only(&reply)
                && ["share", "recipient"]
                    .into_iter()
                    .any(|key| self.preview[key] != reply[key])
        {
            return Err("assistant_review_changed".into());
        }
        self.ticket.check(reply)
    }
}

impl AdminClient {
    pub async fn assist_preview(
        &self,
        ticket: Ticket,
        text: String,
        share: Share,
    ) -> Result<Review, String> {
        if text.trim().is_empty() {
            return Err("empty_assistant_text".into());
        }
        let preview = self
            .conversation(ticket.content("assist.preview", share, &text))
            .await?;
        Review::validated(ticket, text, share, preview)
    }
    pub async fn assist_submit(&self, review: &Review) -> Result<Value, String> {
        if !active(review.preview()) {
            return Err("assistant_review_expired".into());
        }
        review.check(self.conversation(review.submission()).await?)
    }
    pub async fn assist_receipt(&self, ticket: &Ticket) -> Result<Value, String> {
        ticket.check(self.conversation(ticket.envelope("assist.receipt")).await?)
    }
    pub async fn assist_cancel(&self, ticket: &Ticket) -> Result<Value, String> {
        ticket.check(self.conversation(ticket.envelope("assist.cancel")).await?)
    }
}

// Proposals are structured work reviews from the service. The model's summary
// is display-only. Each action retains its independent work request key.
pub fn proposal(caps: &Value, review: &Value) -> Result<ProjectAction, String> {
    let invalid = || "invalid_assistant_proposal".to_owned();
    let id = review["request_id"]
        .as_str()
        .ok_or_else(invalid)?
        .to_owned();
    let ticket = Ticket::new(caps, id.clone())?;
    let operation = Operation::decode(&review["operation"], &ticket.expected_instance)
        .map_err(|_| invalid())?;
    if !ticket.matches(review)
        || !present(&review["operation_id"])
        || !present(&review["review_id"])
        || review["revision"].as_u64().is_none_or(|r| r == 0)
        || !active(review)
        || review["status"] != "review"
        || review["card"]["action"] != operation.kind()
        || !review["operation"]
            .as_object()
            .is_some_and(|op| op.iter().all(|(k, v)| review["card"][k] == *v))
        || review["requires_confirm"] != operation.requires_confirmation()
        || !has(caps, "permissions", operation.kind())
        || operation.requires_confirmation() && !has(caps, "permissions", "confirm")
        || matches!(operation, Operation::Query {})
    {
        return Err(invalid());
    }
    ProjectAction::from_capabilities(caps, id, operation)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn caps() -> Value {
        json!({"capabilities":[CAPABILITY,"conversation.actions.v2"],"permissions":["read","chat","model","automatic","confirm"],
            "project":"p","instance":"i","policy_version":4})
    }
    fn preview() -> Value {
        json!({"project":"p","instance":"i","policy_version":4,"request_id":"r","operation_id":"o","revision":1,
            "review_id":"v","expires_ms":4_102_444_800_000_i64,"status":"review","share":"message",
            "recipient":{"harness":"pi","model":"fixture"}})
    }

    #[test]
    fn preview_needs_its_own_capability_permission_and_immutable_recipient() {
        for field in [
            "capabilities",
            "permissions",
            "project",
            "instance",
            "policy_version",
        ] {
            let mut invalid = caps();
            invalid[field] = Value::Null;
            assert!(!supported(&invalid))
        }
        let mut legacy = caps();
        legacy["capabilities"] = json!(["conversation.v1", "conversation.actions.v2"]);
        assert!(!supported(&legacy));
        for missing in ["read", "chat", "model"] {
            let mut invalid = caps();
            invalid["permissions"]
                .as_array_mut()
                .unwrap()
                .retain(|v| v != missing);
            assert!(!supported(&invalid));
        }
        let ticket = Ticket::new(&caps(), "r".into()).unwrap();
        for field in [
            "request_id",
            "instance",
            "project",
            "revision",
            "policy_version",
            "operation_id",
            "share",
            "review_id",
            "expires_ms",
            "recipient",
        ] {
            let mut invalid = preview();
            invalid[field] = Value::Null;
            assert!(
                Review::validated(ticket.clone(), "x".into(), Share::Message, invalid).is_err(),
                "{field}"
            )
        }
        let mut invalid = preview();
        invalid["recipient"]["model"] = Value::Null;
        assert!(Review::validated(ticket.clone(), "x".into(), Share::Message, invalid).is_err());
        assert!(Review::validated(ticket, "x".into(), Share::History, preview()).is_err());
    }

    #[test]
    fn waiting_probes_only_the_scoped_receipt_and_cannot_confirm_another_turn() {
        let ticket = Ticket::new(&caps(), "r".into()).unwrap();
        let review =
            Review::validated(ticket.clone(), " x\n".into(), Share::Message, preview()).unwrap();
        let req = review.submission();
        assert_eq!(req["text"], " x\n");
        assert_eq!(req["approve"], true);
        let path = "/api/v1/conversation";
        let read = activity::read_for(path, &req).unwrap();
        assert_eq!(
            read,
            json!({"action":"assist.receipt","requires":CAPABILITY,"project":"p",
            "expected_instance":"i","expected_policy_version":4,"request_id":"r"})
        );
        assert!(activity::read_for(path, &ticket.envelope("assist.cancel")).is_none());
        assert!(
            activity::read_for(path, &ticket.content("assist.preview", Share::History, "x"))
                .is_none()
        );
        let mut reply = preview();
        reply["status"] = json!("done");
        for field in [
            "request_id",
            "project",
            "instance",
            "policy_version",
            "revision",
            "operation_id",
            "share",
            "status",
        ] {
            let mut invalid = reply.clone();
            invalid[field] = Value::Null;
            assert!(completed(&req, &read, invalid).is_none(), "{field}");
        }
        for status in ["cancelled", "done", "interrupted"] {
            reply["status"] = json!(status);
            assert!(completed(&req, &read, reply.clone()).is_some());
        }
        reply["status"] = json!("generating");
        assert!(completed(&req, &read, reply).is_none());
    }

    #[test]
    fn assistant_create_preserves_the_exact_preview_even_when_the_schema_supplies_defaults() {
        let mut caps = caps();
        caps["permissions"]
            .as_array_mut()
            .unwrap()
            .push(json!("create"));
        let mut review = preview();
        let original = json!({"kind":"create","work_kind":"read_only","outcome":"opaque"});
        review["operation"] = original.clone();
        review["card"] = original.clone();
        review["card"]["action"] = json!("create");
        review["requires_confirm"] = json!(false);
        let action = proposal(&caps, &review).unwrap();
        assert_ne!(json!(action.operation), original);
        let sent = action.submission(Some(&review), None).unwrap();
        assert_eq!(sent["operation"], original);
        assert_eq!(sent["request_id"], review["request_id"]);
        assert_eq!(sent["operation_id"], review["operation_id"]);
        assert_eq!(sent["review_id"], review["review_id"]);
        assert_eq!(sent["revision"], review["revision"]);
        review["operation"]["dispatch"] = json!("hold");
        assert!(action.submission(Some(&review), None).is_err());
    }

    #[test]
    fn only_service_work_cards_can_be_submitted_with_original_keys() {
        let mut review = preview();
        review["operation"] = json!({"kind":"automatic","expected_version":8,"on":false});
        review["card"] = review["operation"].clone();
        review["card"]["action"] = json!("automatic");
        review["requires_confirm"] = json!(true);
        let op = proposal(&caps(), &review).unwrap();
        assert_eq!(op.request_id, "r");
        let mut missing = caps();
        missing["permissions"] = json!(["read", "chat", "model", "automatic"]);
        assert!(proposal(&missing, &review).is_err());
        review["card"]["on"] = json!(true);
        assert!(proposal(&caps(), &review).is_err());
        assert!(proposal(&caps(), &json!({"summary":review.to_string()})).is_err());
    }
}
