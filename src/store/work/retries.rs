//! Retry counts follow a server-issued order and its root across claims.
//! Only a typed, definitely unsent interruption can schedule an extra Run.
use super::*;

const PER_INPUT: i64 = 3;
const PER_ROOT: i64 = 6;

struct Attempt<'a> {
    uid: &'a str,
    root: &'a str,
    step: &'a str,
    input: String,
    original_requirement: Option<bool>,
    method: String,
}

fn fingerprint(v: Value) -> String {
    sha256_hex(&v.to_string())
}

impl<'a> Attempt<'a> {
    fn from_job(db: &Connection, order: &'a Order, uid: &'a str, job: &Value) -> Result<Self> {
        let root = order.parent.as_deref().unwrap_or(&order.id);
        let snapshot = &job["snapshot"];
        let content = |v: &Value| -> Result<Option<String>> {
            v.as_str()
                .map(|id| Ok(snapshots::record(db, uid, id)?.root))
                .transpose()
        };
        // An approved revision can change requirements without changing
        // a file. A reassignment merely moves a commit to its handover.
        let mut inputs = BTreeSet::new();
        for d in job["dependencies"].as_array().into_iter().flatten() {
            inputs.insert((content(&d["snapshot_id"])?, d["commit"].as_str()));
        }
        let commit = order
            .commit
            .as_deref()
            .or_else(|| order.handover.as_ref()?.get("commit")?.as_str());
        let git = if snapshot.is_object() || commit.is_some() {
            Value::Null
        } else if let Some(candidate) = &order.git_check {
            candidate["commit"].clone()
        } else {
            job["git_input"]["tree"].clone()
        };
        let requirement = meetings::requirement(order);
        let input = fingerprint(json!([
            requirement["revision"],
            content(&snapshot["input"])?,
            content(&snapshot["base"])?,
            content(&snapshot["baseline"])?,
            inputs,
            commit,
            git
        ]));
        let seat = &job["seat"];
        let method = fingerprint(json!([
            "project_work",
            seat["harness"],
            seat["model"],
            seat["effort"],
            seat["source_ref"],
            snapshot.is_object(),
            order.read_only,
            order.planning,
            order.verifying.is_some(),
            order.integration_check.is_some()
        ]));
        Ok(Self {
            uid,
            root,
            step: &order.id,
            input,
            original_requirement: order
                .initial_requirement
                .as_deref()
                .map(|first| requirement["revision"] == first),
            method,
        })
    }

