//! Replies are sent asynchronously. The reader remains free to receive a
//! cancellation, deltas, or another session's response while the user thinks.
use super::*;
use crate::orchestrator::host::native::{Answer, Interactions, Prompt, Start};

// CLI RPC sessions do not have the SDK's authenticated private UI
// binding. Explicitly cancel its dialog instead of inventing an answer.
pub(super) fn cli_cancel(v: &Value) -> Option<String> {
    if v["type"] != "extension_ui_request"
        || !matches!(
            v["method"].as_str(),
            Some("input" | "select" | "confirm" | "editor")
        )
    {
        return None;
    }
    let id = v["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512)?;
    Some(json!({"type":"extension_ui_response","id":id,"cancelled":true}).to_string() + "\n")
}

fn prompt(v: &Value) -> Option<Prompt> {
    let question = v["question"].as_str()?.to_owned();
    let choices: Vec<String> = serde_json::from_value(v["choices"].clone()).ok()?;
    let allow_text = match v["method"].as_str()? {
        "input" if choices.is_empty() => true,
        "confirm" if choices == ["Yes · 确认", "No · 否"] => false,
        "select" if !choices.is_empty() => false,
        _ => return None,
    };
    Some(Prompt::Question {
        question,
        choices,
        allow_text,
    })
}

pub(super) fn route(live: &Interactions, v: &Value, write: &mpsc::Sender<String>) {
    let Some(sid) = v["session_id"].as_str() else {
        return;
    };
    let wire = &v["id"];
    if v["type"] == "ui_cancel" {
        live.withdraw(sid, wire);
        return;
    }
    let Some(id) = wire.as_str().filter(|s| !s.is_empty() && s.len() <= 128) else {
        return;
    };
    let start = match (prompt(v), v["call_id"].as_str()) {
        (Some(p), Some(call)) => live.begin(sid, wire, call, p),
        _ => Start::Refused,
    };
    let mut result = json!({"type":"ui_reply","session_id":sid,"request_id":id,"answer":null});
    if matches!(start, Start::Refused) {
        let _ = write.try_send(result.to_string());
        return;
    }
    let Start::Waiting(ticket) = start else {
        return;
    };
    let tx = write.clone();
    let owner = live.clone();
    let sid = sid.to_string();
    tokio::spawn(async move {
        result["answer"] = match ticket.wait().await {
            Answer::Choice(n) => json!({"choice":n}),
            Answer::Text(text) => json!({"text":text}),
            _ => Value::Null,
        };
        if owner.active(&sid) {
            let _ = tx
                .send_timeout(result.to_string(), Duration::from_secs(2))
                .await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_pi_cli_returns_only_the_original_id_and_cancellation() {
        for method in ["input", "confirm", "select", "editor"] {
            let v = json!({"type":"extension_ui_request","id":"cli","method":method,"title":"sensitive"});
            let reply: Value = serde_json::from_str(&cli_cancel(&v).unwrap()).unwrap();
            assert_eq!(
                reply,
                json!({"type":"extension_ui_response","id":"cli","cancelled":true})
            );
        }
        assert!(
            cli_cancel(&json!({"type":"extension_ui_request","id":"cli","method":"notify"}))
                .is_none()
        );
    }
    #[tokio::test]
    async fn native_pi_cannot_answer_a_question_in_an_unbound_or_cancelled_session() {
        let live = Interactions::default();
        let (send, mut recv) = mpsc::channel(8);
        let (events, mut rx) = broadcast::channel(8);
        let mut v = json!({"type":"ui_request","session_id":"s","id":"pi-1","method":"input","call_id":"tool","question":"Name?","choices":[]});
        route(&live, &v, &send);
        let reply = |s: String| serde_json::from_str::<Value>(&s).unwrap()["answer"].clone();
        assert!(reply(recv.recv().await.unwrap()).is_null());
        let _binding = live.bind("s", events).unwrap();
        route(&live, &v, &send);
        let HostEvent::Interaction { request_id, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        v["type"] = json!("ui_cancel");
        route(&live, &v, &send);
        assert!(!live.respond(
            "s",
            &request_id,
            &json!({"decision":"answer","text":"late"})
        ));
        assert!(reply(recv.recv().await.unwrap()).is_null());
    }
}
