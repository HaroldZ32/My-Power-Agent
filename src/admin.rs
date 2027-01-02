use crate::control_plane::{
    ControlError, ControlPlaneHandle, EventBus, HireAgentRequest, ProjectEvent, StopAgentRequest,
};
use crate::memory::config::{ensure_private_dir, ConfigUpdateRequest};
use crate::memory::service::{
    ConfigTestRequest, ConversationMessage, MemoryService, SearchRequest,
};
use crate::memory::store::embeddings::{EmbeddingPreview, EmbeddingRequest};
use crate::memory::store::{
    FeedbackKind, MemoryError, MemoryStatus, MemoryTier, UpdateMemoryInput, UpsertKbDocument,
};
use crate::orchestrator::HarnessKind;
use crate::store::mint_random_hex;
use axum::extract::ws::{
    rejection::WebSocketUpgradeRejection, Message, WebSocket, WebSocketUpgrade,
};
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::broadcast;
use tower_http::cors::{Any, CorsLayer};

pub const ADMIN_SOCK_FILE: &str = "admin.sock";
pub const ADMIN_TOKEN_FILE: &str = "admin.token";
pub(crate) mod activity;
mod conversation;

#[derive(Clone)]
pub struct AdminState {
    pub memory: MemoryService,
    pub mode: String,
    pub bearer_token: Option<Arc<String>>,
    pub control: Option<ControlPlaneHandle>,
    pub events: Option<EventBus>,
    pub shutdown: Option<tokio::sync::watch::Receiver<bool>>,
}

enum ApiError {
    Memory(MemoryError),
    Control(ControlError),
    Unavailable(String),
    BadRequest(String, String),
}

impl From<MemoryError> for ApiError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl From<ControlError> for ApiError {
    fn from(value: ControlError) -> Self {
        Self::Control(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Memory(err) => {
                let status = match &err {
                    MemoryError::Invalid(_) => StatusCode::BAD_REQUEST,
                    MemoryError::NotFound(_) => StatusCode::NOT_FOUND,
                    MemoryError::Conflict(_) => StatusCode::CONFLICT,
                    MemoryError::Config(_) => StatusCode::PRECONDITION_FAILED,
                    MemoryError::External(_) => StatusCode::BAD_GATEWAY,
                    MemoryError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
                };
                (status, err.code().to_owned(), err.to_string())
            }
            Self::Control(err) => {
                let status = match &err {
                    ControlError::Invalid(code) if code == "device_not_authorized" => {
                        StatusCode::UNAUTHORIZED
                    }
                    ControlError::Invalid(code)
                        if matches!(
                            code.as_str(),
                            "conversation_action_denied" | "work_embedding_local_only"
                        ) =>
                    {
                        StatusCode::FORBIDDEN
                    }
                    ControlError::Invalid(_) => StatusCode::BAD_REQUEST,
                    ControlError::NotFound(_) => StatusCode::NOT_FOUND,
                    ControlError::Conflict(_) => StatusCode::CONFLICT,
                    ControlError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
                };
                (status, err.code().to_owned(), err.to_string())
            }
            Self::Unavailable(msg) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "control_plane_unavailable".to_owned(),
                msg,
            ),
            Self::BadRequest(code, msg) => (StatusCode::BAD_REQUEST, code, msg),
        };
        let mut body = json!({
            "ok": false,
            "error": code,
            "message": message,
        });
        if status == StatusCode::NOT_FOUND
            && matches!(
                code.as_str(),
                "unknown_secretary_request"
                    | "draft_receipt_not_found"
                    | "staffing_receipt_not_found"
            )
        {
            return (
                status,
                axum::Extension(activity::MissingReceipt),
                Json(body),
            )
                .into_response();
        }
        if code == "structured_action_required" {
            body["requires"] = json!(crate::store::action::api::CAPABILITY);
            body["actions"] = json!(["work.preview", "work.submit"]);
        }
        (status, Json(body)).into_response()
    }
}

fn require_control(state: &AdminState) -> Result<&ControlPlaneHandle, ApiError> {
    state.control.as_ref().ok_or_else(|| {
        ApiError::Unavailable("control plane is unavailable in standalone mode".into())
    })
}

fn with_ok(mut val: Value) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        val
    } else {
        json!({ "ok": true, "result": val })
    }
}

pub fn load_or_create_admin_token(state_dir: &Path) -> io::Result<String> {
    ensure_private_dir(state_dir)?;
    let path = state_dir.join(ADMIN_TOKEN_FILE);
    if let Ok(mut file) = File::open(&path) {
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "admin.token must be a private regular file owned by current user (chmod 600)",
            ));
        }
        let mut raw = String::new();
        file.read_to_string(&mut raw)?;
        let token = raw.trim().to_owned();
        if token.len() >= 32 {
            return Ok(token);
        }
    }
    let mut random = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let token = hex::encode(random);
    let tmp = state_dir.join(format!(".{ADMIN_TOKEN_FILE}.tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    writeln!(file, "{token}")?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, &path)?;
    Ok(token)
}

// Authentication may complete before the request body arrives. Admit an
// operation only after its full, size-limited body is available. A pending
// upload must neither outlive the claim fence nor keep shutdown open.
async fn admit_request(State(state): State<AdminState>, req: Request, next: Next) -> Response {
    use axum::{
        body::{Body, Bytes},
        extract::FromRequest,
    };
    let allowed = matches!(
        req.uri().path(),
        "/api/v1/health" | "/api/v1/orchestrator/sessions/verify" | "/api/v1/maintenance/pause"
    );
    let refused = || {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok":false,"error":"maintenance_active"})),
        )
            .into_response()
    };
    let mut draining = state.memory.maintenance();
    if !allowed && *draining.borrow() {
        return refused();
    }
    let req = if state.shutdown.is_some()
        && matches!(
            *req.method(),
            Method::PUT | Method::POST | Method::PATCH | Method::DELETE
        ) {
        let (parts, body) = req.into_parts();
        let mut shutdown = state.shutdown;
        let bytes = tokio::select! {
            biased;
            _=wait_for_shutdown(&mut shutdown)=>return refused(),
            _=draining.changed(),if !allowed=>return refused(),
            result=Bytes::from_request(Request::from_parts(parts.clone(),body),&())=>match result{
                Ok(bytes)=>bytes,
                Err(err)=>return err.into_response(),
            }
        };
        if !allowed && *draining.borrow() {
            return refused();
        }
        Request::from_parts(parts, Body::from(bytes))
    } else {
        req
    };
    next.run(req).await
}

async fn bearer_auth(State(state): State<AdminState>, mut req: Request, next: Next) -> Response {
    if req.method() == Method::OPTIONS {
        return next.run(req).await;
    }
    let Some(expected) = state.bearer_token.as_ref() else {
        return next.run(req).await;
    };
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim);
    match provided {
        Some(tok) if bool::from(tok.as_bytes().ct_eq(expected.as_bytes())) => next.run(req).await,
        Some(tok)
            if (matches!(
                req.uri().path(),
                "/api/v1/director" | "/api/v1/conversation"
            ) && req.method() == Method::POST)
                || (req.uri().path() == "/api/v1/conversation/events"
                    && req.method() == Method::GET) =>
        {
            let digest = crate::store::sha256_hex(tok);
            req.extensions_mut().insert(Device(digest));
            next.run(req).await
        }
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "unauthorized",
                "message": "missing or invalid bearer token",
            })),
        )
            .into_response(),
    }
}

pub fn build_router(
    memory: MemoryService,
    mode: impl Into<String>,
    bearer_token: Option<String>,
) -> Router {
    build_router_with_control(memory, mode, bearer_token, None, None)
}

pub fn build_router_with_control(
    memory: MemoryService,
    mode: impl Into<String>,
    bearer_token: Option<String>,
    control: Option<ControlPlaneHandle>,
    events: Option<EventBus>,
) -> Router {
    build_router_inner(memory, mode, bearer_token, control, events, None)
}

