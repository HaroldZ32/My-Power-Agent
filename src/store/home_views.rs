//! Read order for the local Unix-socket human’s home, workbench and private mail. No
//! cursor is a capability. The store still resolves each complete address
//! (including project instance and appointment) on every read and replay.
use super::*;
use rusqlite::hooks::Action;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

const DATA: u8 = 1;
const SCOPE: u8 = 2;
const ASSIGNMENT: u8 = 4;
const ARRANGEMENT: u8 = 8;

pub struct HomeViews {
    instance: String,
    generation: u64,
    seq: u64,
    changed: Arc<AtomicU8>,
}

impl Store {
    /// Install only on the daemon's single mailbox writer, after migration.
    /// A rolled-back change may cause a conservative reread, never a
    /// snapshot of uncommitted data. No polling or persistent cursor table.
    pub fn observe_home(&mut self) -> Result<HomeViews> {
        let views = HomeViews {
            instance: mint_random_hex(16)?,
            generation: 0,
            seq: 0,
            changed: Arc::default(),
        };
        let changed = views.changed.clone();
        self.db.update_hook(Some(
            move |op: Action, schema: &str, table: &str, _: i64| {
                if schema != "main" {
                    return;
                }
                // A new chat session alone does not invalidate a first send.
                // Replacement/revocation first deletes the old session.
                let flag = match table {
                    "arrangement_revisions" | "arrangement_members" => ARRANGEMENT,
                    "assignment_outbox"
                    | "assignment_plans"
                    | "assignment_attempts"
                    | "assignment_hosts" => ASSIGNMENT | DATA,
                    "chat_sessions" if op == Action::SQLITE_INSERT => DATA,
                    "chat_sessions"
                    | "chat_profiles"
                    | "person_profiles"
                    | "secretary_service"
                    | "model_profiles"
                    | "model_defaults"
                    | "director_manager"
                    | "director_devices"
                    | "projects"
                    | "project_instances"
                    | "project_members"
                    | "work_boards"
                    | "conversation_devices"
                    | "direct_permissions" => SCOPE,
                    "personal_turns"
                    | "chat_requests"
                    | "chat_calls"
                    | "personal_host_slots"
                    | "assignments"
                    | "assignment_revisions"
                    | "secretary_messages"
                    | "secretary_matters"
                    | "secretary_drafts"
                    | "direct_parties"
                    | "direct_envelopes"
                    | "order_attempts"
                    | "work_runs"
                    | "run_environments" => DATA,
                    _ => return,
                };
                changed.fetch_or(flag, Ordering::Relaxed);
            },
        ))?;
        Ok(views)
    }
}

impl HomeViews {
    pub fn take_assignment_wake(&self) -> bool {
        self.changed.fetch_and(!ASSIGNMENT, Ordering::Relaxed) & ASSIGNMENT != 0
    }

    pub fn document(command: &ControlCommand) -> bool {
        let request = match command {
            ControlCommand::Work(WorkCommand::Secretary { request }) => request,
            ControlCommand::Work(
                WorkCommand::Conversation { device: None, .. }
                | WorkCommand::Direct { .. }
                | WorkCommand::Contacts { .. },
            ) => return true,
            ControlCommand::Work(WorkCommand::Snapshot(cmd))
                if matches!(cmd.op, crate::snapshot::Op::ReviewVersion { .. }) =>
            {
                return true;
            }
            _ => return false,
        };
        matches!(
            request["action"].as_str(),
            Some(
                "personal.list"
                    | "personal.assignments"
                    | "personal.matters"
                    | "personal.matter"
                    | "personal.arrangement.get"
                    | "personal.arrangement.save"
                    | "personal.receipt"
                    | "personal.answer_order"
                    | "personal.send"
                    | "personal.legacy_receipt"
                    | "personal.contacts"
                    | "personal.profiles"
                    | "personal.notices"
                    | "personal.notice_ack"
                    | "personal.seen"
                    | "personal.request"
                    | "personal.decide"
                    | "personal.perform"
                    | "personal.pause"
                    | "personal.control"
                    | "personal.interrupt"
                    | "personal.revoke"
                    | "personal.bind"
                    | "personal.evidence"
            )
        )
    }

