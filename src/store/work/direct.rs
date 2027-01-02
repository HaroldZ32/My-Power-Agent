//! Private mail never enters project feeds. Only an explicit reply to a
//! delegated inquiry can complete that specific private matter.
//! Access is indexed by the immutable person identity, including for the human.
use super::*;
use address::{Address, Contact};
pub(in crate::store) mod dialogue;
mod read;
pub(in crate::store::work) use read::{reference as check_reference, unread as unread_count};

pub(in crate::store) fn remind(db: &Connection, actor: &str, value: &mut Value) -> Result<()> {
    if !value.is_object() {
        return Ok(());
    }
    let pending: i64 = db.query_row(
        "SELECT count(*) FROM direct_parties p JOIN contact_directory c USING(identity)
        WHERE c.agent=? AND p.recipient=1 AND p.read_ms IS NULL",
        [actor],
        |r| r.get(0),
    )?;
    if pending > 0 {
        value["direct_unread"] = json!(pending);
    }
    Ok(())
}

impl Store {
    pub(in crate::store::work) fn direct_run(
        &mut self,
        run: &str,
        actor: &str,
        op: &str,
        request: &Value,
    ) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let me = address::person(&tx, actor)?;
        let current:Option<(String,Option<String>)>=tx.query_row(
            "SELECT w.project,e.claim->>'required_input_pin' FROM work_runs w JOIN run_environments e ON w.id=e.run
            JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
            JOIN projects p ON p.name=w.project AND p.status IN ('paused','active')
            WHERE w.id=? AND w.owner=? AND e.claim->>'owner_identity'=? AND w.ended_ms IS NULL AND w.result IS NULL
            AND NOT EXISTS(SELECT 1 FROM meeting_runs WHERE run=w.id)",
            params![run,actor,me.address.identity],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((project, pin)) = current else {
            return conflict("stale_run");
        };
        if op == "direct" && joint_member::bound(&tx, run)? {
            return invalid("run_operation_denied");
        }
        if let Some(pin) = pin {
            if !relation::required::run_current(&tx, &project, run, &pin)? {
                return conflict(relation::required::BLOCKED);
            }
        }
        if op == "direct"
            && matches!(request["action"].as_str(), Some("send" | "ack"))
            && interaction::decision(&tx, run)?["confirmed"] == true
        {
            return conflict("run_submission_locked");
        }
        let result = match op {
            "contacts" => ControlOutcome::plain(address::directory(&tx, actor, request)?),
            "direct" => exchange(&tx, &me, self.capacity, request)?,
            "notice" => ControlOutcome::plain(json!(read::unread(&tx, &me.address.identity)?)),
            _ => return invalid("invalid_direct_request"),
        };
        tx.commit()?;
        Ok(result)
    }
}

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "direct_envelopes")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE direct_envelopes(
            seq INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT NOT NULL UNIQUE,
            thread_id TEXT NOT NULL, body TEXT NOT NULL, created_ms INTEGER NOT NULL);
         CREATE INDEX direct_thread ON direct_envelopes(thread_id,seq);
         CREATE TABLE direct_parties(
            identity TEXT NOT NULL, seq INTEGER NOT NULL REFERENCES direct_envelopes(seq),
            recipient INTEGER NOT NULL CHECK(recipient IN (0,1)), read_ms INTEGER,
            CHECK(recipient=1 OR read_ms IS NULL), PRIMARY KEY(identity,seq));
         CREATE INDEX direct_unread ON direct_parties(identity,seq)
            WHERE recipient=1 AND read_ms IS NULL;
         CREATE INDEX direct_audience ON direct_parties(seq,identity);
         CREATE TABLE direct_receipts(
            identity TEXT NOT NULL, request_id TEXT NOT NULL, digest TEXT NOT NULL,
            response TEXT NOT NULL, PRIMARY KEY(identity,request_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::DIRECT_WRITER],
    )?;
    tx.commit()
}

