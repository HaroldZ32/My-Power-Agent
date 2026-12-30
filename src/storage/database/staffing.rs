//! Writer 60 separates queue order from chat history. The same definitions
//! are used for installation and offline validation, including partial indexes.
use super::*;
use rusqlite::OptionalExtension;

pub(crate) const TABLES: &[&str] = &[
    "personal_queue_clock",
    "personal_host_slots",
    "personal_control_receipts",
    "staffing_drafts",
];

const OBJECTS: &[(&str, &str)] = &[
    ("personal_queue_clock", "CREATE TABLE personal_queue_clock(
        slot INTEGER PRIMARY KEY CHECK(slot=1), last_seq INTEGER NOT NULL CHECK(typeof(last_seq)='integer' AND last_seq>=0))"),
    ("personal_queue", "CREATE UNIQUE INDEX personal_queue ON personal_turns(identity,queue_seq) WHERE status='queued'"),
    ("personal_host_slots", "CREATE TABLE personal_host_slots(
        identity TEXT PRIMARY KEY NOT NULL, request_id TEXT NOT NULL REFERENCES personal_turns(request_id),
        round INTEGER NOT NULL CHECK(round>=0), attempt INTEGER NOT NULL CHECK(attempt>0),
        phase TEXT NOT NULL CHECK(phase IN ('starting','running','stopping','reconcile')),
        host_ref TEXT NOT NULL UNIQUE, process_ref TEXT, next_check_ms INTEGER)"),
    ("personal_host_checks", "CREATE INDEX personal_host_checks ON personal_host_slots(phase,next_check_ms)"),
    ("staffing_drafts", "CREATE TABLE staffing_drafts(
        draft_ref TEXT NOT NULL, draft_revision INTEGER NOT NULL CHECK(draft_revision>0),
        source_id TEXT NOT NULL REFERENCES dispatch_sources(id), op_kind TEXT NOT NULL, item INTEGER NOT NULL CHECK(item>0),
        identity TEXT NOT NULL, session TEXT NOT NULL, audience TEXT NOT NULL,
        parent_turn TEXT NOT NULL REFERENCES personal_turns(request_id), instance TEXT NOT NULL,
        operation_id TEXT NOT NULL, root_question_id TEXT REFERENCES chat_requests(id),
        format TEXT NOT NULL CHECK(format='staffing.seats.v1'),
        phase TEXT NOT NULL CHECK(phase IN ('editing','collecting','needs_input','needs_review','blocked','obsolete','applied','cancelled')),
        seats TEXT NOT NULL CHECK(json_type(seats)='array'), missing TEXT CHECK(json_type(missing)='array'),
        selections TEXT NOT NULL CHECK(json_valid(selections)), discovery TEXT CHECK(json_valid(discovery)),
        patch_digest TEXT NOT NULL, created_ms INTEGER NOT NULL,
        PRIMARY KEY(draft_ref,draft_revision), UNIQUE(source_id,op_kind,item,draft_revision))"),
    ("personal_control_receipts", "CREATE TABLE personal_control_receipts(
        identity TEXT NOT NULL, request_id TEXT NOT NULL, control_id TEXT NOT NULL UNIQUE,
        session TEXT NOT NULL, audience TEXT NOT NULL, digest TEXT NOT NULL,
        action_kind TEXT NOT NULL CHECK(action_kind IN ('stop','withdraw','resume_draft','repreview')),
        activity_ref TEXT NOT NULL, version INTEGER NOT NULL, parent_turn TEXT NOT NULL REFERENCES personal_turns(request_id),
        draft_ref TEXT, draft_revision INTEGER, card_ref TEXT REFERENCES chat_requests(id),
        resume_id TEXT REFERENCES personal_turns(request_id), result TEXT NOT NULL CHECK(json_valid(result)),
        created_ms INTEGER NOT NULL, PRIMARY KEY(identity,request_id),
        FOREIGN KEY(draft_ref,draft_revision) REFERENCES staffing_drafts(draft_ref,draft_revision),
        CHECK((draft_ref IS NULL)=(draft_revision IS NULL)),
        CHECK(action_kind!='repreview' OR (draft_ref IS NOT NULL AND card_ref IS NOT NULL)))"),
    ("chat_staffing_plan_history", "CREATE INDEX chat_staffing_plan_history ON chat_requests(identity,session,turn,body->>'operation_id') WHERE kind='plan'"),
];

