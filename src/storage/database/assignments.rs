//! Mailbox 61: immutable source revisions, one pending-work ledger and
//! separate authority and local process evidence. Installation grants no
//! execution privilege and never creates a dispatch slot.
use super::*;
use rusqlite::OptionalExtension;
use serde::Deserialize;

/// A locator cannot carry a native path. Version 1 denotes the immutable
/// selection on the original human turn, indexed from one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Locator {
    pub(crate) turn: String,
    pub(crate) version: u32,
    pub(crate) index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceKind {
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceRef {
    pub(crate) origin_node: String,
    pub(crate) kind: SourceKind,
    pub(crate) locator: Locator,
    pub(crate) digest: Option<String>,
}

pub(crate) const TABLES: &[&str] = &[
    "assignments",
    "assignment_revisions",
    "assignment_outbox",
    "assignment_plans",
    "assignment_attempts",
    "assignment_hosts",
];

const OBJECTS: &[(&str,&str)] = &[
    ("assignments", "CREATE TABLE assignments(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE CHECK(length(id)>0),
        source_id TEXT NOT NULL REFERENCES dispatch_sources(id),
        item INTEGER NOT NULL CHECK(typeof(item)='integer' AND item>0),
        operation_id TEXT NOT NULL UNIQUE CHECK(length(operation_id)>0),
        issuer TEXT NOT NULL, device TEXT NOT NULL, audience TEXT NOT NULL,
        origin_turn TEXT NOT NULL REFERENCES personal_turns(request_id),
        needs_appointment INTEGER NOT NULL CHECK(needs_appointment IN (0,1)),
        authority TEXT NOT NULL CHECK(json_type(authority)='object'),
        revision INTEGER NOT NULL CHECK(typeof(revision)='integer' AND revision>0),
        bound_uid TEXT, creation_operation TEXT, creation_revision INTEGER,
        withdrawn_ms INTEGER, created_ms INTEGER NOT NULL,
        CHECK((creation_operation IS NULL)=(creation_revision IS NULL)),
        CHECK(creation_revision IS NULL OR creation_revision BETWEEN 1 AND revision),
        CHECK(bound_uid IS NULL OR length(bound_uid)>0),
        UNIQUE(source_id,item), UNIQUE(issuer,device,audience,origin_turn,item),
        UNIQUE(id,source_id,item,operation_id),
        FOREIGN KEY(id,revision) REFERENCES assignment_revisions(assignment_id,revision) DEFERRABLE INITIALLY DEFERRED,
        FOREIGN KEY(id,creation_revision) REFERENCES assignment_revisions(assignment_id,revision) DEFERRABLE INITIALLY DEFERRED)"),
    ("assignment_inbox","CREATE INDEX assignment_inbox ON assignments(issuer,device,audience,seq) WHERE withdrawn_ms IS NULL"),
    ("assignment_project","CREATE INDEX assignment_project ON assignments(bound_uid,seq) WHERE withdrawn_ms IS NULL"),
    ("assignment_creation","CREATE INDEX assignment_creation ON assignments(creation_operation,seq) WHERE creation_operation IS NOT NULL"),
    ("assignment_revisions", "CREATE TABLE assignment_revisions(
        assignment_id TEXT NOT NULL REFERENCES assignments(id),
        revision INTEGER NOT NULL CHECK(typeof(revision)='integer' AND revision>0),
        kind TEXT NOT NULL CHECK(kind IN ('create','revise','withdraw')),
        turn TEXT NOT NULL REFERENCES personal_turns(request_id),
        item INTEGER NOT NULL CHECK(typeof(item)='integer' AND item>0),
        call_id TEXT REFERENCES chat_calls(id),
        digest TEXT NOT NULL CHECK(length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'),
        origin_node TEXT NOT NULL CHECK(length(origin_node)=32 AND origin_node NOT GLOB '*[^0-9a-f]*'),
        intent TEXT NOT NULL CHECK(intent IN ('create','staff','record','execute')),
        project TEXT, project_uid TEXT, goal TEXT NOT NULL CHECK(length(goal)>0),
        constraints_json TEXT NOT NULL CHECK(json_type(constraints_json)='object'),
        sources TEXT NOT NULL CHECK(json_type(sources)='array'),
        review_refs TEXT NOT NULL CHECK(json_type(review_refs)='array'),
        authority TEXT NOT NULL CHECK(json_type(authority)='object'),
        manager_epoch INTEGER, paused INTEGER NOT NULL CHECK(paused IN (0,1)),
        created_ms INTEGER NOT NULL,
        PRIMARY KEY(assignment_id,revision), UNIQUE(turn,kind,item),
        CHECK((kind='create')=(revision=1)),
        CHECK(project_uid IS NULL OR (project IS NOT NULL AND length(project_uid)>0)))"),
    ("assignment_outbox", "CREATE TABLE assignment_outbox(
        kind TEXT NOT NULL CHECK(kind IN ('advance','plan','notify','stop')),
        dedup TEXT NOT NULL CHECK(length(dedup)>0),
        assignment_id TEXT REFERENCES assignments(id), target TEXT NOT NULL CHECK(json_type(target)='object'),
        version INTEGER NOT NULL CHECK(typeof(version)='integer' AND version>0),
        state TEXT NOT NULL CHECK(state IN ('pending','leased','done','blocked')),
        due_ms INTEGER NOT NULL, failures INTEGER NOT NULL DEFAULT 0 CHECK(failures>=0),
        error TEXT, cursor INTEGER, upper_bound INTEGER,
        holder TEXT, lease_epoch INTEGER NOT NULL DEFAULT 0 CHECK(typeof(lease_epoch)='integer' AND lease_epoch>=0),
        lease_version INTEGER, attempt_id TEXT,
        receipt TEXT CHECK(receipt IS NULL OR json_type(receipt)='object'),
        PRIMARY KEY(kind,dedup),
        CHECK(kind='advance' OR assignment_id IS NOT NULL),
        CHECK((assignment_id IS NULL AND cursor IS NOT NULL AND upper_bound IS NOT NULL AND cursor BETWEEN 0 AND upper_bound)
          OR (assignment_id IS NOT NULL AND cursor IS NULL AND upper_bound IS NULL)),
        CHECK((state='leased' AND kind!='advance' AND holder IS NOT NULL AND lease_epoch>0
                AND lease_version IS NOT NULL AND lease_version BETWEEN 1 AND version AND attempt_id IS NOT NULL)
          OR (state!='leased' AND holder IS NULL AND lease_version IS NULL AND attempt_id IS NULL)))"),
    ("assignment_due","CREATE INDEX assignment_due ON assignment_outbox(kind,state,due_ms,dedup)"),
    ("assignment_work","CREATE INDEX assignment_work ON assignment_outbox(assignment_id,kind,state)"),
    ("assignment_single_advance","CREATE UNIQUE INDEX assignment_single_advance ON assignment_outbox(assignment_id) WHERE kind='advance' AND assignment_id IS NOT NULL"),
    ("assignment_plans", "CREATE TABLE assignment_plans(
        assignment_id TEXT NOT NULL, purpose TEXT NOT NULL CHECK(length(purpose)>0),
        revision INTEGER NOT NULL, generation INTEGER NOT NULL CHECK(typeof(generation)='integer' AND generation>0),
        manager TEXT, manager_epoch INTEGER,
        lease_epoch INTEGER NOT NULL CHECK(typeof(lease_epoch)='integer' AND lease_epoch>=0),
        node_id TEXT, attempt_id TEXT, valid_until_ms INTEGER,
        failure_key TEXT, failures INTEGER NOT NULL DEFAULT 0 CHECK(failures>=0), retry_ms INTEGER,
        blocked_since_ms INTEGER, paused INTEGER NOT NULL DEFAULT 0 CHECK(paused IN (0,1)),
        PRIMARY KEY(assignment_id,purpose),
        FOREIGN KEY(assignment_id,revision) REFERENCES assignment_revisions(assignment_id,revision),
        CHECK((manager IS NULL)=(manager_epoch IS NULL)),
        CHECK((attempt_id IS NULL AND node_id IS NULL AND valid_until_ms IS NULL)
          OR (attempt_id IS NOT NULL AND node_id IS NOT NULL AND valid_until_ms IS NOT NULL AND manager IS NOT NULL AND lease_epoch>0)),
        FOREIGN KEY(attempt_id,assignment_id,purpose,revision,generation,node_id,lease_epoch,manager,manager_epoch)
          REFERENCES assignment_attempts(attempt_id,assignment_id,purpose,revision,generation,node_id,lease_epoch,manager,manager_epoch)
          DEFERRABLE INITIALLY DEFERRED)"),
    ("assignment_manager","CREATE INDEX assignment_manager ON assignment_plans(manager,manager_epoch,assignment_id)"),
    ("assignment_attempts","CREATE TABLE assignment_attempts(
        attempt_id TEXT PRIMARY KEY NOT NULL CHECK(length(attempt_id)>0),
        assignment_id TEXT NOT NULL, purpose TEXT NOT NULL,
        revision INTEGER NOT NULL, generation INTEGER NOT NULL CHECK(typeof(generation)='integer' AND generation>0),
        node_id TEXT NOT NULL CHECK(length(node_id)>0),
        lease_epoch INTEGER NOT NULL CHECK(typeof(lease_epoch)='integer' AND lease_epoch>0),
        manager TEXT NOT NULL, manager_epoch INTEGER NOT NULL,
        session TEXT NOT NULL UNIQUE CHECK(length(session)>0), created_ms INTEGER NOT NULL,
        sent_ms INTEGER, revoked_ms INTEGER,
        receipt TEXT CHECK(receipt IS NULL OR json_type(receipt)='object'),
        UNIQUE(assignment_id,purpose,lease_epoch), UNIQUE(attempt_id,assignment_id,purpose,node_id),
        UNIQUE(attempt_id,assignment_id,purpose,revision,generation,node_id,lease_epoch,manager,manager_epoch),
        FOREIGN KEY(assignment_id,purpose) REFERENCES assignment_plans(assignment_id,purpose),
        FOREIGN KEY(assignment_id,revision) REFERENCES assignment_revisions(assignment_id,revision))"),
    ("assignment_hosts","CREATE TABLE assignment_hosts(
        host_ref TEXT PRIMARY KEY NOT NULL CHECK(length(host_ref)>0),
        attempt_id TEXT NOT NULL UNIQUE, assignment_id TEXT NOT NULL, purpose TEXT NOT NULL, node_id TEXT NOT NULL,
        phase TEXT NOT NULL CHECK(phase IN ('reserved','permitted','running','stopping','reconcile','released')),
        process_ref TEXT CHECK(process_ref IS NULL OR json_type(process_ref)='object'),
        permit_ms INTEGER, released_ms INTEGER, exit_evidence TEXT CHECK(exit_evidence IS NULL OR json_type(exit_evidence)='object'),
        next_check_ms INTEGER,
        CHECK((phase='released')=(released_ms IS NOT NULL)),
        CHECK(phase!='reserved' OR (process_ref IS NULL AND permit_ms IS NULL)),
        CHECK(phase NOT IN ('permitted','running') OR permit_ms IS NOT NULL),
        CHECK(phase!='running' OR process_ref IS NOT NULL),
        CHECK(phase!='released' OR permit_ms IS NULL OR exit_evidence IS NOT NULL),
        FOREIGN KEY(attempt_id,assignment_id,purpose,node_id) REFERENCES assignment_attempts(attempt_id,assignment_id,purpose,node_id))"),
    ("assignment_active_host","CREATE UNIQUE INDEX assignment_active_host ON assignment_hosts(assignment_id,purpose) WHERE released_ms IS NULL"),
    ("assignment_host_checks","CREATE INDEX assignment_host_checks ON assignment_hosts(phase,next_check_ms)"),
    ("assignment_live_hosts","CREATE INDEX assignment_live_hosts ON assignment_hosts(node_id,assignment_id,purpose) WHERE released_ms IS NULL"),
];

pub(crate) fn install(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    for (_, sql) in OBJECTS {
        tx.execute(sql, [])?;
    }
    verify(tx, ASSIGNMENT_WRITER)
}

// A writer-61 staffing transaction can implicitly enable a disabled board.
// Do not expose a linked approval to one. A creation operation can belong to
// at most one assignment, including across receipt recovery and upgrades.
const CREATION: &str="CREATE UNIQUE INDEX assignment_creation ON assignments(creation_operation) WHERE creation_operation IS NOT NULL";
pub(crate) fn install_creation(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    verify(tx, ASSIGNMENT_WRITER)?;
    tx.execute("DROP INDEX assignment_creation", [])?;
    tx.execute(CREATION, [])?;
    verify(tx, PROJECT_WRITER)
}

pub(crate) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    let present = writer >= ASSIGNMENT_WRITER;
    let mut schema = db.prepare("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE AND type IN ('table','view','index')")?;
    for &(name, expected) in OBJECTS {
        let expected = if name == "assignment_creation" && writer >= PROJECT_WRITER {
            CREATION
        } else {
            expected
        };
        let actual: Option<String> = schema.query_row([name], |r| r.get(0)).optional()?;
        if actual.as_deref() != present.then_some(expected) {
            return Err(incompatible(&format!("invalid assignment ledger: {name}")));
        }
    }
    if !present {
        return Ok(());
    }
    let mut triggers = db.prepare(
        "SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name=? COLLATE NOCASE",
    )?;
    for &table in TABLES {
        if triggers.exists([table])?
            || db
                .prepare(&format!("PRAGMA foreign_key_check({table})"))?
                .exists([])?
        {
            return Err(incompatible(&format!(
                "invalid assignment references: {table}"
            )));
        }
    }
    verify_sources(db)
}

// Follow references within the revision chain, including a selection retained
// across an edit. This is metadata validation only, never a filesystem lookup.
fn verify_sources(db: &Connection) -> rusqlite::Result<()> {
    let mut selection = db.prepare(
        "SELECT 1 FROM assignment_revisions r JOIN personal_turns t ON t.request_id=r.turn
         WHERE r.assignment_id=?1 AND r.revision<=?2 AND r.turn=?3 AND r.origin_node=?4
           AND json_type(t.body,'$.local_sources')='array'
           AND json_type(t.body,'$.local_sources['||?5||']')='text'",
    )?;
    let mut query = db.prepare(
        "SELECT assignment_id,revision,sources FROM assignment_revisions WHERE sources!='[]'",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let revision: i64 = row.get(1)?;
        let refs: Vec<SourceRef> = serde_json::from_str(&row.get::<_, String>(2)?)
            .map_err(|_| incompatible("invalid assignment source locator"))?;
        for reference in refs {
            let loc = reference.locator;
            // No content has been pinned by this selection protocol.
            if loc.version != 1
                || !(1..=32).contains(&loc.index)
                || reference.digest.is_some()
                || !selection.exists(rusqlite::params![
                    id,
                    revision,
                    loc.turn,
                    reference.origin_node,
                    loc.index - 1
                ])?
            {
                return Err(incompatible("unbound assignment source locator"));
            }
        }
    }
    Ok(())
}
