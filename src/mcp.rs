use crate::{failure, MainResult, FRAME};
use agent_channel::orchestrator::exec::{
    estimate_mcp_tools_call_frame_bytes, BashStartRequest, ExecClient, ExecError, ExecManager,
    EXEC_SOCK_FILE, MAX_TIMEOUT_SEC,
};
use agent_channel::orchestrator::ManagedPaths;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{self as async_io, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;

const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_RESPONSE: u64 = 2 * 1024 * 1024;
const TOOL_WAIT: Duration = Duration::from_secs(70);

fn tool(
    name: &str,
    description: &str,
    required: &[&str],
    properties: Value,
    read_only: bool,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type":"object", "required":required, "properties":properties, "additionalProperties":false},
        "annotations": {"readOnlyHint":read_only, "idempotentHint":!read_only, "openWorldHint":false}
    })
}

fn tools() -> Vec<Value> {
    let agent = json!({"type":"string","pattern":"^[1-9][0-9]{0,17}$"});
    let message = json!({"type":"integer","minimum":1});
    let name = json!({"type":"string","minLength":1,"maxLength":128});
    let limit = json!({"type":"integer","minimum":1,"maximum":32});
    let mem_limit = json!({"type":"integer","minimum":1,"maximum":50});
    let wait = json!({"type":"integer","minimum":0,"maximum":60000});
    let meeting = json!({"meeting_id":name});
    let tier = json!({"type":"string","enum":["l1","l2","l3"]});
    let status = json!({"type":"string","enum":["active","superseded","archived"]});
    let tags = json!({"type":"array","items":{"type":"string","minLength":1,"maxLength":64},"maxItems":32});
    let scopes = json!({"type":"array","items":{"type":"string","enum":["skill","l1","l2","l3","kb"]},"minItems":1,"maxItems":5});
    let conv_msg = json!({
        "type":"object",
        "required":["role","content"],
        "properties":{
            "role":{"type":"string","minLength":1,"maxLength":32},
            "content":{"type":"string","minLength":1,"maxLength":16384}
        },
        "additionalProperties":false
    });
    vec![
        tool("whoami", "Get this agent's fixed channel ID.", &[], json!({}), true),
        tool("inbox", "Count this agent's unacknowledged messages.", &[], json!({}), true),
        tool("send", "Durably send to an agent ID or broadcast to all other IDs with *. Reuse the same request_id and content when retrying.", &["to","request_id","payload"],
            json!({"to":{"anyOf":[agent,{"const":"*"}]},"request_id":name,"payload":{},"reply_to":message}), false),
        tool("receive", "Read unacknowledged messages. Optionally wait for an arrival or paginate after an ID. Acknowledge after processing.", &[],
            json!({"wait_ms":wait,"limit":limit,"after_id":{"type":"integer","minimum":0}}), true),
        tool("ack", "Acknowledge messages in this agent's inbox after processing.", &["ids"],
            json!({"ids":{"type":"array","items":message,"minItems":1,"maxItems":32}}), false),
        tool("meeting_create", "Create a meeting with a fixed participant list. Omit participants to include the whole roster.", &["meeting_id"],
            json!({"meeting_id":name,"participants":{"type":"array","items":agent,"minItems":2,"maxItems":1024,"uniqueItems":true}}), false),
        tool("meeting_ready", "Report this agent ready for a meeting.", &["meeting_id"], meeting, false),
        tool("meeting_status", "Read meeting status. Wait with until=exchange for everyone to be ready, or until=complete for all summaries. On timeout inspect phase.", &["meeting_id"],
            json!({"meeting_id":name,"until":{"enum":["exchange","complete"]},"wait_ms":wait}), true),
        tool("meeting_summary", "Publish this agent's summary once everyone is ready. Retry with identical content.", &["meeting_id","payload"],
            json!({"meeting_id":name,"payload":{}}), false),
        tool("meeting_summaries", "Read summaries published by participants. Use next_after_agent_id to get another page.", &["meeting_id"],
            json!({"meeting_id":name,"limit":limit,"after_agent_id":agent}), true),
        tool("memory_add", "Persist a MemOS memory item scoped strictly to this agent ID in tier l1 (trace), l2 (policy), or l3 (world model) with 2-stage smart deduplication.", &["content"],
            json!({
                "tier": tier,
                "title": {"type":"string","maxLength":256},
                "content": {"type":"string","minLength":1,"maxLength":32768},
                "tags": tags,
                "metadata": {"type":"object"},
                "session_id": {"type":"string","maxLength":128},
                "task_id": {"type":"string","maxLength":128},
                "request_id": name,
                "importance": {"type":"number","minimum":0.0,"maximum":1.0},
                "source_ids": {"type":"array","items":message,"maxItems":64},
                "dedup": {"type":"boolean"}
            }), false),
        tool("memory_add_messages", "Ingest a batch of conversation messages into this agent's L1 traces with automatic task boundary detection.", &["messages"],
            json!({
                "session_id": {"type":"string","minLength":1,"maxLength":128},
                "task_id": {"type":"string","minLength":1,"maxLength":128},
                "messages": {"type":"array","items":conv_msg,"minItems":1,"maxItems":64},
                "tags": tags,
                "new_task": {"type":"boolean"}
            }), false),
        tool("memory_search", "Hybrid FTS5 + vector RRF + MMR diversity search across this agent's isolated skills/l1/l2/l3 memories and/or the shared knowledge base (kb).", &["query"],
            json!({
                "query": {"type":"string","minLength":1,"maxLength":1024},
                "scopes": scopes,
                "tags": tags,
                "limit": mem_limit
            }), true),
        tool("memory_list", "List this agent's persistent memories filtered by tier (l1/l2/l3) and status.", &[],
            json!({
                "tier": tier,
                "status": status,
                "query": {"type":"string","maxLength":256},
                "limit": mem_limit,
                "offset": {"type":"integer","minimum":0}
            }), true),
        tool("memory_get", "Get full detail, provenance links, and feedback history for one of this agent's memories.", &["id"],
            json!({"id": message}), true),
        tool("memory_feedback", "Apply MemOS feedback (reinforce, correct, or deprecate) to one of this agent's memories.", &["id","kind"],
            json!({
                "id": message,
                "kind": {"type":"string","enum":["reinforce","correct","deprecate"]},
                "comment": {"type":"string","maxLength":2048},
                "updated_content": {"type":"string","maxLength":32768},
                "use_llm": {"type":"boolean"}
            }), false),
        tool("memory_delete", "Delete a persistent memory owned by this agent ID.", &["id"],
            json!({"id": message}), false),
        tool("memory_consolidate", "Trigger MemOS tiered consolidation (l1_to_l2, l2_to_l3, or all) for this agent ID using the configured LLM API or local digest mode.", &[],
            json!({
                "direction": {"type":"string","enum":["l1_to_l2","l2_to_l3","all"]},
                "mode": {"type":"string","enum":["auto","llm","local"]},
                "max_items": {"type":"integer","minimum":1,"maximum":200}
            }), false),
        tool("task_list", "List conversation tasks tracked for this agent ID.", &[],
            json!({
                "limit": mem_limit,
                "offset": {"type":"integer","minimum":0}
            }), true),
        tool("task_summarize", "Compile a structured task summary (goal, key steps, outcome, artifacts) from a task's L1 traces and optionally promote to L2 policy.", &["task_id"],
            json!({
                "task_id": name,
                "mode": {"type":"string","enum":["auto","llm","local"]},
                "promote_to_l2": {"type":"boolean"},
                "mark_completed": {"type":"boolean"}
            }), false),
        tool("skill_crystallize", "Crystallize validated L2/L3 memories into reusable procedural Skills saved in this agent's isolated DB and skills/*.md directory.", &[],
            json!({
                "mode": {"type":"string","enum":["auto","llm","local"]},
                "max_sources": {"type":"integer","minimum":1,"maximum":100}
            }), false),
        tool("skill_list", "List crystallized procedural Skills owned by this agent ID.", &[],
            json!({
                "limit": mem_limit,
                "offset": {"type":"integer","minimum":0}
            }), true),
        tool("skill_get", "Get full detail and procedure steps for a crystallized Skill owned by this agent ID.", &["slug"],
            json!({"slug": name}), true),
        tool("skill_delete", "Delete a crystallized Skill owned by this agent ID.", &["slug"],
            json!({"slug": name}), false),
        tool("kb_upsert", "Add or update a document in the shared knowledge base accessible by all agents.", &["title","content"],
            json!({
                "doc_id": name,
                "title": {"type":"string","minLength":1,"maxLength":256},
                "source": {"type":"string","maxLength":512},
                "content": {"type":"string","minLength":1,"maxLength":49152},
                "tags": tags,
                "metadata": {"type":"object"}
            }), false),
        tool("kb_search", "Hybrid FTS5 + vector search over the shared knowledge base.", &["query"],
            json!({
                "query": {"type":"string","minLength":1,"maxLength":1024},
                "tags": tags,
                "limit": mem_limit
            }), true),
        tool("kb_list", "List documents in the shared knowledge base.", &[],
            json!({
                "tag": {"type":"string","maxLength":64},
                "query": {"type":"string","maxLength":256},
                "limit": mem_limit,
                "offset": {"type":"integer","minimum":0}
            }), true),
        tool("kb_get", "Read a full document and its chunks from the shared knowledge base.", &["doc_id"],
            json!({"doc_id": name}), true),
        tool("kb_delete", "Delete a document from the shared knowledge base.", &["doc_id"],
            json!({"doc_id": name}), false),
        tool("project_info", "Get the current managed project, role, workspace, and leader metadata for this agent.", &[],
            json!({}), true),
        tool("project_peers", "List peer AI members in this agent's current managed project (excluding human ID 0).", &[],
            json!({}), true),
        tool("ask_human", "Send a structured question or approval request to the human user (ID 0). Only the project Leader may call this.", &["prompt"],
            json!({
                "prompt": {"type":"string","minLength":1,"maxLength":16384},
                "kind": {"type":"string","enum":["clarification","decision","git_merge","git_push","alert"]},
                "options": {"type":"array","maxItems":32},
                "metadata": {"type":"object"},
                "question_id": name,
                "request_id": name
            }), false),
        tool("question_status", "Inspect the status and answer of a specific human question or list questions for this project.", &[],
            json!({
                "question_id": name,
                "status": {"type":"string","enum":["pending","answered","cancelled","all"]}
            }), true),
        tool("mpa_git_status", "Inspect git branch, dirty state, hub.git ahead/behind counts, and active merge grants for this agent's workspace.", &[],
            json!({}), true),
        tool("mpa_git_sync", "Fetch, push, or merge branches with the project's local bare hub.git repository.", &["action"],
            json!({
                "action": {"type":"string","enum":["fetch","push","merge"]},
                "branch": {"type":"string","minLength":1,"maxLength":256},
                "target_branch": {"type":"string","minLength":1,"maxLength":256}
            }), false),
        tool("mpa_git_request_merge", "Request human approval to merge a hub.git branch back into the original project repository. Only the project Leader may call this.", &["summary"],
            json!({
                "summary": {"type":"string","minLength":1,"maxLength":16384},
                "branch": {"type":"string","minLength":1,"maxLength":256},
                "blocking": {"type":"boolean"},
                "request_id": name,
                "question_id": name
            }), false),
        tool("subagent_spawn", "Spawn an isolated asynchronous subagent (reader, reviewer, or worker; max 8 active per Captain).", &["role","prompt"],
            json!({
                "role": {"type":"string","enum":["reader","reviewer","worker"]},
                "prompt": {"type":"string","minLength":1,"maxLength":32768},
                "model": {"type":"string","minLength":1,"maxLength":128}
            }), false),
        tool("subagent_status", "Check status for a specific subagent or list all subagents owned by this Captain.", &[],
            json!({
                "subagent_id": name,
                "status": {"type":"string","enum":["queued","running","completed","failed","cancelled"]}
            }), true),
        tool("subagent_output", "Read the output summary and error state of a subagent owned by this Captain.", &["subagent_id"],
            json!({"subagent_id": name}), true),
        tool("subagent_cancel", "Cancel a queued or running subagent owned by this Captain.", &["subagent_id"],
            json!({"subagent_id": name}), false),
        tool("repo_git_status", "Read-only git status scoped to this agent's managed workspace.", &[],
            json!({"path":{"type":"string","minLength":1,"maxLength":4096}}), true),
        tool("repo_git_log", "Read-only git commit metadata log scoped to this agent's managed workspace.", &[],
            json!({
                "limit": {"type":"integer","minimum":1,"maximum":50},
                "branch": {"type":"string","minLength":1,"maxLength":256},
                "path": {"type":"string","minLength":1,"maxLength":4096}
            }), true),
        tool("repo_tree", "Read-only directory tree metadata scoped to this agent's managed workspace (does not follow symlinks or read file contents).", &[],
            json!({
                "path": {"type":"string","minLength":1,"maxLength":4096},
                "max_depth": {"type":"integer","minimum":1,"maximum":8},
                "max_entries": {"type":"integer","minimum":1,"maximum":500}
            }), true),
    ]
}

