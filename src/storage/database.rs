//! Inspect SQLite without taking a write lock, checkpointing the source WAL,
//! or creating -shm files beside a database under inspection.
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use super::{Result, FORMAT};

/// First mailbox writer that preserves issued operations across recovery.
pub(crate) const GIT_WRITER: i64 = 2;
/// Project imports reserve a name and a source before creating the UID.
pub(crate) const IMPORT_WRITER: i64 = 3;
/// Service identity, grants and partially completed user requests.
pub(crate) const SECRETARY_WRITER: i64 = 4;
/// Conversations, long-running matters and durable event cursors.
pub(crate) const CONTINUITY_WRITER: i64 = 5;
/// Project-incarnation-scoped conversation devices.
pub(crate) const CONVERSATION_WRITER: i64 = 6;
/// Immutable snapshots, leases and crash-recoverable publication intents.
pub(crate) const SNAPSHOT_WRITER: i64 = 7;
/// Recoverable, explicitly selected source baselines without a Git hub.
pub(crate) const BASELINE_WRITER: i64 = 8;
/// Legacy project claim fences, checked cutover and rollback receipts.
pub(crate) const MIGRATION_WRITER: i64 = 9;
/// Run inputs, quiescent workspace seals and pending capture receipts.
pub(crate) const RUN_WRITER: i64 = 10;
/// Accepted source versions, merge checkpoints and selected candidates.
pub(crate) const COMPOSITION_WRITER: i64 = 11;
/// Conflict inputs and the accepted resolutions of individual merge steps.
pub(crate) const RESOLUTION_WRITER: i64 = 12;
/// Exact promotion and restore receipts tied to reviewed candidate runs.
pub(crate) const VERSION_WRITER: i64 = 13;
/// Version-bound delivery orders, per-step authority and external receipts.
pub(crate) const DELIVERY_WRITER: i64 = 14;
/// Step identities for local and Git delivery, including pending operations.
pub(crate) const STEP_WRITER: i64 = 15;
/// Read-only external inputs and the authorized goals that combine them.
pub(crate) const DRIFT_WRITER: i64 = 16;
/// Split remote branch and pull request receipts.
pub(crate) const PUBLICATION_WRITER: i64 = 17;
/// Issue rounds linked to confirmed delivery receipts.
pub(crate) const HANDOFF_WRITER: i64 = 18;
/// Delivery reviews and project-scoped conversation cards.
pub(crate) const DELIVERY_REVIEW_WRITER: i64 = 19;
// A paused store must not be reopened by a writer that skips the maintenance fence.
pub(crate) const MAINTENANCE_WRITER: i64 = 20;
/// Require the signed transfer ledger and the restored launch policy.
pub(crate) const HANDOVER_WRITER: i64 = 21;
/// Preserve pending runtime settings and per-attempt observations.
pub(crate) const ENVIRONMENT_WRITER: i64 = 22;
/// Snapshot-bound secretary grants and the intake receipt for each goal.
pub(crate) const SECRETARY_GOAL_WRITER: i64 = 23;
/// Preserve post-acceptance delivery requests and scheduled progress reports.
pub(crate) const FOLLOWUP_WRITER: i64 = 24;
/// A Leader's read-only proposal run may refer to private user targets.
pub(crate) const DELIVERY_PLAN_WRITER: i64 = 25;
pub(crate) const MODEL_WRITER: i64 = 26;
/// Older writers would ignore the private source and start the wrong account.
pub(crate) const SOURCE_WRITER: i64 = 27;
pub(crate) const ROLE_WRITER: i64 = 28;
pub(crate) const MEETING_WRITER: i64 = 29;
pub(crate) const PEOPLE_WRITER: i64 = 30;
pub(crate) const INTAKE_WRITER: i64 = 31;
pub(crate) const STAFFING_WRITER: i64 = 32;
pub(crate) const NEEDS_WRITER: i64 = 33;
pub(crate) const GRANTS_WRITER: i64 = 34;
pub(crate) const DELEGATION_WRITER: i64 = 35;
pub(crate) const PROPOSAL_WRITER: i64 = 36;
// Older writers drop explicit reasoning levels when rewriting JSON seats.
pub(crate) const EFFORT_WRITER: i64 = 37;
pub(crate) const GROUPS_WRITER: i64 = 38;
// v0.4 would finish staged reviews without checking their delivery identity.
pub(crate) const REVIEW_WRITER: i64 = 39;
pub(crate) const PLAN_DELIVERY_WRITER: i64 = 40;
pub(crate) const DIRECT_WRITER: i64 = 41;
pub(crate) const DIALOGUE_WRITER: i64 = 42;
pub(crate) const INTERACTION_WRITER: i64 = 43;
pub(crate) const CAPTURE_WRITER: i64 = 44;
pub(crate) const BRIEFING_WRITER: i64 = 45;
pub(crate) const PRESENCE_WRITER: i64 = 46;
pub(crate) const MANAGER_REVIEW_WRITER: i64 = 47;
// Personal turns have their own audience and must never be replayed by old writers.
pub(crate) const PERSONAL_WRITER: i64 = 48;
pub(crate) const CHAT_PROFILE_WRITER: i64 = 49;
pub(crate) const CHAT_REQUEST_WRITER: i64 = 50;
pub(crate) const CHAT_PLAN_WRITER: i64 = 51;
pub(crate) const CHAT_INQUIRY_WRITER: i64 = 52;
pub(crate) const CHAT_BUDGET_WRITER: i64 = 53;
pub(crate) const CHAT_MATTER_WRITER: i64 = 54;
pub(crate) const CHAT_PROGRESS_WRITER: i64 = 55;
pub(crate) mod dispatch;
pub(crate) const DISPATCH_WRITER: i64 = 56;
/// Standing replies require an explicit, current, sender-bound permission.
pub(crate) const REPLY_SCOPE_WRITER: i64 = 57;
pub(crate) const REPLY_SCOPE_SCHEMA: &str = "CREATE TABLE direct_reply_scopes(
    identity TEXT PRIMARY KEY NOT NULL, agent TEXT NOT NULL, version INTEGER NOT NULL CHECK(version>0),
    body TEXT CHECK(body IS NULL OR json_valid(body)), deadline INTEGER, through_seq INTEGER NOT NULL)";
