//! Managed turns use the existing task as their episode. The stable stream
//! survives a host restart, while each trace retains its real host session.
use super::{
    lexical_jaccard, now_ms, row_to_memory, sha256_hex, AgentMemoryStore, MemoryItem, MemoryResult,
    TaskRecord,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Serialize, Deserialize)]
pub struct TraceStep {
    pub action: String,
    pub call_id: Option<String>,
    pub status: String,
    pub observation: String,
    pub timestamp_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TurnTrace {
    pub turn_id: String,
    pub project: String,
    pub harness: String,
    pub role: String,
    pub session_id: String,
    pub action: String,
    pub observation: String,
    pub status: String,
    pub started_ms: i64,
    pub finished_ms: i64,
    pub steps: Vec<TraceStep>,
    pub omitted_steps: usize,
    pub recalled: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EpisodePage {
    pub episode: TaskRecord,
    pub traces: Vec<MemoryItem>,
    pub next_after_id: Option<i64>,
}

pub(crate) fn boundary(goal: &str, prompt: &str) -> Option<&'static str> {
    if prompt.starts_with("Project assignment ") {
        return (goal.lines().next() != prompt.lines().next()).then_some("assignment");
    }
    let lower = prompt.trim().to_lowercase();
    if [
        "new task",
        "new topic",
        "unrelated:",
        "新任务",
        "另一个任务",
        "换个话题",
        "另外一个问题",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    {
        return Some("explicit");
    }
    if [
        "continue",
        "follow up",
        "follow-up",
        "retry",
        "fix that",
        "also ",
        "继续",
        "接着",
        "再试",
        "补充",
        "还有",
        "上面",
        "recovery resume",
        "subagent ",
        "meeting ",
        "human answered",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    {
        return None;
    }
    let substantial = |s: &str| {
        s.split_whitespace().count() >= 4 || s.chars().filter(|c| !c.is_ascii()).count() >= 8
    };
    (substantial(goal) && substantial(prompt) && lexical_jaccard(goal, prompt) < 0.04)
        .then_some("topic_change")
}

impl AgentMemoryStore {
    pub(crate) fn capture_turn(
        &mut self,
        mut turn: TurnTrace,
        idle_mins: u64,
        related_episodes: &[String],
    ) -> MemoryResult<Option<(i64, String)>> {
        let tx = self.db.transaction()?;
        let request = format!("turn:{}", turn.turn_id);
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM memories WHERE agent_id=? AND request_id=?)",
            params![self.agent_id, request],
            |r| r.get(0),
        )?;
        if exists {
            return Ok(None);
        }
        let captain = format!("mpa:{}:captain", turn.project);
        let is_sub = turn.role != "captain";
        let stream = if is_sub {
            format!("mpa:{}:sub:{}", turn.project, turn.session_id)
        } else {
            captain.clone()
        };
        let parent: Option<String> = if is_sub {
            tx.query_row("SELECT task_id FROM tasks WHERE session_id=? AND status='open' ORDER BY updated_ms DESC LIMIT 1", [&captain], |r|r.get(0)).optional()?
        } else {
            None
        };
        let open: Option<(String,i64,String)> = tx.query_row(
            "SELECT task_id,updated_ms,goal FROM tasks WHERE session_id=? AND status='open' ORDER BY updated_ms DESC LIMIT 1",
            [&stream], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let mut reason = "first";
        let mut episode = None;
        if let Some((id, last, goal)) = open {
            let split = if turn.started_ms.saturating_sub(last) > idle_mins as i64 * 60_000 {
                Some("idle")
            } else {
                boundary(&goal, &turn.action)
                    .filter(|why| *why != "topic_change" || !related_episodes.contains(&id))
            };
            if let Some(why) = split {
                reason = why;
                tx.execute("UPDATE tasks SET status='completed' WHERE task_id=?", [&id])?;
            } else {
                reason = "continuation";
                episode = Some(id);
            }
        }
        let title: String = turn
            .action
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(60)
            .collect();
        let episode = match episode {
            Some(id) => id,
            None => {
                let id = format!("episode-{}", turn.turn_id);
                tx.execute("INSERT INTO tasks(task_id,agent_id,session_id,title,goal,status,started_ms,updated_ms)
                    VALUES(?,?,?,?,?,'open',?,?)",params![id,self.agent_id,stream,title,turn.action,turn.started_ms,turn.finished_ms])?;
                id
            }
        };
        let summary = turn.observation.chars().take(600).collect::<String>();
        let tools: Vec<_> = turn
            .steps
            .iter()
            .map(|s| format!("{} ({})", s.action, s.status))
            .collect();
        let status = if is_sub && turn.status != "retrying" {
            "completed"
        } else {
            "open"
        };
        tx.execute("UPDATE tasks SET message_count=message_count+2,summary=?,outcome=?,status=?,updated_ms=?,
            key_steps=(SELECT json_group_array(value) FROM (
                SELECT value FROM (SELECT value FROM json_each(tasks.key_steps) UNION ALL SELECT value FROM json_each(?))
                LIMIT 100)) WHERE task_id=?",
            params![summary,turn.status,status,turn.finished_ms,json!(tools).to_string(),episode])?;
        let mut content = format!(
            "[{}] {}\n[{}] {}",
            turn.role, turn.action, turn.status, turn.observation
        );
        for step in &turn.steps {
            let line = format!(
                "\n[tool:{}] {} {}",
                step.status, step.action, step.observation
            );
            if content.len() + line.len() > super::MAX_MEMORY_CONTENT_BYTES {
                break;
            }
            content.push_str(&line);
        }
        // Keep the structured metadata bounded even with heavily escaped input.
        while serde_json::to_vec(&turn).map_or(0, |v| v.len()) > 15_000 {
            if turn.steps.pop().is_some() {
                turn.omitted_steps += 1;
            } else if turn.observation.len() > 512 {
                turn.observation.truncate(
                    turn.observation
                        .floor_char_boundary(turn.observation.len() / 2),
                );
            } else if turn.action.len() > 512 {
                turn.action
                    .truncate(turn.action.floor_char_boundary(turn.action.len() / 2));
            } else {
                break;
            }
        }
        let meta = json!({"source":"managed_turn","episode_id":episode,"boundary":reason,"parent_episode_id":parent,"trace":turn});
        let meta = meta.to_string();
        if meta.len() > 16 * 1024 {
            return Err(super::MemoryError::Invalid(
                "turn metadata exceeds 16 KiB".into(),
            ));
        }
        let tags = json!(["managed_turn", turn.harness, turn.role, turn.status]);
        let hash = sha256_hex(&format!("{title}\0{content}"));
        let now = now_ms();
        tx.execute("INSERT INTO memories(agent_id,tier,title,content,content_hash,tags,metadata,session_id,task_id,request_id,importance,created_ms,updated_ms,last_accessed_ms)
            VALUES(?,'l1',?,?,?,?,?,?,?,?,0.55,?,?,?)",
            params![self.agent_id,title,content,hash,tags.to_string(),meta,turn.session_id,episode,request,now,now,now])?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Some((id, format!("{title}\n{content}"))))
    }

    pub fn episode_page(&self, id: &str, after: i64, limit: usize) -> MemoryResult<EpisodePage> {
        let episode = self.get_task(id)?;
        let mut stmt = self.db.prepare_cached(
            "SELECT id,agent_id,tier,title,content,tags,metadata,session_id,task_id,request_id,importance,
             value_score,access_count,status,consolidated_into,embedding IS NOT NULL,embedding_model,
             created_ms,updated_ms,last_accessed_ms FROM memories
             WHERE task_id=? AND tier='l1' AND id>? ORDER BY id LIMIT ?")?;
        let mut traces = stmt
            .query_map(params![id, after, limit as i64 + 1], row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_after_id = if traces.len() > limit {
            traces.pop();
            traces.last().map(|item| item.id)
        } else {
            None
        };
        Ok(EpisodePage {
            episode,
            traces,
            next_after_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_episode_boundaries_and_duplicate_completion() {
        let dir = std::env::temp_dir().join(format!(
            "mpa-episode-{}",
            crate::store::mint_random_hex(12).unwrap()
        ));
        let mut store = AgentMemoryStore::open("9899".into(), dir.clone()).unwrap();
        let make = |id: &str, action: &str, at: i64| TurnTrace {
            turn_id: id.into(),
            project: "demo".into(),
            harness: "pi".into(),
            role: "captain".into(),
            session_id: "session".into(),
            action: action.into(),
            observation: "result".into(),
            status: "completed".into(),
            started_ms: at,
            finished_ms: at + 1,
            steps: vec![],
            omitted_steps: 0,
            recalled: vec![],
        };
        let start = || make("1", "investigate database query performance", 1000);
        store.capture_turn(start(), 1, &[]).unwrap();
        assert!(store.capture_turn(start(), 1, &[]).unwrap().is_none());
        store
            .capture_turn(
                make("2", "分析慢查询执行时间", 1100),
                1,
                &["episode-1".into()],
            )
            .unwrap();
        assert_eq!(store.get_task("episode-1").unwrap().message_count, 4);
        store
            .capture_turn(make("3", "continue", 62000), 1, &[])
            .unwrap();
        assert_eq!(store.get_task("episode-1").unwrap().status, "completed");
        assert_eq!(
            store.episode_page("episode-3", 0, 5).unwrap().traces[0].metadata["boundary"],
            "idle"
        );
        store
            .capture_turn(make("4", "Project assignment 1 / a", 63000), 1, &[])
            .unwrap();
        store
            .capture_turn(
                make("5", "Project assignment 1 / b", 64000),
                1,
                &["episode-4".into()],
            )
            .unwrap();
        assert_eq!(
            store.episode_page("episode-5", 0, 5).unwrap().traces[0].metadata["boundary"],
            "assignment"
        );
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn multilingual_boundaries() {
        assert_eq!(boundary("分析数据库索引缺失问题", "继续补充更多测试"), None);
        assert_eq!(
            boundary("分析数据库索引缺失问题", "优化前端页面渲染速度"),
            Some("topic_change")
        );
        assert_eq!(
            boundary("build a search service", "new task: search service"),
            Some("explicit")
        );
        assert_eq!(
            boundary("build a search service", "continue with its tests"),
            None
        );
    }
}