fn exec_tools() -> Vec<Value> {
    let job_id = json!({"type":"string","minLength":1,"maxLength":128});
    vec![
        tool(
            "bash_start",
            "Start an asynchronous bash command in an isolated process group.",
            &["command"],
            json!({
                "command": {"type":"string","minLength":1,"maxLength":32768},
                "cwd": {"type":"string","minLength":1,"maxLength":4096},
                "timeout_sec": {"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_SEC}
            }),
            false,
        ),
        tool(
            "bash_status",
            "Check status, exit code, PGID, and output heartbeat timestamp of an async bash job.",
            &["job_id"],
            json!({"job_id": job_id}),
            true,
        ),
        tool(
            "bash_output",
            "Read incremental UTF-8 output chunks from an async bash job by byte offset and limit.",
            &["job_id"],
            json!({
                "job_id": job_id,
                "offset": {"type":"integer","minimum":0},
                "limit": {"type":"integer","minimum":1}
            }),
            true,
        ),
        tool(
            "bash_kill",
            "Terminate an async bash job and its entire process group.",
            &["job_id"],
            json!({"job_id": job_id}),
            false,
        ),
    ]
}

struct Client {
    socket: PathBuf,
    agent: Option<String>,
    token: Option<String>,
}

impl Client {
    async fn call(&self, operation: &str, mut arguments: Value) -> Value {
        let (Some(agent), Some(token)) = (&self.agent, &self.token) else {
            return failure("missing_agent_channel_credentials");
        };
        arguments["op"] = operation.into();
        arguments["agent_id"] = agent.as_str().into();
        arguments["token"] = token.as_str().into();
        let mut bytes = arguments.to_string().into_bytes();
        bytes.push(b'\n');
        if bytes.len() > FRAME {
            return failure("frame_too_large");
        }
        match tokio::time::timeout(TOOL_WAIT, self.exchange(&bytes)).await {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => failure("channel_unavailable"),
            Err(_) => failure("channel_timeout"),
        }
    }

    async fn exchange(&self, bytes: &[u8]) -> io::Result<Value> {
        let mut stream = UnixStream::connect(&self.socket).await?;
        stream.write_all(bytes).await?;
        let mut response = Vec::new();
        BufReader::new(stream)
            .take(MAX_RESPONSE)
            .read_until(b'\n', &mut response)
            .await?;
        if !response.ends_with(b"\n") {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete channel response",
            ));
        }
        Ok(serde_json::from_slice(&response)?)
    }
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

