//! A deterministic continuation never obtains a host or MCP credential.
//! Queue ownership and every discovery checkpoint are checked by the store.
use super::*;

fn available() -> bool {
    enabled("MPA_PERSONAL_CHAT")
        && enabled("MPA_CHAT_TOOLS")
        && enabled("MPA_CHAT_PLANS")
        && !is_host_mode_off_env()
}

impl ControlPlaneHandle {
    pub(super) fn start_platform(&self, turn: Value) {
        let parent = turn["parent_turn"].clone();
        let mut reservation = json!({"request_id":turn["request_id"],"round":turn["round"]});
        let cp = self.clone();
        tokio::spawn(async move {
            if let Err(e) = cp.run_platform(&mut reservation).await {
                if e.code() != "personal_turn_inactive" {
                    reservation["action"] = json!("personal.platform.block");
                    reservation["reason"] = json!(e.code());
                    let _ = cp.secretary_store(reservation).await;
                }
            }
            cp.event_bus()
                .personal_event(json!({"request_id":parent,"recover":true}));
        });
    }

    async fn run_platform(&self, reservation: &mut Value) -> Result<(), ControlError> {
        let mut events = self.event_bus().subscribe_personal();
        let mut work = self.subscribe_events();
        let mut direct = self.event_bus().subscribe_direct();
        loop {
            if !available() {
                return Err(invalid("chat_plans_disabled"));
            }
            reservation["action"] = json!("personal.platform.acquire");
            let result = self.secretary_store(reservation.clone()).await?;
            if result.is_object() {
                *reservation = result;
                break;
            }
            use tokio::sync::broadcast::error::RecvError;
            tokio::select! {
                change=events.recv()=>if matches!(change,Err(RecvError::Closed)){return Err(invalid("service_interrupted"));},
                change=work.recv()=>if matches!(change,Err(RecvError::Closed)){return Err(invalid("service_interrupted"));},
                change=direct.changed()=>if change.is_err(){return Err(invalid("service_interrupted"));},
            }
        }
        let mut discovery = None;
        loop {
            if !available() {
                return Err(invalid("chat_plans_disabled"));
            }
            let mut req = reservation.clone();
            req["action"] = json!("personal.platform.step");
            req["platform"] = self.plan_platform().await;
            if let Some(result) = discovery.take() {
                req["platform"]["discovery"] = result;
            }
            let result = self.secretary_store(req).await?;
            if !result["reservation"].is_object() {
                return Ok(());
            }
            *reservation = result["reservation"].clone();
            let plan = &result["probe"];
            if plan.is_object() {
                let probe = self.run_chat_model_discovery(plan);
                tokio::pin!(probe);
                loop {
                    tokio::select! {
                        answer=&mut probe=>{discovery=Some(answer);break;},
                        change=events.recv()=>{
                            if matches!(change, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                                return Err(invalid("service_interrupted"));
                            }
                            let mut live=reservation.clone();
                            live["action"]=json!("personal.platform.live");
                            self.secretary_store(live).await?;
                        }
                    }
                }
            }
        }
    }
}
