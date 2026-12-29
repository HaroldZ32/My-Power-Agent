use super::*;

const SPLIT: &str = "请给 delta 的导出目标拆一步交给 8382，只允许修改 src/a.rs";

fn child(managed: bool, raw: &str) -> (Store, Value) {
    let mut s = ready(managed);
    dependencies::write(
        &mut s,
        "delta",
        json!({"action":"create","dispatch_intent":"execute",
        "scope":"Export","outcome":"Export","acceptance":"Tests","write_paths":["src","tests"]}),
    )
    .unwrap();
    let parent = current(&s, "delta").orders[0].id.clone();
    ask(&s.db, "long", raw);
    (
        s,
        json!({"action":"create","project":"delta","parent":parent,"owner":"8382",
        "scope":"export","outcome":"repair","acceptance":"check"}),
    )
}

fn order(s: &Store, args: &Value) -> Result<Value> {
    requests::tool(
        &s.db,
        &json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),
        "tool":"chat_order","args":args,"platform":{"installed":["pi","codex"]}}),
    )
}

fn dispatch(s: &mut Store, p: &Value, managed: bool) -> Value {
    assert_eq!(p["state"], "waiting", "{p}");
    let t = stop(&s.db, "long");
    assert_eq!(t["manager_consultation"], p["request"], "{t}");
    let run = json!({"action":"personal.perform","id":p["request"],"resume":true,
        "platform":{"installed":["pi","codex"]}});
    if managed {
        send_manager(s, &run);
        s.secretary(&json!({"action":"personal.manager_receipt","id":run["id"],
            "reply":{"owner":"8382","outcome":"repair"}}))
            .unwrap();
    }
    let done = s.secretary(&run).unwrap().value;
    // A Manager consultation and its resulting order have distinct receipts.
    if managed {
        let consultation = s.secretary(&run).unwrap().value;
        assert_eq!(consultation["result"]["kind"], "manager_advice");
        assert_eq!(
            consultation["result"]["write_paths"],
            done["result"]["write_paths"]
        );
    }
    let mut replay = run.clone();
    replay["id"] = done["id"].clone();
    let again = s.secretary(&replay).unwrap().value;
    assert_eq!(again["result"], done["result"]);
    done
}

#[test]
fn child_grants_cannot_ignore_a_narrower_user_limit() {
    for managed in [false, true] {
        for (raw, proposed) in [
            (SPLIT, "tests/b.rs"),
            (SPLIT, "src/a.rs.bak"),
            (
                "请给 delta 的导出目标拆一步交给 8382。Only modify src/a.rs.",
                "tests/b.rs",
            ),
            (
                "请给 delta 的导出目标拆一步交给 8382，只允许修改相关文件。",
                "src",
            ),
            (
                "请给 delta 的导出目标拆一步交给 8382。Only modify tests/ except tests/b.rs.",
                "tests",
            ),
        ] {
            let (s, mut args) = child(managed, raw);
            args["write_paths"] = json!([proposed]);
            let p = order(&s, &args).unwrap();
            assert_eq!(p["state"], "unavailable", "{p}");
            assert_eq!(current(&s, "delta").orders.len(), 1);
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        }
    }
}

#[test]
fn child_paths_must_still_be_inside_the_parent_grant() {
    for managed in [true, false] {
        let (s, mut args) = child(
            managed,
            "请给 delta 的导出目标拆一步交给 8382，只允许修改 docs/a.md",
        );
        args["write_paths"] = json!(["docs/a.md"]);
        assert_eq!(order(&s, &args).unwrap_err().code(), "invalid_write_paths");
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
    }
}

#[test]
fn a_child_receipt_keeps_the_intersection_and_never_grants_omitted_writes() {
    for managed in [true, false] {
        for (raw, proposed, allowed) in [
            (SPLIT, Some(json!(["src", "tests"])), json!(["src/a.rs"])),
            (SPLIT, Some(json!(["src/a.rs"])), json!(["src/a.rs"])),
            (SPLIT, Some(json!([])), json!([])),
            (SPLIT, None, json!([])),
            (
                "请给 delta 的导出目标拆一步交给 8382。Only modify src/.",
                Some(json!(["src/c.rs"])),
                json!(["src/c.rs"]),
            ),
            (
                "请给 delta 的导出目标拆一步交给 8382",
                Some(json!(["tests/b.rs"])),
                json!(["tests/b.rs"]),
            ),
        ] {
            let (mut s, mut args) = child(managed, raw);
            if let Some(paths) = proposed {
                args["write_paths"] = paths;
            }
            let p = order(&s, &args).unwrap();
            let effect = &requests::get(&s.db, field(&p, "request").unwrap()).unwrap()["effect"];
            let limits = if managed {
                &effect["context"]["constraints"]
            } else {
                &effect["subtask"]
            };
            assert_eq!(limits["write_paths"], allowed, "{raw} {managed} {limits}");
            let done = dispatch(&mut s, &p, managed);
            let board = current(&s, "delta");
            assert_eq!(board.orders.len(), 2, "{done}");
            assert_eq!(board.orders[0].write_paths, ["src", "tests"]);
            assert_eq!(json!(board.orders[1].write_paths), allowed);
            assert_eq!(done["result"]["write_paths"], allowed);
            assert_eq!(done["completed"][0]["write_paths"], allowed);
        }
    }
}

#[test]
fn order_changes_cannot_smuggle_new_grants_or_skip_a_requested_restriction() {
    for action in ["reassign", "revise"] {
        for managed in [true, false] {
            let (mut s, mut args) = child(
                managed,
                "请给 delta 的导出子单改派给 8383，只允许修改 src/a.rs",
            );
            s.execute_control(ControlCommand::SpawnAgent {
                id: "8383".into(),
                name: "8383".into(),
                token_hash: sha256_hex("8383"),
                credentials_path: "/unused".into(),
            })
            .unwrap();
            dependencies::write(
                &mut s,
                "delta",
                json!({"action":"join","agent":"8383","harness":"codex"}),
            )
            .unwrap();
            args["write_paths"] = json!(["src", "tests"]);
            args.as_object_mut().unwrap().remove("project");
            dependencies::write(&mut s, "delta", args).unwrap();
            let mut change = json!({"project":"delta","action":action,"order":current(&s,"delta").orders[1].id,"write_paths":["tests"]});
            if action == "reassign" {
                change["owner"] = json!("8383");
            } else {
                change["outcome"] = json!("updated");
            }
            assert!(order(&s, &change).is_err(), "{action} {managed}");
            change.as_object_mut().unwrap().remove("write_paths");
            let p = order(&s, &change).unwrap();
            assert_eq!(p["state"], "unavailable", "{p}");
            assert_eq!(current(&s, "delta").orders[1].write_paths, ["src", "tests"]);
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        }
    }
}
