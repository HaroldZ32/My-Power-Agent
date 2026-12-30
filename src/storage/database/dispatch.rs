//! The writer fence is installed in the transaction that creates these
//! ledgers. A partial restore must never silently recreate a lost send fence.
use super::*;

pub(crate) const TABLES: &[&str] = &[
    "dispatch_sources",
    "dispatch_items",
    "dispatch_actions",
    "dispatch_attempts",
    "order_dispatch",
    "project_pauses",
    "order_attempts",
    "order_checkpoints",
    "order_events",
];

// Keep schema and checks together. The canonical SQL is also the contract
// for uniqueness, foreign keys, partial indexes and NULL handling.
const DEFINITIONS: &[(&str, &str)] = &[
    ("dispatch_sources", "CREATE TABLE dispatch_sources(
        id TEXT PRIMARY KEY NOT NULL, issuer TEXT NOT NULL, device TEXT NOT NULL,
        request TEXT NOT NULL, audience TEXT NOT NULL, session TEXT NOT NULL,
        original TEXT NOT NULL, sealed INTEGER NOT NULL DEFAULT 0 CHECK(sealed IN (0,1)),
        created_ms INTEGER NOT NULL, UNIQUE(issuer,device,request))"),
    ("dispatch_items", "CREATE TABLE dispatch_items(
        source TEXT NOT NULL REFERENCES dispatch_sources(id), slot INTEGER NOT NULL CHECK(slot>=0),
        uid TEXT NOT NULL, evidence TEXT NOT NULL, constraints_json TEXT NOT NULL CHECK(json_valid(constraints_json)),
        PRIMARY KEY(source,slot), UNIQUE(uid,source,slot))"),
    ("dispatch_actions", "CREATE TABLE dispatch_actions(
        uid TEXT NOT NULL, source TEXT NOT NULL, slot INTEGER NOT NULL,
        action TEXT NOT NULL CHECK(action IN ('manager','root')),
        operation TEXT NOT NULL, attempt TEXT NOT NULL,
        PRIMARY KEY(uid,source,slot,action), UNIQUE(action,operation),
        FOREIGN KEY(uid,source,slot) REFERENCES dispatch_items(uid,source,slot),
        FOREIGN KEY(action,operation,attempt) REFERENCES dispatch_attempts(action,operation,attempt)
        DEFERRABLE INITIALLY DEFERRED)"),
    ("dispatch_attempts", "CREATE TABLE dispatch_attempts(
        action TEXT NOT NULL, operation TEXT NOT NULL, attempt TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('reserved','sent','unknown','unsent','completed','cancelled')),
        receipt TEXT CHECK(receipt IS NULL OR json_valid(receipt)), created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
        PRIMARY KEY(action,attempt), UNIQUE(action,operation,attempt),
        FOREIGN KEY(action,operation) REFERENCES dispatch_actions(action,operation))"),
    ("order_dispatch", "CREATE TABLE order_dispatch(
        uid TEXT NOT NULL, order_id TEXT NOT NULL, source TEXT, slot INTEGER,
        intent TEXT NOT NULL, constraints_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(constraints_json)),
        reason TEXT, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
        PRIMARY KEY(uid,order_id), UNIQUE(source,slot), CHECK((source IS NULL)=(slot IS NULL)),
        FOREIGN KEY(uid,source,slot) REFERENCES dispatch_items(uid,source,slot))"),
    ("project_pauses", "CREATE TABLE project_pauses(
        uid TEXT PRIMARY KEY NOT NULL, actor TEXT NOT NULL, reason TEXT NOT NULL,
        created_ms INTEGER NOT NULL)"),
    ("order_attempts", "CREATE TABLE order_attempts(
        run TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL, order_id TEXT NOT NULL,
        round INTEGER NOT NULL, owner TEXT NOT NULL, identity TEXT NOT NULL,
        input_version INTEGER NOT NULL, state TEXT NOT NULL, started_ms INTEGER NOT NULL,
        heartbeat_ms INTEGER, host_group INTEGER, progress_ms INTEGER, checkpoint TEXT, waiting_for TEXT,
        retry_ms INTEGER, ended_ms INTEGER)"),
    ("order_attempt_live", "CREATE UNIQUE INDEX order_attempt_live ON order_attempts(uid,order_id,round) WHERE ended_ms IS NULL"),
    ("order_checkpoints", "CREATE TABLE order_checkpoints(
        run TEXT NOT NULL REFERENCES order_attempts(run), digest BLOB NOT NULL CHECK(length(digest)=32),
        PRIMARY KEY(run,digest))"),
    ("order_events", "CREATE TABLE order_events(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, uid TEXT NOT NULL, order_id TEXT NOT NULL,
        kind TEXT NOT NULL, object TEXT NOT NULL, version INTEGER NOT NULL,
        audience TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'pending',
        created_ms INTEGER NOT NULL, visible_ref TEXT, ack_ms INTEGER,
        UNIQUE(uid,order_id,kind,object,version,audience))"),
    ("order_events_pending", "CREATE INDEX order_events_pending ON order_events(state,seq)"),
];

