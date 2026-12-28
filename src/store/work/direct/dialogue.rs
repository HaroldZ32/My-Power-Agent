//! One permission binds one recipient to one sender, appointment and runtime.
//! Reserve before launch. Failed or interrupted turns stay unread and are never
//! retried by a restart, a receipt, or another wake-up.
use super::*;

// Keep the writer-42 permission rows for historical backup verification.
// No active reply reads a sender, allowance or expiry from that table.
pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "direct_permissions")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE direct_permissions(
            identity TEXT PRIMARY KEY, agent TEXT NOT NULL, version INTEGER NOT NULL,
            body TEXT NOT NULL, budget INTEGER NOT NULL CHECK(budget>=0),
            deadline INTEGER NOT NULL, through_seq INTEGER NOT NULL);
         CREATE TABLE direct_turns(
            id TEXT PRIMARY KEY, identity TEXT NOT NULL, seq INTEGER NOT NULL REFERENCES direct_envelopes(seq),
            version INTEGER NOT NULL, status TEXT NOT NULL, body TEXT NOT NULL, created_ms INTEGER NOT NULL,
            UNIQUE(identity,seq));
         CREATE UNIQUE INDEX direct_one_running ON direct_turns(status) WHERE status='running';"
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::DIALOGUE_WRITER],
    )?;
    tx.commit()
}

pub(in crate::store) fn initialize_reply_scopes(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "direct_reply_scopes")? {
        return Ok(());
    }
    // Never widen a finite or exhausted legacy grant. Even an old positive
    // remainder cannot authorize a new reply after migration.
    let tx = db.transaction()?;
    tx.execute(database::REPLY_SCOPE_SCHEMA, [])?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::REPLY_SCOPE_WRITER],
    )?;
    tx.commit()
}

fn address_at(db: &Connection, r: &Value, key: &str) -> Result<Address> {
    let address: Address = serde_json::from_value(r[key].clone())
        .map_err(|_| Error::Request("invalid_address".into()))?;
    address::check(db, "0", &address)?;
    Ok(address)
}

fn binding(db: &Connection, r: &Value) -> Result<Value> {
    bind(db, r, false)
}

pub(in crate::store::work) fn inquiry_scope(db: &Connection, r: &Value) -> Result<Value> {
    bind(db, r, true)
}

pub(in crate::store::work) fn message_reply_scope(db: &Connection, r: &Value) -> Result<Value> {
    bind(db, r, true)
}

fn bind(db: &Connection, r: &Value, chat: bool) -> Result<Value> {
    let to = address_at(db, r, "to")?;
    let from = address_at(db, r, "from")?;
    if to.id == "0"
        || from.id == to.id
        || !matches!(from.role.as_str(), "human" | "person" | "secretary")
    {
        return invalid("invalid_dialogue_parties");
    }
    let id = &to.id;
    let is_sec_chat = chat && from.role == "secretary";
    let is_human_chat = chat && from.id == "0" && from.role == "human";
    if (chat && !is_sec_chat && !is_human_chat)
        || (is_sec_chat && to.role != "person")
        || (is_human_chat && !matches!(to.role.as_str(), "person" | "leader" | "manager"))
        || (from.role == "secretary"
            && !chat
            && (to.role != "person"
                || !secretary::inquiries::is_leader(db, field(r, "project")?, id)?))
    {
        return invalid("invalid_inquiry_grant");
    }
    let (appointment, seat) = if matches!(to.role.as_str(), "secretary" | "manager") {
        if r["project"].is_string() {
            return invalid("unexpected_project");
        }
        let (v, s) = roles::service_seat(db, &to.role)?;
        (json!({"service":v}), s)
    } else {
        let name = field(r, "project")?;
        validate_project_name(name)?;
        if to.project.as_deref().is_some_and(|p| p != name) {
            return invalid("invalid_dialogue_project");
        }
        let p = Store::query_project(db, name)?
            .filter(|p| p.status == "active")
            .ok_or_else(|| Error::NotFound("dialogue_seat_unavailable".into()))?;
        let board = Board::load(db, &p)?;
        if (is_sec_chat || to.role == "leader") && !board.leader(id) {
            return conflict("stale_leader");
        }
        let seat = board
            .seats
            .get(id)
            .filter(|_| !board.runtime_errors.contains_key(id))
            .ok_or_else(|| Error::Conflict("dialogue_seat_unavailable".into()))?;
        let member = p.members.iter().find(|m| &m.agent_id == id);
        (
            json!({"instance":knowledge::uid(db,name)?,"appointment":board.appointments.get(id),
            "hired":member.map(|m|m.hired_ms),"leader":board.leader(id)}),
            seat.clone(),
        )
    };
    Ok(json!({"to":to,"from":from,"project":r["project"],"appointment":appointment,"seat":seat}))
}