    fn check(&self, db: &Connection, upper: Option<i64>) -> Result<Option<&'static str>> {
        let consecutive: i64 = db.query_row(
            "SELECT count(*) FROM (
                SELECT method,phase FROM work_retry_attempts
                WHERE uid=? AND step_id=? AND input_key=? ORDER BY seq DESC LIMIT 2
             ) WHERE method=? AND phase='unsent'",
            params![self.uid, self.step, self.input, self.method],
            |r| r.get(0),
        )?;
        if consecutive >= 2 {
            return Ok(Some("retry_method_exhausted"));
        }
        let (total, same): (i64, i64) = db.query_row(
            "SELECT count(*),count(*) FILTER(WHERE step_id=?3 AND input_key=?4)
            FROM work_retry_attempts WHERE uid=?1 AND root_id=?2 AND predecessor IS NOT NULL",
            params![self.uid, self.root, self.step, self.input],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if total >= PER_ROOT {
            return Ok(Some("retry_total_exhausted"));
        }
        if same >= PER_INPUT {
            return Ok(Some("retry_input_exhausted"));
        }
        let cap: Option<i64> = db
            .query_row(
                "SELECT cap_micros FROM work_retry_limits WHERE uid=? AND root_id=?",
                params![self.uid, self.root],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let Some(mut available) = cap else {
            return Ok(None);
        };
        let Some(bound) = upper.filter(|v| *v >= 0) else {
            return Ok(Some("retry_cost_unknown"));
        };
        let mut st = db.prepare(
            "SELECT coalesce(spent_micros,reserved_micros) FROM work_retry_attempts
             WHERE uid=? AND root_id=? AND predecessor IS NOT NULL",
        )?;
        let mut rows = st.query(params![self.uid, self.root])?;
        while let Some(row) = rows.next()? {
            let Some(cost) = row.get::<_, Option<i64>>(0)? else {
                return Ok(Some("retry_cost_unknown"));
            };
            if cost > available {
                return Ok(Some("retry_cost_exhausted"));
            }
            available -= cost;
        }
        Ok((bound > available).then_some("retry_cost_exhausted"))
    }

    fn reserve(
        &self,
        db: &Connection,
        run: &str,
        upper: Option<i64>,
    ) -> Result<Option<&'static str>> {
        if db.is_autocommit() {
            return conflict("retry_requires_claim_transaction");
        }
        if let Some(same) = db
            .query_row(
                "SELECT phase='reserved' AND uid=?2 AND root_id=?3 AND step_id=?4 AND input_key=?5
             AND method=?6 AND reserved_micros IS ?7 FROM work_retry_attempts WHERE run=?1",
                params![
                    run,
                    self.uid,
                    self.root,
                    self.step,
                    self.input,
                    self.method,
                    upper
                ],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
        {
            return if same {
                Ok(None)
            } else {
                conflict("retry_reservation_changed")
            };
        }
        // The claim row is already in this write transaction. Re-read the
        // immediate predecessor under that same lock before debiting it.
        let previous: Option<(String, bool, Option<String>)> = db
            .query_row(
                "SELECT a.run,a.ended_ms IS NOT NULL AND CASE WHEN t.run IS NULL
                    THEN a.state='interrupted'
                    ELSE t.phase='unsent' AND a.state IN ('waiting','interrupted') END,
                 t.input_key FROM order_attempts a
             LEFT JOIN work_retry_attempts t ON t.run=a.run
             WHERE a.uid=? AND a.order_id=? AND a.run<>?
             ORDER BY a.rowid DESC LIMIT 1",
                params![self.uid, self.step, run],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let predecessor = match previous {
            Some((prior, true, key)) => {
                // Only a genuinely new input gets a fresh first attempt.
                // Returning to a visited version resumes its earlier quota.
                // A legacy interruption with no recorded key remains an
                // extra until a real requirement change proves otherwise.
                let same = match key {
                    Some(k) => k == self.input,
                    None => self.original_requirement.unwrap_or(true),
                };
                let visited = same || db.prepare(
                    "SELECT 1 FROM work_retry_attempts WHERE uid=? AND root_id=? AND step_id=? AND input_key=?"
                )?.exists(params![self.uid,self.root,self.step,self.input])?
                || self.original_requirement == Some(true) && db.prepare(
                    "SELECT 1 FROM order_attempts a LEFT JOIN work_retry_attempts t ON a.run=t.run
                     WHERE a.uid=? AND a.order_id=? AND a.state='interrupted' AND a.ended_ms IS NOT NULL AND t.run IS NULL"
                )?.exists(params![self.uid,self.step])?;
                visited.then_some(prior)
            }
            _ => None,
        };
        if predecessor.is_some() {
            if let Some(stop) = self.check(db, upper)? {
                return Ok(Some(stop));
            }
        }
        db.execute(
            "INSERT INTO work_retry_attempts(
            run,uid,root_id,step_id,input_key,method,predecessor,phase,reserved_micros,created_ms)
            VALUES(?,?,?,?,?,?,?,'reserved',?,?)",
            params![
                run,
                self.uid,
                self.root,
                self.step,
                self.input,
                self.method,
                predecessor,
                upper,
                now_ms()
            ],
        )?;
        Ok(None)
    }
}