// Never reuse the experimental writer. Its mailbox looks like 57 but
// already contains a different interpretation of legacy admission.
pub(crate) const EXPERIMENTAL_WRITER: i64 = 58;
pub(crate) const AUTONOMY_WRITER: i64 = 59;
pub(crate) mod staffing;
pub(crate) const STAFFING_SEATS_WRITER: i64 = 60;
pub(crate) mod assignments;
pub(crate) const ASSIGNMENT_WRITER: i64 = 61;
pub(crate) const PROJECT_WRITER: i64 = 62;
// A roster decision can now include a separate execution choice. Older
// writers cannot preserve it when approving or recovering the same card.
pub(crate) const CONSENT_WRITER: i64 = 63;
// Old schedulers cannot honor outstanding retry reservations or distinguish
// a file checkpoint from a submission when recovering interactive Runs.
pub(crate) mod retries;
pub(crate) const RETRY_WRITER: i64 = 64;
// Preserve the original membership and verification requirements even when
// editing an assignment with joint proposals disabled.
pub(crate) mod arrangements;
pub(crate) const ARRANGEMENT_WRITER: i64 = 65;
// Keep direct references invalid when a link or publication is withdrawn,
// including when creating new evidence is disabled.
pub(crate) mod evidence;
pub(crate) const EVIDENCE_WRITER: i64 = 66;
// Old board serializers ignore and then erase required inputs. Keep the
// writer fence even when creation of new prerequisites is turned off.
pub(crate) const REQUIRED_INPUT_WRITER: i64 = 67;
pub(crate) mod required_inputs;
// Earlier writers could finish a protected member Run as an ordinary
// submission without preserving its grant, observation and review.
pub(crate) const JOINT_MEMBER_WRITER: i64 = 68;
pub(crate) mod joint_members;
pub(crate) const MAILBOX_WRITER: i64 = JOINT_MEMBER_WRITER;
// Applies to per-agent stores (including work orders) and the shared KB.
// An older writer could replace a vector but leave its origin untouched.
const VECTOR_WRITER: i64 = 2;
// Replaying an interrupted provider call can duplicate charges. Never open
// the database for writing without checking the private journal.
const MEMORY_WRITER: i64 = 3;

#[derive(Clone, Copy, Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Mailbox,
    Knowledge,
    Memory,
}

impl Kind {
    fn vector_tables(self) -> &'static [&'static str] {
        match self {
            Self::Mailbox => &[],
            Self::Knowledge => &["kb_chunks"],
            Self::Memory => &["memories", "skills"],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mailbox => "mailbox",
            Self::Knowledge => "knowledge",
            Self::Memory => "memory",
        }
    }

    // Columns shared by supported legacy versions, before their additive migrations.
    fn anchors(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Mailbox => &[
                (
                    "submissions",
                    "id,sender,request_id,destination,payload,created_ms",
                ),
                ("messages", "id,submission,recipient,read_ms"),
                ("meetings", "id,creator,revision"),
                ("attendees", "meeting,agent,ready,summary"),
            ],
            Self::Knowledge => &[
                (
                    "kb_documents",
                    "doc_id,title,content,content_hash,created_by",
                ),
                ("kb_chunks", "id,doc_id,chunk_index,content,content_hash"),
            ],
            Self::Memory => &[
                (
                    "memories",
                    "id,agent_id,tier,content,content_hash,request_id,status",
                ),
                ("skills", "id,agent_id,slug,name,description,version"),
            ],
        }
    }
}