fn version(db: &Connection, identity: &str) -> Result<i64> {
    // Fence off every preview issued before the upgrade, including a
    // preview of a revoked or exhausted legacy policy.
    Ok(db.query_row(
        "SELECT coalesce((SELECT version FROM direct_reply_scopes WHERE identity=?1),
                         (SELECT version+1 FROM direct_permissions WHERE identity=?1),0)",
        [identity],
        |r| r.get(0),
    )?)
}

pub(super) fn preview(db: &Connection, r: &Value) -> Result<Value> {
    if r["action"] == "policy.get" {
        fields(r, &["to"])?;
        let identity = field(&r["to"], "identity")?;
        return Ok(json!({"version":version(db,identity)?}));
    }
    fields(r, &["to", "from", "project"])?;
    let scope = binding(db, r)?;
    let identity = field(&scope["to"], "identity")?;
    let current = db
        .query_row(
            "SELECT deadline,body FROM direct_reply_scopes WHERE identity=? AND body IS NOT NULL",
            [identity],
            |row| {
                Ok(json!({"deadline_ms":row.get::<_,Option<i64>>(0)?,
                    "from":stored_json(row.get(1)?)?["from"]}))
            },
        )
        .optional()?;
    Ok(
        json!({"scope":sha256_hex(&scope.to_string()),"version":version(db,identity)?,
        "harness":scope["seat"]["harness"],"model":scope["seat"]["model"],"current":current}),
    )
}

pub(super) fn change(db: &Connection, r: &Value) -> Result<ControlOutcome> {
    if r.get("budget").is_some() {
        return invalid("upgrade_client_direct_reply_scope");
    }
    let revoke = r["action"] == "policy.revoke";
    let to = address_at(db, r, "to")?;
    let prev = version(db, &to.identity)?;
    if r["version"] != prev {
        return conflict("stale_dialogue_policy");
    }
    let (body, deadline) = if revoke {
        fields(r, &["to", "version", "request_id"])?;
        if prev == 0 {
            return conflict("missing_dialogue_policy");
        }
        (None, None)
    } else {
        fields(
            r,
            &[
                "to",
                "from",
                "project",
                "scope",
                "seconds",
                "version",
                "request_id",
            ],
        )?;
        let body = binding(db, r)?;
        if r["scope"] != sha256_hex(&body.to_string()) {
            return conflict("stale_dialogue_policy");
        }
        let now = now_ms();
        let deadline = r
            .get("seconds")
            .map(|seconds| {
                let seconds = integer(
                    Some(seconds),
                    1,
                    (i64::MAX - now) / 1000,
                    "invalid_dialogue_duration",
                )?;
                Ok::<_, Error>(now + seconds * 1000)
            })
            .transpose()?;
        (Some(body.to_string()), deadline)
    };
    let version = prev
        .checked_add(1)
        .ok_or_else(|| Error::Conflict("stale_dialogue_policy".into()))?;
    db.execute(
        "INSERT INTO direct_reply_scopes(identity,agent,version,body,deadline,through_seq)
        VALUES(?1,?2,?3,?4,?5,(SELECT coalesce(max(seq),0) FROM direct_envelopes))
        ON CONFLICT(identity) DO UPDATE SET agent=excluded.agent,version=excluded.version,
        body=excluded.body,deadline=excluded.deadline,through_seq=excluded.through_seq",
        params![to.identity, to.id, version, body, deadline],
    )?;
    let mut result = ControlOutcome::plain(json!({"status":if revoke{"revoked"}else{"enabled"},
        "version":version,"deadline_ms":deadline}));
    result.wake = Some((Wake::Direct, vec![]));
    Ok(result)
}

fn still_current(db: &Connection, scope: &Value, chat: bool) -> Result<bool> {
    match bind(db, scope, chat) {
        Ok(v) => Ok(v == *scope),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(false),
    }
}

// An unanswered pre-upgrade envelope lacks its own permission marker.
// Do not infer consent from a deadline or a newer decision on its parent.
const CHAT_REPLIES: &str =
    "SELECT i.seq,i.message,json_remove(i.scope,'$.reply_protocol') AS scope,
        nullif(i.deadline,0) AS deadline
    FROM chat_inquiries i
    JOIN chat_requests q ON q.id=i.request AND q.session=i.session
    JOIN chat_sessions s ON s.session=i.session AND s.identity=q.identity
    JOIN direct_envelopes d ON d.seq=i.seq AND d.message_id=i.message
    WHERE i.answered_ms IS NULL AND q.state='done' AND q.body->>'$.effect.immediate'=1
      AND i.scope->>'$.reply_protocol'=1";

