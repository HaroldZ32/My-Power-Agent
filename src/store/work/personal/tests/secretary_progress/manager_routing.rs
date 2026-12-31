//! Role decisions use real personal-turn receipts. A deliberately fabricated
//! tool invocation is checked by the store even if the host never offered it.
use super::*;
pub(in crate::store::work::personal::tests) mod direct;

fn appoint(s: &Store, level: i64) {
    let current = director::appointment(&s.db).unwrap();
    let request = json!({"action":"appoint","agent":"8921","projects":["delta"],
        "epoch":current["epoch"],"level":level});
    let (id, policy) = Store::manager_policy(&s.db, &request, &current).unwrap();
    director::replace_appointment(&s.db, id.as_deref(), &policy).unwrap();
}

pub(in crate::store::work::personal::tests) fn officer(level: i64) -> Store {
    let s = appointment_store();
    appoint(&s, level);
    bind_chat(&s.db);
    s
}

fn bind_chat(db: &Connection) {
    models::write_model(db,&json!({"action":"create","request_id":"desk","profile_id":"desk",
        "name":"desk","version":models::version(db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
    profile::bind(
        db,
        &json!({"action":"personal.bind","scope":"default","request_id":"set",
        "version":0,"binding":{"profile_id":"desk","revision":1}}),
    )
    .unwrap();
}

fn end_chat(db: &Connection, key: &str) {
    let t = finish(
        db,
        &json!({"action":"personal.finish","request_id":key,"reason":"service_interrupted"}),
    )
    .unwrap();
    assert_eq!(t["status"], "waiting", "{t}");
}

pub(super) fn board(db: &Connection) -> Board {
    Board::load(db, &Store::query_project(db, "delta").unwrap().unwrap()).unwrap()
}

fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}
