//! Compare the cached projection with a direct board read. SQL trace counters
//! keep the hot path bounded independent of wall-clock noise in CI.
use super::*;
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::sync::{Arc, Mutex};
use std::time::Instant;

fn sample(store: &mut Store, projects: usize, orders: usize) {
    let mut board = json!(Board::default());
    board["version"] = json!(7);
    board["orders"]=json!((0..orders).map(|i|json!({
        "id":format!("O-{i}"),"owner":"", "issuer":"0","outcome":format!("Goal {i}"),
        "scope":"test","acceptance":"not shown","state":(["READY","SUBMITTED","FAILED","ACCEPTED","CANCELLED"][i%5]),
        "hold":false,"approval":false,"note":"","depends_on":[],"version":1
    })).collect::<Vec<_>>());
    let body = board.to_string();
    for n in 0..projects {
        let name = format!("proj-{n:03}");
        store
            .execute_control(ControlCommand::CreateProject {
                name: name.clone(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
        store
            .db
            .execute("INSERT INTO work_boards VALUES(?,?)", params![name, body])
            .unwrap();
    }
}

fn direct(db: &Connection, name: &str) -> Value {
    let p = Store::query_project(db, name).unwrap().unwrap();
    let uid = knowledge::uid(db, name).unwrap();
    let b = Board::load(db, &p).unwrap();
    let activity = Activity::load(db, name, &b).unwrap();
    let profiles = people(db).unwrap();
    let project = stages::Project {
        board: &b,
        activity: &activity,
        profiles: &profiles,
        status: &p.status,
        updated: p.updated_ms,
    };
    let questions: u32 = db.query_row(
        "SELECT count(*) FROM human_questions WHERE project_name=? AND status='pending' AND kind!='alert'",
        [name], |r| r.get(0)).unwrap();
    let deliveries: u32 = db
        .query_row(
            "SELECT count(*) FROM delivery_orders WHERE uid=? AND state='WAITING_APPROVAL'",
            [&uid],
            |r| r.get(0),
        )
        .unwrap();
    let mut summary = project.summary(name, &uid, (questions + deliveries) as usize, p.updated_ms);
    if deliveries > 0 {
        summary["pending_deliveries"] = json!(deliveries);
    }
    summary
}

#[derive(Default, Debug)]
struct Metrics {
    statements: usize,
    rows: usize,
    boards: usize,
}

#[test]
fn overview_hot_page_does_not_read_boards_or_grow_with_unopened_projects() {
    for (projects, orders) in [(1, 1), (10, 1), (100, 1), (10, 128), (100, 128)] {
        let mut s = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
        sample(&mut s, projects, orders);
        let metrics = Arc::new(Mutex::new(Metrics::default()));
        let log = metrics.clone();
        s.db.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT | TraceEventCodes::SQLITE_TRACE_ROW,
            Some(move |event: TraceEvent<'_>| {
                let mut m = log.lock().unwrap();
                match event {
                    TraceEvent::Stmt(_, sql) => {
                        m.statements += 1;
                        m.boards += usize::from(sql.contains("SELECT body FROM work_boards"));
                    }
                    TraceEvent::Row(_) => m.rows += 1,
                    _ => (),
                }
            }),
        )
        .unwrap();
        let req = json!({"view":"projects","limit":4});
        let started = Instant::now();
        let page = read(&s.db, &req).unwrap();
        let cold_time = started.elapsed();
        let cold = std::mem::take(&mut *metrics.lock().unwrap());
        assert_eq!(cold.boards, projects.min(5));
        let bytes = page.to_string().len();
        for row in page["items"].as_array().unwrap() {
            assert_eq!(*row, direct(&s.db, row["project"].as_str().unwrap()));
        }
        let mut times = vec![];
        let mut hot = Metrics::default();
        for _ in 0..41 {
            *metrics.lock().unwrap() = Metrics::default();
            let started = Instant::now();
            let next = read(&s.db, &req).unwrap();
            times.push(started.elapsed());
            hot = std::mem::take(&mut *metrics.lock().unwrap());
            assert_eq!(next["items"], page["items"]);
            assert_eq!(hot.boards, 0);
            assert!(hot.statements <= 2 && hot.rows <= 6, "{hot:?}");
        }
        times.sort_unstable();
        eprintln!("F4 projects={projects} orders/project={orders} page=4 cold {cold:?} {cold_time:?} hot {hot:?} bytes={bytes} p50={:?} p95={:?}", times[20],times[38]);
    }
}

#[test]
fn waiting_delivery_count_follows_the_original_project_and_clears_after_approval() {
    let mut s = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
    sample(&mut s, 2, 1);
    let uid = knowledge::uid(&s.db, "proj-001").unwrap();
    let page = || read(&s.db, &json!({"view":"projects","filter":"decisions"})).unwrap();
    assert_eq!(page()["items"], json!([]));
    s.db.execute(
        "INSERT INTO delivery_orders(uid,id,state,method,body,created_ms)
        VALUES(?1,'D-1','WAITING_APPROVAL','directory','{}',1),
              (?1,'D-2','WAITING_APPROVAL','archive','{}',2),
              (?1,'D-3','SUCCEEDED','directory','{}',3)",
        [&uid],
    )
    .unwrap();
    for _ in 0..2 {
        let p = page();
        assert_eq!(p["items"].as_array().unwrap().len(), 1);
        let row = &p["items"][0];
        assert_eq!(*row, direct(&s.db, "proj-001"));
        assert_eq!(row["instance"], uid);
        assert_eq!(row["pending_deliveries"], 2);
        assert_eq!(row["decisions"], 2);
    }
    s.db.execute(
        "UPDATE delivery_orders SET state='QUEUED' WHERE id='D-1'",
        [],
    )
    .unwrap();
    assert_eq!(page()["items"][0]["pending_deliveries"], 1);
    assert_eq!(page()["items"][0], direct(&s.db, "proj-001"));
    s.db.execute(
        "UPDATE delivery_orders SET state='CANCELLED' WHERE id='D-2'",
        [],
    )
    .unwrap();
    assert_eq!(page()["items"], json!([]));
}

#[test]
fn overview_invalidates_ready_owners_across_projects() {
    let mut s = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
    sample(&mut s, 4, 1);
    s.db.execute_batch(
        "UPDATE work_boards SET body=json_set(body,'$.enabled',json('true'),
         '$.leader',project,'$.orders[0].approval',json('true'));",
    )
    .unwrap();
    let warm = || {
        let page = read(&s.db, &json!({"view":"projects","limit":4})).unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 4);
        for row in page["items"].as_array().unwrap() {
            assert_eq!(*row, direct(&s.db, row["project"].as_str().unwrap()));
        }
    };
    let cached = || {
        s.db.prepare("SELECT project FROM temp.overview_cache ORDER BY project")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    warm();
    s.db.execute_batch(
        "INSERT INTO work_runs(id,project,owner,order_id,started_ms)
         VALUES('r','proj-003','proj-000','O-0',1);",
    )
    .unwrap();
    assert_eq!(cached(), ["proj-001", "proj-002"]);
    warm();
    s.db.execute_batch("UPDATE work_runs SET owner='proj-001' WHERE id='r';")
        .unwrap();
    assert_eq!(cached(), ["proj-002"]);
    warm();
    s.db.execute_batch("UPDATE work_runs SET ended_ms=2 WHERE id='r';")
        .unwrap();
    assert_eq!(cached(), ["proj-000", "proj-002"]);
    warm();
    s.db.execute_batch("UPDATE work_runs SET ended_ms=NULL WHERE id='r';")
        .unwrap();
    warm();
    s.db.execute_batch("DELETE FROM work_runs WHERE id='r';")
        .unwrap();
    assert_eq!(cached(), ["proj-000", "proj-002"]);
    warm();
}