pub(in crate::store::work) fn next(
    db: &Connection,
    schedule: Option<(&[String], Option<&str>)>,
) -> Result<Value> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM direct_turns WHERE status='running')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(Value::Null);
    }
    let mut query = db.prepare(
        // Positive versions belong to standing permissions. Version zero
        // is valid only for the exact envelope in a live chat session.
        &format!("WITH replies AS ({CHAT_REPLIES}), permissions(identity,agent,version,body,deadline,through_seq,only_seq) AS (
           SELECT identity,agent,version,body,deadline,through_seq,NULL FROM direct_reply_scopes WHERE body IS NOT NULL
           UNION ALL
           SELECT i.scope->>'$.to.identity',i.scope->>'$.to.id',0,i.scope,i.deadline,i.seq-1,i.seq
           FROM replies i
         )
         SELECT a.identity,a.version,a.body,a.deadline,d.seq,d.message_id,d.body
         FROM permissions a JOIN direct_parties p ON p.identity=a.identity
            AND p.seq>a.through_seq AND p.recipient=1 AND p.read_ms IS NULL
            AND ((a.version=0 AND p.seq=a.only_seq) OR (a.version>0 AND NOT EXISTS(
                SELECT 1 FROM chat_inquiries WHERE seq=p.seq)))
         JOIN direct_envelopes d ON d.seq=p.seq
         WHERE (a.deadline IS NULL OR a.deadline>?1) AND json_array_length(d.body,'$.to')=1
         AND d.body->>'reply_to' IS NULL
         AND d.body->>'$.from.address.identity'=a.body->>'$.from.identity'
         AND d.body->'$.to[0].address'=a.body->'to'
         AND NOT EXISTS(SELECT 1 FROM work_runs WHERE owner=a.agent AND ended_ms IS NULL)
         AND NOT EXISTS(SELECT 1 FROM personal_turns WHERE status='generating' AND body->>'$.to.id'=a.agent)
         AND NOT EXISTS(SELECT 1 FROM project_members m JOIN work_boards b ON b.project=m.project_name
             JOIN json_each(b.body,'$.orders') o
             WHERE m.agent_id=a.agent AND o.value->>'owner'=a.agent AND o.value->>'state'='RUNNING')
         AND NOT EXISTS(SELECT 1 FROM direct_turns t WHERE t.identity=p.identity AND t.seq=p.seq)
         ORDER BY d.seq"),
    )?;
    let mut rows = query.query([now_ms()])?;
    while let Some(row) = rows.next()? {
        let scope = stored_json(row.get(2)?)?;
        let id = field(&scope["to"], "id")?;
        if schedule.is_some_and(|(deferred, _)| deferred.iter().any(|agent| agent == id)) {
            continue;
        }
        let version: i64 = row.get(1)?;
        let message: String = row.get(5)?;
        if !still_current(db, &scope, version == 0)?
            || (version != 0 && !secretary::inquiries::active(db, &message, &scope)?)
        {
            continue;
        }
        // The daemon acquires the same per-agent gate used at resident dispatch
        // before coming back to recheck all database conditions and reserve this envelope.
        if schedule.is_some_and(|(_, reserved)| reserved != Some(id)) {
            return Ok(json!({"idle_candidate":id}));
        }
        let identity: String = row.get(0)?;
        let deadline: Option<i64> = row.get(3)?;
        let seq: i64 = row.get(4)?;
        let incoming = stored_json(row.get(6)?)?;
        let run = format!("DM-{}", mint_random_hex(16)?);
        let owner = &scope["to"]["id"];
        let record = json!({"owner":owner,"message_id":message});
        if version != 0 {
            db.execute(
                "UPDATE direct_reply_scopes SET through_seq=? WHERE identity=?",
                params![seq, identity],
            )?;
        }
        db.execute(
            "INSERT INTO direct_turns VALUES(?,?,?,?,'running',?,?)",
            params![run, identity, seq, version, record.to_string(), now_ms()],
        )?;
        return Ok(
            json!({"run":run,"owner":owner,"seat":scope["seat"],"deadline_ms":deadline,
            "service_version":scope["appointment"]["service"],
            "dialogue":{"role":scope["to"]["role"],"from":scope["from"]["id"],"text":incoming["text"]}}),
        );
    }
    Ok(Value::Null)
}

