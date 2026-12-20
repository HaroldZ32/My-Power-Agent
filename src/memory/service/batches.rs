use super::*;
use crate::memory::{config::LlmConfig, llm::batch::Kind, store::batches::Step};

type Active = Arc<Mutex<HashSet<(String, String)>>>;
struct Guard(Active, (String, String));
impl Drop for Guard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.0.lock() {
            set.remove(&self.1);
        }
    }
}
#[derive(Serialize, Deserialize)]
enum Answer {
    Memories(Vec<DistilledMemory>),
    Skills(Vec<CrystallizedSkillDraft>),
    Summary(TaskSummaryDraft),
}

impl Answer {
    fn check_slugs(self, slugs: &mut HashSet<String>) -> MemoryResult<Self> {
        if let Self::Skills(skills) = &self {
            if skills
                .iter()
                .any(|skill| !slugs.insert(sanitize_slug(&skill.slug)))
            {
                return Err(MemoryError::External(
                    "conflicting skill slugs across batches".into(),
                ));
            }
        }
        Ok(self)
    }
}

#[derive(Default)]
pub(super) struct Collected {
    pub(super) memories: Vec<DistilledMemory>,
    pub(super) skills: Vec<CrystallizedSkillDraft>,
    summaries: Vec<TaskSummaryDraft>,
}
impl Collected {
    fn merge(&mut self, answer: Answer) {
        match answer {
            Answer::Memories(rows) => self.memories.extend(rows),
            Answer::Skills(rows) => self.skills.extend(rows),
            Answer::Summary(draft) => self.summaries.push(draft),
        }
    }
    pub(super) fn summary(self) -> MemoryResult<TaskSummaryDraft> {
        let mut iter = self.summaries.into_iter();
        let mut result = iter
            .next()
            .ok_or_else(|| MemoryError::Invalid("no task events".into()))?;
        for mut part in iter {
            result.summary.push('\n');
            result.summary.push_str(&part.summary);
            if result.goal.is_empty() {
                result.goal = part.goal;
            }
            result.key_steps.append(&mut part.key_steps);
            if !part.outcome.trim().is_empty() {
                result.outcome = part.outcome;
            }
            for file in part.artifacts {
                if !result.artifacts.contains(&file) {
                    result.artifacts.push(file)
                }
            }
            for tag in part.tags {
                if !result.tags.contains(&tag) {
                    result.tags.push(tag)
                }
            }
        }
        Ok(result)
    }
}

impl MemoryService {
    fn lock_batch(&self, id: &str, job: &str) -> MemoryResult<Guard> {
        let key = (id.to_string(), job.to_string());
        let set = self.active_batches.clone();
        if !set
            .lock()
            .map_err(|_| MemoryError::Conflict("batch_lock".into()))?
            .insert(key.clone())
        {
            return Err(MemoryError::Conflict("batch_in_progress".into()));
        }
        Ok(Guard(set, key))
    }

    pub(crate) async fn batch_status(
        &self,
        id: &str,
        job: Option<String>,
        offset: usize,
    ) -> MemoryResult<Value> {
        let aid = id.to_string();
        self.with_agent_storage(id, None, move |m| {
            if !m.has_agent_db(&aid)? {
                return Ok(json!({"ok":true,"batches":[],"next_offset":null}));
            }
            m.agent_mut(&aid)?.batch_status(job.as_deref(), offset)
        })
        .await
    }
    pub(crate) async fn release_batch(&self, id: &str, request: Value) -> MemoryResult<Value> {
        let _guard = self.lock_batch(id, request["job"].as_str().unwrap_or_default())?;
        let aid = id.to_string();
        self.with_agent_storage(id, Some(self.agent_generation(id)?), move |m| {
            m.agent_mut(&aid)?.release_batch(&request)
        })
        .await
    }

    pub(super) async fn batches(
        &self,
        id: &str,
        gen: u64,
        cfg: &LlmConfig,
        kind: Kind<'_>,
        items: &[MemoryItem],
    ) -> MemoryResult<Collected> {
        let ranges = kind.plan(cfg, items)?;
        let job = kind.digest(cfg, items);
        let _guard = self.lock_batch(id, &job)?;
        let groups = ranges
            .iter()
            .map(|r| items[r.clone()].iter().map(|m| m.id).collect())
            .collect();
        let (agent, key, label) = (id.to_owned(), job.clone(), kind.label());
        self.with_agent_storage(id, Some(gen), move |m| {
            m.agent_mut(&agent)?.plan_batches(&key, label, groups)
        })
        .await?;
        let mut all = Collected::default();
        let mut slugs = HashSet::new();
        for (index, range) in ranges.into_iter().enumerate() {
            let rows = &items[range.clone()];
            let (agent, key) = (id.to_owned(), job.clone());
            let step = self
                .with_agent_storage(id, Some(gen), move |m| {
                    m.agent_mut(&agent)?.begin_batch(&key, index)
                })
                .await?;
            if let Step::Replay(stored) = step {
                let answer: Answer = serde_json::from_str(&stored)
                    .map_err(|_| MemoryError::Invalid("invalid_batch_record".into()))?;
                all.merge(answer.check_slugs(&mut slugs)?);
                continue;
            }
            // No SQLite or storage guard while awaiting a provider.
            let answer = match kind {
                Kind::L1 => self
                    .llm
                    .consolidate_l1_to_l2(cfg, rows)
                    .await
                    .map(Answer::Memories),
                Kind::L2 => self
                    .llm
                    .consolidate_l2_to_l3(cfg, rows)
                    .await
                    .map(Answer::Memories),
                Kind::Skills => self
                    .llm
                    .crystallize_skills(cfg, rows)
                    .await
                    .map(Answer::Skills),
                Kind::Summary(task) => self
                    .llm
                    .summarize_task(cfg, task, rows)
                    .await
                    .map(Answer::Summary),
            }
            .and_then(|answer| answer.check_slugs(&mut slugs));
            let (agent, key) = (id.to_owned(), job.clone());
            let (state, stored) = match &answer {
                Ok(a) => (
                    "complete",
                    Some(
                        serde_json::to_string(a)
                            .map_err(|_| MemoryError::Invalid("invalid_batch_answer".into()))?,
                    ),
                ),
                Err(MemoryError::External(s))
                    if s.starts_with("[timeout]") || s.starts_with("[network]") =>
                {
                    ("unknown", None)
                }
                Err(_) => ("failed", None),
            };
            self.with_agent_storage(id, Some(gen), move |m| {
                m.agent_mut(&agent)?
                    .finish_batch(&key, index, state, stored)
            })
            .await?;
            match answer {
                Ok(a) => all.merge(a),
                Err(e) => {
                    let ids = |list: &[MemoryItem]| list.iter().map(|m| m.id).collect::<Vec<_>>();
                    return Err(MemoryError::External(format!(
                        "{e} Job {job} batch {index} {state}. Completed {:?}. Unprocessed {:?}.",
                        ids(&items[..range.start]),
                        ids(&items[range.start..])
                    )));
                }
            }
        }
        Ok(all)
    }
}

pub(super) fn receipt(tier: MemoryTier, d: &DistilledMemory) -> String {
    format!(
        "distill-{}",
        crate::memory::store::sha256_hex(&json!([tier, d]).to_string())
    )
}
