//! In-memory store protocol only. The clock covers just this mailbox thread.
use super::*;
use requests::v2::direct::test_queue_advice;
use std::time::Duration;

const NOW: i64 = 1_800_000_000_000;

fn baseline(db: &Connection, project: &str) {
    let snap = crate::snapshot::Snapshot {
        id: mint_random_hex(12).unwrap(),
        uid: knowledge::uid(db, project).unwrap(),
        root: mint_random_hex(32).unwrap(),
        format: crate::snapshot::FORMAT.into(),
        parents: vec![],
        purpose: "baseline".into(),
        source: Default::default(),
        created_ms: 10,
    };
    db.execute(
        "INSERT INTO snapshot_operations VALUES(?1,?2,?1,'{}',?3,'writing',10)",
        params![snap.id, snap.uid, json!(snap).to_string()],
    )
    .unwrap();
    snapshots::publish(db, &snap.uid, &snap.id, false).unwrap();
    db.execute(
        "INSERT INTO snapshot_projects VALUES(?1,?2,?2,1,'{}')",
        params![snap.uid, snap.id],
    )
    .unwrap();
}

fn grant(s: &mut Store, permissions: Value) -> Value {
    change(
        s,
        "delta",
        json!({"action":"relation.grant","module":"M","applies_to":"V","provider":"omega",
            "permissions":permissions,"expires_ms":now_ms()+10_000}),
    )
}

fn dependent(s: &mut Store, project: &str, approval: bool) -> Value {
    let p = Store::query_project(&s.db, project).unwrap().unwrap();
    let b = Board::load(&s.db, &p).unwrap();
    let opaque = mint_random_hex(16).unwrap();
    change(
        s,
        project,
        json!({"action":"create","outcome":opaque,"scope":opaque,"acceptance":opaque,
            "depends_on":[b.orders[0].id],"approval":approval}),
    )
}

fn pair() -> (Store, Value, String) {
    let mut s = projects(false, 2);
    s.cross_priority = false;
    let opaque = competing_goals(&mut s, &["delta", "omega"], false);
    dependent(&mut s, "omega", false);
    dependent(&mut s, "delta", true);
    baseline(&s.db, "delta");
    baseline(&s.db, "omega");
    let t = open(&mut s);
    (s, t, opaque)
}

fn lookup(s: &mut Store, t: &Value) -> Value {
    invoke(s, t, "chat_lookup", json!({"view":"coordination"})).unwrap()
}

#[test]
fn queue_advice_is_read_only_and_preserves_the_original_claim_and_conflict_reference() {
    test_clock::at(NOW, || {
        let (mut s, t, opaque) = pair();
        grant(&mut s, json!(["report", "receipt"]));
        environment::observe_installed(&s.db, &["pi", "codex"]).unwrap();
        let off = test_queue_advice(false);
        let original = lookup(&mut s, &t);
        assert!(original["items"][0].get("queue_advice").is_none());
        drop(off);
        let _on = test_queue_advice(true);
        let page = lookup(&mut s, &t);
        let mut item = page["items"][0].clone();
        let advice = item
            .as_object_mut()
            .unwrap()
            .remove("queue_advice")
            .unwrap();
        assert_eq!(item, original["items"][0]);
        assert!(!page.to_string().contains(&opaque));
        let head = |project: &str, waits: usize| {
            let p = Store::query_project(&s.db, project).unwrap().unwrap();
            let b = Board::load(&s.db, &p).unwrap();
            json!({"project_ref":knowledge::uid(&s.db, project).unwrap(),
                "order_id":b.orders[0].id,"revision":b.orders[0].version,
                "visible_direct_waits":waits,"observed_wait_ms":null})
        };
        assert_eq!(
            advice,
            json!({"mode":"read_only","valid_for":"current_pair_only",
            "basis":"visible_direct_waits","preferred":head("omega", 1),
            "would_delay":head("delta", 0),"balance":null})
        );
        let filtered = invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":"coordination",
            "project_ref":item["project_ref"]}),
        )
        .unwrap();
        assert_eq!(filtered["items"], page["items"]);
        // Recompute the complete projection without recording a chat call.
        let changes = s.db.total_changes();
        assert!(requests::lookup_reusable(&s.db, &t, &page).unwrap());
        assert_eq!(s.db.total_changes(), changes);
        for table in [
            "work_runs",
            "order_attempts",
            "manager_reviews",
            "chat_requests",
            "dispatch_call_items",
        ] {
            assert_eq!(count(&s.db, &format!("SELECT count(*) FROM {table}")), 0);
        }
        let work = schedule(&mut s, None).unwrap();
        assert_eq!(work["project"], "delta");
        assert_eq!(work["order_id"], advice["would_delay"]["order_id"]);
        assert!(!requests::lookup_reusable(&s.db, &t, &page).unwrap());
        assert!(lookup(&mut s, &t)["items"][0].get("queue_advice").is_none());
    });
}