pub(in crate::store::work) fn active(db: &Connection, run: &str) -> Result<Option<Value>> {
    let data=db.query_row(
        &format!("WITH replies AS ({CHAT_REPLIES}) SELECT CASE WHEN t.version=0 THEN i.scope ELSE a.body END,t.body,t.version FROM direct_turns t
         JOIN direct_parties p USING(identity,seq)
         LEFT JOIN direct_reply_scopes a ON a.identity=t.identity AND a.version=t.version
         LEFT JOIN replies i ON i.seq=t.seq AND i.message=t.body->>'message_id'
         WHERE t.id=?1 AND t.status='running' AND t.body->>'finished' IS NULL AND p.recipient=1 AND p.read_ms IS NULL
         AND ((t.version>0 AND a.body IS NOT NULL AND (a.deadline IS NULL OR a.deadline>?2))
          OR (t.version=0 AND i.seq IS NOT NULL AND (i.deadline IS NULL OR i.deadline>?2)))"),
        params![run,now_ms()],|r|Ok((stored_json(r.get(0)?)?,stored_json(r.get(1)?)?,r.get::<_,i64>(2)?))).optional()?;
    let Some((scope, mut turn, version)) = data else {
        return Ok(None);
    };
    if !still_current(db, &scope, version == 0)?
        || (version != 0 && !secretary::inquiries::active(db, field(&turn, "message_id")?, &scope)?)
    {
        return Ok(None);
    }
    turn["from"] = scope["from"].clone();
    Ok(Some(turn))
}

// The running row reserves the owner independently of the message receipt.
// Only the scheduler observes host process groups, never a tool caller.
pub(in crate::store::work) fn started(
    db: &Connection,
    run: &str,
    group: u32,
) -> Result<ControlOutcome> {
    if group <= 1
        || group > i32::MAX as u32
        || db.execute(
            "UPDATE direct_turns SET body=json_set(body,'$.pgid',?)
         WHERE id=? AND status='running' AND body->>'pgid' IS NULL AND body->>'finished' IS NULL",
            params![group, run],
        )? != 1
    {
        return conflict("stale_dialogue");
    }
    Ok(ControlOutcome::plain(json!({})))
}

pub(in crate::store::work) fn stopped(db: &Connection, run: &str) -> Result<ControlOutcome> {
    if db.execute(
        "UPDATE direct_turns SET status=body->>'finished'
         WHERE id=? AND status='running' AND body->>'finished' IS NOT NULL",
        [run],
    )? != 1
    {
        return conflict("stale_dialogue");
    }
    Ok(ControlOutcome::plain(json!({})))
}

pub(in crate::store::work) fn interrupt(db: &Connection) -> Result<Option<Value>> {
    // Never replay an interrupted turn. Keep a staged outcome even if the daemon
    // stopped before recording host exit. At most one turn can be running.
    db.execute(
        "UPDATE direct_turns SET body=json_set(body,'$.finished',COALESCE(body->>'finished','interrupted')),
         status=CASE WHEN body->>'pgid' IS NULL THEN COALESCE(body->>'finished','interrupted')
                     ELSE 'running' END WHERE status='running'",
        [],
    )?;
    Ok(db
        .query_row(
            "SELECT id, body->>'owner', body->>'pgid' FROM direct_turns WHERE status='running'",
            [],
            |row| {
                Ok(
                    json!({"run":row.get::<_,String>(0)?,"owner":row.get::<_,String>(1)?,
                         "dialogue_group":row.get::<_,i32>(2)?}),
                )
            },
        )
        .optional()?)
}

impl Store {
    pub(in crate::store::work) fn finish_dialogue(
        &mut self,
        run: &str,
        result: &Value,
    ) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let mut outcome = ControlOutcome::plain(json!({}));
        let mut status = "cancelled";
        if let Some(turn) = active(&tx, run)? {
            status = "skipped";
            if result["action"] == "reply"
                && field(result, "text").is_ok()
                && result.as_object().is_some_and(|m| m.len() == 2)
            {
                let me = address::person(&tx, field(&turn, "owner")?)?;
                let send = json!({"action":"send","to":[turn["from"]],"reply_to":turn["message_id"],
                    "text":result["text"],"request_id":run});
                match exchange(&tx, &me, self.capacity, &send) {
                    Ok(delivery) => {
                        ack(&tx, &me.address.identity, field(&turn, "message_id")?)?;
                        outcome = delivery;
                        status = "replied";
                    }
                    Err(e @ Error::Storage(_)) => return Err(e),
                    Err(_) => status = "undelivered",
                }
            } else if result["action"] != "skip" {
                status = "failed";
            }
        }
        if tx.execute(
            "UPDATE direct_turns SET body=json_set(body,'$.finished',?)
             WHERE id=? AND status='running' AND body->>'finished' IS NULL",
            params![status, run],
        )? != 1
        {
            return conflict("stale_dialogue");
        }
        tx.commit()?;
        outcome.value["turn"] = json!(status);
        Ok(outcome)
    }
}
