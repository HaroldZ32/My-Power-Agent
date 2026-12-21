use super::*;
use axum::{extract::State, http::HeaderMap};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<(String, HeaderMap, Value)>>>;

async fn gateway(
    State(calls): State<Calls>,
    uri: http::Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let path = uri.path();
    calls
        .lock()
        .unwrap()
        .push((path.into(), headers, body.clone()));
    let sys = match path {
        "/proxy/v1/responses" => &body["instructions"],
        "/proxy/v1/messages" => &body["system"],
        _ => &body["messages"][0]["content"],
    }
    .as_str()
    .unwrap();
    let reply = if sys.contains("Task Summarizer") {
        json!({"title":"Verified","summary":"RPC recovered"}).to_string()
    } else if sys.contains("L1->L2") {
        json!({"memories":[{"title":"Policy","content":"Retry","source_ids":[1]}]}).to_string()
    } else if sys.contains("L2->L3") {
        json!({"memories":[{"title":"World","content":"RPC","source_ids":[2]}]}).to_string()
    } else if sys.contains("Skill Crystallizer") {
        json!({"skills":[{"slug":"retry","name":"Retry","description":"Replay","source_memory_ids":[2,3]}]}).to_string()
    } else if sys.contains("Deduplication Judge") {
        json!({"action":"DUPLICATE","existing_id":1}).to_string()
    } else if sys.contains("Memory Corrector") {
        "Corrected RPC".into()
    } else {
        "OK".into()
    };
    Json(match path {
        "/proxy/v1/responses" => {
            json!({"status":"completed","output":[{"type":"reasoning"},{"type":"message","role":"assistant","content":[{"type":"output_text","text":&reply[..1]},{"type":"output_text","text":&reply[1..]}]}]})
        }
        "/proxy/v1/messages" => {
            json!({"stop_reason":"end_turn","content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":&reply[..1]},{"type":"text","text":&reply[1..]}]})
        }
        _ => json!({"choices":[{"finish_reason":"stop","message":{"content":reply}}]}),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_protocols_bind_wire_auth_path_and_final_text_after_restart() {
    let calls = Calls::default();
    let app = Router::new()
        .fallback(post(gateway))
        .with_state(calls.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/proxy/v1", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (protocol, suffix, limit) in [
        ("responses", "responses", "max_output_tokens"),
        ("anthropic_messages", "messages", "max_tokens"),
        (
            "chat_completions",
            "chat/completions",
            "max_completion_tokens",
        ),
    ] {
        let mut f = MemoryFixture::new(true, true);
        let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
        let update = json!({"llm":{"protocol":protocol,"enabled":true,"api_key":"test-secret","model":"sample","max_tokens":1800,"base_url":format!("{url}/{suffix}")}});
        let saved = client
            .update_config(&serde_json::from_value(update).unwrap())
            .await
            .unwrap();
        let masked = serde_json::to_value(saved).unwrap();
        assert_eq!(masked["llm"]["protocol"], protocol);
        assert!(!masked.to_string().contains("test-secret"));
        f.crash();
        f.start(true);
        assert!(client
            .update_config(&serde_json::from_value(json!({"llm":{"model":"legacy"}})).unwrap())
            .await
            .is_err());
        let first = f.call(
            "1",
            json!({"op":"memory_add","tier":"l1","content":"retry rpc after timeout with backoff"}),
        );
        assert_eq!(first["memory"]["id"], 1);
        let dup = f.call(
            "1",
            json!({"op":"memory_add","tier":"l1","content":"after timeout retry rpc with backoff"}),
        );
        assert_eq!(dup["dedup_action"], "duplicate", "{dup}");
        let correction = f.call(
            "1",
            json!({"op":"memory_feedback","id":1,"kind":"correct","comment":"Correct RPC"}),
        );
        assert_eq!(correction["item"]["content"], "Corrected RPC");
        let levels = f.call(
            "1",
            json!({"op":"memory_consolidate","direction":"all","mode":"llm"}),
        );
        assert_eq!(levels["l2_created"][0]["content"], "Retry", "{levels}");
        assert_eq!(levels["l3_created"][0]["content"], "RPC", "{levels}");
        let skills = f.call("1", json!({"op":"skill_crystallize","mode":"llm"}));
        assert_eq!(skills["skills"][0]["slug"], "retry", "{skills}");
        let turn=f.call("1",json!({"op":"memory_add_messages","session_id":"native","messages":[{"role":"user","content":"Fix RPC"}]}));
        let result = f.call(
            "1",
            json!({"op":"task_summarize","task_id":turn["task_id"],"mode":"llm"}),
        );
        assert_eq!(result["task"]["status"], "completed", "{result}");
        assert!(result.to_string().contains("RPC recovered"));
        let mut calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 6);
        for (path, headers, body) in calls.drain(..) {
            assert_eq!(path, format!("/proxy/v1/{suffix}"));
            assert_eq!(body[limit], 1800);
            assert_eq!(
                ["max_output_tokens", "max_tokens", "max_completion_tokens"]
                    .into_iter()
                    .filter(|k| body.get(k).is_some())
                    .count(),
                1
            );
            assert!(body.get("temperature").is_none());
            if protocol == "anthropic_messages" {
                assert_eq!(headers["x-api-key"], "test-secret");
                assert_eq!(headers["anthropic-version"], "2023-06-01");
                assert!(!headers.contains_key("authorization"));
                assert_eq!(body["messages"][0]["role"], "user");
            } else {
                assert_eq!(headers["authorization"], "Bearer test-secret");
            }
            if protocol == "responses" {
                assert_eq!(body["store"], false);
                assert!(body["input"].is_string());
                assert!(body.get("messages").is_none());
            }
        }
    }
    task.abort();
}

