use super::*;

fn admin(f: &MemoryFixture) -> AdminClient {
    AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE))
}

fn search(f: &MemoryFixture, query: &str) -> Value {
    f.call("1", json!({"op":"memory_search","query":query}))["hits"].clone()
}

async fn post_admin(f: &MemoryFixture, method: &str, body: &Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!(
            "{}/api/v1/embeddings/{method}",
            f.admin_http_url.as_ref().unwrap()
        ))
        .bearer_auth(f.admin_token())
        .json(body)
        .send()
        .await
        .unwrap()
}

fn scope() -> Value {
    json!({"scope":"memory","mode":"repair","agent_id":"1","after_id":0,"limit":1})
}

async fn preview(f: &MemoryFixture, request: &Value) -> Value {
    let body = post_admin(f, "preview", request)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    body["preview"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_model_on_a_different_service_never_matches_or_deduplicates() {
    let (a, first) = start_mock_openai_server().await;
    let (b, second) = start_mock_openai_server().await;
    let mut f = MemoryFixture::new(true, true);
    let c = admin(&f);
    set_embedding(&c, &a, "same", true, 4).await;
    let one = f.call(
        "1",
        json!({"op":"memory_add","content":"qubit","tier":"l2"}),
    );
    assert_eq!(one["memory"]["has_embedding"], true);
    let shared = f.call(
        "1",
        json!({"op":"kb_upsert","title":"physics","content":"qubit"}),
    );
    assert_eq!(shared["document"]["has_embeddings"], true);
    assert_eq!(search(&f, "superposition").as_array().unwrap().len(), 2);
    set_embedding(&c, &b, "same", true, 4).await;
    assert_eq!(search(&f, "superposition"), json!([]));
    let lexical = search(&f, "qubit");
    let hits = lexical.as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|h| h["vector_score"].is_null()));
    assert_eq!(c.get_memory("1", 1).await.unwrap().item.content, "qubit");
    let two = f.call(
        "1",
        json!({"op":"memory_add","content":"quantum","tier":"l2"}),
    );
    assert_ne!(one["memory"]["id"], two["memory"]["id"], "{two}");
    assert_eq!(search(&f, "superposition").as_array().unwrap().len(), 1);
    f.crash();
    f.start(true);
    let c = admin(&f);
    set_embedding(&c, &a, "same", true, 4).await;
    let original = search(&f, "superposition");
    assert_eq!(original.as_array().unwrap().len(), 2);
    assert!(original
        .as_array()
        .unwrap()
        .iter()
        .all(|h| h["content"] == "qubit"));
    first.abort();
    second.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_unconfirmed_request_cannot_send_text() {
    let (url, mock) = start_mock_openai_server().await;
    let f = MemoryFixture::new(true, true);
    f.call("1", json!({"op":"memory_add","content":"private input"}));
    let c = admin(&f);
    set_embedding(&c, &url, "same", true, 4).await;
    assert!(post_admin(&f, "rebuild", &scope())
        .await
        .status()
        .is_client_error());
    assert!(!c.get_memory("1", 1).await.unwrap().item.has_embedding);
    let p = preview(&f, &scope()).await;
    let root = f.memory_dir();
    let saved = root.with_extension("previous");
    fs::rename(&root, &saved).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    fs::rename(saved.join("agents"), root.join("agents")).unwrap();
    let result = post_admin(&f, "rebuild", &p).await;
    fs::rename(root.join("agents"), saved.join("agents")).unwrap();
    fs::remove_dir(&root).unwrap();
    fs::rename(saved, root).unwrap();
    assert_eq!(result.status().as_u16(), 409);
    assert!(!c.get_memory("1", 1).await.unwrap().item.has_embedding);
    mock.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_is_local_binds_exact_text_scope_and_service_and_can_be_consumed_once() {
    let mut f = MemoryFixture::new(true, true);
    let c = admin(&f);
    for (id, text) in [
        ("1", "private input"),
        ("1", "second row"),
        ("2", "other owner"),
    ] {
        f.call(id, json!({"op":"memory_add","content":text}));
    }
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let app = Router::new().route(
        "/v1/embeddings",
        post(move |Json(body): Json<Value>| {
            tx.send(body.clone()).unwrap();
            async move { Json(json!({"data":[{"index":0,"embedding":[1,0,0,0]}]})) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    set_embedding(&c, &url, "same", true, 4).await;
    let p = preview(&f, &scope()).await;
    assert_eq!(p["request"], scope());
    assert_eq!(p["endpoint"], format!("{url}/embeddings"));
    assert_eq!(p["ids"], json!([1]));
    assert_eq!(p["bytes"], "private input".len());
    assert_eq!(p["done"], false);
    assert_eq!(p["model"], "same");
    assert_eq!(p["dimensions"], 4);
    assert!(p["confirmation"].is_string());
    assert!(!p.to_string().contains("private input"));
    for (key, v) in [
        ("agent_id", json!("2")),
        ("scope", json!("skill")),
        ("mode", json!("rebuild")),
        ("after_id", json!(1)),
        ("limit", json!(2)),
    ] {
        let mut bad = preview(&f, &scope()).await;
        bad["request"][key] = v;
        assert!(post_admin(&f, "rebuild", &bad)
            .await
            .status()
            .is_client_error());
    }
    let p = preview(&f, &scope()).await;
    set_embedding(&c, &url, "another", true, 4).await;
    set_embedding(&c, &url, "same", true, 4).await;
    assert!(post_admin(&f, "rebuild", &p)
        .await
        .status()
        .is_client_error());
    let p = preview(&f, &scope()).await;
    f.crash();
    f.start(true);
    assert!(post_admin(&f, "rebuild", &p)
        .await
        .status()
        .is_client_error());
    let p = preview(&f, &scope()).await;
    // Same owner, id, byte count, service and model. Only the text changed.
    let db =
        rusqlite::Connection::open(f.memory_dir().join("agents/1").join(AGENT_DB_FILE)).unwrap();
    assert_eq!(
        db.execute("UPDATE memories SET content='newer content' WHERE id=1", [])
            .unwrap(),
        1
    );
    drop(db);
    assert!(post_admin(&f, "rebuild", &p)
        .await
        .status()
        .is_client_error());
    assert!(requests.try_recv().is_err());
    let p = preview(&f, &scope()).await;
    let (a, b) = tokio::join!(post_admin(&f, "rebuild", &p), post_admin(&f, "rebuild", &p));
    assert_ne!(a.status().is_success(), b.status().is_success());
    assert!(post_admin(&f, "rebuild", &p)
        .await
        .status()
        .is_client_error());
    assert_eq!(
        requests.try_recv().unwrap()["input"],
        json!(["newer content"])
    );
    assert!(requests.try_recv().is_err());
    let c = admin(&f);
    assert!(c.get_memory("1", 1).await.unwrap().item.has_embedding);
    assert!(!c.get_memory("1", 2).await.unwrap().item.has_embedding);
    assert!(!c.get_memory("2", 1).await.unwrap().item.has_embedding);
    mock.abort();
}

async fn change_service(f: &MemoryFixture, patch: Value) {
    reqwest::Client::new()
        .put(format!(
            "{}/api/v1/config",
            f.admin_http_url.as_ref().unwrap()
        ))
        .bearer_auth(f.admin_token())
        .json(&json!({"embedding":patch}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revision_disambiguates_retargets_of_one_alias_and_survives_restart() {
    let (url, mock) = start_mock_openai_server().await;
    let mut f = MemoryFixture::new(true, true);
    set_embedding(&admin(&f), &url, "same", true, 4).await;
    f.call("1", json!({"op":"memory_add","content":"qubit"}));
    let semantic = || search(&f, "superposition").as_array().unwrap().len();
    assert_eq!(semantic(), 1);
    for patch in [
        json!({"api_key":"temporary-key","timeout_ms":7500}),
        json!({"base_url":format!("{url}/")}),
    ] {
        change_service(&f, patch).await;
        assert_eq!(semantic(), 1);
    }
    change_service(&f, json!({"provider":"other"})).await;
    assert_eq!(semantic(), 0);
    change_service(&f, json!({"provider":"custom","space_revision":2})).await;
    assert_eq!(semantic(), 0);
    assert_eq!(search(&f, "qubit")[0]["content"], "qubit");
    change_service(&f, json!({"timeout_ms":8000})).await;
    f.crash();
    f.start(true);
    assert_eq!(search(&f, "superposition"), json!([]));
    let p = preview(&f, &scope()).await;
    assert_eq!(p["ids"], json!([1]));
    assert_eq!(p["space_revision"], 2);
    post_admin(&f, "rebuild", &p)
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(search(&f, "superposition").as_array().unwrap().len(), 1);
    change_service(&f, json!({"space_revision":0})).await;
    assert_eq!(search(&f, "superposition"), json!([]));
    mock.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_rejects_unsafe_destination_and_untrusted_callers() {
    let f = MemoryFixture::new(true, true);
    f.call("1", json!({"op":"memory_add","content":"confidential"}));
    for method in ["preview", "rebuild"] {
        let response = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/embeddings/{method}",
                f.admin_http_url.as_ref().unwrap()
            ))
            .json(&scope())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 401);
    }
    for endpoint in [
        "http://key@127.0.0.1/v1",
        "http://127.0.0.1/v1?token=key",
        "https://localhost/v1#key",
    ] {
        set_embedding(&admin(&f), endpoint, "mock", true, 4).await;
        let response = post_admin(&f, "preview", &scope()).await;
        assert!(response.status().is_client_error());
        let error = response.text().await.unwrap();
        assert!(!error.contains("key") && !error.contains("confidential"));
    }
    let (url, mock) = start_mock_openai_server().await;
    set_embedding(&admin(&f), &url, "mock", true, 4).await;
    let approved = preview(&f, &scope()).await;
    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/embeddings/rebuild",
            f.admin_http_url.as_ref().unwrap()
        ))
        .json(&approved)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    post_admin(&f, "rebuild", &approved)
        .await
        .error_for_status()
        .unwrap();
    mock.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_keeps_secretary_notes_local_and_does_not_echo_provider_errors() {
    let f = MemoryFixture::new(true, true);
    let c = admin(&f);
    let one = f.call("1",json!({"op":"memory_add","tier":"l2","content":"personal preference","metadata":{"source":"secretary"}}));
    assert_eq!(one["ok"], true);
    f.call("1", json!({"op":"memory_add","content":"ordinary text"}));
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/v1/embeddings",
        post(move |Json(body): Json<Value>| {
            tx.send(body.clone()).unwrap();
            async move { (axum::http::StatusCode::BAD_GATEWAY, Json(body)) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    set_embedding(&c, &url, "same", true, 4).await;
    for mode in ["repair", "rebuild"] {
        let mut request = scope();
        request["limit"] = json!(16);
        request["mode"] = json!(mode);
        let p = preview(&f, &request).await;
        assert_eq!(p["ids"], json!([2]));
        let response = post_admin(&f, "rebuild", &p).await;
        assert!(response.error_for_status_ref().is_err());
        let error = response.text().await.unwrap();
        assert!(
            error.contains("502") && !error.contains("ordinary text"),
            "{error}"
        );
        let body = requests.try_recv().unwrap();
        assert_eq!(body["input"], json!(["ordinary text"]));
        assert!(!c.get_memory("1", 2).await.unwrap().item.has_embedding);
        assert!(post_admin(&f, "rebuild", &p)
            .await
            .status()
            .is_client_error());
        assert!(requests.try_recv().is_err());
    }
    mock.abort();
}
