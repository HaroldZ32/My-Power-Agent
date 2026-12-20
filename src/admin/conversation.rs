use super::*;
use futures_util::StreamExt;
use std::collections::VecDeque;
use std::time::Duration;

pub(super) async fn request(
    State(state): State<AdminState>,
    device: Option<axum::Extension<Device>>,
    Json(input): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let token = device.map(|axum::Extension(Device(d))| d);
    let local = state.mode == "live-unix" && state.bearer_token.is_none() && token.is_none();
    if !local
        && (matches!(
            input["action"].as_str(),
            Some("preview" | "progress" | "private")
        ) || input["action"] == "send" && input.get("review_id").is_some())
    {
        return Err(ControlError::Invalid("action_cards_local_only".into()).into());
    }
    let mut reply = require_control(&state)?
        .conversation_request(input, token)
        .await?;
    if !local {
        if let Some(caps) = reply.get_mut("capabilities").and_then(Value::as_array_mut) {
            caps.retain(|v| v != "secretary.cards.v1");
        }
    }
    Ok(Json(with_ok(reply)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StreamParams {
    project: Option<String>,
    after: Option<u64>,
    meeting_updates: Option<bool>,
}

struct ConversationStream {
    cp: ControlPlaneHandle,
    rx: broadcast::Receiver<ProjectEvent>,
    shutdown: Option<tokio::sync::watch::Receiver<bool>>,
    device: Option<String>,
    project: Option<String>,
    uid: Option<String>,
    expires: Option<i64>,
    cursor: u64,
    pending: VecDeque<Value>,
    reload: bool,
    meeting_updates: bool,
}

impl ConversationStream {
    async fn refill(&mut self) -> Result<(), ControlError> {
        let page = self
            .cp
            .conversation_request(
                json!({"action":"messages","project":self.project,
            "after":self.cursor}),
                self.device.clone(),
            )
            .await?;
        self.reload = page["more"] == true;
        self.pending
            .extend(page["messages"].as_array().into_iter().flatten().cloned());
        Ok(())
    }

    async fn valid(&self) -> bool {
        if self.device.is_none() && self.project.is_none() {
            return true;
        }
        let query = json!({"action":"capabilities","project":self.project});
        self.cp
            .conversation_store(query, self.device.as_deref())
            .await
            .is_ok_and(|c| c["instance"].as_str() == self.uid.as_deref())
    }

    // This is an invalidation only. It carries no meeting material or
    // message id, and the receiver re-reads the authorized projection.
    async fn invalidate(&mut self) -> Option<Event> {
        if !self.valid().await {
            return None;
        }
        let e = ProjectEvent {
            seq: self.cursor,
            timestamp_ms: crate::orchestrator::now_ms(),
            project_name: self.project.clone()?,
            agent_id: None,
            kind: "meeting_update".into(),
            payload: json!({}),
        };
        Some(
            Event::default()
                .event("meeting_update")
                .data(serde_json::to_string(&e).ok()?),
        )
    }
    async fn next(&mut self) -> Option<Event> {
        loop {
            if self.shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
                return None;
            }
            if let Some(v) = self.pending.pop_front() {
                // Revalidate even when the client paused mid-page.
                if !self.valid().await {
                    return None;
                }
                self.cursor = v["message_id"].as_u64()?;
                let ev = ProjectEvent {
                    seq: self.cursor,
                    timestamp_ms: v["created_ms"].as_i64()?,
                    project_name: v["project"].as_str().unwrap_or_default().into(),
                    agent_id: None,
                    kind: v["kind"].as_str()?.into(),
                    payload: v,
                };
                return Some(
                    Event::default()
                        .id(self.cursor.to_string())
                        .event(&ev.kind)
                        .data(serde_json::to_string(&ev).ok()?),
                );
            }
            if self.reload {
                self.refill().await.ok()?;
                continue;
            }
            let expires = self.expires;
            let expiry = async move {
                if let Some(ms) = expires {
                    let duration = ms.saturating_sub(crate::orchestrator::now_ms()).max(0);
                    tokio::time::sleep(Duration::from_millis(duration as u64)).await
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                _=wait_for_shutdown(&mut self.shutdown)=>return None,
                _=expiry=>return None,
                event=self.rx.recv()=>match event{
                    Ok(mut e) if e.kind=="conversation_delta"=>{
                        if self.project.is_some() && e.payload["instance"].as_str()!=self.uid.as_deref(){continue;}
                        let valid=self.cp.conversation_store(json!({"action":"stream_delta",
                            "operation_id":e.payload["operation_id"],"project":self.project}),self.device.as_deref()).await.ok()?;
                        if valid["visible"]!=true{continue;}
                        // Deltas are transient. Only a committed message advances the SSE id.
                        e.seq=self.cursor;
                        e.kind="delta".into();
                        e.project_name=e.payload["project"].as_str().unwrap_or_default().into();
                        return Some(Event::default().event("delta").data(serde_json::to_string(&e).ok()?));
                    }
                    Ok(e) if matches!(e.kind.as_str(),"conversation_devices_changed"|"project_deleted")=>{
                        if !self.valid().await{return None;}
                    }
                    Ok(e) if matches!(e.kind.as_str(),"secretary_changed"|"secretary_notifications")=>self.reload=true,
                    Ok(e) if e.kind=="work_changed" && self.project.as_ref().is_none_or(|p|p==&e.project_name)=>{
                        self.reload=true;
                        if self.meeting_updates{return self.invalidate().await}
                    }
                    Ok(_)=>{},
                    Err(broadcast::error::RecvError::Lagged(_))=>{
                        if self.meeting_updates{self.reload=true;return self.invalidate().await}
                        if !self.valid().await{return None;}
                        self.reload=true;
                    }
                    Err(broadcast::error::RecvError::Closed)=>return None,
                }
            }
        }
    }
}

pub(super) async fn events(
    State(state): State<AdminState>,
    device: Option<axum::Extension<Device>>,
    Query(params): Query<StreamParams>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let cp = require_control(&state)?.clone();
    let token = device.map(|axum::Extension(Device(d))| d);
    let cursor = match headers.get("last-event-id") {
        Some(h) => h
            .to_str()
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| ControlError::Invalid("invalid_cursor".into()))?,
        None => params.after.unwrap_or(0),
    };
    // Subscribe before reading history. Buffered events only wake the reader,
    // the mailbox sequence determines order across restarts and reconnects.
    let rx = cp.subscribe_events();
    let caps = cp
        .conversation_store(
            json!({"action":"capabilities","project":params.project}),
            token.as_deref(),
        )
        .await?;
    let meeting_updates = params.meeting_updates.unwrap_or_default();
    if meeting_updates
        && !caps["capabilities"]
            .as_array()
            .is_some_and(|v| v.iter().any(|name| name == "meetings.events.v1"))
    {
        return Err(ControlError::Invalid("conversation_action_denied".into()).into());
    }
    let mut state = ConversationStream {
        meeting_updates,
        cp,
        rx,
        device: token,
        project: params.project,
        uid: caps["instance"].as_str().map(str::to_owned),
        shutdown: state.shutdown,
        expires: caps["expires_ms"].as_i64(),
        cursor,
        pending: VecDeque::new(),
        reload: false,
    };
    state.refill().await?;
    let stream = futures_util::stream::unfold(state, |mut s| async move {
        s.next().await.map(|ev| (Ok::<_, Infallible>(ev), s))
    });
    // Some browsers wait for the first chunk before exposing the response.
    // A comment opens an idle stream without changing the client's cursor.
    let hello = futures_util::stream::once(async { Ok(Event::default().comment("connected")) });
    Ok(Sse::new(hello.chain(stream))
        .keep_alive(KeepAlive::default())
        .into_response())
}
