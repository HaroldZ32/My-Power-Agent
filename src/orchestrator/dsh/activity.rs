//! A transient observation of ACP generation. The work window owns all
//! deadlines. Generation never records a checkpoint or renews a lease.
use super::*;
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct ModelActivity(StdRwLock<HashMap<String, (String, Instant)>>);

pub(super) fn model_chunk(frame: &Value) -> bool {
    let update = &frame["params"]["update"];
    frame["method"] == "session/update"
        && frame.get("id").is_none()
        && frame.get("result").is_none()
        && frame.get("error").is_none()
        && frame["params"].get("error").is_none()
        && update.get("error").is_none()
        && update.get("role").is_none_or(|role| role == "assistant")
        && update["content"].get("error").is_none()
        && matches!(
            update["sessionUpdate"].as_str(),
            Some("agent_message_chunk" | "agent_thought_chunk")
        )
        && update["content"]["type"] == "text"
        && update["content"]["text"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
}

impl ModelActivity {
    pub(super) fn observe(
        &self,
        sid: &str,
        external: &str,
        role: HostRole,
        state: &DshSessionState,
        pending: bool,
    ) {
        let request = state.permissions.request.as_str();
        if !pending
            || request.is_empty()
            || state.meta.session_id != sid
            || !state.active_for(external, role)
        {
            return;
        }
        let mut active = self.0.write().unwrap();
        if let Some((_, at)) = active
            .get_mut(sid)
            .filter(|(key, _)| key.as_str() == request)
        {
            *at = Instant::now();
        } else {
            active.insert(sid.to_owned(), (request.to_owned(), Instant::now()));
        }
    }

    pub(super) fn last(&self, sid: &str) -> Option<Instant> {
        self.0.read().ok()?.get(sid).map(|(_, at)| *at)
    }

    pub(super) fn reset(&self, sid: &str) {
        self.0.write().unwrap().remove(sid);
    }

    pub(super) fn finish(&self, request: &str) {
        self.0
            .write()
            .unwrap()
            .retain(|_, (key, _)| key.as_str() != request);
    }

    pub(super) fn clear(&self) {
        self.0.write().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsh_model_activity_requires_real_acp_generation() {
        let mut frame = json!({"method":"session/update","params":{"sessionId":"outer","update":{
            "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}}}});
        for kind in ["agent_message_chunk", "agent_thought_chunk"] {
            frame["params"]["update"]["sessionUpdate"] = json!(kind);
            assert!(model_chunk(&frame));
        }
        for kind in [
            "usage_update",
            "config_option_update",
            "tool_call",
            "tool_call_update",
            "user_message_chunk",
            "error",
        ] {
            frame["params"]["update"]["sessionUpdate"] = json!(kind);
            assert!(!model_chunk(&frame));
        }
        frame["params"]["update"]["sessionUpdate"] = json!("agent_thought_chunk");
        frame["error"] = json!({});
        assert!(!model_chunk(&frame));
        frame.as_object_mut().unwrap().remove("error");
        frame["params"]["update"]["content"]["text"] = json!(" ");
        assert!(!model_chunk(&frame));
    }

    #[tokio::test(start_paused = true)]
    async fn dsh_model_activity_is_scoped_to_one_pending_work_prompt() {
        let role = HostRole::Captain;
        let host = DshHost::new(role);
        host.alive.store(true, Ordering::SeqCst);
        let mut state = DshSessionState {
            meta: DshSessionMeta {
                session_id: "run".into(),
                role,
                subagent_role: None,
                model: None,
                effort: None,
                system_prompt: String::new(),
                working_dir: PathBuf::new(),
                external_session_id: Some("ext".into()),
            },
            turn_buffer: String::new(),
            permissions: Permissions::start("first".into()),
            outcomes: outcomes::Calls::default(),
            turn_active: true,
            cancelled_by_host: false,
            prompt_task: None,
            headless_capture_done: None,
            headless_capture_task: None,
        };
        let a = &host.activity;
        a.observe("run", "old", role, &state, true);
        a.observe("other", "ext", role, &state, true);
        a.observe("run", "ext", role, &state, false);
        assert_eq!(host.last_model_activity("run"), None);
        assert_eq!(host.last_model_activity("other"), None);
        let at = Instant::now();
        a.observe("run", "ext", role, &state, true);
        assert_eq!(host.last_model_activity("run"), Some(at));
        tokio::time::advance(Duration::from_secs(1)).await;
        a.reset("run");
        assert_eq!(host.last_model_activity("run"), None);
        state.permissions = Permissions::start("second".into());
        a.observe("run", "ext", role, &state, true);
        a.finish("first");
        assert_eq!(host.last_model_activity("run"), Some(Instant::now()));
        // Only the local monotonic window is simulated. No host or wall
        // clock observation supplies a checkpoint or active command.
        let mut window = crate::orchestrator::liveness::Window::new();
        for expected in [true, false] {
            tokio::time::advance(crate::secretary::STALL_AFTER).await;
            a.observe("run", "ext", role, &state, true);
            let checked =
                window.checked_work(&Value::Null, 0, false, host.last_model_activity("run"));
            assert_eq!(checked.is_ok(), expected);
        }
        a.finish("second");
        state.cancelled_by_host = true;
        a.observe("run", "ext", role, &state, true);
        assert_eq!(host.last_model_activity("run"), None);
    }
}
