//! M71's actual paired operations. The independent fixture is deliberately
//! frozen, so removing a current catalog entry cannot shrink the denominator.
use super::*;
mod protocol;
use catalog::{HomeRoute, USER_ACTION_CATALOG};
use std::collections::{BTreeMap, BTreeSet};

const MATRIX: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/e2e/m71_actions.tsv"
));

struct Row {
    operation: &'static str,
    codes: &'static str,
    path: &'static str,
    cases: &'static str,
}

fn rows() -> impl Iterator<Item = Row> {
    MATRIX.lines().skip(1).map(|line| {
        let [operation, codes, path, cases] =
            line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        Row {
            operation,
            codes,
            path,
            cases,
        }
    })
}

impl Row {
    fn selector(&self) -> (&str, Option<(&str, &str)>) {
        let Some((tool, value)) = self.operation.split_once('.') else {
            return (self.operation, None);
        };
        let field = match tool {
            "chat_message" => "audience",
            "chat_staffing" => "mode",
            _ => "action",
        };
        (tool, Some((field, value)))
    }

    fn offered(&self, tools: &[Value]) -> bool {
        let (name, selector) = self.selector();
        tools.iter().any(|schema| {
            schema["name"] == name
                && selector.is_none_or(|(field, value)| {
                    schema["inputSchema"]["properties"][field]["enum"]
                        .as_array()
                        .is_some_and(|choices| choices.iter().any(|s| s == value))
                })
        })
    }

    fn arguments(&self) -> Value {
        let mut args = json!({});
        if let Some((key, value)) = self.selector().1 {
            args[key] = json!(value);
        }
        args
    }
}

#[test]
fn v26_all_m71_operations_have_an_explicit_route_and_scoped_discovery() {
    // Hash the canonical rows as well as counting them. A replacement with
    // the same number of operations or a moved case must trigger review.
    assert_eq!(
        sha256_hex(&MATRIX.replace("\r\n", "\n")),
        "33efa7cd11f6571e4da7068c1c847893e933d202cb90c6d418da13f757e063d3"
    );
    let secretary = catalog::personal_chat_tools("personal_secretary", true, true);
    let office = catalog::personal_chat_tools("personal_dispatch", true, true);
    let blocked = [
        catalog::personal_chat_tools("personal", true, true),
        catalog::personal_chat_tools("personal_secretary", true, false),
        catalog::personal_chat_tools("personal_secretary", false, true),
        catalog::personal_chat_tools("personal_dispatch", true, false),
        catalog::personal_chat_tools("personal_dispatch", false, true),
    ];
    let mut names = BTreeSet::new();
    let mut cases = BTreeSet::new();
    let mut routes = BTreeMap::new();
    let mut memberships = 0;
    for row in rows() {
        let op = row.operation;
        let (tool, selector) = row.selector();
        assert!(names.insert(op), "duplicate {op}");
        let from = row.cases.split(',').collect::<BTreeSet<_>>();
        assert_eq!(from.len(), row.cases.split(',').count(), "{op}");
        for case in from {
            assert!(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/e2e")
                    .join(format!("{case}.py"))
                    .is_file(),
                "{op}: {case}"
            );
            memberships += 1;
            cases.insert(case);
        }
        *routes.entry(row.path).or_insert(0) += 1;
        let retired = row.path == "retired";
        let direct = row.path == "direct";
        assert_eq!(row.offered(&secretary), !retired, "{op}");
        assert_eq!(row.offered(&office), direct, "{op}");
        assert!(blocked.iter().all(|tools| !row.offered(tools)), "{op}");
        assert!(catalog::is_personal_plan_tool(tool), "{op}");
        for code in row.codes.split(',') {
            let spec = USER_ACTION_CATALOG
                .iter()
                .find(|s| s.code == code)
                .unwrap_or_else(|| panic!("missing historical action {code}"));
            if retired {
                assert!(
                    matches!(spec.home_route, HomeRoute::Excluded { .. }),
                    "{op}"
                );
                assert_eq!(spec.work_action, None, "{op}");
                continue;
            }
            let HomeRoute::Connected {
                tool: active,
                selector_field,
                selector_values,
            } = spec.home_route
            else {
                panic!("disconnected {op}: {code}")
            };
            assert_eq!(active, tool, "{op}");
            assert_eq!(selector_field, selector.map(|item| item.0), "{op}");
            if let Some((_, value)) = selector {
                assert!(selector_values.contains(&value), "{op}");
            } else {
                assert!(selector_values.is_empty(), "{op}");
            }
        }
        let args = row.arguments();
        for (source, role, expected) in [
            ("local_human_composer", "manager", direct),
            ("local_human_composer", "leader", direct),
            ("local_human_composer", "member", false),
            ("result_event", "leader", false),
        ] {
            let turn = json!({"source":source,"dispatch_role":role,"dispatch_protocol":2});
            let expected = expected
                || role == "manager"
                    && matches!(
                        op,
                        "chat_meeting.open" | "chat_coordination.wait" | "chat_coordination.move"
                    );
            assert_eq!(
                requests::v2::direct::allows_call(&turn, tool, &args),
                expected,
                "{op}: {source} / {role}"
            );
        }
    }
    assert_eq!((names.len(), cases.len(), memberships), (108, 22, 157));
    assert_eq!(
        routes,
        BTreeMap::from([("review", 100), ("direct", 5), ("retired", 3)])
    );
}

