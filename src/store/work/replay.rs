//! Local lab recorder. Selection, reservation, and commit never consume its
//! output. Drop a whole observation on overflow, never a competing head.
use super::*;
use std::collections::VecDeque;

const LIMIT: usize = 64;

#[derive(Default)]
pub(in crate::store) struct History {
    turns: VecDeque<Turn>,
    omitted: usize,
}

#[derive(Serialize)]
struct Turn {
    attempt: String,
    actual: String,
    #[serde(flatten)]
    sample: Sample,
}

#[derive(Serialize)]
pub(super) struct Sample {
    at_ms: i64,
    heads: Vec<Head>,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_once: Option<Head>,
    active: Option<Vec<String>>,
}

#[derive(Serialize)]
struct Head {
    key: String,
    instance: String,
    project: String,
    order: String,
    version: u64,
    owner: String,
    source: Option<String>,
    waits: usize,
    preflight: bool,
    #[serde(skip)]
    rank: (i64, i64),
}

// Same opaque join key as tests/e2e/attempt_usage.py. No run capability,
// conversation, model config or raw credential-source ID in the export.
pub(super) fn attempt(run: &str) -> String {
    sha256_hex(&format!("order_attempt:{run}"))[..32].to_owned()
}

impl Sample {
    pub(super) fn new() -> Self {
        Self {
            at_ms: now_ms(),
            heads: Vec::new(),
            move_once: None,
            active: None,
        }
    }

    pub(super) fn head(
        &mut self,
        db: &Connection,
        uid: &str,
        p: &ProjectRecord,
        b: &Board,
        o: &Order,
        rank: (i64, i64),
    ) {
        if self.heads.len() <= LIMIT {
            self.heads.push(Head::capture(db, uid, p, b, o, rank));
        }
    }

    pub(super) fn move_once(
        &mut self,
        db: &Connection,
        uid: &str,
        p: &ProjectRecord,
        b: &Board,
        o: &Order,
        rank: (i64, i64),
    ) {
        self.move_once = Some(Head::capture(db, uid, p, b, o, rank));
    }

    pub(super) fn observe_load(&mut self, db: &Connection) {
        // Unattributed activity (including chats or interrupted attempts)
        // cannot be presumed to have independent capacity.
        self.active = active(db).ok().flatten();
    }
}

impl Head {
    fn capture(
        db: &Connection,
        uid: &str,
        p: &ProjectRecord,
        b: &Board,
        o: &Order,
        rank: (i64, i64),
    ) -> Self {
        let seat = b.seats.get(&o.owner);
        let key = sha256_hex(
            &json!([
                uid,
                o.id,
                o.version,
                o.owner,
                b.appointments.get(&o.owner),
                b.leader,
                b.leader.as_ref().and_then(|id| b.appointments.get(id)),
                seat
            ])
            .to_string(),
        );
        let source = seat
            .and_then(|s| s.source_ref.as_ref())
            .map(|s| sha256_hex(&json!([s.kind, s.source_id, s.revision]).to_string()));
        // Count only direct, otherwise unblocked prerequisites. Never inspect
        // goals, prose, cross-project payloads, or infer a due date.
        let blocker = format!("dependency:{}", o.id);
        let snapshot = format!("missing_snapshot:{}", o.id);
        let waits = b
            .orders
            .iter()
            .filter(|d| {
                d.state == "READY" && d.depends_on.contains(&o.id) && b.dispatch.order(b, d)
            })
            .filter(|d| {
                // A fresh dependency has no snapshot yet. Both blockers
                // describe this one prerequisite, never an unrelated lock.
                let reasons = b.blockers(d, p);
                reasons == [blocker.as_str()] || reasons == [blocker.as_str(), snapshot.as_str()]
            })
            .count();
        Self {
            key,
            instance: uid.into(),
            project: p.name.clone(),
            order: o.id.clone(),
            version: o.version,
            owner: o.owner.clone(),
            source,
            waits,
            rank,
            // The queue scan cannot attest to a Git probe, composition or
            // scope change, or reserve a retry budget for a different head.
            preflight: p.snapshot_id.is_none()
                || o.resuming_scope()
                || o.integration.is_some()
                || o.depends_on.len() > 1
                || !o.snapshot_blockers.is_empty()
                || db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM (
                    SELECT state FROM order_attempts WHERE uid=? AND order_id=?
                    ORDER BY rowid DESC LIMIT 1) WHERE state IN ('waiting','interrupted'))",
                        params![uid, o.id],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(true),
        }
    }
}

fn active(db: &Connection) -> rusqlite::Result<Option<Vec<String>>> {
    let other = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM personal_turns WHERE status='generating')
            OR EXISTS(SELECT 1 FROM direct_turns WHERE status='running')
            OR EXISTS(SELECT 1 FROM order_attempts a WHERE a.ended_ms IS NULL
                AND NOT EXISTS(SELECT 1 FROM work_runs w WHERE w.id=a.run AND w.ended_ms IS NULL))",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if other {
        return Ok(None);
    }
    let mut st =
        db.prepare("SELECT id FROM work_runs WHERE ended_ms IS NULL ORDER BY rowid LIMIT ?")?;
    let ids = st
        .query_map([LIMIT as i64 + 1], |r| Ok(attempt(&r.get::<_, String>(0)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((ids.len() <= LIMIT).then_some(ids))
}

impl History {
    pub(in crate::store) fn configured() -> Option<Self> {
        (std::env::var("MPA_SCHEDULE_REPLAY").as_deref() == Ok("on")).then(Self::default)
    }

    pub(super) fn record(&mut self, mut sample: Sample, project: &str, order: &str, run: &str) {
        // Stable sort retains the scheduler's project tie order.
        sample.heads.sort_by_key(|h| h.rank);
        let Some(actual) = sample
            .heads
            .iter()
            .chain(sample.move_once.iter())
            .find(|h| h.project == project && h.order == order)
            .filter(|_| sample.heads.len() <= LIMIT)
        else {
            self.omitted += self.turns.len() + 1;
            self.turns.clear();
            return;
        };
        // A backwards wall-clock jump invalidates the entire earlier streak.
        // Keep the current claim as the first observation of the new suffix.
        if self
            .turns
            .back()
            .is_some_and(|last| last.sample.at_ms > sample.at_ms)
        {
            self.omitted += self.turns.len();
            self.turns.clear();
        } else if self.turns.len() == LIMIT {
            self.omitted += 1;
            self.turns.pop_front();
        }
        self.turns.push_back(Turn {
            actual: actual.key.clone(),
            attempt: attempt(run),
            sample,
        });
    }

    pub(super) fn page(&self, db: &Connection) -> Result<Value> {
        // A removed or replaced instance invalidates the entire prefix.
        // Never stitch two disjoint eligibility streaks across a gap.
        let mut st = db.prepare(
            "SELECT i.uid FROM project_instances i JOIN projects p
            ON p.name=i.project WHERE p.status NOT IN ('aborted','deleted')",
        )?;
        let live = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let skip = self
            .turns
            .iter()
            .rposition(|t| t.sample.heads.iter().any(|h| !live.contains(&h.instance)))
            .map_or(0, |i| i + 1);
        let turns: Vec<_> = self.turns.iter().skip(skip).collect();
        Ok(json!({"format":"order_turns.v1","omitted":self.omitted + skip,"turns":turns}))
    }
}
