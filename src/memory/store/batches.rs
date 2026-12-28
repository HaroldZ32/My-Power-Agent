//! A private per-agent journal. Store only validated business objects, never
//! raw model responses, prompts, credentials or provider diagnostics.
use super::*;

#[derive(Debug)]
pub(in crate::memory) enum Step {
    Send,
    Replay(String),
}

impl AgentMemoryStore {
    pub(in crate::memory) fn summary_traces(&self, task_id: &str) -> MemoryResult<Vec<MemoryItem>> {
        // Bound memory consumption without treating a truncated query as a
        // complete task. The operator can inspect the intact original events.
        let (n,bytes,first,last):(i64,i64,i64,i64)=self.db.query_row(
            "SELECT count(*),coalesce(sum(length(cast(content AS blob))+length(metadata)),0),coalesce(min(id),0),coalesce(max(id),0)
             FROM memories WHERE tier='l1' AND task_id=?", [task_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        if n > 4096 || bytes > 64 * 1024 * 1024 {
            return Err(MemoryError::Invalid(format!(
                "task_input_too_large: all {n} events ({first}..{last}) remain unprocessed"
            )));
        }
        self.task_traces(task_id, n as usize)
    }
    pub(in crate::memory) fn plan_batches(
        &mut self,
        job: &str,
        operation: &str,
        groups: Vec<Vec<i64>>,
    ) -> MemoryResult<()> {
        let tx = self.db.transaction()?;
        let now = now_ms();
        for (index, sources) in groups.into_iter().enumerate() {
            let index = index as i64;
            let ids = json!(sources).to_string();
            // A new event, a different budget or a model change must not
            // silently resubmit the unknown portion of a previous job.
            let uncertain: Option<String> = tx
                .query_row(
                    "SELECT job FROM llm_batches b
                WHERE operation=?1 AND job<>?2 AND state='unknown'
                  AND EXISTS(SELECT value FROM json_each(b.sources)
                    INTERSECT SELECT value FROM json_each(?3)) LIMIT 1",
                    params![operation, job, ids],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(prior) = uncertain {
                return Err(MemoryError::Conflict(format!(
                    "batch_unknown: review job {prior} before reusing its sources"
                )));
            }
            tx.execute("INSERT OR IGNORE INTO llm_batches(job,ordinal,operation,sources,state,created_ms,updated_ms)
                VALUES(?1,?2,?3,?4,'planned',?5,?5)",params![job,index,operation,ids,now])?;
            if !tx.query_row("SELECT EXISTS(SELECT 1 FROM llm_batches WHERE job=? AND ordinal=? AND sources=? AND operation=?)",
                params![job,index,ids,operation],|r|r.get::<_,bool>(0))?{
                return Err(MemoryError::Conflict("batch_plan_changed".into()))
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub(in crate::memory) fn begin_batch(&mut self, job: &str, index: usize) -> MemoryResult<Step> {
        let index = index as i64;
        // An interruption after this durable update has an unknown outcome.
        // Never treat a missing response as permission to send another request.
        if self.db.execute(
            "UPDATE llm_batches SET state='unknown',revision=revision+1,updated_ms=?
            WHERE job=? AND ordinal=? AND state='planned'",
            params![now_ms(), job, index],
        )? == 1
        {
            return Ok(Step::Send);
        }
        let (state, answer): (String, Option<String>) = self.db.query_row(
            "SELECT state,answer FROM llm_batches WHERE job=? AND ordinal=?",
            params![job, index],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        match (state.as_str(), answer) {
            ("complete", Some(value)) => Ok(Step::Replay(value)),
            _ => Err(MemoryError::Conflict(format!(
                "batch_{state}: check job {job} batch {index} before retrying"
            ))),
        }
    }
    pub(in crate::memory) fn finish_batch(
        &mut self,
        job: &str,
        index: usize,
        state: &str,
        answer: Option<String>,
    ) -> MemoryResult<()> {
        let index = index as i64;
        if self.db.execute("UPDATE llm_batches SET state=?,answer=?,revision=revision+1,updated_ms=? WHERE job=? AND ordinal=? AND state='unknown'",
            params![state,answer,now_ms(),job,index])?!=1{
            return Err(MemoryError::Conflict("stale_batch".into()))
        }
        Ok(())
    }
    pub(in crate::memory) fn batch_status(
        &self,
        job: Option<&str>,
        offset: usize,
    ) -> MemoryResult<Value> {
        let mut stmt = self.db.prepare(
            "SELECT job,ordinal,operation,sources,state,revision,updated_ms FROM llm_batches
            WHERE (?1 IS NULL OR job=?1) ORDER BY created_ms DESC,job,ordinal LIMIT 64 OFFSET ?2",
        )?;
        let rows=stmt.query_map(params![job,i64::try_from(offset).map_err(|_|MemoryError::Invalid("invalid_offset".into()))?],|r|Ok(json!({
            "job":r.get::<_,String>(0)?,"ordinal":r.get::<_,i64>(1)?,"operation":r.get::<_,String>(2)?,
            "source_ids":serde_json::from_str::<Vec<i64>>(&r.get::<_,String>(3)?).map_err(|_|rusqlite::Error::InvalidQuery)?,
            "state":r.get::<_,String>(4)?,"revision":r.get::<_,i64>(5)?,"updated_ms":r.get::<_,i64>(6)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(
            json!({"ok":true,"batches":rows,"next_offset":(rows.len()==64).then_some(offset+rows.len())}),
        )
    }
    pub(in crate::memory) fn release_batch(&mut self, req: &Value) -> MemoryResult<Value> {
        let invalid = || MemoryError::Invalid("confirm_batch_retry".into());
        let request = req["request_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
            .ok_or_else(invalid)?;
        let job = req["job"].as_str().ok_or_else(invalid)?;
        let ordinal = req["ordinal"]
            .as_i64()
            .filter(|v| *v >= 0)
            .ok_or_else(invalid)?;
        let rev = req["revision"]
            .as_i64()
            .filter(|v| *v >= 0)
            .ok_or_else(invalid)?;
        let tx = self.db.transaction()?;
        let digest = sha256_hex(&json!([job, ordinal, rev]).to_string());
        let replay: Option<String> = tx
            .query_row(
                "SELECT digest FROM llm_batch_retries WHERE request_id=?",
                [request],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(previous) = replay {
            if previous != digest {
                return Err(MemoryError::Conflict("request_id_conflict".into()));
            }
        } else {
            // A prior receipt can be read after upgrading. Only a decision
            // about the observed batch may reopen an uncertain attempt.
            if req.get("accept_possible_charge").is_some() {
                return Err(MemoryError::Invalid(
                    "upgrade_client_confirm_batch_reconciliation".into(),
                ));
            }
            if req["reconciled"] != true {
                return Err(invalid());
            }
            if tx.execute(
                "UPDATE llm_batches SET state='planned',revision=revision+1,updated_ms=?
                WHERE job=? AND ordinal=? AND revision=? AND state IN ('unknown','failed')",
                params![now_ms(), job, ordinal, rev],
            )? != 1
            {
                return Err(MemoryError::Conflict("stale_batch".into()));
            }
            tx.execute(
                "INSERT INTO llm_batch_retries VALUES(?,?,?)",
                params![request, digest, now_ms()],
            )?;
        }
        tx.commit()?;
        Ok(
            json!({"ok":true,"request_id":request,"job":job,"ordinal":ordinal,"released_revision":rev}),
        )
    }
}