fn build_router_inner(
    memory: MemoryService,
    mode: impl Into<String>,
    bearer_token: Option<String>,
    control: Option<ControlPlaneHandle>,
    events: Option<EventBus>,
    shutdown: Option<tokio::sync::watch::Receiver<bool>>,
) -> Router {
    let state = AdminState {
        memory,
        mode: mode.into(),
        bearer_token: bearer_token.map(Arc::new),
        control,
        events,
        shutdown,
    };

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::ACCEPT])
        .expose_headers([HeaderValue::from_static("content-type")
            .to_str()
            .unwrap()
            .parse::<header::HeaderName>()
            .unwrap()]);

    Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/maintenance/pause",post(pause))
        .route("/api/v1/config", get(get_config).put(put_config))
        .route("/api/v1/config/test", post(test_config))
        .route("/api/v1/config/models", post(discover_models))
        .route("/api/v1/embeddings/preview", post(preview_embeddings))
        .route("/api/v1/embeddings/rebuild", post(rebuild_embeddings))
        .route("/api/v1/stats", get(get_stats))
        .route("/api/v1/scheduler", get(get_scheduler_status))
        .route("/api/v1/scheduler/run", post(run_scheduler))
        .route("/api/v1/agents", get(list_agents))
        .route(
            "/api/v1/agents/{agent_id}/memories",
            get(list_agent_memories).post(add_agent_memory),
        )
        .route(
            "/api/v1/agents/{agent_id}/messages",
            post(add_agent_messages),
        )
        .route(
            "/api/v1/agents/{agent_id}/memories/{id}",
            get(get_agent_memory)
                .patch(patch_agent_memory)
                .delete(delete_agent_memory),
        )
        .route(
            "/api/v1/agents/{agent_id}/memories/{id}/feedback",
            post(feedback_agent_memory),
        )
        .route(
            "/api/v1/agents/{agent_id}/consolidate",
            post(consolidate_agent_memories),
        )
        .route("/api/v1/agents/{agent_id}/llm-batches",get(batch_status).post(release_batch))
        .route("/api/v1/agents/{agent_id}/tasks", get(list_agent_tasks))
        .route("/api/v1/agents/{agent_id}/episodes", get(list_agent_tasks))
        .route(
            "/api/v1/agents/{agent_id}/episodes/{task_id}",
            get(get_episode),
        )
        .route(
            "/api/v1/agents/{agent_id}/tasks/{task_id}/summarize",
            post(summarize_agent_task),
        )
        .route("/api/v1/agents/{agent_id}/skills", get(list_agent_skills))
        .route(
            "/api/v1/agents/{agent_id}/skills/crystallize",
            post(crystallize_agent_skills),
        )
        .route(
            "/api/v1/agents/{agent_id}/skills/{slug}",
            get(get_agent_skill).delete(delete_agent_skill),
        )
        .route(
            "/api/v1/agents/{agent_id}/skills/{slug}/use",
            post(record_agent_skill_use),
        )
        .route(
            "/api/v1/kb/documents",
            get(list_kb_documents).post(upsert_kb_document),
        )
        .route(
            "/api/v1/kb/documents/{doc_id}",
            get(get_kb_document).delete(delete_kb_document),
        )
        .route("/api/v1/search", post(search_all))
        // Control plane: Projects
        .route("/api/v1/people",post(people_request))
        .route("/api/v1/models",post(models_request))
        .route("/api/v1/contacts", post(contacts_request))
        .route("/api/v1/direct", post(direct_request))
        .route("/api/v1/direct/events", get(direct_events))
        .route("/api/v1/personal/events", get(personal_events))
        .route("/api/v1/personal/views", get(local_view_events))
        .route("/api/v1/secretary/briefings/events", get(briefing_events))
        .route("/api/v1/director", post(director_request))
        .route("/api/v1/secretary",post(secretary_request))
        .route("/api/v1/secretary/work/events",get(work_events))
        .route("/api/v1/snapshots",post(snapshot_request))
        .route("/api/v1/conversation",post(conversation::request))
        .route("/api/v1/conversation/events",get(conversation::events))
        .route("/api/v1/projects", get(list_projects).post(create_project))
        .route("/api/v1/project-imports", get(outstanding_imports).post(import_project))
        .route(
            "/api/v1/projects/{name}",
            get(get_project).delete(delete_project),
        )
        .route(
            "/api/v1/projects/{name}/work-queue",
            get(project_work_queue),
        )
        .route("/api/v1/projects/{name}/work", post(work_request))
        .route("/api/v1/projects/{name}/leader", post(set_project_leader))
        .route("/api/v1/projects/{name}/pause", post(pause_project))
        .route("/api/v1/projects/{name}/resume", post(resume_project))
        .route("/api/v1/projects/{name}/abort", post(abort_project))
        .route("/api/v1/projects/{name}/apply", post(apply_project_branch))
        .route("/api/v1/projects/{name}/git-operations", post(git_operation))
        .route(
            "/api/v1/projects/{name}/messages",
            post(post_project_message),
        )
        .route(
            "/api/v1/projects/{name}/questions",
            get(list_project_questions),
        )
        .route(
            "/api/v1/projects/{name}/questions/{qid}/answer",
            post(answer_project_question),
        )
        .route("/api/v1/projects/{name}/events", get(project_events_stream))
        // Control plane: Orchestrator agents, session nonces & reserved gateway
        .route("/api/v1/orchestrator/agents", get(list_orchestrator_agents))
        .route(
            "/api/v1/orchestrator/agents/spawn",
            post(spawn_orchestrator_agent),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/hire",
            post(hire_orchestrator_agent),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/switch",
            post(switch_orchestrator_agent),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/fire",
            post(fire_orchestrator_agent),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/kill",
            post(kill_orchestrator_agent),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/stop",
            post(stop_orchestrator_agent),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/restart",
            post(restart_orchestrator_agent),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/status",
            get(get_orchestrator_agent_status),
        )
        .route(
            "/api/v1/orchestrator/agents/{id}/logs",
            get(get_orchestrator_agent_logs),
        )
        .route(
            "/api/v1/orchestrator/sessions/verify",
            post(verify_orchestrator_session).get(verify_orchestrator_session_get),
        )
        .route("/api/v1/agents/{agent_id}/gateway", get(agent_gateway))
        .layer(middleware::from_fn_with_state(activity::Calls::default(), activity::track))
        .layer(middleware::from_fn_with_state(state.clone(), admit_request))
        .layer(middleware::from_fn_with_state(state.clone(), bearer_auth))
        .layer(cors)
        .route("/desk",get(|| async {(
            [(header::CACHE_CONTROL,"no-store"),(header::X_FRAME_OPTIONS,"DENY"),
            (header::CONTENT_SECURITY_POLICY,"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; form-action 'none'")],
            axum::response::Html(include_str!("desk.html"))
        )}))
        .with_state(state)
}