// Writer 56 and 57 databases are valid without this table. Keep their
// canonical definitions independent from the writer 59 migration.
pub(crate) const CALL_ITEMS: &str = "CREATE TABLE dispatch_call_items(
    source_id TEXT NOT NULL REFERENCES dispatch_sources(id),
    protocol INTEGER NOT NULL CHECK(protocol=2),
    op_kind TEXT NOT NULL CHECK(length(op_kind)>0),
    item INTEGER NOT NULL CHECK(typeof(item)='integer' AND item>0),
    operation_id TEXT NOT NULL UNIQUE,
    call_id TEXT REFERENCES chat_calls(id),
    api_ref TEXT,
    question_id TEXT UNIQUE REFERENCES chat_requests(id),
    PRIMARY KEY(source_id,op_kind,item),
    CHECK((call_id IS NOT NULL AND api_ref IS NULL)
       OR (call_id IS NULL AND api_ref IS NOT NULL AND question_id IS NULL))
)";

const WAIT_INDEX:&str="CREATE INDEX IF NOT EXISTS order_attempt_wait ON order_attempts(uid,order_id,retry_ms) WHERE state='unknown' OR retry_ms IS NOT NULL";

pub(crate) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if has_table(db, "dispatch_sources")? {
        db.execute(WAIT_INDEX, [])?;
        return Ok(());
    }
    let tx = db.transaction()?;
    for (_, stmt) in DEFINITIONS {
        tx.execute(stmt, [])?;
    }
    tx.execute(WAIT_INDEX, [])?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [DISPATCH_WRITER],
    )?;
    tx.commit()
}

pub(crate) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let mut sql=db.prepare("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE AND type IN ('table','index','view')")?;
    for &(name, expected) in DEFINITIONS {
        let stored: Option<String> = sql.query_row([name], |r| r.get(0)).optional()?;
        if stored.as_deref() != (writer >= DISPATCH_WRITER).then_some(expected) {
            return Err(incompatible(&format!("invalid dispatch ledger: {name}")));
        }
    }
    let mapping: Option<String> = sql
        .query_row(["dispatch_call_items"], |r| r.get(0))
        .optional()?;
    if mapping.as_deref() != (writer >= AUTONOMY_WRITER).then_some(CALL_ITEMS) {
        return Err(incompatible("invalid dispatch ledger: dispatch_call_items"));
    }
    let mut triggers = db.prepare(
        "SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name=? COLLATE NOCASE",
    )?;
    for &name in TABLES.iter().chain(&["dispatch_call_items"]) {
        if triggers.exists([name])? {
            return Err(incompatible("unexpected dispatch trigger"));
        }
        if (writer >= AUTONOMY_WRITER
            || (writer >= DISPATCH_WRITER && name != "dispatch_call_items"))
            && db
                .prepare(&format!("PRAGMA foreign_key_check({name})"))?
                .exists([])?
        {
            return Err(incompatible(&format!("invalid foreign key in {name}")));
        }
    }
    if writer >= AUTONOMY_WRITER {
        verify_mappings(db)?;
    }
    Ok(())
}

