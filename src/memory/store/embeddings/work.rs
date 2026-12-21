//! Work captures have a separate directory per project incarnation and seat.
//! Only the filtered result was embedded at capture time. Keep titles, project
//! metadata and the Run identity out of model requests.
use super::*;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub expected_instance: String,
    pub agent_id: String,
    pub mode: EmbeddingMode,
    #[serde(default)]
    pub after_id: i64,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct Row {
    pub id: i64,
    pub run: String,
    pub order: String,
    pub text: String,
}

#[derive(Clone)]
pub(crate) struct Target {
    pub base: PathBuf,
    pub project: String,
    pub key: String,
    pub agent: String,
}

const ACTIVE: &str = "status='active' AND tier='l1'";
const OWNER: &str = "agent_id=?7 AND json_extract(metadata,'$.project')=?8";
const CAPTURE: &str = "session_id=request_id AND session_id=json_extract(metadata,'$.run')
           AND task_id=json_extract(metadata,'$.order')";

impl crate::memory::store::AgentMemoryStore {
    // Include recent rows even if search filled every slot. All the top
    // matches may belong to a previous person with this agent number.
    pub(crate) fn work_candidates(
        &self,
        project: &str,
        ranked: &[i64],
        limit: usize,
    ) -> MemoryResult<Vec<Row>> {
        let sql = format!(
            "WITH candidates AS (
                SELECT value AS capture,key AS rank FROM json_each(?1)
                UNION ALL
                SELECT id,json_array_length(?1) FROM (
                    SELECT id FROM memories WHERE {ACTIVE}
                    ORDER BY updated_ms DESC,id DESC LIMIT ?2
                )
             )
             SELECT id,session_id,task_id,content FROM candidates
             JOIN memories ON id=capture
             WHERE {ACTIVE} AND {CAPTURE} AND agent_id=?3 AND json_extract(metadata,'$.project')=?4
             GROUP BY id ORDER BY min(rank), updated_ms DESC,id DESC",
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt
            .query_map(
                params![
                    serde_json::json!(ranked).to_string(),
                    limit as i64,
                    self.agent_id,
                    project
                ],
                |r| {
                    Ok(Row {
                        id: r.get(0)?,
                        run: r.get(1)?,
                        order: r.get(2)?,
                        text: r.get(3)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

impl Target {
    fn connect(&self, write: bool) -> MemoryResult<Connection> {
        crate::storage::work_memory_database(
            &self.base,
            &self.project,
            &self.key,
            &self.agent,
            write,
        )
        .map_err(|err| MemoryError::Conflict(format!("work memory unavailable: {err}")))
    }

    pub(crate) fn load(
        &self,
        selection: &Selection,
        config: &EmbeddingConfig,
    ) -> MemoryResult<Vec<Row>> {
        let limit = checked_limit(selection.after_id, selection.limit)?;
        let db = self.connect(false)?;
        let sql = format!(
            "SELECT id,session_id,task_id,content,coalesce(({OWNER} AND {CAPTURE}),0)
            FROM memories WHERE {ACTIVE} AND {SELECTED} ORDER BY id LIMIT ?5"
        );
        let mut stmt = db.prepare(&sql)?;
        let mut cursor = stmt.query(params![
            selection.after_id,
            selection.mode == EmbeddingMode::Rebuild,
            config.model,
            config.dimensions.map(|n| n as i64),
            limit as i64 + 1,
            config.space(),
            self.agent,
            self.project
        ])?;
        let mut rows = Vec::new();
        while let Some(r) = cursor.next()? {
            if !r.get::<_, bool>(4)? {
                return Err(MemoryError::Conflict("work_memory_owner_mismatch".into()));
            }
            rows.push(Row {
                id: r.get(0)?,
                run: r.get(1)?,
                order: r.get(2)?,
                text: r.get(3)?,
            });
        }
        Ok(rows)
    }

    pub(crate) fn save(
        &self,
        config: &EmbeddingConfig,
        rows: &[Row],
        vectors: &[Vec<f32>],
    ) -> MemoryResult<usize> {
        let mut db = self.connect(true)?;
        let tx = db.transaction()?;
        let sql = format!(
            "UPDATE memories SET embedding=?1,embedding_model=?2,embedding_dim=?3,embedding_space=?4
             WHERE {ACTIVE} AND {OWNER} AND {CAPTURE} AND id=?5 AND content=?6 AND session_id=?9 AND task_id=?10"
        );
        let space = config.space();
        let mut updated = 0;
        {
            let mut stmt = tx.prepare(&sql)?;
            for (row, v) in rows.iter().zip(vectors) {
                updated += stmt.execute(params![
                    encode_embedding(v),
                    config.model,
                    v.len() as i64,
                    space,
                    row.id,
                    row.text,
                    self.agent,
                    self.project,
                    row.run,
                    row.order
                ])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }
}