pub fn prepare_admin_unix_listener(state_dir: &Path) -> io::Result<(UnixListener, PathBuf)> {
    ensure_private_dir(state_dir)?;
    let path = state_dir.join(ADMIN_SOCK_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() => fs::remove_file(&path)?,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "admin.sock exists and is not a Unix socket",
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(&path)?;
    Ok((listener, path))
}

pub async fn serve_unix(
    listener: UnixListener,
    memory: MemoryService,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    serve_unix_with_control(listener, memory, None, None, shutdown).await
}

pub async fn serve_unix_with_control(
    listener: UnixListener,
    memory: MemoryService,
    control: Option<ControlPlaneHandle>,
    events: Option<EventBus>,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    let app = build_router_inner(
        memory,
        "live-unix",
        None,
        control,
        events,
        Some(shutdown.clone()),
    );
    let mut rx = shutdown;
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
}

pub async fn serve_http(
    listener: TcpListener,
    memory: MemoryService,
    bearer_token: String,
    mode: &str,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    serve_http_with_control(listener, memory, bearer_token, mode, None, None, shutdown).await
}

pub async fn serve_http_with_control(
    listener: TcpListener,
    memory: MemoryService,
    bearer_token: String,
    mode: &str,
    control: Option<ControlPlaneHandle>,
    events: Option<EventBus>,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    let app = build_router_inner(
        memory,
        mode,
        Some(bearer_token),
        control,
        events,
        Some(shutdown.clone()),
    );
    let mut rx = shutdown;
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
}

#[derive(Deserialize, Default)]
struct PauseOptions {
    #[serde(default)]
    upgrade: bool,
}

async fn pause(
    State(state): State<AdminState>,
    Query(options): Query<PauseOptions>,
    Json(roots): Json<crate::storage::maintenance::Roots>,
) -> Result<Json<Value>, ApiError> {
    if state.mode != "live-unix" || state.bearer_token.is_some() || state.shutdown.is_none() {
        return Err(ApiError::Unavailable(
            "maintenance requires the local daemon socket".into(),
        ));
    }
    let cp = require_control(&state)?.clone();
    // Dropping the HTTP request cannot cancel a committed pause halfway
    // between the mailbox barrier and the live shutdown notification.
    let id = tokio::spawn(async move {
        // Ordinary maintenance is explicitly requested. An automatic update
        // must not interrupt a live resident, service turn or subprocess.
        let busy =
            || ControlError::Conflict("upgrade_busy: retry when sessions and jobs are idle".into());
        let _guards = if options.upgrade {
            let guards = (
                cp.lifecycle_lock.try_lock().map_err(|_| busy())?,
                cp.secretary_lock.try_lock().map_err(|_| busy())?,
                cp.manager_lock.try_lock().map_err(|_| busy())?,
                // Readers span spawn through supervision, including jobs with
                // no exec_jobs row. Fence new readers until draining is visible.
                cp.exec_admission.try_write().map_err(|_| busy())?,
            );
            let hooks = cp.orchestrator().hooks();
            if cp.list_agents().await?.iter().any(|a| {
                hooks.is_host_running(&a.id)
                    || hooks.is_subagent_host_running(&a.id)
                    || hooks.captain_turn_active(&a.id)
                    || hooks.captain_wakeup_queue_len(&a.id) > 0
            }) {
                return Err(busy());
            }
            Some(guards)
        } else {
            None
        };
        state.memory.pause_claims(&cp, roots, options.upgrade).await
    })
    .await
    .map_err(|e| ApiError::Unavailable(e.to_string()))??;
    Ok(Json(json!({"ok":true,"id":id})))
}

async fn health(State(state): State<AdminState>) -> Json<Value> {
    let cfg = state.memory.get_config().await;
    let mem_dir = state.memory.resolved_memory_dir().await;
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": "v1",
        "mode": state.mode,
        "control_plane": state.control.is_some(),
        "head_only_import": state.control.is_some(),
        "upgrade_pause": state.control.is_some(),
        "state_dir": state.memory.state_dir().display().to_string(),
        "memory_data_dir": mem_dir.display().to_string(),
        "llm_enabled": cfg.llm.enabled,
        "llm_provider": cfg.llm.provider,
        "llm_model": cfg.llm.model,
        "embedding_enabled": cfg.embedding.enabled,
        "embedding_model": cfg.embedding.model,
    }))
}

async fn preview_embeddings(
    State(state): State<AdminState>,
    Json(request): Json<EmbeddingRequest>,
) -> Result<Json<Value>, ApiError> {
    let preview = state.memory.preview_embeddings(request).await?;
    Ok(Json(json!({"ok": true, "preview": preview})))
}

async fn rebuild_embeddings(
    State(state): State<AdminState>,
    Json(request): Json<EmbeddingPreview>,
) -> Result<Json<Value>, ApiError> {
    let report = state.memory.rebuild_embeddings(request).await?;
    Ok(Json(json!({"ok": true, "report": report})))
}

async fn get_scheduler_status(State(state): State<AdminState>) -> Json<Value> {
    let status = state.memory.scheduler_status().await;
    Json(json!({
        "ok": true,
        "scheduler": status,
    }))
}

#[derive(Deserialize, Default)]
struct RunSchedulerBody {
    #[serde(default)]
    allow_local: bool,
}

async fn run_scheduler(
    State(state): State<AdminState>,
    body: Option<Json<RunSchedulerBody>>,
) -> Result<Json<Value>, ApiError> {
    let allow_local = body.map(|b| b.allow_local).unwrap_or(false);
    let report = state.memory.run_scheduler_pass(allow_local).await?;
    Ok(Json(json!({
        "ok": true,
        "report": report,
    })))
}

async fn get_config(State(state): State<AdminState>) -> Json<Value> {
    let masked = state.memory.get_masked_config().await;
    Json(json!({
        "ok": true,
        "config": masked,
    }))
}

async fn put_config(
    State(state): State<AdminState>,
    Json(req): Json<ConfigUpdateRequest>,
) -> Result<Json<Value>, ApiError> {
    let masked = state.memory.update_config(req).await?;
    Ok(Json(json!({
        "ok": true,
        "config": masked,
    })))
}

async fn discover_models(
    State(state): State<AdminState>,
    Json(input): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let req = ConfigTestRequest::from_wire(input, true)?;
    Ok(Json(json!(state.memory.discover_models(req).await?)))
}

async fn test_config(
    State(state): State<AdminState>,
    Json(input): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let req = ConfigTestRequest::from_wire(input, false)?;
    let resp = state.memory.test_config(req).await?;
    Ok(Json(json!({
        "ok": resp.ok,
        "results": resp.results,
    })))
}

async fn get_stats(State(state): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let stats = state.memory.stats().await?;
    Ok(Json(json!({
        "ok": true,
        "stats": stats,
    })))
}

async fn list_agents(State(state): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let stats = state.memory.stats().await?;
    Ok(Json(json!({
        "ok": true,
        "agents": stats.agents,
    })))
}

#[derive(Deserialize)]
struct MemoryListQuery {
    tier: Option<String>,
    status: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn list_agent_memories(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    Query(query): Query<MemoryListQuery>,
) -> Result<Json<Value>, ApiError> {
    let tier = query
        .tier
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "all")
        .map(MemoryTier::parse)
        .transpose()?;
    let status = query
        .status
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "all")
        .map(MemoryStatus::parse)
        .transpose()?;
    let (memories, total) = state
        .memory
        .list_memories(
            agent_id.clone(),
            tier,
            status,
            query.q,
            query.limit.unwrap_or(50),
            query.offset.unwrap_or(0),
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "total": total,
        "memories": memories,
    })))
}

#[derive(Deserialize)]
struct AddMemoryBody {
    tier: Option<String>,
    #[serde(default)]
    title: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    metadata: Value,
    session_id: Option<String>,
    task_id: Option<String>,
    request_id: Option<String>,
    importance: Option<f64>,
    #[serde(default)]
    source_ids: Vec<i64>,
    dedup: Option<bool>,
}

async fn add_agent_memory(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    Json(body): Json<AddMemoryBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let tier = match body.tier.as_deref() {
        Some(t) => MemoryTier::parse(t)?,
        None => MemoryTier::L1,
    };
    let outcome = state
        .memory
        .add_memory(
            agent_id,
            tier,
            body.title,
            body.content,
            body.tags,
            if body.metadata.is_null() {
                json!({})
            } else {
                body.metadata
            },
            body.session_id,
            body.task_id,
            body.request_id,
            body.importance.unwrap_or(0.5),
            body.source_ids,
            body.dedup,
        )
        .await?;
    let mut out = json!({
        "ok": true,
        "memory": outcome.memory,
        "dedup_action": outcome.dedup_action,
    });
    if let Some(w) = outcome.embedding_warning {
        out["embedding_warning"] = w.into();
    }
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Deserialize)]
struct AddMessagesBody {
    #[serde(default = "default_session")]
    session_id: String,
    task_id: Option<String>,
    messages: Vec<ConversationMessage>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    new_task: bool,
}

fn default_session() -> String {
    "default".into()
}

async fn add_agent_messages(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    Json(body): Json<AddMessagesBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let outcome = state
        .memory
        .add_messages(
            agent_id,
            body.session_id,
            body.task_id,
            body.messages,
            body.tags,
            body.new_task,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "result": outcome,
        })),
    ))
}

#[derive(Deserialize)]
struct PageQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Deserialize)]
struct EpisodeQuery {
    after_id: Option<i64>,
    limit: Option<usize>,
}

async fn get_episode(
    State(state): State<AdminState>,
    AxumPath((agent_id, task_id)): AxumPath<(String, String)>,
    Query(query): Query<EpisodeQuery>,
) -> Result<Json<Value>, ApiError> {
    let page = state
        .memory
        .episode_page(
            agent_id,
            task_id,
            query.after_id.unwrap_or(0),
            query.limit.unwrap_or(10),
        )
        .await?;
    Ok(Json(json!({"ok":true,"page":page})))
}

#[derive(Deserialize)]
struct BatchPage {
    job: Option<String>,
    offset: Option<usize>,
}

async fn batch_status(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<BatchPage>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        state
            .memory
            .batch_status(&id, q.job, q.offset.unwrap_or_default())
            .await?,
    ))
}

async fn release_batch(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.bearer_token.is_some()
        || !state.mode.ends_with("unix")
        || request["action"] != "release_retry"
    {
        return Err(ControlError::Invalid("local_batch_confirmation_required".into()).into());
    }
    Ok(Json(state.memory.release_batch(&id, request).await?))
}