type Output = Arc<Mutex<tokio::io::Stdout>>;

async fn reply(output: &Output, value: Value) -> io::Result<()> {
    let mut bytes = value.to_string().into_bytes();
    bytes.push(b'\n');
    let mut out = output.lock().await;
    out.write_all(&bytes).await?;
    out.flush().await
}

#[derive(Clone)]
enum McpBackend {
    Channel(Arc<Client>),
    Exec(Arc<ExecClient>),
}

impl McpBackend {
    async fn call(&self, name: &str, args: Value) -> Value {
        match self {
            Self::Channel(client) => client.call(name, args).await,
            Self::Exec(exec_client) => exec_call(exec_client, name, args).await,
        }
    }
}

fn exec_error(err: ExecError) -> Value {
    json!({
        "ok": false,
        "error": err.code(),
        "message": err.to_string(),
    })
}

fn exec_ok<T: serde::Serialize>(res: T) -> Value {
    match serde_json::to_value(res) {
        Ok(mut val) => {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("ok".into(), json!(true));
            }
            val
        }
        Err(e) => exec_error(ExecError::Internal(format!("serialization error: {e}"))),
    }
}

fn parse_exec_job_id(args: &Value) -> Result<&str, Value> {
    let Some(id) = args.get("job_id").and_then(Value::as_str) else {
        return Err(exec_error(ExecError::Invalid(
            "job_id must be a non-empty string".into(),
        )));
    };
    if id.is_empty() || id.len() > 128 || id.contains('\0') {
        return Err(exec_error(ExecError::Invalid(
            "job_id must be 1..=128 characters without NUL".into(),
        )));
    }
    Ok(id)
}

