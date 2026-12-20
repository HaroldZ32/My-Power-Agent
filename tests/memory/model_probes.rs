use super::*;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;
struct ProbeServer {
    url: String,
    calls: Calls,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ProbeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn respond(State(calls): State<Calls>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    let auth = req
        .headers()
        .get("authorization")
        .map(|h| h.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = axum::body::to_bytes(req.into_body(), 65536).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    calls
        .lock()
        .unwrap()
        .push((path.clone(), auth, body.clone()));
    let (_, route) = path[1..].split_once('/').unwrap();
    let scenario = path.split('/').nth(1).unwrap();
    if let Ok(status) = scenario.parse::<u16>() {
        return (
            http::StatusCode::from_u16(status).unwrap(),
            [("location", "/v1/models")],
            "echo-private",
        )
            .into_response();
    }
    if scenario == "huge" {
        return "x".repeat(4 * 1024 * 1024 + 1).into_response();
    }
    if scenario == "bad" {
        return "not-json echo-private".into_response();
    }
    if scenario == "slow" {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if (route, scenario) == ("chat/completions", "listed") && body["model"] == "alpha" {
        return (http::StatusCode::FORBIDDEN, "echo-private").into_response();
    }
    let result = match (route, scenario) {
        ("models", "empty") => json!({"data":[]}),
        ("models", "many") => {
            json!({"data":(0..600).map(|id|json!({"id":format!("m{id}")})).collect::<Vec<_>>()})
        }
        ("models", _) => {
            json!({"data":[{"id":"  alpha  "},{"id":"alpha"},{"id":"bad\nid"},{"id":"beta","capabilities":["embedding","bogus"]},{"id":"  "},{"id":"echo-private"},{"id":"x".repeat(257)}]})
        }
        ("chat/completions", "length" | "reasoning" | "content_filter") => json!({
            "choices":[{"finish_reason":if scenario=="reasoning" {"echo-private"} else {scenario},
                "message":{"content":if scenario=="length" {"partial"} else {""},"reasoning_content":"echo-private"}}],
            "usage":{"completion_tokens":32,"prompt_tokens":"echo-private","completion_tokens_details":{"reasoning_tokens":31}}
        }),
        ("chat/completions", "blank") => json!({"choices":[{"message":{"content":"  "}}]}),
        ("chat/completions", _) => json!({"choices":[{"message":{"content":"echo-private"}}]}),
        ("embeddings", "empty") => json!({"data":[{"embedding":[]}]}),
        ("embeddings", "zero") => json!({"data":[{"embedding":[0,0]}]}),
        ("embeddings", "overflow") => json!({"data":[{"embedding":[1e50,1]}]}),
        ("embeddings", "missing") => json!({"data":[]}),
        ("embeddings", _) => json!({"data":[{"embedding":[0.5,0.2]}]}),
        ("rerank", "duplicate") => {
            json!({"results":[{"index":0,"relevance_score":1},{"index":0,"relevance_score":0}]})
        }
        ("rerank", "range") => {
            json!({"results":[{"index":0,"relevance_score":1},{"index":2,"relevance_score":0}]})
        }
        ("rerank", "score") => json!({"results":[{"index":0},{"index":1,"relevance_score":0}]}),
        ("rerank", "partial") => json!({"results":[{"index":0,"relevance_score":1}]}),
        ("rerank", _) => {
            json!({"results":[{"index":1,"relevance_score":0.1},{"index":0,"relevance_score":0.8}]})
        }
        _ => return http::StatusCode::NOT_FOUND.into_response(),
    };
    Json(result).into_response()
}
impl ProbeServer {
    async fn start() -> Self {
        let calls = Calls::default();
        let app = Router::new().fallback(respond).with_state(calls.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, calls, task }
    }
    fn draft(&self, target: &str, scenario: &str) -> Value {
        json!({"target":target,"draft":{target:{"enabled":false,"model":"test","api_key":"echo-private","base_url":format!("{}/{scenario}/", self.url)}}})
    }
}

async fn send(f: &MemoryFixture, path: &str, input: Value) -> Value {
    let resp = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/config/{path}",
            f.admin_http_url.as_ref().unwrap().trim_end_matches('/')
        ))
        .bearer_auth(f.admin_token())
        .json(&input)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert!(!body.contains("echo-private"));
    assert!(status.is_success(), "{status} {body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn single_disabled_draft_is_ephemeral_and_never_sends_another_key() {
    let f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    let a = ProbeServer::start().await;
    let b = ProbeServer::start().await;
    client
        .update_config(
            &serde_json::from_value(json!({
                "rerank":{"api_key":"first","base_url":format!("{}/v1",a.url),"model":"rank"},
                "embedding":{"base_url":format!("{}/v1",a.url),"dimensions":3}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let saved = fs::read(f.state_dir().join(CONFIG_FILE_NAME)).unwrap();
    let stats = serde_json::to_value(client.stats().await.unwrap().work).unwrap();
    for (base, clear) in [(&a.url, false), (&a.url, true), (&b.url, false)] {
        let response = send(
            &f,
            "test",
            json!({"target":"rerank","draft":{
                "rerank":{"base_url":format!("{base}/v1/"),"clear_api_key":clear},
                "llm":{"timeout_ms":"incomplete"},"embedding":{"dimensions":0}
            }}),
        )
        .await;
        assert_eq!(response["ok"], true);
        assert_eq!(response["results"][0]["evidence"]["documents"], 2);
    }
    assert_eq!(a.calls.lock().unwrap()[0].1, "Bearer first");
    assert_eq!(a.calls.lock().unwrap()[1].1, "");
    assert_eq!(b.calls.lock().unwrap()[0].1, "");
    assert_eq!(
        b.calls.lock().unwrap()[0].2["documents"],
        json!(["apple", "train"])
    );
    let draft = json!({"target":"embedding","draft":{"embedding":{"dimensions":null}}});
    let result = send(&f, "test", draft).await;
    assert_eq!(result["results"][0]["evidence"]["dimensions"], 2);
    assert!(a.calls.lock().unwrap()[2].2.get("dimensions").is_none());
    assert_eq!(
        fs::read(f.state_dir().join(CONFIG_FILE_NAME)).unwrap(),
        saved
    );
    assert_eq!(
        serde_json::to_value(client.stats().await.unwrap().work).unwrap(),
        stats
    );
    assert!(client
        .update_config(&serde_json::from_value(json!({"embedding":{"dimensions":0}})).unwrap())
        .await
        .is_err());
}

#[tokio::test]
async fn discovery_is_bounded_untrusted_and_never_infers_or_redirects() {
    let f = MemoryFixture::new(true, true);
    let server = ProbeServer::start().await;
    let mut req = server.draft("embedding", "v1");
    req["draft"]["embedding"]["model"] = json!("");
    let response = send(&f, "models", req).await;
    assert_eq!(
        response["models"],
        json!([{"id":"alpha","capabilities":[]},{"id":"beta","capabilities":["embedding"]}])
    );
    let many = send(&f, "models", server.draft("rerank", "many")).await;
    assert_eq!(many["truncated"], true);
    assert_eq!(many["models"].as_array().unwrap().len(), 512);
    for (scenario, code) in [
        ("404", "unavailable"),
        ("405", "unavailable"),
        ("empty", "empty"),
        ("401", "authentication"),
        ("403", "permission"),
        ("429", "rate_limit"),
        ("503", "service"),
        ("307", "redirect"),
        ("huge", "too_large"),
        ("bad", "invalid_response"),
    ] {
        let res = send(&f, "models", server.draft("llm", scenario)).await;
        assert_eq!(res["code"], code, "{res}");
    }
    let calls = server.calls.lock().unwrap();
    assert_eq!(calls.len(), 12);
    assert!(calls
        .iter()
        .all(|(path, _, body)| path.ends_with("/models") && body.is_null()));
}

#[tokio::test]
async fn all_probe_results_are_independent_bounded_and_redacted() {
    let f = MemoryFixture::new(true, true);
    let server = ProbeServer::start().await;
    for (target, scenario) in [
        ("llm", "blank"),
        ("llm", "huge"),
        ("llm", "401"),
        ("llm", "307"),
        ("embedding", "zero"),
        ("embedding", "overflow"),
        ("embedding", "missing"),
        ("rerank", "duplicate"),
        ("rerank", "range"),
        ("rerank", "score"),
        ("rerank", "partial"),
    ] {
        let r = send(&f, "test", server.draft(target, scenario)).await;
        let row = &r["results"][0];
        assert_eq!(row["ok"], false, "{scenario} {row}");
        assert!(row["code"].is_string());
        assert!(row["error"].is_string());
    }
    let mut draft = json!({});
    for target in ["llm", "embedding", "rerank"] {
        draft[target] = server.draft(target, if target == "rerank" { "slow" } else { "v1" })
            ["draft"][target]
            .take();
        draft[target]["enabled"] = true.into();
    }
    draft["rerank"]["timeout_ms"] = 100.into();
    let r = send(&f, "test", json!({"target":"enabled","draft":draft})).await;
    assert_eq!(r["results"][0]["ok"], true);
    assert_eq!(r["results"][1]["ok"], true);
    assert_eq!(r["results"][2]["code"], "timeout");
    for target in [Value::Null, json!("both")] {
        let r = send(&f, "test", json!({"target":target,"draft":draft})).await;
        assert_eq!(r["results"].as_array().unwrap().len(), 2);
        assert_eq!(r["ok"], true);
    }
    assert_eq!(server.calls.lock().unwrap().len(), 18);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn published_id_needs_a_real_probe_and_offline_keyword_search_stays_local() {
    let f = MemoryFixture::new(true, true);
    let server = ProbeServer::start().await;
    let mut llm = server.draft("llm", "listed");
    llm["draft"]["llm"]["model"] = json!("");
    let list = send(&f, "models", llm.clone()).await;
    assert_eq!(list["models"][0]["id"], "alpha");
    llm["draft"]["llm"]["model"] = list["models"][0]["id"].clone();
    let denied = send(&f, "test", llm.clone()).await;
    assert_eq!(denied["results"][0]["code"], "permission");
    llm["draft"]["llm"]["model"] = json!("manual");
    assert_eq!(send(&f, "test", llm).await["ok"], true);
    for scenario in ["empty", "v1"] {
        let mut draft = server.draft("embedding", scenario);
        draft["draft"]["embedding"]["dimensions"] = json!(3);
        let result = send(&f, "test", draft).await;
        assert_eq!(result["results"][0]["code"], "invalid_response");
    }
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    set_embedding(&client, &format!("{}/v1", server.url), "beta", false, 2).await;
    let added = f.call(
        "1",
        json!({"op":"memory_add", "tier":"l1","content":"cobalt"}),
    );
    assert_eq!(added["memory"]["has_embedding"], false);
    let found = f.call("1", json!({"op":"memory_search","query":"cobalt"}));
    assert_eq!(found["hits"][0]["content"], "cobalt");
    assert!(found["hits"][0]["vector_score"].is_null());
    let calls = server.calls.lock().unwrap();
    assert_eq!(calls.len(), 5);
    assert!(calls
        .iter()
        .all(|(_, _, body)| !body.to_string().contains("cobalt")));
}

#[tokio::test]
async fn discovery_and_probes_reject_misplaced_keys_and_url_parameters_before_contact() {
    let f = MemoryFixture::new(true, true);
    let server = ProbeServer::start().await;
    for target in ["llm", "embedding", "rerank"] {
        for url in [
            format!("{}/v1?token=private-query", server.url),
            format!("{}/v1#private-fragment", server.url),
            server.url.replacen("://", "://user:password@", 1),
            format!("{}/v1/echo-private", server.url),
        ] {
            let mut req = server.draft(target, "v1");
            req["draft"][target]["base_url"] = json!(url);
            let list = send(&f, "models", req.clone()).await;
            assert_eq!(list["code"], "configuration");
            assert_eq!(list["models"], json!([]));
            let probe = send(&f, "test", req).await;
            let row = &probe["results"][0];
            assert_eq!(row["code"], "configuration");
            assert_eq!(row["endpoint"], "");
            for marker in ["private-query", "private-fragment", "user:password"] {
                assert!(!list.to_string().contains(marker));
                assert!(!probe.to_string().contains(marker));
            }
        }
        let mut req = server.draft(target, "v1");
        req["draft"][target]["model"] = json!("mistyped-echo-private");
        let probe = send(&f, "test", req).await;
        assert_eq!(probe["results"][0]["code"], "configuration");
        assert_eq!(probe["results"][0]["model"], "");
    }
    assert!(server.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn llm_limits_survive_save_and_draft_and_failures_keep_safe_evidence() {
    let f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    let server = ProbeServer::start().await;
    let mut saved = server.draft("llm", "v1")["draft"].take();
    saved["llm"]["max_tokens"] = json!(393216);
    client
        .update_config(&serde_json::from_value(saved).unwrap())
        .await
        .unwrap();
    assert_eq!(client.get_config().await.unwrap().llm.max_tokens, 393216);
    let result = send(&f, "test", json!({"target":"llm"})).await;
    assert_eq!(result["ok"], true);
    for (scenario, code) in [
        ("length", "length"),
        ("reasoning", "reasoning_only"),
        ("content_filter", "content_filter"),
    ] {
        let mut req = server.draft("llm", scenario);
        req["draft"]["llm"]["max_tokens"] = json!(131072);
        let result = send(&f, "test", req).await;
        let row = &result["results"][0];
        assert_eq!(row["ok"], false);
        assert_eq!(row["code"], code);
        assert_eq!(
            row["evidence"]["usage"],
            json!({"completion_tokens":32,"reasoning_tokens":31})
        );
        if scenario != "reasoning" {
            assert_eq!(row["evidence"]["finish_reason"], scenario);
        }
    }
    let calls = server.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].2["max_tokens"], 393216);
    assert!(calls[1..]
        .iter()
        .all(|(_, _, b)| b["max_tokens"] == 131072 && b.get("thinking").is_none()));
}

#[tokio::test]
async fn full_operation_urls_and_base_urls_share_discovery_and_test_paths() {
    let f = MemoryFixture::new(true, true);
    let server = ProbeServer::start().await;
    for (target, suffix) in [
        ("llm", "chat/completions"),
        ("embedding", "embeddings"),
        ("rerank", "rerank"),
    ] {
        for tail in [String::new(), format!("/{suffix}/")] {
            let mut req = server.draft(target, "v1");
            req["draft"][target]["base_url"] = json!(format!("{}/v1{tail}", server.url));
            assert_eq!(send(&f, "models", req.clone()).await["ok"], true);
            let out = send(&f, "test", req).await;
            assert_eq!(out["ok"], true);
            assert_eq!(
                out["results"][0]["endpoint"],
                format!("{}/v1/{suffix}", server.url)
            );
            let mut calls = server.calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].0, "/v1/models");
            assert_eq!(calls[1].0, format!("/v1/{suffix}"));
            calls.clear();
        }
    }
}

#[tokio::test]
async fn probes_and_chat_share_parameters_and_switches_do_not_leak_them() {
    use agent_channel::memory::{config::MemoryConfig, llm::LlmClient};
    let f = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    let server = ProbeServer::start().await;
    let mut saved = server.draft("llm", "v1")["draft"].take();
    saved["llm"]["enabled"] = true.into();
    saved["llm"]["extra_body"] =
        json!({"thinking":{"type":"disabled"},"vendor_flag":"hidden-value"});
    let config = client
        .update_config(&serde_json::from_value(saved).unwrap())
        .await
        .unwrap();
    assert!(config.llm.extra_body_set);
    assert!(!serde_json::to_string(&config)
        .unwrap()
        .contains("hidden-value"));
    let cfg = MemoryConfig::load_or_default(&f.state_dir()).unwrap().llm;
    LlmClient::new()
        .chat_completion(&cfg, "system", "sample", None)
        .await
        .unwrap();
    assert_eq!(send(&f, "test", json!({"target":"llm"})).await["ok"], true);
    {
        let mut calls = server.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for (_, _, body) in calls.iter_mut() {
            assert_eq!(body["thinking"]["type"], "disabled");
            assert_eq!(body["vendor_flag"], "hidden-value");
            body.as_object_mut().unwrap().remove("messages");
        }
        assert_eq!(calls[0], calls[1]);
        calls.clear();
    }
    let other = ProbeServer::start().await;
    for draft in [
        json!({"model":"changed"}),
        json!({"extra_body":{}}),
        json!({"provider":"another-provider"}),
        json!({"base_url":format!("{}/v1",other.url)}),
    ] {
        let req = json!({"target":"llm","draft":{"llm":draft}});
        assert_eq!(send(&f, "test", req).await["ok"], true);
    }
    assert!(client.get_config().await.unwrap().llm.extra_body_set);
    for server in [&server, &other] {
        let calls = server.calls.lock().unwrap();
        assert!(!calls.is_empty());
        assert!(calls.iter().all(
            |(_, _, body)| body.get("thinking").is_none() && body.get("vendor_flag").is_none()
        ));
    }
    assert!(other.calls.lock().unwrap()[0].1.is_empty());
    for params in [
        json!({"messages":[]}),
        json!({"max_tokens":32}),
        json!({"stream":true}),
        json!({"x":"x".repeat(8193)}),
    ] {
        let req = json!({"target":"llm","draft":{"llm":{"extra_body":params}}});
        assert_eq!(
            send(&f, "test", req).await["results"][0]["code"],
            "configuration"
        );
    }
    assert_eq!(server.calls.lock().unwrap().len(), 3);
}