async fn list_agent_tasks(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    let (tasks, total) = state
        .memory
        .list_tasks(
            agent_id.clone(),
            query.limit.unwrap_or(50),
            query.offset.unwrap_or(0),
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "total": total,
        "tasks": tasks,
    })))
}

#[derive(Deserialize, Default)]
struct SummarizeTaskBody {
    mode: Option<String>,
    promote_to_l2: Option<bool>,
    mark_completed: Option<bool>,
}

async fn summarize_agent_task(
    State(state): State<AdminState>,
    AxumPath((agent_id, task_id)): AxumPath<(String, String)>,
    body: Option<Json<SummarizeTaskBody>>,
) -> Result<Json<Value>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let out = state
        .memory
        .summarize_task(
            agent_id,
            task_id,
            req.mode.as_deref().unwrap_or("auto"),
            req.promote_to_l2.unwrap_or(true),
            req.mark_completed.unwrap_or(true),
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "result": out,
    })))
}

async fn list_agent_skills(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    let (skills, total) = state
        .memory
        .list_skills(
            agent_id.clone(),
            query.limit.unwrap_or(50),
            query.offset.unwrap_or(0),
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "total": total,
        "skills": skills,
    })))
}

#[derive(Deserialize, Default)]
struct CrystallizeBody {
    mode: Option<String>,
    max_sources: Option<usize>,
}

async fn crystallize_agent_skills(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    body: Option<Json<CrystallizeBody>>,
) -> Result<Json<Value>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let report = state
        .memory
        .crystallize_skills(
            agent_id,
            req.mode.as_deref().unwrap_or("auto"),
            req.max_sources,
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "report": report,
    })))
}

async fn get_agent_skill(
    State(state): State<AdminState>,
    AxumPath((agent_id, slug)): AxumPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let skill = state.memory.get_skill(agent_id, slug).await?;
    Ok(Json(json!({
        "ok": true,
        "skill": skill,
    })))
}

#[derive(Deserialize)]
struct SkillUseBody {
    request_id: String,
}

async fn record_agent_skill_use(
    State(state): State<AdminState>,
    AxumPath((agent_id, slug)): AxumPath<(String, String)>,
    Json(body): Json<SkillUseBody>,
) -> Result<Json<Value>, ApiError> {
    let skill = state
        .memory
        .record_skill_use(agent_id, slug, body.request_id)
        .await?;
    Ok(Json(json!({"ok": true, "skill": skill})))
}

async fn delete_agent_skill(
    State(state): State<AdminState>,
    AxumPath((agent_id, slug)): AxumPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    state.memory.delete_skill(agent_id, slug.clone()).await?;
    Ok(Json(json!({
        "ok": true,
        "deleted_slug": slug,
    })))
}

async fn get_agent_memory(
    State(state): State<AdminState>,
    AxumPath((agent_id, id)): AxumPath<(String, i64)>,
) -> Result<Json<Value>, ApiError> {
    let detail = state.memory.get_memory(agent_id, id).await?;
    Ok(Json(json!({
        "ok": true,
        "detail": detail,
    })))
}

async fn patch_agent_memory(
    State(state): State<AdminState>,
    AxumPath((agent_id, id)): AxumPath<(String, i64)>,
    Json(body): Json<UpdateMemoryInput>,
) -> Result<Json<Value>, ApiError> {
    let memory = state.memory.update_memory(agent_id, id, body).await?;
    Ok(Json(json!({
        "ok": true,
        "memory": memory,
    })))
}

#[derive(Deserialize)]
struct FeedbackBody {
    kind: String,
    #[serde(default)]
    comment: String,
    updated_content: Option<String>,
    use_llm: Option<bool>,
}

async fn feedback_agent_memory(
    State(state): State<AdminState>,
    AxumPath((agent_id, id)): AxumPath<(String, i64)>,
    Json(body): Json<FeedbackBody>,
) -> Result<Json<Value>, ApiError> {
    let kind = FeedbackKind::parse(&body.kind)?;
    let detail = state
        .memory
        .feedback_memory(
            agent_id,
            id,
            kind,
            body.comment,
            body.updated_content,
            body.use_llm.unwrap_or(true),
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "detail": detail,
    })))
}

async fn delete_agent_memory(
    State(state): State<AdminState>,
    AxumPath((agent_id, id)): AxumPath<(String, i64)>,
) -> Result<Json<Value>, ApiError> {
    state.memory.delete_memory(agent_id, id).await?;
    Ok(Json(json!({
        "ok": true,
        "deleted_id": id,
    })))
}

#[derive(Deserialize, Default)]
struct ConsolidateBody {
    direction: Option<String>,
    mode: Option<String>,
    max_items: Option<usize>,
}

async fn consolidate_agent_memories(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    body: Option<Json<ConsolidateBody>>,
) -> Result<Json<Value>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let report = state
        .memory
        .consolidate(
            agent_id,
            req.direction.as_deref().unwrap_or("all"),
            req.mode.as_deref().unwrap_or("auto"),
            req.max_items,
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "report": report,
    })))
}

#[derive(Deserialize)]
struct KbListQuery {
    tag: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn list_kb_documents(
    State(state): State<AdminState>,
    Query(query): Query<KbListQuery>,
) -> Result<Json<Value>, ApiError> {
    let (documents, total) = state
        .memory
        .list_kb_documents(
            query.tag,
            query.q,
            query.limit.unwrap_or(50),
            query.offset.unwrap_or(0),
        )
        .await?;
    Ok(Json(json!({
        "ok": true,
        "total": total,
        "documents": documents,
    })))
}

#[derive(Deserialize)]
struct UpsertKbBody {
    doc_id: Option<String>,
    title: String,
    #[serde(default)]
    source: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    metadata: Value,
    created_by: Option<String>,
}

async fn upsert_kb_document(
    State(state): State<AdminState>,
    Json(body): Json<UpsertKbBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (detail, warning) = state
        .memory
        .upsert_kb_document(UpsertKbDocument {
            doc_id: body.doc_id,
            title: body.title,
            source: body.source,
            content: body.content,
            tags: body.tags,
            metadata: if body.metadata.is_null() {
                json!({})
            } else {
                body.metadata
            },
            created_by: body.created_by.unwrap_or_else(|| "admin".into()),
        })
        .await?;
    let mut out = json!({
        "ok": true,
        "document": detail.document,
        "chunk_count": detail.chunks.len(),
    });
    if let Some(w) = warning {
        out["embedding_warning"] = w.into();
    }
    Ok((StatusCode::CREATED, Json(out)))
}

async fn get_kb_document(
    State(state): State<AdminState>,
    AxumPath(doc_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let detail = state.memory.get_kb_document(doc_id).await?;
    Ok(Json(json!({
        "ok": true,
        "detail": detail,
    })))
}

async fn delete_kb_document(
    State(state): State<AdminState>,
    AxumPath(doc_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    state.memory.delete_kb_document(doc_id.clone()).await?;
    Ok(Json(json!({
        "ok": true,
        "deleted_doc_id": doc_id,
    })))
}

async fn search_all(
    State(state): State<AdminState>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<Value>, ApiError> {
    let result = state.memory.search(req).await?;
    Ok(Json(json!({
        "ok": true,
        "result": result,
    })))
}

// ---------------------------------------------------------------------------
// M2.2 Control Plane REST, SSE & WebSocket Endpoints
// ---------------------------------------------------------------------------

fn wants_websocket(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("websocket"))
        })
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, Default)]
struct ForceQuery {
    force: Option<bool>,
}

#[derive(Deserialize, Default)]
struct ForceBody {
    force: Option<bool>,
}

async fn list_projects(State(state): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let projects = control.list_projects().await?;
    Ok(Json(json!({
        "ok": true,
        "projects": projects,
    })))
}

#[derive(Deserialize)]
struct CreateProjectBody {
    name: String,
    location: String,
    #[serde(default)]
    snapshot: bool,
    #[serde(default)]
    head_only: bool,
}

async fn outstanding_imports(State(state): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(with_ok(
        require_control(&state)?.outstanding_imports().await?,
    )))
}

async fn import_project(
    State(state): State<AdminState>,
    Json(request): Json<crate::store::ImportRequest>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(with_ok(
        require_control(&state)?.import_project(request).await?,
    )))
}