    /// Called once per job, before releasing the serial mailbox worker.
    /// A single authority change invalidates all contact-specific cursors
    /// belonging to this home, including cached summaries of other peers.
    pub fn finish(&mut self, document: Option<&mut Value>) -> Option<Value> {
        let mut flags = self.changed.swap(0, Ordering::Relaxed) & !ASSIGNMENT;
        // The local save is the sole proposal writer. Its document exists
        // only after commit. SQLite can also invoke the hook before rollback.
        if document.is_none() {
            flags &= !ARRANGEMENT;
        }
        if flags == 0 && document.is_none() {
            return None;
        }
        if flags & SCOPE != 0 || self.seq == u64::MAX {
            self.generation += 1;
            self.seq = 0;
        }
        self.seq += 1;
        let epoch = format!("{}.{}", self.instance, self.generation);
        if let Some(Value::Object(map)) = document {
            map.insert("view_epoch".into(), json!(epoch));
            map.insert("snapshot_seq".into(), json!(self.seq));
        }
        (flags != 0).then(|| json!({"view_epoch":epoch,"snapshot_seq":self.seq}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_changes_refresh_only_the_home_after_success() {
        let mut store = Store::open(Path::new(":memory:"), 256, BTreeSet::new()).unwrap();
        let mut clock = store.observe_home().unwrap();
        let command = ControlCommand::Work(WorkCommand::Secretary {
            request: json!({"action":"personal.arrangement.save"}),
        });
        assert!(HomeViews::document(&command));
        // Exercise the actual hook with a deferred anchor. An incomplete
        // proposal rolls back without waking either consumer.
        let insert = "INSERT INTO arrangement_revisions VALUES(
            'a',1,'0','local','u','r',lower(hex(zeroblob(32))),'p',NULL,'[]',1)";
        let tx = store.db.transaction().unwrap();
        tx.execute(insert, []).unwrap();
        tx.rollback().unwrap();
        assert!(!clock.take_assignment_wake());
        assert_eq!(clock.finish(None), None);

        // Isolate the notification contract from the membership fixture.
        // No synthetic proposal survives the transaction.
        let tx = store.db.transaction().unwrap();
        tx.execute(insert, []).unwrap();
        tx.execute("DELETE FROM arrangement_revisions WHERE anchor_id='a'", [])
            .unwrap();
        tx.commit().unwrap();
        assert!(!clock.take_assignment_wake());
        let mut saved = json!({});
        let stamp = clock.finish(Some(&mut saved)).unwrap();
        assert_eq!(saved, stamp);
        let mut replay = json!({});
        assert!(!clock.take_assignment_wake());
        assert_eq!(clock.finish(Some(&mut replay)), None);
        assert_eq!(saved["view_epoch"], replay["view_epoch"]);
        assert!(replay["snapshot_seq"].as_u64() > saved["snapshot_seq"].as_u64());
    }

    #[test]
    fn private_clock_uses_worker_order_even_when_writes_race_with_reads() {
        let mut store = Store::open(Path::new(":memory:"), 256, BTreeSet::new()).unwrap();
        let mut clock = store.observe_home().unwrap();
        let mut first = json!({});
        assert_eq!(clock.finish(Some(&mut first)), None);
        store
            .db
            .execute("INSERT INTO chat_sessions VALUES('who','s','f')", [])
            .unwrap();
        let mut receipt = json!({});
        let changed = clock.finish(Some(&mut receipt)).unwrap();
        assert_eq!(receipt, changed);
        assert_eq!(receipt["view_epoch"], first["view_epoch"]);
        assert!(receipt["snapshot_seq"].as_u64() > first["snapshot_seq"].as_u64());
        assert_eq!(clock.finish(None), None);
        store
            .db
            .execute("DELETE FROM chat_sessions WHERE identity='who'", [])
            .unwrap();
        let revoked = clock.finish(None).unwrap();
        assert_ne!(receipt["view_epoch"], revoked["view_epoch"]);
        let mut current = json!({});
        clock.finish(Some(&mut current));
        assert_eq!(current["view_epoch"], revoked["view_epoch"]);
        assert!(current["snapshot_seq"].as_u64() > revoked["snapshot_seq"].as_u64());
    }
}
