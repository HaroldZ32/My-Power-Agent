//! Correlate a read-only receipt with the HTTP handler still serving the
//! original request. This is transport liveness, never a grant or a lease.
use super::*;
use axum::body::{Body, Bytes};
use axum::extract::FromRequest;
use std::{collections::BTreeSet, sync::Mutex};

pub(crate) const CALL: &str = "x-mpa-call";
pub(crate) const PROBE: &str = "x-mpa-probe";
pub(crate) const ACTIVE: &str = "x-mpa-call-active";

#[derive(Clone)]
pub(super) struct MissingReceipt;

// Shared by both ends. The read carries only the original scope and key,
// never user text or a model instruction. No recovery operation is a probe.
pub(crate) fn read_for(path: &str, request: &Value) -> Option<Value> {
    let key = &request["request_id"];
    let action = request["action"].as_str()?;
    let mut read = match (path, action) {
        ("/api/v1/director", "ask" | "advise" | "refresh") => {
            json!({"action":"inbox","receipt_for":{"action":action,"request_id":key}})
        }
        ("/api/v1/director", "coordination.review") => {
            return Some(json!({"action":"coordination.owner"}))
        }
        ("/api/v1/conversation", "assist.submit")
            if request["requires"] == "conversation.assist.v2"
                && request["use_host"] == true
                && request["approve"] == true
                && request["project"].is_string()
                && request["expected_instance"].is_string()
                && request["expected_policy_version"].is_u64()
                && key.is_string() =>
        {
            json!({"action":"assist.receipt","request_id":key,"requires":request["requires"],
                "expected_policy_version":request["expected_policy_version"]})
        }
        ("/api/v1/conversation", "chat" | "send" | "follow_up") if request["use_host"] == true => {
            json!({"action":"receipt","request_id":key})
        }
        ("/api/v1/secretary", "chat" | "send") if request["use_host"] == true => {
            return Some(json!({"action":"receipt","request_id":key}))
        }
        // Either local operation can reach the configured manager. A
        // liveness probe cannot establish the exact operation or arguments.
        ("/api/v1/secretary", "resume") => return Some(json!({"action":"status"})),
        ("/api/v1/secretary", "delegate")
            if request["use_host"] == true || request["operation"]["kind"] == "create" =>
        {
            return Some(json!({"action":"status"}))
        }
        ("/api/v1/secretary", "confirm") if request["approve"] == true => {
            return Some(json!({"action":"status"}))
        }
        ("/api/v1/secretary", "draft") if request["step"] == "interpret" => {
            json!({"action":"draft","step":"receipt","request_id":key})
        }
        ("/api/v1/secretary", "staffing")
            if request["step"] == "apply" && request["plan"]["kind"] == "advice" =>
        {
            json!({"action":"staffing","step":"receipt","request_id":key})
        }
        _ => return None,
    };
    for field in ["project", "expected_instance"] {
        if request[field].is_string() {
            read[field] = request[field].clone();
        }
    }
    Some(read)
}

fn read_only(path: &str, request: &Value) -> bool {
    match (path, request["action"].as_str()) {
        ("/api/v1/director", Some("inbox" | "coordination.owner"))
        | ("/api/v1/conversation", Some("receipt" | "assist.receipt"))
        | ("/api/v1/secretary", Some("receipt" | "status")) => true,
        ("/api/v1/secretary", Some("draft" | "staffing")) => request["step"] == "receipt",
        _ => false,
    }
}

#[derive(Clone, Default)]
pub(crate) struct Calls {
    pending: Arc<Mutex<BTreeSet<[u8; 32]>>>,
}

struct InFlight(Calls, [u8; 32]);
impl Drop for InFlight {
    fn drop(&mut self) {
        if let Ok(mut calls) = self.0.pending.lock() {
            calls.remove(&self.1);
        }
    }
}