async fn create_project(
    State(state): State<AdminState>,
    Json(body): Json<CreateProjectBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let control = require_control(&state)?;
    let project = control
        .create_project_with_options(
            &body.name,
            Path::new(&body.location),
            body.snapshot,
            body.head_only,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "project": project,
        })),
    ))
}

#[derive(Clone)]
struct Device(String);

async fn snapshot_request(
    State(state): State<AdminState>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.bearer_token.is_some() {
        return Err(ControlError::Invalid("local_snapshots_only".into()).into());
    }
    let result = require_control(&state)?.snapshot_request(request).await?;
    Ok(Json(with_ok(result)))
}

// Invalidation only. Clients subscribe before fetching a snapshot and
// never merge a model message, event payload or stale state into that view.
async fn work_events(State(state): State<AdminState>) -> Result<Response, ApiError> {
    use futures_util::StreamExt;
    if state.bearer_token.is_some() {
        return Err(ControlError::Invalid("local_secretary_only".into()).into());
    }
    let rx = require_control(&state)?.subscribe_events();
    let stream = futures_util::stream::unfold(
        (rx, state.shutdown),
        |(mut rx, mut shutdown)| async move {
            loop {
                let event = tokio::select! {
                    _=wait_for_shutdown(&mut shutdown)=>return None,
                    item=rx.recv()=>item,
                };
                let (kind, seq, project) = match event {
                    Ok(e)
                        if matches!(
                            e.kind.as_str(),
                            "work_changed"
                                | "project_status"
                                | "project_created"
                                | "project_deleted"
                                | "agent_hired"
                                | "agent_fired"
                                | "human_question_created"
                                | "question_answered"
                                | "manager_changed"
                                | "snapshots_changed"
                                | "agent_switched"
                                | "leader_changed"
                                | "people_changed"
                                | "secretary_changed"
                                | "secretary_notifications"
                        ) =>
                    {
                        ("changed", e.seq, e.project_name)
                    }
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        ("snapshot_required", 0, String::new())
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                };
                let data = json!({"kind":kind,"seq":seq,"project_name":project,"timestamp_ms":crate::orchestrator::now_ms(),"payload":{}});
                let event = Event::default().event(kind).data(data.to_string());
                return Some((Ok::<_, Infallible>(event), (rx, shutdown)));
            }
        },
    );
    let hello = futures_util::stream::once(async { Ok(Event::default().comment("connected")) });
    Ok(Sse::new(hello.chain(stream))
        .keep_alive(KeepAlive::default())
        .into_response())
}

async fn secretary_request(
    State(state): State<AdminState>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.bearer_token.is_some() {
        return Err(ControlError::Invalid("local_secretary_only".into()).into());
    }
    if state.mode != "live-unix"
        && request["action"].as_str().is_some_and(|s| {
            s.starts_with("presence.") || s.starts_with("briefing.") || s.starts_with("personal.")
        })
    {
        return Err(ControlError::Invalid("local_secretary_only".into()).into());
    }
    // Legacy draft receipts store the key in the primary key rather than
    // the public snapshot. Echo it only after a scoped receipt read succeeds.
    let key = (headers.contains_key(activity::PROBE)
        && request["action"] == "draft"
        && request["step"] == "receipt")
        .then(|| request["request_id"].clone());
    let mut result = require_control(&state)?.secretary_request(request).await?;
    if let Some(key) = key {
        if result.is_object() && result.get("request_id").is_none() {
            result["request_id"] = key;
        }
    }
    Ok(Json(with_ok(result)))
}

async fn director_request(
    State(state): State<AdminState>,
    device: Option<axum::Extension<Device>>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if request["action"]
        .as_str()
        .is_some_and(|action| action.starts_with("coordination.priority."))
        && (state.mode != "live-unix" || state.bearer_token.is_some())
    {
        return Err(ControlError::Invalid("claim_priority_local_only".into()).into());
    }
    if request["action"] == "coordination.replay"
        && (state.mode != "live-unix" || state.bearer_token.is_some())
    {
        return Err(ControlError::Invalid("schedule_replay_local_only".into()).into());
    }
    let cp = require_control(&state)?;
    let digest = device.map(|axum::Extension(Device(digest))| digest);
    let mut result = cp.director_request(request, digest).await?;
    // A full HTTP admin has no Device extension either. Only the private
    // Unix listener returns the local note-free confirmation capability.
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        omit_text_acceptance(&mut result);
    }
    Ok(Json(with_ok(result)))
}

fn omit_text_acceptance(result: &mut Value) {
    if let Some(rows) = result
        .pointer_mut("/board/orders")
        .and_then(Value::as_array_mut)
    {
        for order in rows.iter_mut().filter_map(Value::as_object_mut) {
            order.remove("text_acceptance");
        }
    }
}

#[test]
fn text_acceptance_remote_inbox_keeps_the_orders_and_normal_review_actions() {
    let mut page = json!({"board":{"orders":[{"id":"x","text_acceptance":{}},
        {"id":"y"},{"id":"z","text_acceptance":{"order_version":3}}]},"other":[]});
    omit_text_acceptance(&mut page);
    assert_eq!(
        page,
        json!({"board":{"orders":[{"id":"x"},{"id":"y"},{"id":"z"}]},"other":[]})
    );
}

// No mailbox contents, project metadata or participant IDs on this stream.
// Connecting before listing closes the read/subscribe race on reconnect.
async fn direct_events(State(state): State<AdminState>) -> Result<Response, ApiError> {
    private_signal(state, "direct_changed")
}

// The private stream has its own publisher. Dropped deltas only require
// a reload of durable receipts, never a second model invocation.
async fn personal_events(State(state): State<AdminState>) -> Result<Response, ApiError> {
    use futures_util::StreamExt;
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("personal_local_only".into()).into());
    }
    let bus = require_control(&state)?.event_bus();
    let rx = bus.subscribe_personal();
    let views = bus.subscribe_home();
    let stream = futures_util::stream::unfold(
        (rx, views, state.shutdown),
        |(mut rx, mut views, mut shutdown)| async move {
            let payload = tokio::select! {
                _=wait_for_shutdown(&mut shutdown)=>return None,
                change=views.changed()=> {
                    change.ok()?;
                    views.borrow_and_update().clone()
                },
                event=rx.recv()=> match event {
                    Ok(value) if value["text"].is_string()=>value,
                    // An asynchronous wakeup is only a hint. Reuse the
                    // last committed watermark, never number it on arrival.
                    Ok(_)=> {
                        let mut hint=views.borrow().clone();
                        hint["refresh"]=json!(true);
                        hint
                    }
                    Err(broadcast::error::RecvError::Lagged(_))=>json!({"reset":true}),
                    Err(broadcast::error::RecvError::Closed)=>return None,
                }
            };
            let kind = if payload["text"].is_string() {
                "delta"
            } else {
                "personal_changed"
            };
            let data = json!({"kind":kind,"seq":0,"project_name":"","timestamp_ms":crate::orchestrator::now_ms(),"payload":payload});
            Some((
                Ok::<_, Infallible>(Event::default().event(kind).data(data.to_string())),
                (rx, views, shutdown),
            ))
        },
    );
    let hello = futures_util::stream::once(async { Ok(Event::default().comment("connected")) });
    Ok(Sse::new(hello.chain(stream))
        .keep_alive(KeepAlive::default())
        .into_response())
}

async fn briefing_events(State(state): State<AdminState>) -> Result<Response, ApiError> {
    private_signal(state, "briefing_changed")
}

fn private_signal(state: AdminState, kind: &'static str) -> Result<Response, ApiError> {
    use futures_util::StreamExt;
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("direct_local_only".into()).into());
    }
    let bus = require_control(&state)?.event_bus();
    let rx = if kind == "briefing_changed" {
        bus.subscribe_briefings()
    } else {
        bus.subscribe_human_mail()
    };
    let stream = futures_util::stream::unfold(
        (rx, state.shutdown),
        move |(mut rx, mut shutdown)| async move {
            tokio::select! {
                _=wait_for_shutdown(&mut shutdown)=>return None,
                change=rx.changed()=>change.ok()?,
            }
            let data = json!({"kind":kind,"seq":0,"project_name":"","timestamp_ms":crate::orchestrator::now_ms(),"payload":{}});
            Some((
                Ok::<_, Infallible>(Event::default().event(kind).data(data.to_string())),
                (rx, shutdown),
            ))
        },
    );
    let hello = futures_util::stream::once(async { Ok(Event::default().comment("connected")) });
    Ok(Sse::new(hello.chain(stream))
        .keep_alive(KeepAlive::default())
        .into_response())
}

