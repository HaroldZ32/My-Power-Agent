//! Reject real SQLite operations inside the migration, including commit.
//! No production fault injection switch or intermediate format is needed.
use super::*;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[test]
fn each_interrupted_mapping_rebuild_opens_as_an_intact_old_database() {
    for stage in [
        "rename", "create", "copy", "drop", "verify", "writer", "commit",
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mailbox.sqlite3");
        let mut db = Store::open(&path, 16, Default::default()).unwrap().db;
        db.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/remove-writer-68.sql"
        )))
        .unwrap();
        db.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/remove-writer-67.sql"
        )))
        .unwrap();
        db.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/remove-writer-66.sql"
        )))
        .unwrap();
        db.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/remove-writer-65.sql"
        )))
        .unwrap();
        db.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/remove-writer-64.sql"
        )))
        .unwrap();
        db.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/remove-writer-61.sql"
        )))
        .unwrap();
        db.execute("UPDATE mpa_format SET min_writer=60", [])
            .unwrap();
        let hit = Arc::new(AtomicBool::new(false));
        let observed = hit.clone();
        if stage == "commit" {
            db.commit_hook(Some(move || {
                observed.store(true, Ordering::Relaxed);
                true
            }))
            .unwrap();
        } else {
            db.authorizer(Some(move |ctx: AuthContext<'_>| {
                let stop = matches!(
                    (stage, ctx.action),
                    (
                        "rename",
                        AuthAction::AlterTable {
                            table_name: "dispatch_call_items",
                            ..
                        }
                    ) | (
                        "create",
                        AuthAction::CreateTable {
                            table_name: "dispatch_call_items"
                        }
                    ) | (
                        "copy",
                        AuthAction::Insert {
                            table_name: "dispatch_call_items"
                        }
                    ) | (
                        "drop",
                        AuthAction::DropTable {
                            table_name: "mappings_60"
                        }
                    ) | (
                        "verify",
                        AuthAction::Read {
                            table_name: "dispatch_call_items",
                            column_name: "assignment_ref"
                        }
                    ) | (
                        "writer",
                        AuthAction::Update {
                            table_name: "mpa_format",
                            column_name: "min_writer"
                        }
                    )
                );
                if stop {
                    observed.store(true, Ordering::Relaxed);
                    Authorization::Deny
                } else {
                    Authorization::Allow
                }
            }))
            .unwrap();
        }
        assert!(initialize(&mut db).is_err(), "{stage}");
        assert!(hit.load(Ordering::Relaxed), "{stage}");
        drop(db);
        let mut db = Connection::open(&path).unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        assert_eq!(
            db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            60,
            "{stage}"
        );
        database::dispatch::verify(&db, 60).unwrap();
        database::assignments::verify(&db, 60).unwrap();
        assert!(!database::has_table(&db, "mappings_60").unwrap());
        initialize(&mut db).unwrap();
        database::assignments::verify(&db, database::MAILBOX_WRITER).unwrap();
        database::dispatch::verify(&db, database::MAILBOX_WRITER).unwrap();
    }
}
