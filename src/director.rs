//! Director history is replay-only. New recommendations come from an
//! appointment-scoped MCP call over one scheduler-selected problem.
use crate::control_plane::{ControlError, ControlPlaneHandle};
use crate::store::WorkCommand;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use tokio::sync::watch;

#[derive(Clone, Copy)]
pub(crate) enum Review {
    Conflict,
    Issue,
}

impl Review {
    pub(crate) fn role(self) -> &'static str {
        match self {
            Self::Conflict => "manager_coordination",
            Self::Issue => "manager_issue",
        }
    }
}

// Binds the one allowed recommendation to its bearer. Never accept an
// operation body, appointment, request key or authority from the host.
#[derive(Clone)]
pub(crate) struct Recommendation {
    pub(crate) review: Review,
    pub(crate) answer: Arc<OnceLock<Value>>,
}

impl Recommendation {
    pub(crate) fn submit(&self, context: &Value, req: &Value) -> Option<Value> {
        if req["op"] != "manager_submit"
            || !req.as_object()?.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "op" | "token" | "agent_id" | "choice" | "issue_id" | "project_ref"
                )
            })
        {
            return None;
        }
        let choice = req["choice"].as_str()?;
        if req.get("project_ref").is_some() != (choice == "cross_once") {
            return None;
        }
        let mut result = json!({"choice":choice});
        match (self.review, choice, req.get("issue_id")) {
            (_, "wait", None) | (Review::Conflict, "staff", None) => {}
            (Review::Conflict, "move", None)
                if context["conflict"]["options"]["move"]["candidate"].is_object() => {}
            (Review::Conflict, "move_once", None)
                if context["level"] == 2
                    && context["conflict"]["options"]["move_once"]["protocol"] == 1
                    && context["conflict"]["options"]["move"]["candidate"].is_object() => {}
            (Review::Conflict, "cross_once", None) if context["level"] == 2 => {
                let option = &context["conflict"]["options"]["cross_once"];
                let uid = req["project_ref"].as_str()?;
                let pair = option["instances"].as_array()?;
                if option["protocol"] != 1
                    || pair.len() != 2
                    || pair[0] == pair[1]
                    || !pair.iter().any(|v| v == uid)
                {
                    return None;
                }
                result["project_ref"] = json!(uid);
            }
            (Review::Issue, "repair", Some(Value::String(id))) => {
                let issue = context["issues"]
                    .as_array()?
                    .iter()
                    .find(|i| i["id"] == *id)?;
                result["operation"] = json!({"action":"issue.authorize","id":id,
                    "serial":issue["serial"],"round":issue["round"]});
            }
            _ => return None,
        }
        let submitted = self.answer.get_or_init(|| result.clone());
        (submitted == &result).then(|| json!({"ok":true,"status":"recommended","choice":choice}))
    }
}

impl ControlPlaneHandle {
    async fn director_call(
        &self,
        request: Value,
        generated: Option<Value>,
        device: Option<String>,
    ) -> Result<Value, ControlError> {
        self.work(WorkCommand::Director {
            request,
            generated,
            device,
        })
        .await
    }

    pub async fn director_request(
        &self,
        request: Value,
        device: Option<String>,
    ) -> Result<Value, ControlError> {
        if matches!(
            request["action"].as_str(),
            Some(
                "coordination.decide"
                    | "coordination.owner"
                    | "coordination.preview"
                    | "coordination.move"
            )
        ) && device.is_none()
        {
            let installed = Self::installed_harnesses();
            return self
                .director_call(request, Some(json!({"installed":installed})), None)
                .await;
        }
        if request["action"] == "coordination.review" && device.is_none() {
            return self.coordinate(request, false).await;
        }
        let replay = matches!(
            request["action"].as_str(),
            Some("ask" | "advise" | "refresh")
        );
        self.director_call(
            request,
            replay.then(|| json!({"receipt_only":true})),
            device,
        )
        .await
    }

    async fn coordinate(&self, request: Value, watch: bool) -> Result<Value, ControlError> {
        let _guard = self.manager_lock.lock().await;
        let reserved = self
            .director_call(
                request.clone(),
                Some(json!({"reserve":true,"watch":watch,"installed":Self::installed_harnesses()})),
                None,
            )
            .await?;
        if !reserved["ticket"].is_string() {
            return Ok(reserved);
        }
        let mut result = json!({"ticket":reserved["ticket"]});
        match self
            .manager_recommendation(Review::Conflict, reserved["input"].clone())
            .await
        {
            Ok((reply, version)) => {
                result["reply"] = reply;
                result["manager_version"] = version;
            }
            Err(e) => result["error"] = json!(e.code()),
        }
        result["installed"] = json!(Self::installed_harnesses());
        self.director_call(request, Some(result), None).await
    }