// A view stamp belongs to the delivery of a response. Preserve the original
// shape (including exact replay equality) for unmodified API consumers.
#[derive(Deserialize)]
struct LocalView {
    ordered: Option<u8>,
}

impl LocalView {
    fn response(&self, mut value: Value, local: bool) -> Json<Value> {
        if !local || self.ordered != Some(1) {
            if let Some(map) = value.as_object_mut() {
                map.remove("view_epoch");
                map.remove("snapshot_seq");
            }
        }
        Json(with_ok(value))
    }
}

// No user text or business data on the shared invalidation channel.
async fn local_view_events(State(state): State<AdminState>) -> Result<Response, ApiError> {
    use futures_util::StreamExt;
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("personal_local_only".into()).into());
    }
    let views = require_control(&state)?.event_bus().subscribe_home();
    let stream = futures_util::stream::unfold(
        (views, state.shutdown),
        |(mut views, mut shutdown)| async move {
            tokio::select! {
                _=wait_for_shutdown(&mut shutdown)=>return None,
                change=views.changed()=>change.ok()?,
            }
            let data = json!({"kind":"view_changed","seq":0,"project_name":"",
                "timestamp_ms":crate::orchestrator::now_ms(),"payload":views.borrow_and_update().clone()});
            Some((
                Ok::<_, Infallible>(
                    Event::default()
                        .event("view_changed")
                        .data(data.to_string()),
                ),
                (views, shutdown),
            ))
        },
    );
    let hello = futures_util::stream::once(async { Ok(Event::default().comment("connected")) });
    Ok(Sse::new(hello.chain(stream))
        .keep_alive(KeepAlive::default())
        .into_response())
}

async fn direct_request(
    State(state): State<AdminState>,
    Query(view): Query<LocalView>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("direct_local_only".into()).into());
    }
    let result = require_control(&state)?
        .work(crate::store::WorkCommand::Direct { request })
        .await?;
    Ok(view.response(result, true))
}

async fn contacts_request(
    State(state): State<AdminState>,
    Query(view): Query<LocalView>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("contacts_local_only".into()).into());
    }
    let result = require_control(&state)?
        .work(crate::store::WorkCommand::Contacts { request })
        .await?;
    Ok(view.response(result, true))
}

async fn people_request(
    State(state): State<AdminState>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("people_local_only".into()).into());
    }
    Ok(Json(with_ok(
        require_control(&state)?.people(request).await?,
    )))
}

async fn models_request(
    State(state): State<AdminState>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("model_settings_local_only".into()).into());
    }
    let control = require_control(&state)?;
    if request["action"] == "discover" {
        return Ok(Json(with_ok(
            crate::orchestrator::discovery::discover(control, request).await?,
        )));
    }
    let enumerate = request["action"] == "list";
    let mut result = control
        .work(crate::store::WorkCommand::Models { request })
        .await?;
    if enumerate {
        let root = control.state_dir().to_owned();
        let sources =
            tokio::task::spawn_blocking(move || crate::orchestrator::sources::sources(&root))
                .await
                .map_err(|_| ControlError::Conflict("model_source_catalog_unavailable".into()))?
                .map_err(|_| ControlError::Conflict("model_source_catalog_unavailable".into()))?;
        result["sources"] = json!(sources);
    }
    Ok(Json(with_ok(result)))
}

async fn work_request(
    State(state): State<AdminState>,
    AxumPath(project): AxumPath<String>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if matches!(
        request["action"].as_str(),
        Some(
            "relation.joint.member.preview"
                | "relation.joint.member.grant"
                | "relation.joint.member.revoke"
        )
    ) {
        if state.mode != "live-unix" || state.bearer_token.is_some() {
            return Err(ControlError::Invalid("joint_material_local_only".into()).into());
        }
        let result = require_control(&state)?
            .joint_authorization(&project, &request)
            .await?;
        return Ok(Json(with_ok(result)));
    }
    if matches!(
        request["action"].as_str(),
        Some("relation.joint.preview" | "relation.joint.compare")
    ) {
        if state.mode != "live-unix" || state.bearer_token.is_some() {
            return Err(ControlError::Invalid("joint_material_local_only".into()).into());
        }
        let result = require_control(&state)?
            .compare_material(&project, &request)
            .await?;
        return Ok(Json(with_ok(result)));
    }
    if request.get("text_acceptance").is_some()
        && (state.mode != "live-unix" || state.bearer_token.is_some())
    {
        return Err(ControlError::Invalid("text_acceptance_local_only".into()).into());
    }
    if (matches!(
        request["action"].as_str(),
        Some("runtime.preview" | "runtime.batch" | "runtime.forget")
    ) || request.get("effort").is_some()
        || request.get("sub_effort").is_some()
        || (request["action"] == "join"
            && ["profile_id", "revision", "inherit", "expected_default"]
                .iter()
                .any(|k| request.get(*k).is_some())))
        && (state.mode != "live-unix" || state.bearer_token.is_some())
    {
        return Err(ControlError::Invalid("model_settings_local_only".into()).into());
    }
    if request["action"]
        .as_str()
        .is_some_and(|s| s.starts_with("meeting."))
        && (state.mode != "live-unix" || state.bearer_token.is_some())
    {
        return Err(ControlError::Invalid("meeting_settings_local_only".into()).into());
    }
    if request["action"]
        .as_str()
        .is_some_and(|s| s.starts_with("grant."))
        && (state.mode != "live-unix" || state.bearer_token.is_some())
    {
        return Err(ControlError::Invalid("goal_grants_local_only".into()).into());
    }
    if request["action"] == "delivery.plan"
        && (state.mode != "live-unix" || state.bearer_token.is_some())
    {
        return Err(ControlError::Invalid("delivery_plan_local_only".into()).into());
    }
    if matches!(
        request["action"].as_str(),
        Some("relation.sources" | "relation.adoption.preview")
    ) {
        if state.mode != "live-unix" || state.bearer_token.is_some() {
            return Err(ControlError::Invalid("publication_preview_local_only".into()).into());
        }
        if std::env::var("MPA_PUBLICATION_PREVIEW").as_deref() != Ok("on") {
            return Err(ControlError::Invalid("publication_preview_disabled".into()).into());
        }
    }
    if request["action"]
        .as_str()
        .is_some_and(|op| op.starts_with("relation.input."))
    {
        if state.mode != "live-unix" || state.bearer_token.is_some() {
            return Err(ControlError::Invalid("required_input_local_only".into()).into());
        }
        // An existing prerequisite and its recovery controls survive opt-out.
        if !matches!(
            request["action"].as_str(),
            Some("relation.input.get" | "relation.input.release")
        ) && [
            "MPA_REQUIRED_INPUTS",
            "MPA_VERSION_EVIDENCE",
            "MPA_PUBLICATION_PREVIEW",
        ]
        .iter()
        .any(|k| std::env::var(k).as_deref() != Ok("on"))
        {
            return Err(ControlError::Invalid("required_input_disabled".into()).into());
        }
    }
    if request["action"].as_str().is_some_and(|op| {
        op.starts_with("relation.version.")
            || op.starts_with("relation.adoption.") && op != "relation.adoption.preview"
    }) {
        if state.mode != "live-unix" || state.bearer_token.is_some() {
            return Err(ControlError::Invalid("version_evidence_local_only".into()).into());
        }
        if std::env::var("MPA_VERSION_EVIDENCE").as_deref() != Ok("on")
            || std::env::var("MPA_PUBLICATION_PREVIEW").as_deref() != Ok("on")
        {
            return Err(ControlError::Invalid("version_evidence_disabled".into()).into());
        }
        if request["action"] == "relation.adoption.status" && request.get("wait_ms").is_some() {
            let mut stop = state.shutdown.clone();
            let control = require_control(&state)?;
            let result = tokio::select! {
                result = control.adoption_status(project, request) => result?,
                _ = wait_for_shutdown(&mut stop) => return Err(ApiError::Unavailable("shutting_down".into())),
            };
            return Ok(Json(with_ok(result)));
        }
    }
    if matches!(
        request["action"].as_str(),
        Some("embedding.preview" | "embedding.rebuild")
    ) {
        if state.mode != "live-unix" || state.bearer_token.is_some() {
            return Err(ControlError::Invalid("work_embedding_local_only".into()).into());
        }
        let result = require_control(&state)?
            .work_embedding_request(&project, request)
            .await?;
        return Ok(Json(with_ok(result)));
    }
    let result = require_control(&state)?
        .work(crate::store::WorkCommand::User { project, request })
        .await?;
    Ok(Json(with_ok(result)))
}
async fn project_work_queue(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let queue = require_control(&state)?.work_queue(&name).await?;
    Ok(Json(json!({"ok":true,"queue":queue})))
}