#[derive(Serialize, serde::Deserialize, Clone, PartialEq, Eq)]
pub(super) struct Database {
    pub(super) path: PathBuf,
    pub(super) kind: Kind,
    pub(super) format: i64,
    min_reader: i64,
    pub(super) min_writer: i64,
}

fn incompatible(detail: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISMATCH),
        Some(format!("unsupported_storage_format: {detail}")),
    )
}

pub(crate) fn has_table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
}

impl Database {
    pub(super) fn inspect(db: &Connection, path: &Path, kind: Kind) -> rusqlite::Result<Self> {
        let format: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let application: i64 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
        let marked = has_table(db, "mpa_format")?;
        let (min_reader, min_writer) = match (format, application, marked) {
            (0, 0, false) => (0, 0),
            (FORMAT, APPLICATION_ID, true) => {
                let (name, reader, writer): (String, i64, i64) = db
                    .query_row(
                        "SELECT kind,min_reader,min_writer FROM mpa_format WHERE slot=1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .map_err(|_| incompatible("invalid format record"))?;
                if name != kind.name() || !(1..=FORMAT).contains(&reader) || writer < reader {
                    return Err(incompatible("incompatible database role or reader version"));
                }
                (reader, writer)
            }
            _ => {
                return Err(incompatible(&format!(
                    "{} version {format}, application {application}",
                    kind.name()
                )))
            }
        };
        for (name, columns) in kind.anchors() {
            if !has_table(db, name)?
                || db
                    .prepare(&format!("SELECT {columns} FROM {name} LIMIT 0"))
                    .is_err()
            {
                return Err(incompatible(&format!("invalid {name} in {}", kind.name())));
            }
        }
        if min_writer <= MEMORY_WRITER {
            for table in kind.vector_tables() {
                let tagged = db
                    .prepare(&format!("SELECT embedding_space FROM {table} LIMIT 0"))
                    .is_ok();
                if tagged != (min_writer >= VECTOR_WRITER) {
                    return Err(incompatible(&format!(
                        "invalid {table} embedding provenance"
                    )));
                }
            }
        }
        if kind == Kind::Memory && min_writer <= MEMORY_WRITER {
            let present = has_table(db, "llm_batches")?;
            if has_table(db, "llm_batch_retries")? != present
                || present
                    && db
                        .prepare(
                            "SELECT request_id,digest,created_ms FROM llm_batch_retries LIMIT 0",
                        )
                        .is_err()
            {
                return Err(incompatible("invalid batch retry ledger"));
            }
            if present!=(min_writer>=MEMORY_WRITER) || present && db.prepare(
                "SELECT job,ordinal,operation,sources,state,answer,revision,created_ms,updated_ms FROM llm_batches LIMIT 0"
            ).is_err(){return Err(incompatible("invalid LLM batch journal"));}
        }
        if kind == Kind::Mailbox && min_writer <= MAILBOX_WRITER {
            // Each marker and its ledger are installed atomically. Recreating
            // a lost ledger would also forget unconfirmed external operations.
            for (version, table, columns) in [
                (
                    GIT_WRITER,
                    "git_operations",
                    "id,uid,actor,request_id,request_hash,repository,
                  target_ref,binding,digest,state,created_ms,approved_ms,reserved_ms,issued_ms,
                  used_ms,revoked_ms,candidate,receipt",
                ),
                (
                    IMPORT_WRITER,
                    "project_imports",
                    "id,actor,location,request_id,digest,name,
                  source_id,hub,source_commit,snapshot,state,created_ms,uid,response",
                ),
                (
                    SECRETARY_WRITER,
                    "secretary_service",
                    "slot,agent,version,policy,bindings",
                ),
                (
                    SECRETARY_WRITER,
                    "secretary_requests",
                    "op,request_id,input,body,created_ms",
                ),
                (CONTINUITY_WRITER,"secretary_messages","seq,project,uid,origin,kind,op,matter,revision,body,created_ms"),
                (CONTINUITY_WRITER,"secretary_matters","id,project,uid,revision,goal,state,waiting_for,next_action,due_ms,timezone,reminded,order_id,op,source_seq,receipt,updated_ms,since_event"),
                (CONTINUITY_WRITER,"secretary_events","seq,uid,project,kind,body"),
                (CONTINUITY_WRITER,"secretary_cursor","slot,seq"),
                (CONTINUITY_WRITER,"secretary_subscriptions","uid,kind,enabled,after_seq,notified_seq,next_ms,minute,timezone,last_ms"),
                (CONVERSATION_WRITER,"conversation_devices","id,digest,uid,label,permissions,expires_ms"),
                (SNAPSHOT_WRITER,"snapshot_operations","id,uid,request_id,input,intent,state,updated_ms"),
                (SNAPSHOT_WRITER,"snapshots","id,uid,format,root,parents,purpose,source,created_ms"),
                (SNAPSHOT_WRITER,"snapshot_pins","uid,id,kind,binding"),
                (SNAPSHOT_WRITER,"snapshot_mappings","uid,id,kind,identity,path,version,root"),
                (BASELINE_WRITER,"snapshot_imports","id,uid,name,location,input,data,state,response"),
                (BASELINE_WRITER,"snapshot_import_requests","name,request_id,id"),
                (BASELINE_WRITER,"snapshot_projects","uid,baseline,head,revision,data"),
                (MIGRATION_WRITER,"snapshot_migrations","seq,id,uid,request_id,state,enabled,automatic,prepared,activation,rollback,created_ms,prior_snapshots"),
                (RUN_WRITER,"snapshot_runs","run,uid,claim,phase,identity,seal,output,artifact,reason"),
                (COMPOSITION_WRITER,"snapshot_compositions","id,uid,plan,state,step,output,detail,created_ms"),
                (RESOLUTION_WRITER,"snapshot_resolutions","uid,composition,step,order_id,context,accepted"),
                (VERSION_WRITER,"snapshot_versions","uid,revision,snapshot_id,receipt"),
                (DELIVERY_WRITER,"delivery_orders","uid,id,state,method,body,created_ms"),
                (DELIVERY_WRITER,"delivery_events","seq,uid,id,operation_id,actor,event,record,created_ms"),
                (DELIVERY_WRITER,"delivery_adapters","uid,method,enabled"),
                (PUBLICATION_WRITER,"delivery_publications","uid,id,action,operation_id,receipt"),
                (HANDOFF_WRITER,"issue_deliveries","issue,round,uid,delivery_id,operation_id,delivery_run"),
                (MAINTENANCE_WRITER,"maintenance","id,phase,body,released_ms"),
                (HANDOVER_WRITER,"handover_receipts","seq,id,kind,digest,recipient,proof,body,created_ms"),
                (ENVIRONMENT_WRITER,"run_environments","run,claim,host,session,mcp_protocol"),
                (SECRETARY_GOAL_WRITER,"secretary_snapshot_goals","op,uid,order_id,revision,snapshot_id,write_paths"),
                (FOLLOWUP_WRITER,"secretary_followups","op,uid,order_id,deliveries"),
                (INTAKE_WRITER,"intake_drafts","id,owner,body,updated_ms"),
                (INTAKE_WRITER,"intake_receipts","owner,request_id,digest,draft_id,reply,created_ms"),
                (PEOPLE_WRITER,"person_signatures","kind,seq,agent,display_name"),
                (PEOPLE_WRITER,"person_profiles","agent,identity,display_name,origin,revision"),
                (PEOPLE_WRITER,"person_receipts","request_id,digest,reply,created_ms"),
                (PROPOSAL_WRITER,"secretary_drafts","uid,owner,id,revision,body,updated_ms"),
                (PROPOSAL_WRITER,"secretary_draft_receipts","uid,owner,request_id,digest,body,created_ms"),
                (PLAN_DELIVERY_WRITER,"plan_deliveries","submission,order_id,revision,owner,identity,hired_ms,retired,request_id,delivery"),
                (DIRECT_WRITER,"direct_envelopes","seq,message_id,thread_id,body,created_ms"),
                (DIRECT_WRITER,"direct_parties","identity,seq,recipient,read_ms"),
                (DIRECT_WRITER,"direct_receipts","identity,request_id,digest,response"),
                (DIALOGUE_WRITER,"direct_permissions","identity,agent,version,body,budget,deadline,through_seq"),
                (REPLY_SCOPE_WRITER,"direct_reply_scopes","identity,agent,version,body,deadline,through_seq"),
                (DIALOGUE_WRITER,"direct_turns","id,identity,seq,version,status,body,created_ms"),
                (INTERACTION_WRITER,"work_interactions","run,request_id,ticket,kind,digest,body,receipt,created_ms"),
                (CAPTURE_WRITER,"work_captures","run,state,attempts,retry_ms,reason,final,updated_ms"),
                (BRIEFING_WRITER,"briefing_settings","uid,enabled,version,updated_ms"),
                (BRIEFING_WRITER,"briefing_sources","seq,uid,kind,object,version,source_ref,created_ms"),
                (PRESENCE_WRITER,"presence_sessions","digest,entered_ms,expires_ms"),
                (PRESENCE_WRITER,"presence_state","slot,epoch,left_ms,after_seq"),
                (PRESENCE_WRITER,"briefings","id,epoch,since_ms,returned_ms,after_seq,through_seq,delivered_ms,read_ms"),
                (PRESENCE_WRITER,"briefing_entries","briefing,seq,changes"),
                (CHAT_PROGRESS_WRITER,"chat_progress_facts","turn,digest"),
                (CHAT_MATTER_WRITER,"chat_open_matters","seq,id,identity,revision,state,kind,project,instance,source_turn,request_id,secretary_matter_id,body,created_ms,updated_ms"),
                (CHAT_BUDGET_WRITER,"chat_budgets","seq,identity,request_id,digest,turns,started,created_ms"),
                (CHAT_INQUIRY_WRITER,"chat_inquiries","seq,request,session,message,scope,deadline,answered_ms"),
                (CHAT_PLAN_WRITER,"chat_plan_steps","request,step,body,created_ms"),
                (CHAT_REQUEST_WRITER,"chat_requests","seq,id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body,decision,receipt"),
                (CHAT_REQUEST_WRITER,"chat_calls","seq,id,session,turn,tool,scope,args,result,created_ms"),
                (CHAT_REQUEST_WRITER,"chat_sessions","identity,session,fingerprint"),
                (CHAT_PROFILE_WRITER,"chat_profiles","seq,scope,request_id,digest,body,created_ms"),
                (PERSONAL_WRITER,"personal_turns","seq,identity,request_id,digest,status,body,created_ms,updated_ms,seen_ms"),
                (MANAGER_REVIEW_WRITER,"manager_reviews","problem,epoch,body,created_ms"),
                (GROUPS_WRITER,"work_groups","uid,group_id,name,version,contact,archived,created_ms,updated_ms"),
                (GROUPS_WRITER,"work_group_members","seq,uid,group_id,agent,identity,appointment,mode,display_name,joined_ms,ended_ms"),
                (GROUPS_WRITER,"work_group_orders","seq,uid,order_id,group_id,collaborators,assigned_ms,ended_ms"),
                (GROUPS_WRITER,"work_group_receipts","uid,request_id,digest,reply,created_ms"),
                (EFFORT_WRITER,"resident_sub_preferences","scope,owner,harness,model,effort"),
                (DELEGATION_WRITER,"staffing_delegations","uid,id,state,expires_ms,body,created_ms"),
                (DELEGATION_WRITER,"staffing_decisions","uid,need_id,delegation_id,state,body,created_ms"),
                (GRANTS_WRITER,"goal_grants","uid,id,goal,state,expires_ms,body,created_ms"),
                (NEEDS_WRITER,"staffing_needs","uid,id,signature,goal,state,body,created_ms,updated_ms"),
                (STAFFING_WRITER,"staffing_steps","uid,request_id,digest,kind,state,body,created_ms"),
                (MEETING_WRITER,"meeting_policy","uid,body"),
                (MEETING_WRITER,"requirement_meetings","uid,id,goal,phase,due_ms,body,created_ms,updated_ms"),
                (MEETING_WRITER,"meeting_runs","run,uid,meeting,cell,round,stage,owner,material,receipt"),
                (MEETING_WRITER,"meeting_events","seq,uid,meeting,round,actor,kind,body,created_ms"),
                (MEETING_WRITER,"meeting_receipts","uid,actor,request_id,digest,reply"),
                (MEETING_WRITER,"meeting_minutes","uid,meeting,revision,goal,body,excerpt,created_ms"),
                (ROLE_WRITER,"role_preferences","scope,owner,harness,runtime"),
                (ROLE_WRITER,"role_observations","scope,owner,body"),
                (ROLE_WRITER,"role_receipts","scope,request_id,digest,response,pending,created_ms"),
                (MODEL_WRITER,"model_profiles","id,revision,body"),
                (MODEL_WRITER,"model_defaults","scope,role,harness,profile_id,revision"),
                (MODEL_WRITER,"model_receipts","seq,scope,request_id,digest,response,created_ms"),
                (DELIVERY_PLAN_WRITER,"delivery_plans","uid,goal,order_id,revision,snapshot_id,requests,targets,delivery_ids"),
                (DELIVERY_REVIEW_WRITER,"delivery_reviews","uid,id,operation_id,serial,review_id,board_version,digest,expires_ms,device_id,response"),
                (DRIFT_WRITER,"delivery_integrations","uid,goal,delivery_id,external_id,proof"),
                (STEP_WRITER,"delivery_steps","uid,id,action,operation_id,attempt,state,receipt,updated_ms"),
            ] {
                let present = has_table(db, table)?;
                if present != (min_writer >= version)
                    || (present
                        && db
                            .prepare(&format!("SELECT {columns} FROM {table} LIMIT 0"))
                            .is_err())
                {
                    return Err(incompatible(&format!("invalid {table} ledger")));
                }
            }
            // Mapping checks join the conversation and secretary ledgers.
            // Validate those schemas first so missing dependencies report
            // an unsupported mailbox format, not a raw SQLite lookup error.
            assignments::verify(db, min_writer)?;
            dispatch::verify(db, min_writer)?;
            staffing::verify(db, min_writer)?;
            retries::verify(db, min_writer)?;
            arrangements::verify(db, min_writer)?;
            evidence::verify(db, min_writer)?;
            required_inputs::verify(db, min_writer)?;
            joint_members::verify(db, min_writer)?;
            // Writer 54 may predate the optional, independent draft table.
            if has_table(db, "secretary_deferred_drafts")? && (
                min_writer < PROPOSAL_WRITER
                || db.prepare("SELECT uid,owner,id,revision,body,updated_ms FROM secretary_deferred_drafts LIMIT 0").is_err()
                || !db.query_row(
                    "SELECT coalesce((SELECT group_concat(name,',' ORDER BY pk) FROM pragma_table_info('secretary_deferred_drafts') WHERE pk > 0),'')='uid,owner,id'
                    AND NOT EXISTS (SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='secretary_deferred_drafts')",
                    [],|r|r.get::<_,bool>(0))?
            ) {
                return Err(incompatible("invalid secretary_deferred_drafts ledger"));
            }
            if min_writer >= REPLY_SCOPE_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='direct_reply_scopes' AND sql=?1)
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='direct_reply_scopes' COLLATE NOCASE)",
                [REPLY_SCOPE_SCHEMA],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid direct reply scopes"));
            }
            if min_writer >= CHAT_PROGRESS_WRITER && !db.query_row(
                "SELECT coalesce((SELECT group_concat(name,',' ORDER BY pk) FROM pragma_table_info('chat_progress_facts') WHERE pk>0),'')='turn,digest'
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='chat_progress_facts')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid chat progress ledger"));
            }
            if min_writer >= CHAT_MATTER_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('chat_open_matters') WHERE name='chat_open_matter_owner')
                 AND EXISTS(SELECT 1 FROM pragma_index_list('chat_open_matters') WHERE origin='u')
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='chat_open_matters')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid chat open matter indexes or triggers"));
            }
            if min_writer >= CHAT_BUDGET_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('chat_budgets') WHERE name='chat_budget_owner')
                 AND EXISTS(SELECT 1 FROM pragma_index_list('chat_budgets') WHERE origin='u')
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='chat_budgets')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid chat budget indexes or triggers"));
            }
            if min_writer >= CHAT_INQUIRY_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('chat_inquiries') WHERE name='chat_inquiry_due')
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='chat_inquiries')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid chat inquiry indexes or triggers"));
            }
            if min_writer >= CHAT_PLAN_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('chat_plan_steps') WHERE origin='pk')
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='chat_plan_steps')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid chat plan indexes or triggers"));
            }
            if min_writer >= CHAT_REQUEST_WRITER && !db.query_row(
                "SELECT (SELECT count(*) FROM pragma_index_list('chat_requests') WHERE name IN ('chat_pending','chat_permits','chat_one_request'))=3
                 AND (SELECT count(*) FROM pragma_index_list('chat_calls') WHERE name IN ('chat_call_history','chat_call_turn'))=2
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name IN ('chat_requests','chat_calls','chat_sessions'))",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid chat request indexes or triggers"));
            }
            if min_writer >= CHAT_PROFILE_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('chat_profiles') WHERE name='chat_profile_scope')
                 AND (SELECT count(*) FROM pragma_index_list('personal_turns') WHERE name IN ('personal_unread','personal_speaker'))=2
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='chat_profiles')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid chat profile indexes or triggers"));
            }
            if min_writer >= PERSONAL_WRITER && !db.query_row(
                "SELECT (SELECT count(*) FROM pragma_index_list('personal_turns') WHERE name IN ('personal_history','personal_active','personal_queue'))=3
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='personal_turns')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid personal history indexes or triggers"));
            }
            if min_writer >= MANAGER_REVIEW_WRITER && !db.query_row(
                "SELECT (SELECT count(*) FROM pragma_index_list('manager_reviews') WHERE name IN ('manager_review_epoch','manager_question'))=2
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='manager_reviews')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid manager review index or trigger"));
            }
            if min_writer >= PRESENCE_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('presence_sessions') WHERE name='session_expiry')
                 AND EXISTS(SELECT 1 FROM pragma_index_list('briefing_entries') WHERE name='briefing_entry_source')
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
                    AND tbl_name IN ('presence_sessions','presence_state','briefings','briefing_entries'))",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid presence indexes or triggers"));
            }
            if min_writer >= BRIEFING_WRITER && !db.query_row(
                "SELECT (SELECT count(*) FROM pragma_index_list('briefing_sources')
                    WHERE name IN ('briefing_object','briefing_age'))=2
                AND (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND
                     ((name='briefing_report' AND tbl_name='secretary_events')
                      OR (name IN ('briefing_matter','briefing_progress') AND tbl_name='secretary_matters')))=3
                AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name IN ('briefing_sources','briefing_settings'))",
                [], |r|r.get::<_,bool>(0))? {
                return Err(incompatible("invalid briefing source indexes or triggers"));
            }
            if min_writer >= CAPTURE_WRITER
                && !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_index_list('work_captures')
                WHERE name='work_capture_due') AND NOT EXISTS(SELECT 1 FROM sqlite_schema
                WHERE type='trigger' AND tbl_name='work_captures')",
                    [],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(incompatible("invalid final capture queue"));
            }
            if min_writer>=INTERACTION_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('work_interactions')
                WHERE name='one_work_confirmation' AND partial=1 AND [unique]=1)
                AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='work_interactions')",
                [],|r|r.get::<_,bool>(0))? {return Err(incompatible("invalid interaction ledger"));}
            if min_writer >= DIALOGUE_WRITER
                && !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_index_list('direct_turns')
                  WHERE name='direct_one_running' AND partial=1 AND [unique]=1)
                  AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
                  AND tbl_name IN ('direct_turns','direct_permissions'))",
                    [],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(incompatible("invalid private dialogue indexes or triggers"));
            }
            if min_writer >= DIRECT_WRITER
                && !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_index_list('direct_parties')
                   WHERE name='direct_unread' AND partial=1)
                 AND EXISTS(SELECT 1 FROM pragma_index_list('direct_parties')
                   WHERE name='direct_audience')
                 AND EXISTS(SELECT 1 FROM pragma_index_list('direct_envelopes')
                   WHERE name='direct_thread')
                 AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
                   AND tbl_name IN ('direct_envelopes','direct_parties','direct_receipts'))",
                    [],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(incompatible("invalid private message indexes or triggers"));
            }
            if min_writer >= PLAN_DELIVERY_WRITER
                && db.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE type='trigger'
                 AND name IN ('plan_member_changed','plan_member_left')",
                    [],
                    |r| r.get::<_, i64>(0),
                )? != 2
            {
                return Err(incompatible("missing PLAN appointment guards"));
            }
            if min_writer >= GROUPS_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('work_group_orders') WHERE name='work_group_primary' AND [unique]=1 AND partial=1)
                 AND EXISTS(SELECT 1 FROM pragma_index_list('work_group_members') WHERE name='work_group_current' AND [unique]=1 AND partial=1)
                 AND (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN
                     ('work_group_departure','work_group_resident_departure','work_group_seat_departure'))=3",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("missing current group membership or assignment constraint"));
            }
            if min_writer>=PEOPLE_WRITER && db.query_row(
                "SELECT (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN ('person_report','person_secretary')) != 2
                OR EXISTS(SELECT id FROM agents UNION SELECT agent FROM secretary_service EXCEPT SELECT agent FROM person_profiles)
                OR EXISTS(SELECT agent FROM person_profiles EXCEPT SELECT id FROM agents EXCEPT SELECT agent FROM secretary_service)",
                [],|r|r.get::<_,bool>(0))?{
                return Err(incompatible("mismatched person profiles"));
            }
            if min_writer >= MEETING_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('meeting_runs') WHERE name='meeting_live' AND [unique]=1 AND partial=1)
                  AND EXISTS(SELECT 1 FROM pragma_index_list('requirement_meetings') WHERE name='meeting_due' AND partial=1)",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("missing meeting execution or deadline index"));
            }
            if min_writer >= ROLE_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='resident_preference_cleanup' AND tbl_name='project_members')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("missing resident preference cleanup trigger"));
            }
            if min_writer >= SOURCE_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='model_profile_sources' AND tbl_name='model_profiles')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("missing model source binding index"));
            }
            if min_writer >= MODEL_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='model_default_cleanup' AND tbl_name='project_instances')",
                [],|r|r.get::<_,bool>(0))? {
                return Err(incompatible("missing model default cleanup trigger"));
            }
            if min_writer >= CONTINUITY_WRITER && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM secretary_cursor WHERE slot=1 AND seq>=0)
                AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='secretary_report')",
                [], |r|r.get::<_,bool>(0))? {
                return Err(incompatible("missing secretary event cursor or report trigger"));
            }
            if min_writer >= CONVERSATION_WRITER
                && db
                    .prepare("SELECT op FROM conversation_private LIMIT 0")
                    .is_err()
            {
                return Err(incompatible("missing conversation visibility rules"));
            }
        }
        Ok(Self {
            path: path.to_owned(),
            kind,
            format,
            min_reader,
            min_writer,
        })
    }

    fn writer(&self) -> i64 {
        match self.kind {
            Kind::Mailbox => MAILBOX_WRITER,
            Kind::Knowledge => VECTOR_WRITER,
            Kind::Memory => MEMORY_WRITER,
        }
    }

    pub(super) fn writable(&self) -> bool {
        self.write_blocker().is_none()
    }

    pub(super) fn write_blocker(&self) -> Option<&'static str> {
        self.write_blocker_for(self.writer())
    }

    fn write_blocker_for(&self, supported: i64) -> Option<&'static str> {
        if self.kind == Kind::Mailbox && self.min_writer == EXPERIMENTAL_WRITER {
            Some("experimental mailbox writer 58 requires an isolated writer 57 backup")
        } else {
            (self.min_writer > supported).then_some("newer writer required")
        }
    }

    pub(super) fn current(&self) -> bool {
        self.format == FORMAT && self.min_writer == self.writer()
    }
}