async fn exec_call(exec_client: &ExecClient, name: &str, args: Value) -> Value {
    match name {
        "bash_start" => {
            let Some(command) = args.get("command").and_then(Value::as_str) else {
                return exec_error(ExecError::Invalid(
                    "command must be a non-empty string".into(),
                ));
            };
            if command.trim().is_empty() || command.len() > 32 * 1024 || command.contains('\0') {
                return exec_error(ExecError::Invalid(
                    "command must be 1..=32768 non-whitespace characters without NUL".into(),
                ));
            }
            let cwd = match args.get("cwd") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.is_empty() && s.len() <= 4096 && !s.contains('\0') => {
                    Some(PathBuf::from(s))
                }
                Some(_) => {
                    return exec_error(ExecError::Invalid("cwd must be a valid path string".into()))
                }
            };
            let timeout_sec = match args.get("timeout_sec") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let Some(n) = v.as_u64() else {
                        return exec_error(ExecError::Invalid(
                            "timeout_sec must be a positive integer".into(),
                        ));
                    };
                    if n == 0 || n > MAX_TIMEOUT_SEC {
                        return exec_error(ExecError::Invalid(format!(
                            "timeout_sec must be between 1 and {MAX_TIMEOUT_SEC}"
                        )));
                    }
                    Some(n)
                }
            };
            let owner_agent_id = std::env::var("MPA_EXEC_OWNER_AGENT_ID")
                .ok()
                .filter(|v| !v.is_empty());
            let subagent_id = std::env::var("MPA_EXEC_SUBAGENT_ID")
                .ok()
                .filter(|v| !v.is_empty());
            let project_name = std::env::var("MPA_EXEC_PROJECT_NAME")
                .ok()
                .filter(|v| !v.is_empty());

            match exec_client
                .bash_start(BashStartRequest {
                    command: command.to_owned(),
                    cwd,
                    timeout_sec,
                    owner_agent_id,
                    subagent_id,
                    project_name,
                    session_id: None,
                })
                .await
            {
                Ok(res) => exec_ok(res),
                Err(err) => exec_error(err),
            }
        }
        "bash_status" => {
            let job_id = match parse_exec_job_id(&args) {
                Ok(id) => id,
                Err(err) => return err,
            };
            match exec_client.bash_status(job_id).await {
                Ok(res) => exec_ok(res),
                Err(err) => exec_error(err),
            }
        }
        "bash_output" => {
            let job_id = match parse_exec_job_id(&args) {
                Ok(id) => id,
                Err(err) => return err,
            };
            let offset = match args.get("offset") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let Some(n) = v.as_u64() else {
                        return exec_error(ExecError::Invalid(
                            "offset must be a non-negative integer".into(),
                        ));
                    };
                    Some(n)
                }
            };
            let mut req_limit = match args.get("limit") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let Some(n) = v.as_u64() else {
                        return exec_error(ExecError::Invalid(
                            "limit must be a positive integer".into(),
                        ));
                    };
                    if n == 0 {
                        return exec_error(ExecError::Invalid("limit must be at least 1".into()));
                    }
                    Some(usize::try_from(n).unwrap_or(usize::MAX))
                }
            };
            let mut frame_shrunk = false;
            let budget = (MAX_RESPONSE as usize).saturating_sub(4096);
            loop {
                let res = match exec_client.bash_output(job_id, offset, req_limit).await {
                    Ok(r) => r,
                    Err(err) => return exec_error(err),
                };
                let mut val = match serde_json::to_value(&res) {
                    Ok(v) => v,
                    Err(e) => {
                        return exec_error(ExecError::Internal(format!("serialization error: {e}")))
                    }
                };
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                    obj.insert("output".into(), Value::String(res.data.clone()));
                    if frame_shrunk {
                        obj.insert("truncated".into(), json!(true));
                    }
                }
                let frame_bytes = estimate_mcp_tools_call_frame_bytes(&val);
                if frame_bytes <= budget || res.data.is_empty() {
                    return val;
                }
                let prev_limit = req_limit.unwrap_or(usize::MAX);
                if prev_limit <= 1 {
                    return val;
                }
                frame_shrunk = true;
                let cur_bytes = res.data.len();
                let proportional =
                    cur_bytes.saturating_mul(budget.saturating_sub(1024)) / frame_bytes.max(1);
                let next_limit = proportional
                    .min(cur_bytes.saturating_sub(1))
                    .min(prev_limit.saturating_sub(1))
                    .max(1);
                req_limit = Some(next_limit);
            }
        }
        "bash_kill" => {
            let job_id = match parse_exec_job_id(&args) {
                Ok(id) => id,
                Err(err) => return err,
            };
            match exec_client.bash_kill(job_id).await {
                Ok(res) => exec_ok(res),
                Err(err) => exec_error(err),
            }
        }
        _ => exec_error(ExecError::Invalid(format!("unknown exec tool '{name}'"))),
    }
}