#[test]
fn overview_invalidation_survives_rollback_and_missed_or_out_of_order_events() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("db");
    let mut s = Store::open(&file, 16, Default::default()).unwrap();
    sample(&mut s, 3, 10);
    let name = "proj-000";
    let uid = knowledge::uid(&s.db, name).unwrap();
    let req = json!({"view":"projects","limit":1});
    let first = read(&s.db, &req).unwrap();
    let summary = json!({"view":"project","project":name,"instance":uid});
    assert_eq!(read(&s.db, &summary).unwrap()["total"], 10);
    s.db.execute_batch("SAVEPOINT pending;
        INSERT INTO human_questions(id,project_name,asked_by,prompt,created_ms) VALUES('q','proj-000','0','check',1);").unwrap();
    let changed = read(&s.db, &summary).unwrap();
    assert_eq!(changed["decisions"], 3);
    assert_eq!(changed["decisions"], direct(&s.db, name)["decisions"]);
    s.db.execute_batch("ROLLBACK TO pending; RELEASE pending")
        .unwrap();
    assert_eq!(read(&s.db, &summary).unwrap()["decisions"], 2);

    // Same version, no UI event. The other connection cannot fire our
    // triggers. data_version still rejects stale summaries on the next read.
    let other = Connection::open(&file).unwrap();
    other.execute("UPDATE work_boards SET body=json_set(body,'$.orders[0].state','SUBMITTED') WHERE project=?",[name]).unwrap();
    let fresh = read(&s.db, &req).unwrap();
    assert_eq!(fresh["items"][0], direct(&s.db, name));
    assert_eq!(fresh["items"][0]["decisions"], 3);
    // Even if a lower version arrives, never trust a previously cached count.
    s.db.execute("UPDATE work_boards SET body=json_set(body,'$.version',6,'$.orders[0].state','ACCEPTED') WHERE project=?",[name]).unwrap();
    assert_eq!(read(&s.db, &req).unwrap()["items"][0], direct(&s.db, name));
    s.execute_control(ControlCommand::DeleteProject {
        project_name: name.into(),
        force: true,
    })
    .unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: name.into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    assert_eq!(
        read(&s.db, &summary).unwrap_err().code(),
        "stale_project_instance"
    );
    let old = json!({"view":"projects","limit":1,"cursor":first["cursor"]});
    assert_eq!(read(&s.db, &old).unwrap_err().code(), "work_cursor_expired");
    assert_eq!(read(&s.db, &req).unwrap()["items"][0]["total"], 0);
}