// ASCII "MPA1". A nonzero unknown application_id never denotes a legacy store.
const APPLICATION_ID: i64 = 0x4d504131;

/// Repeat compatibility checks on the actual connection before any DDL.
/// A brand-new SQLite file has no schema objects or version markers.
pub(crate) fn before_write(db: &Connection, kind: Kind) -> rusqlite::Result<()> {
    let empty: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)
            AND (SELECT user_version FROM pragma_user_version)=0
            AND (SELECT application_id FROM pragma_application_id)=0",
        [],
        |r| r.get(0),
    )?;
    if !empty {
        let record = Database::inspect(db, Path::new(""), kind)?;
        if let Some(reason) = record.write_blocker() {
            return Err(incompatible(reason));
        }
    }
    Ok(())
}

/// Advance the marker only after the existing idempotent schema initialization
/// finishes. Each database commits independently and can be retried after exit.
pub(crate) fn finish(db: &Connection, kind: Kind) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    if !has_table(&tx, "mpa_format")? {
        tx.execute_batch(
            "CREATE TABLE mpa_format(
            slot INTEGER PRIMARY KEY CHECK(slot=1),kind TEXT NOT NULL,
            min_reader INTEGER NOT NULL,min_writer INTEGER NOT NULL);",
        )?;
        tx.execute(
            "INSERT INTO mpa_format VALUES(1,?1,?2,?2)",
            rusqlite::params![kind.name(), FORMAT],
        )?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", FORMAT)?;
    }
    if kind != Kind::Mailbox
        && tx.query_row(
            "SELECT min_writer FROM mpa_format WHERE slot=1",
            [],
            |row| row.get::<_, i64>(0),
        )? < VECTOR_WRITER
    {
        for table in kind.vector_tables() {
            // NULL deliberately keeps existing vectors out of every space.
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN embedding_space TEXT"
            ))?;
        }
        tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1",
            [VECTOR_WRITER],
        )?;
    }
    if kind == Kind::Memory && !has_table(&tx, "llm_batches")? {
        tx.execute_batch(
            "CREATE TABLE llm_batches(
            job TEXT NOT NULL, ordinal INTEGER NOT NULL, operation TEXT NOT NULL,
            sources TEXT NOT NULL, state TEXT NOT NULL, answer TEXT,revision INTEGER NOT NULL DEFAULT 1,
            created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
            PRIMARY KEY(job,ordinal));
            CREATE INDEX llm_batch_pending ON llm_batches(operation) WHERE state='unknown';
            CREATE TABLE llm_batch_retries(request_id TEXT PRIMARY KEY,digest TEXT NOT NULL,created_ms INTEGER NOT NULL);",
        )?;
        tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1",
            [MEMORY_WRITER],
        )?;
    }
    tx.commit()
}