async fn get_project(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let project = control.get_project(&name).await?;
    let subagents = control.list_subagents(None, Some(&name), None).await?;
    let exec_jobs = control.list_exec_jobs(None, Some(&name), None).await?;
    let git_grants = control.list_git_grants(&name).await?;
    Ok(Json(json!({
        "ok": true,
        "project": project,
        "subagents": subagents,
        "exec_jobs": exec_jobs,
        "git_grants": git_grants,
    })))
}

async fn delete_project(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<ForceQuery>,
    body: Option<Json<ForceBody>>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let force = query.force.unwrap_or(false) || body.and_then(|b| b.0.force).unwrap_or(false);
    let res = control.delete_project(&name, force).await?;
    Ok(Json(with_ok(res)))
}

#[derive(Deserialize)]
struct SetLeaderBody {
    #[serde(alias = "id")]
    agent_id: String,
}

async fn set_project_leader(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
    Json(body): Json<SetLeaderBody>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let project = control.set_leader(&name, &body.agent_id).await?;
    Ok(Json(json!({
        "ok": true,
        "project": project,
    })))
}

async fn pause_project(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let project = control.set_project_status(&name, "paused").await?;
    Ok(Json(json!({
        "ok": true,
        "project": project,
    })))
}

async fn resume_project(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let project = control.set_project_status(&name, "active").await?;
    Ok(Json(json!({
        "ok": true,
        "project": project,
    })))
}

async fn abort_project(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let project = control.set_project_status(&name, "aborted").await?;
    Ok(Json(json!({
        "ok": true,
        "project": project,
    })))
}

async fn git_operation(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
    Json(action): Json<crate::control_plane::GitAction>,
) -> Result<Json<Value>, ApiError> {
    let res = require_control(&state)?
        .git_operation(&name, action)
        .await?;
    Ok(Json(with_ok(res)))
}

#[derive(Deserialize)]
struct ApplyBranchBody {
    branch: String,
}

async fn apply_project_branch(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
    Json(body): Json<ApplyBranchBody>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let res = control.apply_project_branch(&name, &body.branch).await?;
    Ok(Json(with_ok(res)))
}

#[derive(Deserialize)]
struct ProjectMessageBody {
    request_id: Option<String>,
    payload: Value,
}

async fn post_project_message(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
    Json(body): Json<ProjectMessageBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let control = require_control(&state)?;
    let request_id = match body.request_id {
        Some(r) => r,
        None => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let suffix = mint_random_hex(4).map_err(|e| {
                ControlError::Internal(format!("failed to generate request_id: {e}"))
            })?;
            format!("human-{now}-{suffix}")
        }
    };
    let res = control
        .send_human_message(&name, &request_id, body.payload)
        .await?;
    Ok((StatusCode::CREATED, Json(with_ok(res))))
}

#[derive(Deserialize)]
struct QuestionListQuery {
    status: Option<String>,
}