fn fields(r: &Value, allowed: &[&str]) -> Result<()> {
    if r.as_object().is_none_or(|m| {
        m.keys()
            .any(|k| k != "action" && !allowed.contains(&k.as_str()))
    }) {
        return invalid("invalid_direct_request");
    }
    Ok(())
}

impl Store {
    pub(in crate::store) fn direct_messages(
        &mut self,
        actor: &str,
        r: &Value,
    ) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let me = address::person(&tx, actor)?;
        let result = exchange(&tx, &me, self.capacity, r)?;
        tx.commit()?;
        Ok(result)
    }
}

pub(super) fn exchange(
    db: &Connection,
    me: &Contact,
    capacity: i64,
    r: &Value,
) -> Result<ControlOutcome> {
    let identity = &me.address.identity;
    let action = field(r, "action")?;
    match action {
        "list" | "get" | "inbox" => {
            return Ok(ControlOutcome::plain(read::view(db, me, r, action)?))
        }
        "policy.get" | "policy.preview" if me.address.id == "0" => {
            return Ok(ControlOutcome::plain(dialogue::preview(db, r)?))
        }
        "policy.set" | "policy.revoke" if me.address.id == "0" => {}
        "send" => fields(r, &["to", "text", "reply_to", "reference", "request_id"])?,
        "ack" => fields(r, &["message_id", "request_id"])?,
        _ => return invalid("invalid_direct_action"),
    }
    let key = field(r, "request_id")?;
    validate_request_id(key)?;
    let digest = sha256_hex(&r.to_string());
    if let Some((prior, v)) = db
        .query_row(
            "SELECT digest,response FROM direct_receipts WHERE identity=? AND request_id=?",
            params![identity, key],
            |row| Ok((row.get::<_, String>(0)?, stored_json(row.get(1)?)?)),
        )
        .optional()?
    {
        check_request_match(&prior, &digest)?;
        return Ok(ControlOutcome::plain(v));
    }
    let mut result = match action {
        "send" => send(db, me, capacity, r)?,
        "policy.set" | "policy.revoke" => dialogue::change(db, r)?,
        _ => ack(db, identity, field(r, "message_id")?)?,
    };
    result.value["request_id"] = json!(key);
    db.execute(
        "INSERT INTO direct_receipts VALUES(?,?,?,?)",
        params![identity, key, digest, result.value.to_string()],
    )?;
    Ok(result)
}

fn ack(db: &Connection, identity: &str, message: &str) -> Result<ControlOutcome> {
    let (seq, prior, sender, author): (i64, Option<i64>, String, String) = db
        .query_row(
            "SELECT p.seq,p.read_ms,e.body->>'$.from.address.id',e.body->>'$.from.address.identity'
         FROM direct_envelopes e JOIN direct_parties p USING(seq)
         WHERE e.message_id=? AND p.identity=? AND p.recipient=1",
            params![message, identity],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound("direct_message_not_found".into()))?;
    let read_ms = prior.unwrap_or_else(now_ms);
    let mut out = ControlOutcome::plain(
        json!({"status":"read","kind":"direct","message_id":message,"read_ms":read_ms}),
    );
    if prior.is_none() {
        db.execute(
            "UPDATE direct_parties SET read_ms=? WHERE seq=? AND identity=? AND read_ms IS NULL",
            params![read_ms, seq, identity],
        )?;
        match address::person(db, &sender) {
            Ok(me) if me.address.identity == author => {
                out.wake = Some((Wake::Direct, vec![sender]))
            }
            Err(e @ Error::Storage(_)) => return Err(e),
            _ => {}
        }
    }
    Ok(out)
}