pub(super) fn regular_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(true),
        Ok(_) => Err(format!("unsafe_storage_file: {}", path.display()).into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn inspect<T>(
    path: &Path,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<Option<T>> {
    let wal = path.with_extension("sqlite3-wal");
    let journal = path.with_extension("sqlite3-journal");
    let has_wal = regular_file(&wal)? && wal.metadata()?.len() > 0;
    let has_journal = regular_file(&journal)? && journal.metadata()?.len() > 0;
    regular_file(&path.with_extension("sqlite3-shm"))?;
    if !regular_file(path)? {
        if has_wal || has_journal {
            return Err(format!("missing_database: {}", path.display()).into());
        }
        return Ok(None);
    }
    if has_journal {
        return Err(format!("pending_rollback_journal: {}", journal.display()).into());
    }
    let scratch;
    let db = if has_wal {
        // immutable=1 ignores committed WAL frames. Replay a private copy and
        // rebuild its transient SHM index, never the source's.
        let root = std::env::temp_dir().join(format!(
            "mpa-preflight-{}",
            crate::store::mint_random_hex(16)?
        ));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        scratch = Scratch(root);
        let copy = scratch.0.join("copy.sqlite3");
        fs::copy(path, &copy)?;
        fs::copy(&wal, scratch.0.join("copy.sqlite3-wal"))?;
        Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?
    } else {
        let path = path
            .to_str()
            .ok_or("non-UTF-8 storage path")?
            .replace('%', "%25")
            .replace('?', "%3F")
            .replace('#', "%23");
        Connection::open_with_flags(
            format!("file:{path}?immutable=1"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?
    };
    db.pragma_update(None, "query_only", true)?;
    read(&db)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()).into())
}
