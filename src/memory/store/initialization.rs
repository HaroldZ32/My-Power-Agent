//! The old writer could leave memories committed without skills if the
//! process died between those two CREATE statements.
use super::*;
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::process::{self, Command};

const CHILD: &str = "MPA_TEST_MEMORY_INIT_DIR";
const POINT: &str = "MPA_TEST_MEMORY_INIT_STATEMENT";

fn interrupt(path: PathBuf, statement: String) -> ! {
    let (kind, schema) = if statement.contains("kb_chunks") {
        (Kind::Knowledge, SharedKbStore::SCHEMA)
    } else {
        (Kind::Memory, AgentMemoryStore::SCHEMA)
    };
    let mut db = Connection::open(path).unwrap();
    db.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |event: TraceEvent<'_>| {
            if let TraceEvent::Stmt(_, sql) = event {
                if sql.contains(&statement) {
                    // No transaction or connection destructor runs.
                    process::exit(29);
                }
            }
        }),
    )
    .unwrap();
    initialize(&db, kind, schema).unwrap();
    panic!("initialization did not hit the selected statement")
}

#[test]
fn v25_interrupted_memory_initialization_is_atomic_and_retriable() {
    if let Some(path) = std::env::var_os(CHILD) {
        interrupt(path.into(), std::env::var(POINT).unwrap());
    }
    for (relative, statement, version) in [
        (
            "agents/8640/memory.sqlite3",
            "CREATE TABLE IF NOT EXISTS skills (",
            3,
        ),
        ("agents/8640/memory.sqlite3", "CREATE TABLE llm_batches(", 3),
        (
            "shared/kb.sqlite3",
            "CREATE TABLE IF NOT EXISTS kb_chunks (",
            2,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(relative);
        ensure_private_dir(path.parent().unwrap()).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, &path)
            .env(POINT, statement)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(29), "{result:?}");
        assert!(path.is_file());
        let db = Connection::open(&path).unwrap();
        let tables: u32 = db
            .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tables, 0, "{statement}");
        drop(db);
        for _ in 0..2 {
            let mut stores = MemoryStorageManager::open(dir.path().to_owned()).unwrap();
            stores.agent_mut("8640").unwrap();
            let db = Connection::open(&path).unwrap();
            let writer: i64 = db
                .query_row("SELECT min_writer FROM mpa_format WHERE slot=1", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(writer, version);
        }
    }
}