    async fn review_conflicts(&self, epoch: &Value) -> Result<(), ControlError> {
        let view = self
            .director_call(json!({"action":"coordination.list"}), None, None)
            .await?;
        if view["epoch"] != *epoch {
            return Ok(());
        }
        for row in view["conflicts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["review"].is_null())
        {
            let req =
                json!({"action":"coordination.review","problem":row["problem"],"epoch":epoch});
            self.coordinate(req, true).await?;
        }
        // Existing inbound issue delegation keeps its independent policy,
        // issue identity and relation. Waiting on a parent never authorizes a repair.
        for issue in view["issues"].as_array().into_iter().flatten() {
            let key = format!(
                "watch-{epoch}-{}",
                crate::store::sha256_hex(&issue.to_string())
            );
            let _guard = self.manager_lock.lock().await;
            let req = json!({"action":"advise","project":issue["project"],
                "expected_instance":issue["instance"],"expected_epoch":epoch,
                "request_id":key,"pending":issue["pending"]});
            let mut checked = self
                .director_call(req.clone(), Some(json!({"issue_watch":true})), None)
                .await?;
            if !checked["context"].is_object() {
                continue;
            }
            let (mut reply, version) = self
                .manager_recommendation(Review::Issue, checked["context"].take())
                .await?;
            reply["summary"] = reply["choice"].clone();
            checked["reply"] = reply;
            checked["manager_version"] = version;
            self.director_call(req, Some(checked), None).await?;
        }
        Ok(())
    }

    pub async fn manager_watch(&self, mut stop: watch::Receiver<bool>) {
        let mut events = self.subscribe_events();
        while !*stop.borrow() {
            let config = self
                .director_call(
                    json!({"action":"manager","include_staffing":true}),
                    None,
                    None,
                )
                .await
                .unwrap_or_default();
            // The default path never takes the adviser lock or inspects
            // installed hosts. New requests wake this task via work_changed.
            if config["staffing_pending"] == true {
                tokio::select! {
                    _=stop.changed()=>return,
                    result=self.staff_shortage()=>match result {
                        Ok(true)=>continue,
                        Ok(false)=>{},
                        Err(e)=>eprintln!("staffing review: {e}"),
                    }
                }
            }
            if config["policy"]["watch"] == true {
                tokio::select! {
                    _=stop.changed()=>return,
                    result=self.review_conflicts(&config["epoch"])=>if let Err(e)=result{eprintln!("manager review: {e}");}
                }
            }
            loop {
                tokio::select! {
                    _=stop.changed()=>return,
                    event=events.recv()=>match event{
                        Ok(e) if matches!(e.kind.as_str(),"work_changed"|"manager_changed")=>break,
                        Ok(_)=>{},
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>break,
                        Err(_)=>return,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendations_are_closed_scoped_and_idempotent() {
        let scope = |review| Recommendation {
            review,
            answer: Default::default(),
        };
        let conflict = scope(Review::Conflict);
        let issue = scope(Review::Issue);
        let mut facts = json!({"issues":[{"id":"I-1","round":2,"serial":7}]});
        let shift = json!({"op":"manager_submit","choice":"move"});
        let once = json!({"op":"manager_submit","choice":"move_once"});
        let prefer = json!({"op":"manager_submit","choice":"cross_once","project_ref":"uid-b"});
        let repair = json!({"op":"manager_submit","choice":"repair","issue_id":"I-1"});
        assert!(conflict.submit(&facts, &shift).is_none());
        facts["conflict"]["options"]["move"]["candidate"] = json!({"owner":"1"});
        for request in [
            json!({"op":"manager_submit","choice":"wait","operation":{"action":"create"}}),
            json!({"op":"manager_submit","choice":"repair","issue_id":"I-2"}),
            json!({"op":"manager_submit","choice":"repair","issue_id":"I-1","serial":8}),
            json!({"op":"manager_submit","choice":"staff","issue_id":"I-1"}),
            json!({"op":"secretary_step","choice":"wait"}),
        ] {
            assert!(conflict.submit(&facts, &request).is_none());
            assert!(issue.submit(&facts, &request).is_none());
        }
        assert!(conflict.submit(&facts, &repair).is_none());
        assert!(conflict.submit(&facts, &once).is_none());
        let next = scope(Review::Conflict);
        facts["conflict"]["options"]["move_once"] = json!({"protocol":1});
        facts["level"] = json!(1);
        assert!(next.submit(&facts, &once).is_none());
        facts["level"] = json!(2);
        assert!(issue.submit(&facts, &once).is_none());
        assert!(next.submit(&facts, &once).is_some());
        let cross = scope(Review::Conflict);
        assert!(cross.submit(&facts, &prefer).is_none());
        facts["conflict"]["options"]["cross_once"] =
            json!({"protocol":1,"instances":["uid-a","uid-b"]});
        assert!(issue.submit(&facts, &prefer).is_none());
        for invalid in [
            json!({"op":"manager_submit","choice":"wait","project_ref":"uid-b"}),
            json!({"op":"manager_submit","choice":"cross_once","project_ref":"uid-c"}),
            json!({"op":"manager_submit","choice":"cross_once","project_ref":"uid-b","issue_id":"I-1"}),
            json!({"op":"manager_submit","choice":"cross_once"}),
        ] {
            assert!(cross.submit(&facts, &invalid).is_none());
        }
        facts["level"] = json!(1);
        assert!(cross.submit(&facts, &prefer).is_none());
        facts["level"] = json!(2);
        assert!(cross.submit(&facts, &prefer).is_some());
        assert!(cross.submit(&facts, &prefer).is_some());
        assert!(cross.submit(&facts, &once).is_none());
        assert!(next.submit(&facts, &shift).is_none());
        assert!(issue.submit(&facts, &shift).is_none());
        assert!(conflict.submit(&facts, &shift).is_some());
        assert!(issue.submit(&facts, &repair).is_some());
        assert!(issue.submit(&facts, &repair).is_some());
        assert!(issue
            .submit(&facts, &json!({"op":"manager_submit","choice":"wait"}))
            .is_none());
        assert_eq!(
            issue.answer.get().unwrap()["operation"],
            json!({"action":"issue.authorize","id":"I-1","round":2,"serial":7})
        );
    }
}