async fn list_project_questions(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<QuestionListQuery>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
    let questions = control.list_questions(&name, status).await?;
    Ok(Json(json!({
        "ok": true,
        "project_name": name,
        "questions": questions,
    })))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum GitOnceInput {
    Flag(bool),
    Spec {
        operation: Option<String>,
        branch: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum GitBranchInput {
    Branch(String),
    Spec {
        operation: Option<String>,
        branch: String,
    },
}

#[derive(Deserialize)]
struct AnswerQuestionBody {
    expected_instance: Option<String>,
    #[serde(alias = "answer_text")]
    answer: String,
    grant_git_once: Option<GitOnceInput>,
    grant_git_branch: Option<GitBranchInput>,
    operation: Option<String>,
}

async fn answer_project_question(
    State(state): State<AdminState>,
    AxumPath((name, qid)): AxumPath<(String, String)>,
    Json(body): Json<AnswerQuestionBody>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let default_op = body
        .operation
        .unwrap_or_else(|| "merge_to_origin".to_owned());
    let grant_git_once = match body.grant_git_once {
        None | Some(GitOnceInput::Flag(false)) => None,
        Some(GitOnceInput::Flag(true)) => Some((default_op.clone(), None)),
        Some(GitOnceInput::Spec { operation, branch }) => {
            Some((operation.unwrap_or_else(|| default_op.clone()), branch))
        }
    };
    let grant_git_branch = match body.grant_git_branch {
        None => None,
        Some(GitBranchInput::Branch(branch)) => Some((default_op, branch)),
        Some(GitBranchInput::Spec { operation, branch }) => {
            Some((operation.unwrap_or(default_op), branch))
        }
    };
    if grant_git_once.is_some() && grant_git_branch.is_some() {
        return Err(ApiError::BadRequest(
            "conflicting_git_grants".into(),
            "cannot specify both grant_git_once and grant_git_branch".into(),
        ));
    }
    let res = control
        .answer_question_at(
            &name,
            &qid,
            &body.answer,
            grant_git_once,
            grant_git_branch,
            body.expected_instance.as_deref(),
        )
        .await?;
    Ok(Json(with_ok(res)))
}

async fn wait_for_shutdown(rx: &mut Option<tokio::sync::watch::Receiver<bool>>) {
    match rx {
        Some(rx) => {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
        None => std::future::pending::<()>().await,
    }
}

async fn project_events_stream(
    State(state): State<AdminState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    ws_upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let control = require_control(&state)?;
    let _ = control.get_project(&name).await?;
    let rx = state
        .events
        .as_ref()
        .map(EventBus::subscribe)
        .unwrap_or_else(|| control.subscribe_events());
    let shutdown_rx = state.shutdown.clone();

    match ws_upgrade {
        Ok(ws) => Ok(ws
            .on_upgrade(move |socket| handle_project_ws(socket, rx, name, shutdown_rx))
            .into_response()),
        Err(rej) => {
            if wants_websocket(&headers) {
                return Ok(rej.into_response());
            }
            let stream = futures_util::stream::unfold(
                (rx, name, shutdown_rx),
                |(mut rx, project_name, mut shutdown_rx)| async move {
                    loop {
                        tokio::select! {
                            _ = wait_for_shutdown(&mut shutdown_rx) => return None,
                            res = rx.recv() => match res {
                                Ok(ev) => {
                                    if ev.project_name != project_name {
                                        continue;
                                    }
                                    let Ok(data) = serde_json::to_string(&ev) else {
                                        continue;
                                    };
                                    let sse_ev = Event::default()
                                        .id(ev.seq.to_string())
                                        .event(ev.kind)
                                        .data(data);
                                    return Some((
                                        Ok::<Event, Infallible>(sse_ev),
                                        (rx, project_name, shutdown_rx),
                                    ));
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => return None,
                            }
                        }
                    }
                },
            );
            Ok(Sse::new(stream)
                .keep_alive(KeepAlive::default())
                .into_response())
        }
    }
}

async fn handle_project_ws(
    mut socket: WebSocket,
    mut rx: broadcast::Receiver<ProjectEvent>,
    project_name: String,
    mut shutdown_rx: Option<tokio::sync::watch::Receiver<bool>>,
) {
    loop {
        tokio::select! {
            _ = wait_for_shutdown(&mut shutdown_rx) => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            ev = rx.recv() => match ev {
                Ok(ev) => {
                    if ev.project_name != project_name {
                        continue;
                    }
                    if let Ok(text) = serde_json::to_string(&ev) {
                        if socket.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(Message::Ping(data))) => {
                    if socket.send(Message::Pong(data)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(_)) => {}
            }
        }
    }
}

async fn list_orchestrator_agents(
    State(state): State<AdminState>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let agents = control.list_agents().await?;
    Ok(Json(json!({
        "ok": true,
        "agents": agents,
    })))
}

#[derive(Deserialize)]
struct SpawnAgentBody {
    id: String,
    name: String,
}

async fn spawn_orchestrator_agent(
    State(state): State<AdminState>,
    Json(body): Json<SpawnAgentBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let control = require_control(&state)?;
    let res = control.spawn_agent(&body.id, &body.name).await?;
    let val = serde_json::to_value(res)
        .map_err(|e| ControlError::Internal(format!("serialize spawn result failed: {e}")))?;
    Ok((StatusCode::CREATED, Json(with_ok(val))))
}

#[derive(Deserialize)]
struct HireAgentBody {
    #[serde(alias = "project")]
    project_name: String,
    harness: String,
    #[serde(default, alias = "leader")]
    is_leader: bool,
    role: Option<String>,
    model: Option<String>,
    sub_model: Option<String>,
}

async fn hire_orchestrator_agent(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<HireAgentBody>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let harness = HarnessKind::parse(&body.harness)
        .map_err(|msg| ApiError::BadRequest("invalid_harness".into(), msg))?;
    let role = body
        .role
        .filter(|r| !r.trim().is_empty())
        .unwrap_or_else(|| {
            if body.is_leader {
                "leader".to_owned()
            } else {
                "peer".to_owned()
            }
        });
    let res = control
        .hire_agent(HireAgentRequest {
            agent_id: id,
            project_name: body.project_name,
            harness,
            is_leader: body.is_leader,
            role,
            model: body.model,
            sub_model: body.sub_model,
        })
        .await?;
    let val = serde_json::to_value(res)
        .map_err(|e| ControlError::Internal(format!("serialize hire result failed: {e}")))?;
    Ok(Json(with_ok(val)))
}

#[derive(Deserialize)]
struct SwitchAgentBody {
    harness: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    sub_model: Option<Option<String>>,
}

async fn switch_orchestrator_agent(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<SwitchAgentBody>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let harness = body
        .harness
        .as_deref()
        .map(HarnessKind::parse)
        .transpose()
        .map_err(|msg| ApiError::BadRequest("invalid_harness".into(), msg))?;
    let model = body.model.map(|opt| opt.filter(|s| !s.trim().is_empty()));
    let sub_model = body
        .sub_model
        .map(|opt| opt.filter(|s| !s.trim().is_empty()));
    let agent = control.switch_agent(&id, harness, model, sub_model).await?;
    Ok(Json(json!({
        "ok": true,
        "agent": agent,
    })))
}

async fn fire_orchestrator_agent(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ForceQuery>,
    body: Option<Json<ForceBody>>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let force = query.force.unwrap_or(false) || body.and_then(|b| b.0.force).unwrap_or(false);
    let res = control.fire_agent(&id, force).await?;
    let val = serde_json::to_value(res)
        .map_err(|e| ControlError::Internal(format!("serialize fire result failed: {e}")))?;
    Ok(Json(with_ok(val)))
}

#[derive(Deserialize, Default)]
struct KillAgentBody {
    confirm_id: Option<String>,
}

async fn kill_orchestrator_agent(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<KillAgentBody>>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let confirm_id = body
        .and_then(|b| b.0.confirm_id)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::BadRequest(
                "confirm_id_required".into(),
                "confirm_id is required to kill an agent".into(),
            )
        })?;
    let res = control.kill_agent(&id, &confirm_id).await?;
    Ok(Json(with_ok(res)))
}

async fn stop_orchestrator_agent(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<StopAgentRequest>,
) -> Result<Json<Value>, ApiError> {
    if state.mode != "live-unix" || state.bearer_token.is_some() {
        return Err(ControlError::Invalid("resident_stop_local_only".into()).into());
    }
    let stopped = require_control(&state)?
        .stop_reviewed_agent(&id, request)
        .await?;
    Ok(Json(json!({
        "ok": true,
        "agent": stopped.id,
        "project": stopped.project_name,
        "status": stopped.lifecycle_status,
    })))
}

async fn restart_orchestrator_agent(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let agent = control.restart_agent(&id).await?;
    Ok(Json(json!({
        "ok": true,
        "agent": agent,
    })))
}

async fn get_orchestrator_agent_status(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let agent = control.get_agent(&id).await?;
    let hooks = control.orchestrator().hooks();
    let host_running = hooks.is_host_running(&id);
    let subagent_running = hooks.is_subagent_host_running(&id);
    let captain_pid = if host_running {
        hooks.captain_host_pid(&id).map(i64::from).or(agent.pid)
    } else {
        agent.pid
    };
    let subagent_pid = if subagent_running {
        hooks
            .subagent_host_pid(&id)
            .map(i64::from)
            .or(agent.subagent_pid)
    } else {
        agent
            .subagent_pid
            .or_else(|| hooks.subagent_host_pid(&id).map(i64::from))
    };
    let turn_active = hooks.captain_turn_active(&id);
    let wakeup_queue_len = hooks.captain_wakeup_queue_len(&id);
    let subagents = control.list_subagents(Some(&id), None, None).await?;
    let exec_jobs = control.list_exec_jobs(Some(&id), None, None).await?;
    Ok(Json(json!({
        "ok": true,
        "agent": agent,
        "host_running": host_running,
        "last_heartbeat_ms": agent.last_heartbeat_ms,
        "captain_pid": captain_pid,
        "subagent_pid": subagent_pid,
        "turn_active": turn_active,
        "wakeup_queue_len": wakeup_queue_len,
        "subagent_host": {
            "pid": subagent_pid,
            "running": subagent_running,
        },
        "subagents": subagents,
        "exec_jobs": exec_jobs,
    })))
}

#[derive(Deserialize)]
struct LogsQuery {
    tail: Option<usize>,
}

async fn get_orchestrator_agent_logs(
    State(state): State<AdminState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let tail = query.tail.unwrap_or(100);
    let lines = control.agent_logs(&id, tail).await?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "lines": lines,
    })))
}

#[derive(Deserialize)]
struct VerifySessionParams {
    nonce: String,
    agent_id: Option<String>,
    #[serde(alias = "project")]
    project_name: Option<String>,
    role: Option<String>,
    harness: Option<String>,
}

async fn verify_orchestrator_session(
    State(state): State<AdminState>,
    Json(body): Json<VerifySessionParams>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let res = control
        .verify_and_consume_nonce_full(
            &body.nonce,
            body.agent_id.as_deref(),
            body.project_name.as_deref(),
            body.role.as_deref(),
            body.harness.as_deref(),
        )
        .await?;
    Ok(Json(with_ok(res)))
}

async fn verify_orchestrator_session_get(
    State(state): State<AdminState>,
    Query(query): Query<VerifySessionParams>,
) -> Result<Json<Value>, ApiError> {
    let control = require_control(&state)?;
    let res = control
        .verify_and_consume_nonce_full(
            &query.nonce,
            query.agent_id.as_deref(),
            query.project_name.as_deref(),
            query.role.as_deref(),
            query.harness.as_deref(),
        )
        .await?;
    Ok(Json(with_ok(res)))
}

async fn agent_gateway(
    State(state): State<AdminState>,
    AxumPath(agent_id): AxumPath<String>,
    headers: HeaderMap,
    ws_upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let control = require_control(&state)?;
    let agent = control.get_agent(&agent_id).await?;
    let host_running = control.orchestrator().hooks().is_host_running(&agent_id);
    let mut shutdown_rx = state.shutdown.clone();

    match ws_upgrade {
        Ok(ws) => Ok(ws
            .on_upgrade(move |mut socket| async move {
                let ready = json!({
                    "ok": true,
                    "event": "gateway_ready",
                    "gateway_status": "reserved",
                    "agent_id": agent.id,
                    "project_name": agent.project_name,
                    "host_running": host_running,
                })
                .to_string();
                if socket.send(Message::Text(ready.into())).await.is_err() {
                    return;
                }
                loop {
                    tokio::select! {
                        _ = wait_for_shutdown(&mut shutdown_rx) => {
                            let _ = socket.send(Message::Close(None)).await;
                            break;
                        }
                        msg = socket.recv() => match msg {
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                            Some(Ok(Message::Ping(data))) => {
                                if socket.send(Message::Pong(data)).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Text(_))) | Some(Ok(Message::Binary(_))) => {
                                let notice = json!({
                                    "ok": false,
                                    "error": "gateway_reserved",
                                    "message": "external single-agent terminal gateway is reserved",
                                })
                                .to_string();
                                if socket.send(Message::Text(notice.into())).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Pong(_))) => {}
                        }
                    }
                }
            })
            .into_response()),
        Err(rej) => {
            if wants_websocket(&headers) {
                return Ok(rej.into_response());
            }
            Ok(Json(json!({
                "ok": true,
                "agent_id": agent.id,
                "gateway_status": "reserved",
                "websocket_supported": true,
                "host_running": host_running,
                "agent": agent,
            }))
            .into_response())
        }
    }
}
