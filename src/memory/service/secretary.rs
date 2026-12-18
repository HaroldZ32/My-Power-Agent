//! Explicitly saved secretary notes. No embedding request, LLM extraction or
//! automatic sharing with a project team is required for recall.
use super::*;

impl MemoryService {
    pub(crate) async fn remember_for_secretary(
        &self,
        agent: &str,
        scope: &Value,
        input: &Value,
    ) -> MemoryResult<i64> {
        let aid = agent.to_owned();
        let note = NewMemory {
            agent_id: aid.clone(),
            tier: MemoryTier::L2,
            title: input["kind"].as_str().unwrap_or_default().to_owned(),
            content: input["text"].as_str().unwrap_or_default().to_owned(),
            tags: vec!["secretary".into()],
            metadata: json!({"source":"secretary","instance":scope["instance"],"message_id":scope["message_id"]}),
            session_id: None,
            task_id: None,
            request_id: Some(format!("note-{}", scope["operation_id"].as_str().unwrap())),
            importance: 0.75,
            source_ids: Vec::new(),
            embedding: None,
        };
        self.with_agent_storage(agent, None, move |m| {
            Ok(m.agent_mut(&aid)?.add_memory(note)?.id)
        })
        .await
    }

    pub(crate) async fn secretary_background(
        &self,
        agent: &str,
        uid: Option<String>,
    ) -> MemoryResult<Vec<Value>> {
        let aid = agent.to_owned();
        self.with_agent_storage(agent, None, move |m| {
            m.agent_mut(&aid)?.secretary_background(uid.as_deref())
        })
        .await
    }
}