pub(crate) fn install(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "ALTER TABLE personal_turns ADD COLUMN queue_seq INTEGER;
        UPDATE personal_turns SET queue_seq=seq;
        DROP INDEX personal_queue;",
    )?;
    for (_, sql) in OBJECTS {
        tx.execute(sql, [])?;
    }
    tx.execute(
        "INSERT INTO personal_queue_clock SELECT 1,coalesce(max(queue_seq),0) FROM personal_turns",
        [],
    )?;
    verify(tx, STAFFING_SEATS_WRITER)
}

pub(crate) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    let current = writer >= STAFFING_SEATS_WRITER;
    let mut schema=db.prepare("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE AND type IN ('table','view','index')")?;
    for &(name, expected) in OBJECTS {
        if name == "personal_queue" && !current {
            continue;
        }
        let actual: Option<String> = schema.query_row([name], |r| r.get(0)).optional()?;
        if actual.as_deref() != current.then_some(expected) {
            return Err(incompatible(&format!("invalid staffing ledger: {name}")));
        }
    }
    if writer >= PERSONAL_WRITER {
        let columns: String = db.query_row(
            "SELECT group_concat(name,',' ORDER BY cid) FROM pragma_table_xinfo('personal_turns')",
            [],
            |r| r.get(0),
        )?;
        let legacy = "seq,identity,request_id,digest,status,body,created_ms,updated_ms,seen_ms";
        let valid = if current {
            columns == format!("{legacy},queue_seq")
                && db
                    .prepare(
                        "SELECT 1 FROM pragma_table_xinfo('personal_turns')
                    WHERE name='queue_seq' AND type='INTEGER' AND hidden=0",
                    )?
                    .exists([])?
        } else {
            columns == legacy
        };
        if !valid {
            return Err(incompatible("invalid personal queue columns"));
        }
    }
    if !current {
        return Ok(());
    }
    for &name in TABLES {
        if db
            .prepare(
                "SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name=? COLLATE NOCASE",
            )?
            .exists([name])?
            || db
                .prepare(&format!("PRAGMA foreign_key_check({name})"))?
                .exists([])?
        {
            return Err(incompatible(&format!(
                "invalid staffing references: {name}"
            )));
        }
    }
    if !db.prepare("SELECT 1 FROM personal_queue_clock WHERE slot=1 AND typeof(last_seq)='integer'
            AND last_seq>=coalesce((SELECT max(queue_seq) FROM personal_turns),0)
            AND (SELECT count(*) FROM personal_queue_clock)=1")?.exists([])?
        || db.prepare("SELECT 1 FROM personal_turns WHERE (queue_seq IS NOT NULL OR status IN ('queued','generating'))
            AND (typeof(queue_seq)!='integer' OR queue_seq<1)")?.exists([])? {
        return Err(incompatible("invalid personal queue clock or position"));
    }
    verify_links(db)
}

