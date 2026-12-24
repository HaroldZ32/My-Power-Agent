//! Common ACP consent. A host confirmation is narrower than a standing
//! platform permission. Project reads and business operations keep their
//! own preflight and decision. Only an exact directory read can share an
//! individual decision with the platform.
use super::native::{Answer, Interactions, Prompt, Start};
use serde_json::{json, Value};
use tokio::sync::mpsc;

fn option(params: &Value, allow: bool) -> Option<&str> {
    let options = params["options"].as_array()?;
    let (kind, legacy) = if allow {
        ("allow_once", "allow-once")
    } else {
        ("reject_once", "reject-once")
    };
    let mut offered = options
        .iter()
        .filter(|o| o["kind"] == kind || o["kind"] == legacy);
    let option = offered.next()?;
    if offered.next().is_some() {
        return None;
    }
    let id = option["optionId"].as_str()?;
    if id.trim() != id
        || id.is_empty()
        || id.len() > 512
        || id.chars().any(char::is_control)
        || options.iter().filter(|o| o["optionId"] == id).count() != 1
    {
        return None;
    }
    match id.to_ascii_lowercase().as_str() {
        "allow" | "allow_once" | "allow-once" if !allow => None,
        "deny" | "reject" | "reject_once" | "reject-once" if allow => None,
        "allow_always" | "allow-always" | "reject_always" | "reject-always" => None,
        _ => Some(id),
    }
}

fn selected(id: &str) -> Value {
    json!({"outcome":"selected","optionId":id})
}

pub(crate) fn outcome(params: &Value, allow: bool) -> Value {
    option(params, allow)
        .map(selected)
        .unwrap_or_else(|| json!({"outcome":"cancelled"}))
}

pub(crate) fn directory(args: &Value) -> Option<&str> {
    if args.as_object()?.len() != 1 {
        return None;
    }
    args["view"].as_str().filter(|v| {
        matches!(
            *v,
            "people" | "projects" | "models" | "coordination" | "staff_config"
        )
    })
}

// Returns true only if the ordinary synchronous reply must be suppressed.
// Each host still validates the active turn, filtered tool and identity.
pub(crate) fn dispatch(
    broker: &Interactions,
    session: &str,
    wire: &Value,
    params: &Value,
    view: &str,
    replies: &mpsc::Sender<String>,
) -> bool {
    let Some(call) = params["toolCall"]["toolCallId"].as_str() else {
        return false;
    };
    let Some((allow, deny)) = option(params, true).zip(option(params, false)) else {
        return false;
    };
    let prompt = Prompt::Directory {
        view: view.to_owned(),
    };
    let ticket = match broker.begin(session, wire, call, prompt) {
        Start::Waiting(ticket) => ticket,
        Start::Duplicate => return true,
        Start::Refused => return false,
    };
    let id = wire.clone();
    let (allow, deny) = (selected(allow), selected(deny));
    let broker = broker.clone();
    let sid = session.to_owned();
    let replies = replies.clone();
    tokio::spawn(async move {
        let outcome = match ticket.wait().await {
            Answer::AllowOnce => allow,
            Answer::Deny => deny,
            _ => json!({"outcome":"cancelled"}),
        };
        if broker.active(&sid) {
            let line = json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}}).to_string();
            if replies.try_send(line).is_err() {
                broker.unanswered(&sid);
            }
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn native_acp_replies_map_the_wire_id_and_discard_unspent_permits() {
        use crate::orchestrator::host::HostEvent;
        let broker = Interactions::default();
        let (events, mut rx) = tokio::sync::broadcast::channel(16);
        let (tx, mut replies) = mpsc::channel(8);
        let _bound = broker.bind("private", events).unwrap();
        for (i, decision, expected) in [
            (1, "once", "allow-X"),
            (2, "deny", "deny-Y"),
            (3, "cancel", ""),
            (4, "once", "allow-X"),
        ] {
            let call = format!("call-{i}");
            let p = json!({"toolCall":{"toolCallId":call},"options":[{"kind":"allow_once","optionId":"allow-X"},{"kind":"reject_once","optionId":"deny-Y"}]});
            assert!(dispatch(&broker, "private", &json!(i), &p, "people", &tx));
            assert!(dispatch(&broker, "private", &json!(i), &p, "people", &tx));
            let HostEvent::Interaction { request_id, .. } = rx.try_recv().unwrap() else {
                panic!()
            };
            assert!(rx.try_recv().is_err());
            assert!(broker.respond("private", &request_id, &json!({"decision":decision})));
            let line = tokio::time::timeout(std::time::Duration::from_secs(2), replies.recv())
                .await
                .unwrap()
                .unwrap();
            let r: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(r["id"], i);
            let out = &r["result"]["outcome"];
            if expected.is_empty() {
                assert_eq!(out["outcome"], "cancelled");
            } else {
                assert_eq!(out["optionId"], expected);
            }
            assert!(replies.try_recv().is_err());
            assert!(broker
                .take_lookup("other", &json!({"view":"people"}))
                .is_none());
            assert!(broker
                .take_lookup("private", &json!({"view":"projects"}))
                .is_none());
            if i == 4 {
                broker.finish_call("private", &call);
            }
            assert_eq!(
                broker.take_lookup("private", &json!({"view":"people"})),
                (i == 1).then_some(request_id)
            );
            assert!(broker
                .take_lookup("private", &json!({"view":"people"}))
                .is_none());
        }
    }

    #[test]
    fn native_acp_offered_nonpersistent_ids_only() {
        let mut p = json!({"options":[{"kind":"allow_always","optionId":"always"},{"kind":"allow_once","optionId":"yes-3"},{"kind":"reject_once","optionId":"not-this-time"}]});
        assert_eq!(outcome(&p, true)["optionId"], "yes-3");
        assert_eq!(outcome(&p, false)["optionId"], "not-this-time");
        p["options"][1]["optionId"] = json!("not-this-time");
        assert_eq!(outcome(&p, true)["outcome"], "cancelled");
        assert_eq!(outcome(&p, false)["outcome"], "cancelled");
        assert_eq!(
            outcome(
                &json!({"options":[{"kind":"allow_always","optionId":"permit"}]}),
                true
            )["outcome"],
            "cancelled"
        );
        assert_eq!(
            outcome(
                &json!({"options":[{"kind":"reject_once","optionId":"allow-once"}]}),
                false
            )["outcome"],
            "cancelled"
        );
        assert_eq!(directory(&json!({"view":"people","project":"a"})), None);
    }
}