async fn resolve_exec_client(state_dir: &Path) -> MainResult<Arc<ExecClient>> {
    if let Some(explicit) = std::env::var_os("MPA_EXEC_SOCKET").filter(|v| !v.is_empty()) {
        let client = ExecClient::connect_unix(PathBuf::from(explicit)).await?;
        return Ok(Arc::new(client));
    }
    let candidates = [
        state_dir.join(EXEC_SOCK_FILE),
        ManagedPaths::resolve(state_dir, None)
            .data_root
            .join(EXEC_SOCK_FILE),
    ];
    for candidate in candidates {
        if candidate.exists() {
            if let Ok(client) = ExecClient::connect_unix(&candidate).await {
                return Ok(Arc::new(client));
            }
        }
    }
    Ok(Arc::new(ExecClient::in_process(Arc::new(
        ExecManager::new(),
    ))))
}

pub async fn serve(directory: &Path) -> MainResult<()> {
    let (agent, token) = credentials()?;
    let client = Arc::new(Client {
        socket: directory.join("channel.sock"),
        agent,
        token,
    });
    serve_rpc_stdio("agent-channel", tools(), McpBackend::Channel(client)).await
}

pub async fn serve_exec(state_dir: &Path) -> MainResult<()> {
    let exec_client = resolve_exec_client(state_dir).await?;
    let res = serve_rpc_stdio(
        "agent-channel-exec",
        exec_tools(),
        McpBackend::Exec(exec_client.clone()),
    )
    .await;
    let _ = exec_client.shutdown_session().await;
    res
}