#[tokio::test]
async fn discovery_stays_on_protocol_and_does_not_accept_redirects_or_reserved_fields() {
    use axum::routing::get;
    async fn page(State(calls): State<Calls>, uri: http::Uri, headers: HeaderMap) -> Json<Value> {
        calls
            .lock()
            .unwrap()
            .push((uri.to_string(), headers, Value::Null));
        if uri.query().is_none() {
            Json(json!({"data":[{"id":"one"}],"has_more":true,"last_id":"one"}))
        } else {
            Json(json!({"data":[{"id":"one"},{"id":"two"}],"has_more":true,"last_id":"one"}))
        }
    }
    let calls = Calls::default();
    let app = Router::new()
        .route("/proxy/v1/models", get(page))
        .with_state(calls.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/proxy/v1/messages",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    let mut draft =
        json!({"llm":{"protocol":"anthropic_messages","api_key":"test-secret","base_url":url}});
    let list = client
        .discover_models(&ConfigTestRequest {
            target: Some("llm".into()),
            draft: Some(serde_json::from_value(draft.clone()).unwrap()),
        })
        .await
        .unwrap();
    assert!(list.ok && list.truncated);
    assert_eq!(list.models.len(), 2);
    for key in [
        "instructions",
        "system",
        "input",
        "store",
        "previous_response_id",
        "max_output_tokens",
        "conversation",
        "x-api-key",
        "mcp_servers",
        "background",
        "tools",
        "stream",
        "function_call",
    ] {
        draft["llm"]["extra_body"] = json!({key:true});
        assert!(
            client
                .update_config(&serde_json::from_value(draft.clone()).unwrap())
                .await
                .is_err(),
            "{key}"
        );
    }
    draft["llm"]["extra_body"] = json!({});
    draft["llm"]["protocol"] = "responses".into();
    assert!(client
        .update_config(&serde_json::from_value(draft).unwrap())
        .await
        .is_err());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, "/proxy/v1/models?after_id=one");
    for (_, headers, _) in calls.iter() {
        assert_eq!(headers["x-api-key"], "test-secret");
        assert_eq!(headers["anthropic-version"], "2023-06-01");
        assert!(!headers.contains_key("authorization"));
    }
    task.abort();
}