// Use the actual mailbox guard with opaque input. No host is started. Check
// both principal and attempt so the test cannot pass on a missing tool alone.
#[test]
fn v26_wrong_actor_or_attempt_never_records_a_call_or_business_effect() {
    let s = store();
    let db = &s.db;
    let mut seed = message(db, "v26");
    seed["text"] = json!(mint_random_hex(16).unwrap());
    begin(db, &seed).unwrap();
    let turn = launch(db, "v26").unwrap();
    let changes = db.total_changes();
    for row in rows() {
        let (tool, _) = row.selector();
        let call = json!({"request_id":"v26","actor":turn["to"]["id"],"attempt":turn["starts"],
            "tool":tool,"args":row.arguments(),"platform":{}});
        for (key, invalid) in [("actor", json!("another-contact")), ("attempt", json!(-1))] {
            let mut request = call.clone();
            request[key] = invalid;
            assert_eq!(
                requests::tool(db, &request).unwrap_err().code(),
                "personal_turn_inactive",
                "{} / {key}",
                row.operation
            );
            assert_eq!(db.total_changes(), changes, "{} / {key}", row.operation);
        }
    }
}

// A directly issued v2 root need not leave a pending chat_requests row. Read
// only sealed personal dispatches with their own order and no human review.
// Check the real idempotency path on the copy. A lookup alone is insufficient.
pub(super) fn root_replays(db: &mut Connection, results: &mut Vec<Value>) {
    use crate::store::dispatch::{Action, Item};
    let tx = db.transaction().unwrap();
    let changes = tx.total_changes();
    let mut stmt = tx
        .prepare(
            "SELECT d.uid,d.source,d.slot,m.operation_id,d.order_id
         FROM dispatch_call_items m
         JOIN dispatch_sources s ON m.source_id=s.id AND s.sealed=1
         JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session AND c.tool='chat_goal'
         JOIN personal_turns p ON p.request_id=s.request AND p.identity=s.audience AND p.body->>'session'=s.session
         JOIN personal_turns u ON u.request_id=c.turn AND u.identity=s.audience AND u.body->>'session'=s.session
              AND coalesce(u.body->>'parent_turn',u.request_id)=s.request
         JOIN dispatch_items i ON i.source=s.id AND i.slot=m.item-1 AND i.evidence=m.operation_id
         JOIN order_dispatch d ON d.uid=i.uid AND d.source=i.source AND d.slot=i.slot
         JOIN project_instances pinst ON pinst.uid=i.uid
         JOIN work_boards b ON b.project=pinst.project
         WHERE EXISTS(SELECT 1 FROM json_each(b.body,'$.orders') o WHERE o.value->>'id'=d.order_id)
           AND m.protocol=2 AND m.op_kind='root' AND m.api_ref IS NULL
           AND NOT EXISTS(SELECT 1 FROM chat_requests q WHERE q.kind='plan'
                          AND q.body->>'operation_id'=m.operation_id)",
        )
        .unwrap();
    let mut rows = stmt.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let uid: String = row.get(0).unwrap();
        let source: String = row.get(1).unwrap();
        let slot = u64::try_from(row.get::<_, i64>(2).unwrap()).unwrap();
        let operation: String = row.get(3).unwrap();
        let order_id: String = row.get(4).unwrap();
        let item = Item {
            uid: &uid,
            source: &source,
            slot,
        };
        let saved = item.lookup(&tx, Action::Root).unwrap().unwrap();
        assert_eq!(saved.operation, operation);
        assert_eq!(saved.state, "completed");
        assert_eq!(saved.receipt.as_ref().unwrap()["goal"], order_id);
        let replay = item
            .reserve(&tx, Action::Root, &operation, &saved.attempt)
            .unwrap()
            .unwrap();
        assert_eq!(replay.operation, operation);
        assert_eq!(replay.receipt, saved.receipt);
        assert_eq!(tx.total_changes(), changes);
        results.push(json!([
            "O01.create_goal",
            "chat_goal",
            "create",
            "direct_replay",
            operation
        ]));
    }
}

