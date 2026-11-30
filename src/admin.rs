use crate::control_plane::{ControlPlaneHandle, EventBus};
use crate::memory::config::{ensure_private_dir, ConfigUpdateRequest};
use crate::memory::service::{
    ConfigTestRequest, ConversationMessage, MemoryService, SearchRequest,
};
use crate::memory::store::{
    FeedbackKind, MemoryError, MemoryStatus, MemoryTier, UpdateMemoryInput, UpsertKbDocument,
};
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::net::{TcpListener, UnixListener};
use tower_http::cors::{Any, CorsLayer};

pub const ADMIN_SOCK_FILE: &str = "admin.sock";
pub const ADMIN_TOKEN_FILE: &str = "admin.token";

#[derive(Clone)]
pub struct AdminState {
    pub memory: MemoryService,
    pub mode: String,
    pub bearer_token: Option<Arc<String>>,
    pub control: Option<ControlPlaneHandle>,
    pub events: Option<EventBus>,
}

struct ApiError(MemoryError);

impl From<MemoryError> for ApiError {
    fn from(value: MemoryError) -> Self {
        Self(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            MemoryError::Invalid(_) => StatusCode::BAD_REQUEST,
            MemoryError::NotFound(_) => StatusCode::NOT_FOUND,
            MemoryError::Conflict(_) => StatusCode::CONFLICT,
            MemoryError::Config(_) => StatusCode::PRECONDITION_FAILED,
            MemoryError::External(_) => StatusCode::BAD_GATEWAY,
            MemoryError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = json!({
            "ok": false,
            "error": self.0.code(),
            "message": self.0.to_string(),
        });
        (status, Json(body)).into_response()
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

async fn bearer_auth(State(state): State<AdminState>, req: Request, next: Next) -> Response {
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
    let state = AdminState {
        memory,
        mode: mode.into(),
        bearer_token: bearer_token.map(Arc::new),
        control,
        events,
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
        .route("/api/v1/config", get(get_config).put(put_config))
        .route("/api/v1/config/test", post(test_config))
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
        .route("/api/v1/agents/{agent_id}/tasks", get(list_agent_tasks))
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
            "/api/v1/kb/documents",
            get(list_kb_documents).post(upsert_kb_document),
        )
        .route(
            "/api/v1/kb/documents/{doc_id}",
            get(get_kb_document).delete(delete_kb_document),
        )
        .route("/api/v1/search", post(search_all))
        .layer(middleware::from_fn_with_state(state.clone(), bearer_auth))
        .layer(cors)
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
    let app = build_router_with_control(memory, "live-unix", None, control, events);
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
    let app = build_router_with_control(memory, mode, Some(bearer_token), control, events);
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

async fn health(State(state): State<AdminState>) -> Json<Value> {
    let cfg = state.memory.get_config().await;
    let mem_dir = state.memory.resolved_memory_dir().await;
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": "v1",
        "mode": state.mode,
        "state_dir": state.memory.state_dir().display().to_string(),
        "memory_data_dir": mem_dir.display().to_string(),
        "llm_enabled": cfg.llm.enabled,
        "llm_provider": cfg.llm.provider,
        "llm_model": cfg.llm.model,
        "embedding_enabled": cfg.embedding.enabled,
        "embedding_model": cfg.embedding.model,
    }))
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

async fn test_config(
    State(state): State<AdminState>,
    Json(req): Json<ConfigTestRequest>,
) -> Result<Json<Value>, ApiError> {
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