pub(crate) async fn track(State(calls): State<Calls>, req: Request, next: Next) -> Response {
    let (checking, id) = match (req.headers().get(CALL), req.headers().get(PROBE)) {
        (None, None) => return next.run(req).await,
        (Some(id), None) => (false, id),
        (None, Some(id)) => (true, id),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let Ok(id) = id.to_str() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if req.method() != Method::POST || id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let id = id.to_owned();
    let (parts, body) = req.into_parts();
    let path = parts.uri.path();
    let device = parts.extensions.get::<Device>().map(|device| &device.0);
    let bytes = match Bytes::from_request(Request::new(body), &()).await {
        Ok(bytes) => bytes,
        Err(error) => return error.into_response(),
    };
    let Ok(input) = serde_json::from_slice::<Value>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let read = if checking {
        if !read_only(path, &input) {
            return StatusCode::BAD_REQUEST.into_response();
        }
        input
    } else if let Some(read) = read_for(path, &input) {
        read
    } else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Each router owns its registry. Device identities are supplied by
    // bearer_auth, and the ordinary read must still pass store authorization.
    let key = crate::store::sha256_bytes(&json!([device, path, id, read]).to_string());
    let request = Request::from_parts(parts, Body::from(bytes));
    if !checking {
        if !calls
            .pending
            .lock()
            .is_ok_and(|mut active| active.insert(key))
        {
            return StatusCode::CONFLICT.into_response();
        }
        let _guard = InFlight(calls, key);
        return next.run(request).await;
    }
    let mut reply = next.run(request).await;
    if !calls
        .pending
        .lock()
        .is_ok_and(|active| active.contains(&key))
    {
        return reply;
    }
    // A queued handler may still be waiting for the reservation transaction.
    // A missing receipt after authorization is distinct from a missing project,
    // a different instance or a denied request. No recovery key is created.
    if reply.extensions().get::<MissingReceipt>().is_some() {
        reply = (
            StatusCode::ACCEPTED,
            Json(json!({"ok":true,"status":"pending"})),
        )
            .into_response();
    }
    if reply.status().is_success() {
        reply.headers_mut().insert(
            ACTIVE,
            HeaderValue::from_str(&id).expect("validated hex ID"),
        );
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;
    use tower::ServiceExt;

    #[tokio::test]
    async fn activity_is_scoped_read_only_and_removed_on_cancellation() {
        const PATH: &str = "/api/v1/conversation";
        const ID: &str = "0123456789abcdef0123456789abcdef";
        let calls = Calls::default();
        let started = Arc::new(Notify::new());
        let seen = started.clone();
        let failure = Arc::new(Mutex::new(None));
        let next_error = failure.clone();
        let router = Router::new()
            .route(
                PATH,
                post(move |Json(req): Json<Value>| {
                    let seen = seen.clone();
                    let failure = next_error.clone();
                    async move {
                        if req["action"] == "chat" {
                            if req["request_id"] == "legacy" {
                                return StatusCode::OK.into_response();
                            }
                            seen.notify_one();
                            std::future::pending().await
                        } else if let Some(err) = failure.lock().unwrap().take() {
                            ApiError::Control(err).into_response()
                        } else {
                            StatusCode::OK.into_response()
                        }
                    }
                }),
            )
            .layer(middleware::from_fn_with_state(calls.clone(), track));
        let send = |actor: &str, header: Option<&'static str>, value: &Value| {
            let mut req = Request::post(PATH)
                .extension(Device(actor.to_owned()))
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(name) = header {
                req = req.header(name, ID);
            }
            router
                .clone()
                .oneshot(req.body(Body::from(value.to_string())).unwrap())
        };
        let original = json!({"action":"chat","use_host":true,"text":"private",
            "project":"demo","expected_instance":"original","request_id":"first"});
        let mut old = original.clone();
        old["request_id"] = json!("legacy");
        let reply = send("alice", None, &old).await.unwrap();
        assert!(reply.status().is_success() && !reply.headers().contains_key(ACTIVE));
        assert!(calls.pending.lock().unwrap().is_empty());
        let task = tokio::spawn(send("alice", Some(CALL), &original));
        tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let read = read_for(PATH, &original).unwrap();
        let probe = |who: &str, query: &Value| send(who, Some(PROBE), query);
        assert_eq!(probe("alice", &read).await.unwrap().headers()[ACTIVE], ID);
        *failure.lock().unwrap() = Some(ControlError::NotFound("unknown_secretary_request".into()));
        let queued = probe("alice", &read).await.unwrap();
        assert_eq!(queued.status(), StatusCode::ACCEPTED);
        assert_eq!(queued.headers()[ACTIVE], ID);
        *failure.lock().unwrap() = Some(ControlError::NotFound("unknown_secretary_request".into()));
        assert_eq!(
            send("alice", None, &read).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        for rejected in [
            ControlError::NotFound("project_not_found".into()),
            ControlError::Conflict("secretary_project_changed".into()),
            ControlError::Invalid("device_not_authorized".into()),
        ] {
            *failure.lock().unwrap() = Some(rejected);
            let denied = probe("alice", &read).await.unwrap();
            assert!(denied.status().is_client_error() && !denied.headers().contains_key(ACTIVE));
        }
        assert!(!probe("bob", &read)
            .await
            .unwrap()
            .headers()
            .contains_key(ACTIVE));
        for field in ["project", "expected_instance", "request_id"] {
            let mut other = read.clone();
            other[field] = json!("another");
            assert!(!probe("alice", &other)
                .await
                .unwrap()
                .headers()
                .contains_key(ACTIVE));
        }
        for action in ["recover_dialogue", "interrupt", "chat"] {
            let mut unsafe_read = read.clone();
            unsafe_read["action"] = json!(action);
            assert_eq!(
                probe("alice", &unsafe_read).await.unwrap().status(),
                StatusCode::BAD_REQUEST
            );
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(calls.pending.lock().unwrap().is_empty());
        assert!(!probe("alice", &read)
            .await
            .unwrap()
            .headers()
            .contains_key(ACTIVE));
    }
}