pub(super) fn order_replays(db: &mut Connection, results: &mut Vec<Value>) {
    let tx = db.transaction().unwrap();
    let changes = tx.total_changes();
    let mut stmt = tx.prepare(
        "SELECT m.operation_id,c.args->>'action',l.project,l.request,c.result
         FROM dispatch_call_items m
         JOIN dispatch_sources s ON m.source_id=s.id AND s.sealed=1
         JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session AND c.tool='chat_order'
         JOIN personal_turns p ON p.request_id=s.request AND p.identity=s.audience AND p.body->>'session'=s.session
         JOIN personal_turns u ON u.request_id=c.turn AND u.identity=s.audience AND u.body->>'session'=s.session
              AND coalesce(u.body->>'parent_turn',u.request_id)=s.request
         JOIN work_log l ON l.actor='0' AND l.request_id='dispatch-'||m.operation_id
              AND l.request->>'action'=c.args->>'action'
         JOIN project_instances i ON i.project=l.project AND i.uid=l.request->>'expected_instance'
         WHERE c.result->>'state'='done' AND c.result->>'operation_id'=m.operation_id
           AND m.protocol=2 AND m.api_ref IS NULL AND m.op_kind IN ('child','reassign','move','priority')
           AND NOT EXISTS(SELECT 1 FROM chat_requests q WHERE q.kind='plan'
                          AND q.body->>'operation_id'=m.operation_id)").unwrap();
    let mut rows = stmt.query([]).unwrap();
    while let Some(r) = rows.next().unwrap() {
        let operation: String = r.get(0).unwrap();
        let action: String = r.get(1).unwrap();
        let project: String = r.get(2).unwrap();
        let input = stored_json(r.get(3).unwrap()).unwrap();
        let receipt = stored_json(r.get(4).unwrap()).unwrap();
        let prior = crate::store::work::replay(
            &tx,
            &project,
            "0",
            &format!("dispatch-{operation}"),
            &input,
        )
        .unwrap()
        .unwrap();
        assert_eq!(prior, receipt["result"]);
        assert_eq!(tx.total_changes(), changes);
        let route = rows_for_order(&action);
        results.push(json!([
            route.codes,
            "chat_order",
            action,
            "direct_replay",
            operation
        ]));
    }
}

fn rows_for_order(action: &str) -> Row {
    rows()
        .find(|row| {
            row.path == "direct" && row.operation.strip_prefix("chat_order.") == Some(action)
        })
        .unwrap()
}

#[test]
fn v26_root_snapshot_requires_the_original_session_and_actual_order() {
    use crate::store::dispatch::{Action, Item, Source};
    let mut s = store();
    team(&mut s, "v26");
    let mut seed = message(&s.db, "opaque-turn");
    seed["text"] = json!(mint_random_hex(16).unwrap());
    begin(&s.db, &seed).unwrap();
    let turn = launch(&s.db, "opaque-turn").unwrap();
    let db = s.db.transaction().unwrap();
    let uid = knowledge::uid(&db, "v26").unwrap();
    let session = field(&turn, "session").unwrap();
    let source = Source {
        issuer: "0",
        device: "local",
        request: "opaque-turn",
        audience: field(&turn["to"], "identity").unwrap(),
        session,
        original: field(&seed, "text").unwrap(),
    }
    .record(&db)
    .unwrap();
    db.execute("UPDATE dispatch_sources SET sealed=1 WHERE id=?", [&source])
        .unwrap();
    db.execute(
        "INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
        VALUES('v26-call',?,'opaque-turn','chat_goal','','{}','{}',1)",
        [session],
    )
    .unwrap();
    db.execute(
        "INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,call_id)
        VALUES(?,2,'root',1,'operation-a','v26-call')",
        [&source],
    )
    .unwrap();
    db.execute(
        "INSERT INTO dispatch_items(uid,source,slot,evidence,constraints_json)
        VALUES(?,?,0,'operation-a','{\"dispatch_protocol\":2}')",
        params![uid, source],
    )
    .unwrap();
    let item = Item {
        uid: &uid,
        source: &source,
        slot: 0,
    };
    let op = "operation-a";
    assert!(item.reserve(&db, Action::Root, op, op).unwrap().is_none());
    let project = Store::query_project(&db, "v26").unwrap().unwrap();
    let v = Board::load(&db, &project).unwrap().version;
    let created = Store::work_tx(
        &db,
        "v26",
        "0",
        &json!({"action":"create","version":v,
        "request_id":"dispatch-operation-a","outcome":"a","scope":"s","acceptance":"a"}),
        None,
    )
    .unwrap();
    item.complete(
        &db,
        Action::Root,
        op,
        &json!({"operation_id":op,"goal":created.value["id"]}),
    )
    .unwrap();
    db.commit().unwrap();
    let mut data = Vec::new();
    root_replays(&mut s.db, &mut data);
    assert_eq!(
        data,
        [json!([
            "O01.create_goal",
            "chat_goal",
            "create",
            "direct_replay",
            op
        ])]
    );
    s.db.execute(
        "UPDATE chat_calls SET session='other' WHERE id='v26-call'",
        [],
    )
    .unwrap();
    data.clear();
    root_replays(&mut s.db, &mut data);
    assert!(data.is_empty());
}