async fn serve_rpc_stdio(
    server_name: &str,
    tools: Vec<Value>,
    backend: McpBackend,
) -> MainResult<()> {
    let output = Arc::new(Mutex::new(async_io::stdout()));
    let mut input = BufReader::new(async_io::stdin());
    let mut frame = Vec::new();
    let mut tasks = JoinSet::new();
    let slots = Arc::new(Semaphore::new(32));
    let mut initialized = false;
    loop {
        while let Some(result) = tasks.try_join_next() {
            result??;
        }
        frame.clear();
        let size = (&mut input)
            .take((FRAME + 1) as u64)
            .read_until(b'\n', &mut frame)
            .await?;
        if size == 0 {
            break;
        }
        if size > FRAME {
            reply(&output, rpc_error(Value::Null, -32600, "Request too large")).await?;
            break;
        }
        let Ok(request) = serde_json::from_slice::<Value>(&frame) else {
            reply(&output, rpc_error(Value::Null, -32700, "Parse error")).await?;
            continue;
        };
        let id = request["id"].clone();
        if request["jsonrpc"] != "2.0" || !request["method"].is_string() {
            reply(&output, rpc_error(id, -32600, "Invalid request")).await?;
            continue;
        }
        if request.get("id").is_none() {
            continue;
        }
        let params = &request["params"];
        let response = match request["method"].as_str().unwrap() {
            "initialize" => {
                let Some(version) = params["protocolVersion"].as_str() else {
                    reply(
                        &output,
                        rpc_error(id, -32602, "protocolVersion is required"),
                    )
                    .await?;
                    continue;
                };
                let version = if VERSIONS.contains(&version) {
                    version
                } else {
                    VERSIONS[0]
                };
                initialized = true;
                rpc_result(
                    id,
                    json!({"protocolVersion":version, "capabilities":{"tools":{}},
                    "serverInfo":{"name":server_name,"version":env!("CARGO_PKG_VERSION")}}),
                )
            }
            "ping" => rpc_result(id, json!({})),
            _ if !initialized => rpc_error(id, -32002, "Server not initialized"),
            "tools/list" => rpc_result(id, json!({"tools":tools})),
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                let args = match params.get("arguments") {
                    None | Some(Value::Null) => json!({}),
                    Some(value) => value.clone(),
                };
                let definition = tools.iter().find(|tool| tool["name"] == name);
                if let Some((definition, args)) = definition.zip(args.as_object()) {
                    if !args
                        .keys()
                        .all(|key| definition["inputSchema"]["properties"].get(key).is_some())
                    {
                        reply(&output, rpc_error(id, -32602, "Unexpected tool argument")).await?;
                        continue;
                    }
                } else {
                    reply(
                        &output,
                        rpc_error(id, -32602, "Unknown tool or invalid arguments"),
                    )
                    .await?;
                    continue;
                }
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    reply(
                        &output,
                        rpc_error(id, -32000, "Too many in-flight tool calls"),
                    )
                    .await?;
                    continue;
                };
                let (name, backend, output) = (name.to_owned(), backend.clone(), output.clone());
                tasks.spawn(async move {
                    let _permit = permit;
                    let result = backend.call(&name, args).await;
                    let response = rpc_result(
                        id,
                        json!({
                            "isError":result["ok"] != true,
                            "content":[{"type":"text","text":result.to_string()}],
                            "structuredContent":result,
                        }),
                    );
                    reply(&output, response).await
                });
                continue;
            }
            _ => rpc_error(id, -32601, "Method not found"),
        };
        reply(&output, response).await?;
    }
    while let Some(result) = tasks.join_next().await {
        result??;
    }
    Ok(())
}

fn credentials() -> MainResult<(Option<String>, Option<String>)> {
    let agent = std::env::var("AGENT_CHANNEL_ID")
        .ok()
        .filter(|value| !value.is_empty());
    let token = std::env::var("AGENT_CHANNEL_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    if agent.is_some() && token.is_some() {
        return Ok((agent, token));
    }
    let Some(path) =
        std::env::var_os("AGENT_CHANNEL_CREDENTIALS_FILE").filter(|path| !path.is_empty())
    else {
        return Ok((agent, token));
    };
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(
            "credential file must be a private regular file owned by the current user".into(),
        );
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err("credential file exceeds 4 KiB".into());
    }
    let value: Value = serde_json::from_slice(&bytes)?;
    let agent = value["agent_id"]
        .as_str()
        .ok_or("credential file is missing agent_id")?;
    let token = value["token"]
        .as_str()
        .ok_or("credential file is missing token")?;
    Ok((Some(agent.into()), Some(token.into())))
}