pub(super) fn reserve(
    db: &Connection,
    p: &ProjectRecord,
    order: &Order,
    job: &Value,
) -> Result<Option<&'static str>> {
    let uid = knowledge::uid(db, &p.name)?;
    if job.get("git_input").is_some_and(|v| !v["tree"].is_string()) {
        return Ok(Some("git_input_unavailable"));
    }
    // Current host adapters have no attested upper charge. A configured
    // hard monetary ceiling therefore disallows a billable automatic retry.
    Attempt::from_job(db, order, &uid, job)?.reserve(db, field(job, "run")?, None)
}

#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Unsent,
    Unknown,
    Finished(Option<i64>),
}

pub(super) fn settle(db: &Connection, run: &str, outcome: Outcome) -> Result<()> {
    let (phase, spent) = match outcome {
        Outcome::Unsent => ("unsent", Some(0)),
        Outcome::Unknown => ("unknown", None),
        Outcome::Finished(cost) => ("finished", cost),
    };
    if db.execute(
        "UPDATE work_retry_attempts SET phase=?,spent_micros=?,closed_ms=?
         WHERE run=? AND phase='reserved'",
        params![phase, spent, now_ms(), run],
    )? == 0
    {
        let differs=db.prepare(
            "SELECT 1 FROM work_retry_attempts WHERE run=? AND (phase!=? OR spent_micros IS NOT ?)")?
            .exists(params![run,phase,spent])?;
        if differs {
            return conflict("retry_settlement_changed");
        }
        // An identical receipt or a pre-upgrade Run has nothing to debit.
    }
    Ok(())
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE work_retry_attempts SET phase='unknown',closed_ms=?
        WHERE phase='reserved' AND EXISTS(SELECT 1 FROM order_attempts a
        WHERE a.run=work_retry_attempts.run AND a.ended_ms IS NOT NULL AND a.state='unknown')",
        [now_ms()],
    )?;
    Ok(())
}

pub(super) fn limit(db: &Connection, p: &ProjectRecord, b: &Board, req: &Value) -> Result<Value> {
    models::check_fields(
        req,
        &[
            "action",
            "expected_instance",
            "version",
            "id",
            "request_id",
            "cap_micros",
            "currency",
        ],
    )?;
    let uid = knowledge::uid(db, &p.name)?;
    if req["expected_instance"] != uid
        || !b.enabled
        || !matches!(p.status.as_str(), "active" | "paused")
    {
        return conflict("stale_retry_policy");
    }
    let id = field(req, "id")?;
    let order = &b.orders[b.index(id)?];
    if order.parent.is_some() || matches!(order.state.as_str(), "ACCEPTED" | "CANCELLED") {
        return conflict("retry_policy_requires_open_root");
    }
    let currency = field(req, "currency")?;
    if currency.len() != 3 || !currency.bytes().all(|v| v.is_ascii_uppercase()) {
        return invalid("invalid_retry_currency");
    }
    let cap = match req.get("cap_micros") {
        Some(Value::Null) => None,
        Some(n) if n.as_i64().is_some_and(|v| v >= 0) => n.as_i64(),
        _ => return invalid("invalid_retry_limit"),
    };
    let revision:Option<i64>=db.query_row(
        "INSERT INTO work_retry_limits(uid,root_id,currency,cap_micros,revision,operation_id,updated_ms)
        VALUES(?1,?2,?3,?4,1,?5,?6) ON CONFLICT(uid,root_id) DO UPDATE SET
        cap_micros=?4,revision=revision+1,operation_id=?5,updated_ms=?6
        WHERE currency=?3 RETURNING revision",
        params![uid,id,currency,cap,mint_random_hex(16)?,now_ms()],|r|r.get(0)).optional()?;
    let revision = revision.ok_or_else(|| Error::Conflict("retry_currency_changed".into()))?;
    Ok(json!({"id":id,"currency":currency,"cap_micros":cap,"revision":revision}))
}

#[cfg(test)]
mod tests;
