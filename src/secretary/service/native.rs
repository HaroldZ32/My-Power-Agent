//! Wire an ephemeral host request to the locally authenticated human.
//! No native reply is carried over to a later process or model turn.
use super::*;
use crate::orchestrator::host::native::{Binding, Interactions};

impl Services {
    pub(in crate::secretary) fn dispatch_native(&self, delivery: &Value) -> bool {
        let Ok(map) = self.0.lock() else {
            return false;
        };
        let Some(s) = map.values().find(|s| {
            s.context["personal_turn"] == delivery["turn"]
                && delivery["agent"] == s.agent
                && delivery["harness"] == s.harness.as_str()
                && s.expires() > Instant::now()
                && s.stop.borrow().is_none()
                && s.native.is_some()
        }) else {
            return false;
        };
        let Some((session, id)) = delivery["session"].as_str().zip(delivery["id"].as_str()) else {
            return false;
        };
        s.native.as_ref().is_some_and(|(sid, live)| {
            sid == session && live.respond(session, id, &delivery["reply"])
        })
    }
}

impl ControlPlaneHandle {
    pub(super) async fn native_events(
        &self,
        mut events: tokio::sync::broadcast::Receiver<HostEvent>,
        lease: &Lease,
        binding: &Binding,
        session: &str,
    ) {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            let ev = match events.recv().await {
                Ok(ev) => ev,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            };
            let HostEvent::Interaction {
                session_id,
                request_id,
                pending,
            } = ev
            else {
                continue;
            };
            if session_id != session {
                continue;
            }
            let Some(scope) = self.services.lookup(&lease.key) else {
                break;
            };
            let turn = &scope.context["personal_turn"];
            let mut request = json!({"action":"personal.native.expire","host_session":session,"id":request_id,"request_id":turn});
            if pending {
                let Some(mut details) = binding.owner.details(session, &request_id) else {
                    continue;
                };
                let left = scope
                    .expires()
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u64;
                details["ttl_ms"] = json!(left.min(details["ttl_ms"].as_u64().unwrap_or(0)));
                request["action"] = json!("personal.native.open");
                request["details"] = details;
                request["actor"] = json!(scope.agent);
                request["harness"] = json!(scope.harness.as_str());
            }
            if let Ok(reply) = self.secretary_store(request).await {
                if let Some(allowed) = reply["reuse"].as_bool() {
                    binding.owner.respond(
                        session,
                        &request_id,
                        &json!({"decision":if allowed{"once"}else{"deny"},"reuse":true}),
                    );
                } else {
                    self.event_bus().personal_event(json!({"request_id":turn}));
                }
            } else if pending {
                binding
                    .owner
                    .respond(session, &request_id, &json!({"decision":"cancel"}));
            }
        }
    }
}

pub(super) fn registry(binding: &Option<Binding>) -> Option<(String, Interactions)> {
    binding
        .as_ref()
        .map(|v| (v.session.clone(), v.owner.clone()))
}
