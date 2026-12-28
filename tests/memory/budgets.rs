use super::*;
use axum::extract::State;
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<Vec<i64>>>>;

async fn summarize(State(seen): State<Seen>, Json(body): Json<Value>) -> Json<Value> {
    let text = body["messages"][1]["content"].as_str().unwrap();
    let rows: Vec<Value> = serde_json::from_str(text.split_once('\n').unwrap().1).unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r["id"].as_i64().unwrap()).collect();
    assert_eq!(body["max_tokens"], 128);
    let mut seen = seen.lock().unwrap();
    seen.push(ids.clone());
    let reason = if seen.len() == 2 { "length" } else { "stop" };
    let steps = ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    let draft = json!({"title":"Consolidated","key_steps":steps,"summary":format!("Batch {}",ids[0]),"outcome":steps.last()});
    Json(json!({"choices":[{"finish_reason":reason,"message":{"content":draft.to_string()}}]}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_after_truncation_preserves_coverage_and_requires_explicit_retry() {
    let seen = Seen::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .fallback(post(summarize))
        .with_state(seen.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    let config = |max_batches, cap| {
        serde_json::from_value(json!({"llm":{
            "base_url":url,"model":"unit","enabled":true,"max_tokens":128,
            "limits":{"max_input_tokens":4096,"max_output_tokens":128},
            "budget":{"max_batches":max_batches,"max_total_tokens":cap}
        }}))
        .unwrap()
    };
    client.update_config(&config(1, 100_000)).await.unwrap();
    let mut task = Value::Null;
    for i in 0..110 {
        let turn=f.call("1",json!({"op":"memory_add_messages","session_id":"long","messages":[{"role":"user","content":format!("{i} {}","mark".repeat(42))}]}));
        if i == 0 {
            task = turn["task_id"].clone();
        }
        assert_eq!(turn["task_id"], task);
    }
    let req = json!({"op":"task_summarize","mode":"llm","task_id":task,"promote_to_l2":true});
    let blocked = f.call("1", req.clone());
    assert!(blocked.to_string().contains("batch_limit"), "{blocked}");
    client.update_config(&config(32, 5000)).await.unwrap();
    assert!(f
        .call("1", req.clone())
        .to_string()
        .contains("total_token_budget"));
    assert!(seen.lock().unwrap().is_empty());
    client.update_config(&config(32, 100_000)).await.unwrap();
    let failed = f.call("1", req.clone());
    assert_eq!(failed["ok"], false, "{failed}");
    assert!(failed.to_string().contains("Unprocessed"));
    assert_eq!(seen.lock().unwrap().len(), 2);
    let rows = client.llm_batches("1", 0).await.unwrap();
    assert_eq!(rows["batches"][0]["state"], "complete");
    let step = &rows["batches"][1];
    assert_eq!(step["state"], "failed");
    assert_eq!(rows["batches"][2]["state"], "planned");
    assert!(!rows.to_string().contains("mark"));
    let other = client.llm_batches("2", 0).await.unwrap();
    assert_eq!(other["batches"], json!([]));
    let tasks = f.call("1", json!({"op":"task_list"}));
    assert_ne!(tasks["tasks"][0]["status"], "completed");
    assert_eq!(tasks["tasks"][0]["message_count"], 110);
    f.crash();
    f.start(true);
    assert_eq!(f.call("1", req.clone())["ok"], false);
    assert_eq!(seen.lock().unwrap().len(), 2);
    let mut retry = json!({"action":"release_retry","job":step["job"],"ordinal":1,"revision":step["revision"],"request_id":"confirmed"});
    assert!(client.release_llm_batch("1", retry.clone()).await.is_err());
    let mut old = retry.clone();
    old["accept_possible_charge"] = true.into();
    assert!(client
        .release_llm_batch("1", old.clone())
        .await
        .unwrap_err()
        .contains("upgrade_client_confirm_batch_reconciliation"));
    assert_eq!(client.llm_batches("1", 0).await.unwrap(), rows);
    retry["reconciled"] = true.into();
    let ack = client.release_llm_batch("1", retry.clone()).await.unwrap();
    assert_eq!(client.release_llm_batch("1", old).await.unwrap(), ack);
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(
        client.release_llm_batch("1", retry.clone()).await.unwrap(),
        ack
    );
    let done = f.call("1", req.clone());
    assert_eq!(done["task"]["status"], "completed", "{done}");
    assert_eq!(done["task"]["outcome"], "110");
    let expected = (1..=110).map(|i| i.to_string()).collect::<Vec<_>>();
    assert_eq!(done["task"]["key_steps"], json!(expected));
    assert_eq!(done["task"]["message_count"], 110);
    let n = seen.lock().unwrap().len();
    assert!(n > 3 && n <= 33);
    let replay = f.call("1", req);
    assert_eq!(replay["promoted_l2"]["id"], done["promoted_l2"]["id"]);
    assert_eq!(seen.lock().unwrap().len(), n);
    retry["request_id"] = "stale".into();
    assert!(client.release_llm_batch("1", retry).await.is_err());
    let big=f.call("1",json!({"op":"memory_add_messages","session_id":"oversized","messages":[{"role":"user","content":"a".repeat(8000)}]}));
    let rejected = f.call(
        "1",
        json!({"op":"task_summarize","mode":"llm","task_id":big["task_id"]}),
    );
    assert!(
        rejected.to_string().contains("input_too_long"),
        "{rejected}"
    );
    assert_eq!(seen.lock().unwrap().len(), n);
    server.abort();
}

#[tokio::test]
async fn catalog_limits_and_quick_sample_do_not_certify_a_larger_draft() {
    let count = Arc::new(AtomicU32::new(0));
    let counter = count.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/models",
            axum::routing::get(|| async {
                Json(json!({"data":[
            {"id":"small","max_input_tokens":12000,"max_output_tokens":256},
            {"id":"unknown-64k","max_tokens":65536}]}))
            }),
        )
        .fallback(post(move |Json(body): Json<Value>| async move {
            counter.fetch_add(1, Ordering::Relaxed);
            assert_eq!(body["max_tokens"], 64);
            assert_eq!(body["messages"][1]["content"], "Ping");
            Json(json!({"choices":[{"finish_reason":"stop","message":{"content":"OK"}}]}))
        }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    let mut draft =
        json!({"llm":{"enabled":false,"base_url":url,"model":"small","max_tokens":4096}});
    let req = |target: &str, draft: &Value| {
        serde_json::from_value(json!({"target":target,"draft":draft})).unwrap()
    };
    let list = client.discover_models(&req("llm", &draft)).await.unwrap();
    assert_eq!(list.models[0].limits.max_input_tokens, Some(12000));
    assert!(list.models[1].limits.unknown());
    draft["llm"]["limits"] = json!(list.models[0].limits);
    let quick = client.test_config(&req("quick_llm", &draft)).await.unwrap();
    assert!(quick.ok);
    assert_eq!(quick.results[0].target, "quick_llm");
    assert_eq!(quick.results[0].evidence["sample"], "quick");
    let configured = client.test_config(&req("llm", &draft)).await.unwrap();
    assert!(!configured.ok);
    assert!(configured.results[0].diagnostic().contains("output_limit"));
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(!client.get_config().await.unwrap().llm.enabled);
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killed_during_a_paid_step_is_unknown_even_if_the_task_grows() {
    let ready = Arc::new(tokio::sync::Notify::new());
    let barrier = ready.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(post(move || {
        let barrier = barrier.clone();
        async move {
            barrier.notify_one();
            std::future::pending::<Json<Value>>().await
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    client
        .update_config(
            &serde_json::from_value(json!({"llm":{"base_url":url,
        "model":"unit","enabled":true,"timeout_ms":30000}}))
            .unwrap(),
        )
        .await
        .unwrap();
    let event = json!({"op":"memory_add_messages","session_id":"held","messages":[{"role":"user","content":"Save the original event"}]});
    let turn = f.call("1", event.clone());
    let mut req = json!({"agent_id":"1","token":token("1"),"op":"task_summarize","mode":"llm","task_id":turn["task_id"]});
    let mut sock = UnixStream::connect(f.socket()).unwrap();
    writeln!(sock, "{req}").unwrap();
    tokio::time::timeout(Duration::from_secs(5), ready.notified())
        .await
        .unwrap();
    let page = client.llm_batches("1", 0).await.unwrap();
    let row = &page["batches"][0];
    assert_eq!(row["state"], "unknown");
    let retry = json!({"action":"release_retry","request_id":"reviewed","job":row["job"],
        "ordinal":0,"revision":row["revision"],"reconciled":true});
    assert!(client
        .release_llm_batch("1", retry)
        .await
        .unwrap_err()
        .contains("batch_in_progress"));
    f.crash();
    drop(sock);
    server.abort();
    f.start(true);
    req.as_object_mut().unwrap().remove("token");
    assert!(f
        .call("1", req.clone())
        .to_string()
        .contains("batch_unknown"));
    let next = f.call("1", event);
    assert_eq!(next["task_id"], turn["task_id"]);
    let replay = f.call("1", req);
    assert!(replay.to_string().contains("batch_unknown"), "{replay}");
    assert_eq!(client.llm_batches("1", 0).await.unwrap(), page);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_distillation_is_retryable_before_any_source_is_consumed() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    let app = Router::new().fallback(post(move || {
        let step = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move {
            let mut item = json!({"title":"Second","content":"Recovered","source_ids":[2]});
            match step {
                0 => item["title"] = json!("中".repeat(86)),
                1 => item["tags"] = json!(["a".repeat(65)]),
                2 => item["content"] = json!("x".repeat(32769)),
                _ => {}
            }
            let out =
                json!({"memories":[{"title":"First","content":"Keep","source_ids":[1]},item]});
            Json(
                json!({"choices":[{"finish_reason":"stop","message":{"content":out.to_string()}}]}),
            )
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    client
        .update_config(
            &serde_json::from_value(
                json!({"llm":{"base_url":url,"enabled":true,"model":"fixture"}}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    for line in ["one", "two"] {
        let r = f.call("1",json!({"op":"memory_add_messages","session_id":"test","messages":[{"role":"user","content":line}]}));
        assert_eq!(r["ok"], true, "{r}");
    }
    let request = json!({"op":"memory_consolidate","mode":"llm","direction":"l1_to_l2"});
    for step in 1..=3 {
        let r = f.call("1", request.clone());
        assert_eq!(r["ok"], false, "{r}");
        let page = client.llm_batches("1", 0).await.unwrap();
        let batch = &page["batches"][0];
        assert_eq!(batch["state"], "failed", "{page} · {r}");
        assert_eq!(page["batches"].as_array().unwrap().len(), 1);
        f.crash();
        f.start(true);
        assert_eq!(f.call("1", request.clone())["ok"], false);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), step);
        client.release_llm_batch("1",json!({"action":"release_retry","job":batch["job"],"ordinal":0,"revision":batch["revision"],"request_id":format!("retry-{step}"),"reconciled":true})).await.unwrap();
    }
    let done = f.call("1", request);
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
    assert_eq!(
        client.llm_batches("1", 0).await.unwrap()["batches"][0]["state"],
        "complete"
    );
    server.abort();
}