#[test]
fn queue_advice_requires_one_live_link_and_the_same_manager_term() {
    test_clock::at(NOW, || {
        let _on = test_queue_advice(true);
        let (mut s, t, _) = pair();
        environment::observe_installed(&s.db, &["pi", "codex"]).unwrap();
        grant(&mut s, json!(["report"]));
        grant(&mut s, json!(["receipt"]));
        let blocked = json!([{"agent":"8381","blocked":true}]);
        assert_eq!(lookup(&mut s, &t)["items"], blocked);
        let link = grant(&mut s, json!(["report", "receipt"]));
        let visible = lookup(&mut s, &t);
        assert!(visible["items"][0]["queue_advice"].is_object());
        change(
            &mut s,
            "delta",
            json!({"action":"relation.revoke","id":link["id"]}),
        );
        assert!(!requests::lookup_reusable(&s.db, &t, &visible).unwrap());
        assert_eq!(lookup(&mut s, &t)["items"], blocked);
        grant(&mut s, json!(["report", "receipt"]));
        let replacement = lookup(&mut s, &t);
        assert!(replacement["items"][0]["queue_advice"].is_object());
        test_clock::advance(Duration::from_secs(10));
        assert!(!requests::lookup_reusable(&s.db, &t, &replacement).unwrap());
        assert_eq!(lookup(&mut s, &t)["items"], blocked);
        test_clock::advance(Duration::from_secs(45));
        grant(&mut s, json!(["report", "receipt"]));
        let last = lookup(&mut s, &t);
        assert!(last["items"][0]["queue_advice"].is_object());
        test_clock::advance(Duration::from_secs(5));
        assert!(!requests::lookup_reusable(&s.db, &t, &last).unwrap());
    });
}

#[test]
fn queue_advice_requires_observed_hosts_fresh_heads_and_unequal_direct_waits() {
    test_clock::at(NOW, || {
        let _on = test_queue_advice(true);
        let (mut s, t, _) = pair();
        grant(&mut s, json!(["report", "receipt"]));
        let advice = |s: &mut Store| lookup(s, &t)["items"][0]["queue_advice"].clone();
        assert!(advice(&mut s).is_null());
        environment::observe_installed(&s.db, &["pi", "codex"]).unwrap();
        assert!(advice(&mut s).is_object());
        dependent(&mut s, "delta", false);
        assert!(advice(&mut s).is_null());
        dependent(&mut s, "delta", false);
        let favored = advice(&mut s);
        assert_eq!(favored["preferred"]["visible_direct_waits"], 2);
        let run = mint_random_hex(16).unwrap();
        s.db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms)
             VALUES(?,'delta','8381',?,?)",
            params![run, field(&favored["preferred"], "order_id").unwrap(), NOW],
        )
        .unwrap();
        assert!(advice(&mut s).is_null());
        s.db.execute(
            "UPDATE work_runs SET ended_ms=? WHERE id=?",
            params![NOW, run],
        )
        .unwrap();
        assert!(advice(&mut s).is_null());
    });
}