// A foreign key alone cannot distinguish a valid retry from a pointer into a
// different conversation. Check immutable facts only. Live roles, attempts,
// approvals and policy are rechecked when an operation is actually performed.
fn verify_mappings(db: &Connection) -> rusqlite::Result<()> {
    let invalid_chat = db
        .prepare(
            "SELECT 1 FROM dispatch_call_items m
         JOIN dispatch_sources s ON s.id=m.source_id
         JOIN chat_calls c ON c.id=m.call_id
         LEFT JOIN personal_turns t ON t.request_id=s.request
         LEFT JOIN personal_turns u ON u.request_id=c.turn
         LEFT JOIN chat_requests q ON q.id=m.question_id
         WHERE s.sealed!=1 OR s.issuer!='0' OR s.device!='local'
            OR s.audience IS NOT t.identity OR s.session IS NOT c.session
            OR s.session IS NOT t.body->>'session' OR s.original IS NOT t.body->>'text'
            OR t.body->>'dispatch_protocol' IS NOT 2 OR t.body->>'parent_turn' IS NOT NULL
            OR t.body->>'source' IS NOT 'local_human_composer' OR t.body->>'$.to.identity' IS NOT s.audience
            OR u.identity IS NOT s.audience
            OR (c.turn!=s.request AND (u.body->>'parent_turn' IS NOT s.request
                OR u.body->>'session' IS NOT s.session OR u.body->>'resume_id' IS NOT c.turn
                OR (m.question_id IS NOT NULL AND u.body->>'root_question_id' IS NOT m.question_id)))
            OR (m.op_kind='root' AND c.tool NOT IN ('chat_goal','chat_order'))
            OR (m.question_id IS NOT NULL AND
                (q.turn IS NOT s.request OR q.session IS NOT s.session
                 OR q.identity IS NOT s.audience OR q.body->>'root_question_id' IS NOT q.id))",
        )?
        .exists([])?;
    if invalid_chat {
        return Err(incompatible("invalid dispatch conversation binding"));
    }

    // secretary_requests persists even when the original project has been
    // removed. Its key is minted by the server and its input is the original
    // structured request, not a second copy supplied by a tool.
    let invalid_api = db
        .prepare(
            "SELECT 1 FROM dispatch_call_items m
         JOIN dispatch_sources s ON s.id=m.source_id
         LEFT JOIN secretary_requests a ON a.op=m.api_ref
         WHERE m.api_ref IS NOT NULL AND (
            s.sealed!=1 OR s.original IS NOT a.input
            OR a.body->>'dispatch_protocol' IS NOT 2 OR a.body->>'source_id' IS NOT s.id
            OR a.body->>'issuer' IS NOT s.issuer OR a.body->>'device' IS NOT s.device
            OR a.body->>'request_id' IS NOT s.request OR a.body->>'session' IS NOT s.session
            OR a.body->>'audience' IS NOT s.audience)",
        )?
        .exists([])?;
    if invalid_api {
        return Err(incompatible("invalid dispatch API binding"));
    }

    // A segmented proposal has no card or mapped call until final review.
    // Preserve the previous writer's validation before the table exists.
    let staged = if has_table(db, "staffing_drafts")? {
        "AND NOT EXISTS(SELECT 1 FROM staffing_drafts d WHERE d.source_id=s.id
          AND d.parent_turn=t.request_id AND d.op_kind='chat_staffing:seats'
          AND d.root_question_id IS NULL AND d.draft_revision=1 AND s.sealed=1
          AND s.original=t.body->>'text' AND t.body->>'source'='local_human_composer'
          AND t.body->>'$.to.identity'=s.audience AND t.body->>'parent_turn' IS NULL)"
    } else {
        ""
    };
    let missing = db.prepare(&format!(
        "SELECT 1 FROM dispatch_sources s JOIN personal_turns t ON t.request_id=s.request
         WHERE s.issuer='0' AND s.device='local' AND t.body->>'dispatch_protocol'=2
         AND NOT EXISTS(SELECT 1 FROM dispatch_call_items m WHERE m.source_id=s.id AND m.call_id IS NOT NULL)
         {staged}
         UNION ALL
         SELECT 1 FROM secretary_requests a WHERE a.body->>'dispatch_protocol'=2
         AND a.body->>'source_id' IS NOT NULL
         AND NOT EXISTS(SELECT 1 FROM dispatch_call_items m
             WHERE m.source_id=a.body->>'source_id' AND m.api_ref=a.op)
         UNION ALL
         SELECT 1 FROM dispatch_items i LEFT JOIN dispatch_call_items m
             ON m.source_id=i.source AND m.op_kind='root' AND m.item=i.slot+1
         WHERE (i.constraints_json->>'dispatch_protocol'=2
                OR EXISTS(SELECT 1 FROM dispatch_call_items x WHERE x.source_id=i.source))
         AND (m.operation_id IS NOT i.evidence OR i.constraints_json->>'dispatch_protocol' IS NOT 2)"
    ))?.exists([])?;
    if missing {
        return Err(incompatible("missing dispatch item binding"));
    }
    Ok(())
}