fn reply_thread(
    db: &Connection,
    key: &str,
    identity: &str,
    parties: &BTreeSet<String>,
) -> Result<String> {
    let (seq, thread) = db
        .query_row(
            "SELECT d.seq,d.thread_id FROM direct_envelopes d JOIN direct_parties p USING(seq)
        WHERE d.message_id=? AND p.identity=?",
            params![key, identity],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound("direct_message_not_found".into()))?;
    let mut query = db.prepare("SELECT identity FROM direct_parties WHERE seq=?")?;
    let previous = query
        .query_map([seq], |row| row.get(0))?
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    if &previous != parties {
        return conflict("direct_audience_changed");
    }
    Ok(thread)
}

fn send(db: &Connection, me: &Contact, capacity: i64, r: &Value) -> Result<ControlOutcome> {
    let text = field(r, "text")?;
    let recipients = r["to"]
        .as_array()
        .filter(|a| (1..=32).contains(&a.len()))
        .ok_or_else(|| Error::Request("invalid_direct_recipients".into()))?;
    let mut parties = BTreeSet::from([me.address.identity.clone()]);
    let mut contacts = Vec::new();
    for value in recipients {
        let address: Address = serde_json::from_value(value.clone())
            .map_err(|_| Error::Request("invalid_address".into()))?;
        let dest = address::check(db, &me.address.id, &address)?;
        if !parties.insert(address.identity.clone()) {
            return invalid("duplicate_or_self_recipient");
        }
        if read::unread(db, &address.identity)? >= capacity {
            return conflict("direct_mailbox_full");
        }
        contacts.push(dest);
    }
    let reply = r
        .get("reply_to")
        .map(|_| field(r, "reply_to"))
        .transpose()?;
    let thread = match reply {
        Some(key) => reply_thread(db, key, &me.address.identity, &parties)?,
        None => mint_random_hex(16)?,
    };
    if let Some(source) = r.get("reference") {
        fields(source, &["project", "instance", "order_id", "version"])?;
        if source.get("action").is_some() || read::reference(db, &me.address.id, source)?.is_none()
        {
            return conflict("direct_reference_unavailable");
        }
    }
    let id = mint_random_hex(16)?;
    let at = now_ms();
    let body =
        json!({"from":me,"to":contacts,"text":text,"reply_to":reply,"reference":r["reference"]});
    db.execute(
        "INSERT INTO direct_envelopes(message_id,thread_id,body,created_ms) VALUES(?,?,?,?)",
        params![id, thread, body.to_string(), at],
    )?;
    let seq = db.last_insert_rowid();
    for identity in &parties {
        db.execute(
            "INSERT INTO direct_parties(identity,seq,recipient) VALUES(?,?,?)",
            params![identity, seq, identity != &me.address.identity],
        )?;
    }
    if contacts.iter().any(|to| to.address.id == "0") {
        secretary::briefing::unread(db, seq, at)?;
    }
    let mut outcome = ControlOutcome::plain(json!({"status":"delivered","kind":"direct",
        "message_id":id,"thread_id":thread,"seq":seq,"created_ms":at,"recipients":contacts.len()}));
    outcome.wake = Some((
        Wake::Direct,
        contacts.into_iter().map(|c| c.address.id).collect(),
    ));
    if let Some(key) = reply {
        if personal::inquiry::respond(db, key, &body, &outcome.value)? {
            ack(db, field(&body["to"][0]["address"], "identity")?, &id)?;
            outcome.events.push(StoreEvent {
                kind: "personal_changed".into(),
                project_name: String::new(),
                agent_id: None,
                payload: json!({}),
            });
        } else if secretary::inquiries::respond(db, key, &body, &outcome.value)? {
            ack(db, field(&body["to"][0]["address"], "identity")?, &id)?;
            outcome.events.push(StoreEvent {
                kind: "secretary_changed".into(),
                project_name: String::new(),
                agent_id: None,
                payload: json!({}),
            });
        } else {
            // Stamp one-shot `chat_message` (`from = human:0`) reply completion without
            // reading/forwarding private DM text or clearing user-0's unread marker.
            personal::message::note_direct_reply(db, key, &body, &outcome.value, at)?;
        }
    }
    Ok(outcome)
}