fn verify_links(db: &Connection) -> rusqlite::Result<()> {
    for sql in [
        "SELECT 1 FROM personal_host_slots h JOIN personal_turns p USING(request_id)
         WHERE h.identity IS NOT p.identity OR h.attempt IS NOT p.body->>'starts'
         OR (h.round IS NOT coalesce(p.body->>'round',0) AND NOT (h.phase='reconcile'
             AND h.round+1 IS p.body->>'round' AND p.body->>'$.progress.dispatch.phase' IS 'reserved'
             AND p.body->>'$.progress.rebuilt' IS 1))
         OR coalesce(p.body->>'runner','host')!='host'",
        "SELECT 1 FROM staffing_drafts d JOIN dispatch_sources s ON s.id=d.source_id
         JOIN personal_turns p ON p.request_id=d.parent_turn
         LEFT JOIN staffing_drafts f ON f.draft_ref=d.draft_ref AND f.draft_revision=1
         LEFT JOIN chat_requests q ON q.id=d.root_question_id
         LEFT JOIN dispatch_call_items m ON m.source_id=d.source_id AND m.op_kind=d.op_kind AND m.item=d.item
         WHERE s.issuer!='0' OR s.device!='local' OR s.sealed!=1 OR s.request IS NOT d.parent_turn
         OR (m.operation_id IS NOT NULL AND m.operation_id IS NOT d.operation_id)
         OR (m.question_id IS NOT NULL AND d.root_question_id IS NOT NULL AND m.question_id IS NOT d.root_question_id)
         OR (d.root_question_id IS NOT NULL AND m.operation_id IS NULL) OR s.session IS NOT d.session OR s.audience IS NOT d.identity
         OR p.identity IS NOT d.identity OR p.body->>'session' IS NOT d.session OR d.audience!='human:0'
         OR d.op_kind NOT IN ('chat_staffing:hire','chat_staffing:transfer','chat_staffing:fill','chat_staffing:mixed','chat_staffing:seats')
         OR f.source_id IS NOT d.source_id OR f.op_kind IS NOT d.op_kind OR f.item IS NOT d.item
         OR f.operation_id IS NOT d.operation_id OR f.instance IS NOT d.instance
         OR (d.draft_revision>1 AND NOT EXISTS(SELECT 1 FROM staffing_drafts prev
              WHERE prev.draft_ref=d.draft_ref AND prev.draft_revision=d.draft_revision-1))
         OR (d.root_question_id IS NOT NULL AND (q.turn IS NOT d.parent_turn OR q.identity IS NOT d.identity
             OR q.session IS NOT d.session OR q.body->>'root_question_id' IS NOT q.id))",
        "SELECT 1 FROM chat_requests q LEFT JOIN staffing_drafts d ON d.draft_ref=q.body->>'draft_ref'
            AND d.draft_revision=q.body->>'draft_revision'
         WHERE (q.body->>'format'='staffing.seats.v1' OR q.body->>'draft_ref' IS NOT NULL)
         AND (d.format IS NOT q.body->>'format' OR d.identity IS NOT q.identity OR d.session IS NOT q.session
         OR d.parent_turn IS NOT q.turn OR d.operation_id IS NOT q.body->>'operation_id'
         OR d.root_question_id IS NULL OR d.root_question_id IS NOT q.body->>'root_question_id' OR d.audience IS NOT q.body->>'audience')",
        "SELECT 1 FROM personal_control_receipts c JOIN personal_turns p ON p.request_id=c.parent_turn
         LEFT JOIN personal_turns r ON r.request_id=c.resume_id
         LEFT JOIN chat_requests q ON q.id=c.card_ref
         LEFT JOIN staffing_drafts d ON d.draft_ref=c.draft_ref AND d.draft_revision=c.draft_revision
         WHERE p.identity IS NOT c.identity OR p.body->>'session' IS NOT c.session OR c.audience!='human:0'
         OR (c.draft_ref IS NOT NULL AND (d.parent_turn IS NOT c.parent_turn OR d.audience IS NOT c.audience))
         OR (c.resume_id IS NOT NULL AND (r.identity IS NOT c.identity OR r.body->>'parent_turn' IS NOT c.parent_turn
             OR r.body->>'session' IS NOT c.session OR r.body->>'resume_id' IS NOT c.resume_id))
         OR (c.action_kind='repreview' AND (q.turn IS NOT c.parent_turn OR q.identity IS NOT c.identity
             OR q.session IS NOT c.session OR q.body->>'draft_ref' IS NOT c.draft_ref
             OR q.body->>'draft_revision' IS NOT c.draft_revision
             OR (c.resume_id IS NOT NULL AND (r.body->>'trigger_kind' IS NOT 'repreview'
                 OR r.body->>'runner' IS NOT 'platform' OR r.body->>'root_question_id' IS NOT d.root_question_id
                 OR r.body->>'resume_decision_id' IS NOT c.control_id OR r.body->>'operation_id' IS NOT d.operation_id))))",
    ] {
        if db.prepare(sql)?.exists([])? {return Err(incompatible("invalid staffing ownership or revision"));}
    }
    Ok(())
}
