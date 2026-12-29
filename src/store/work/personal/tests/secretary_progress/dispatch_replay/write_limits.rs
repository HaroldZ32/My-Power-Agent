//! The original local request limits the root before any technical plan.
use super::*;
mod children;

const REQUEST: &str = "请给 delta 项目修复导出，只允许修改 src/a.rs";

fn grant(s: &Store, name: &str, paths: &[&str]) {
    s.db.execute(
        "UPDATE secretary_service SET policy=json_set(policy,?,json(?))",
        params![
            format!("$.snapshots.{name}"),
            json!({"digest":"test","write_paths":paths}).to_string()
        ],
    )
    .unwrap();
}

fn ready(managed: bool) -> Store {
    let mut s = store();
    if managed {
        manager(&mut s, "delta");
    } else {
        team(&mut s, "delta");
    }
    grant(&s, "delta", &["src", "tests"]);
    s
}

fn args(project: &str) -> Value {
    json!({"action":"create","project":project,"outcome":"Repair export"})
}

fn issue(s: &mut Store, input: Value, managed: bool) -> Value {
    let proposed = propose(&s.db, "long", input);
    assert_eq!(proposed["state"], "waiting", "{proposed}");
    let stopped = stop(&s.db, "long");
    assert_eq!(
        stopped["manager_consultation"], proposed["request"],
        "{stopped}"
    );
    let run = json!({"action":"personal.perform","id":proposed["request"],"resume":true,
        "platform":{"installed":["pi","codex"]}});
    if managed {
        send_manager(s, &run);
        s.secretary(&advice_receipt(&run)).unwrap();
    }
    let done = s.secretary(&run).unwrap().value;
    assert!(done["result"]["goal"].is_string(), "{done}");
    let again = s.secretary(&run).unwrap().value;
    assert_eq!(again["result"]["goal"], done["result"]["goal"]);
    done
}

fn assert_plan(s: &Store, name: &str, allowed: &[&str], denied: &str) {
    let mut board = current(s, name);
    assert_eq!(board.orders.len(), 1);
    let order = &board.orders[0];
    let (owner, id) = (order.owner.clone(), order.id.clone());
    let project = Store::query_project(&s.db, name).unwrap().unwrap();
    let proposal = |file: &str| {
        json!({"action":"wait","plan":{
        "scope":"export","acceptance":"export succeeds","verification":"test","write_paths":[file]}})
    };
    assert!(
        board
            .plan(&s.db, &project, &owner, &id, &proposal(denied))
            .is_err(),
        "Leader expanded {:?} to {denied}",
        board.orders[0].write_paths
    );
    assert_eq!(board.orders[0].write_paths, allowed);
    board
        .plan(&s.db, &project, &owner, &id, &proposal(allowed[0]))
        .unwrap();
}

#[test]
fn an_omitted_model_field_cannot_authorize_an_unrelated_file() {
    for managed in [false, true] {
        let mut s = ready(managed);
        ask(&s.db, "long", REQUEST);
        issue(&mut s, args("delta"), managed);
        assert_plan(&s, "delta", &["src/a.rs"], "tests/b.rs");
    }
}

#[test]
fn workbench_preserves_the_users_ceiling_across_replay() {
    let mut s = ready(false);
    s.secretary(&json!({"action":"configure","version":1,"policy":{
        "roots":{"delta":"/unused"},"allow":["create"]}}))
        .unwrap();
    grant(&s, "delta", &["src", "tests"]);
    let input = json!({"action":"send","project":"delta","request_id":"workbench",
        "text":"给 delta 下单，修复导出，只允许修改 src/a.rs"});
    let plan = s.secretary(&input).unwrap().value;
    assert_eq!(plan["status"], "running", "{plan}");
    let step =
        json!({"action":"advance","operation_id":plan["operation_id"],"step":plan["next"]["id"]});
    let done = s.secretary(&step).unwrap().value;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(s.secretary(&input).unwrap().value, done);
    assert_plan(&s, "delta", &["src/a.rs"], "tests/b.rs");
}

#[test]
fn direct_dispatch_intersects_structured_grants_and_the_original_outcome() {
    let mut s = ready(false);
    let input = json!({"action":"create","outcome":"Fix export. Only modify src/a.rs.",
        "write_paths":["src","tests"],"request_id":"direct","dispatch_protocol":"order.dispatch.v1",
        "expected_instance":knowledge::uid(&s.db,"delta").unwrap(),
        "version":current(&s,"delta").version});
    let send = |s: &mut Store| {
        s.execute_control(ControlCommand::Work(WorkCommand::User {
            project: "delta".into(),
            request: input.clone(),
        }))
        .unwrap()
        .value
    };
    assert_eq!(send(&mut s), send(&mut s));
    assert_plan(&s, "delta", &["src/a.rs"], "tests/b.rs");
}

#[test]
fn a_shared_limit_and_each_projects_own_limit_both_apply() {
    let mut s = ready(true);
    second_team(&mut s, true);
    grant(&s, "omega", &["src", "tests"]);
    ask(&s.db,"long","请给 delta 项目修复导出，只允许修改 src/a.rs。另给 omega 项目修复导入。两边都只允许修改 src/。");
    for (n, (name, allowed)) in [("delta", "src/a.rs"), ("omega", "src")]
        .into_iter()
        .enumerate()
    {
        if n > 0 {
            launch(&s.db, "long").unwrap();
        }
        issue(&mut s, args(name), true);
        assert_plan(&s, name, &[allowed], "tests/b.rs");
    }
}

#[test]
fn preamble_and_quoted_shared_paths_stay_with_every_dispatch_item() {
    for (raw, allowed) in [
        (
            "只允许修改 src/common.rs。请给 delta 项目修复导出。另给 omega 项目修复导入。",
            "src/common.rs",
        ),
        (
            "请给 delta 项目修复导出。另给 omega 项目修复导入。两边都只允许修改“src/common.rs”。",
            "src/common.rs",
        ),
        (
            "只允许修改“src”。请给 delta 项目修复导出。另给 omega 项目修复导入。",
            "src",
        ),
        (
            "请给 delta 项目修复导出。另给 omega 项目修复导入。两边都只允许修改“src”。",
            "src",
        ),
        (
            "Only edit 'src'. 请给 delta 项目修复导出。另给 omega 项目修复导入。",
            "src",
        ),
    ] {
        let mut s = ready(true);
        second_team(&mut s, true);
        grant(&s, "omega", &["src", "tests"]);
        ask(&s.db, "long", raw);
        for (i, name) in ["delta", "omega"].into_iter().enumerate() {
            if i > 0 {
                launch(&s.db, "long").unwrap();
            }
            issue(&mut s, args(name), true);
            assert_eq!(
                current(&s, name).orders[0].write_paths,
                [allowed],
                "{raw} {name}"
            );
        }
    }
}

#[test]
fn an_unclear_shared_limit_never_falls_back_to_the_project_policy() {
    for raw in [
        "只允许修改“docs”。请给 delta 项目修复导出。另给 omega 项目修复导入。",
        "请给 delta 项目修复导出。另给 omega 项目修复导入。两边都只允许修改“相关文件”。",
        "请给 delta 项目修复导出。另给 omega 项目修复导入。两边都只允许修改“src/*.rs”。",
        "只允许修改“src/../tests”。请给 delta 项目修复导出。另给 omega 项目修复导入。",
        "Only edit 'relevant files'. 请给 delta 项目修复导出。另给 omega 项目修复导入。",
    ] {
        for name in ["delta", "omega"] {
            let mut s = ready(true);
            second_team(&mut s, true);
            grant(&s, "omega", &["src", "tests"]);
            ask(&s.db, "long", raw);
            let p = propose(&s.db, "long", args(name));
            assert_eq!(p["state"], "unavailable", "{raw} {name} {p}");
            assert!(current(&s, name).orders.is_empty());
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        }
    }
}

#[test]
fn path_mentions_and_quoted_or_hypothetical_requests_cannot_authorize_a_dispatch() {
    for message in [
        "先讨论一下给 delta 修复导出的方案，只允许修改 src/a.rs，先不要派单。",
        "同事说“请给 delta 修复导出，只允许修改 src/a.rs”。这是什么意思？",
        "What if we fix export in project delta and only change src/a.rs?",
    ] {
        let s = ready(false);
        ask(&s.db, "long", message);
        let p = propose(&s.db, "long", args("delta"));
        assert_ne!(p["state"], "waiting", "{message} {p}");
        assert!(current(&s, "delta").orders.is_empty());
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
    }
}

#[test]
fn path_limits_preserve_case_lists_and_never_widen_ambiguous_exclusions() {
    let resolve = |raw: &str, proposed: &[&str]| {
        let policy = ["src".to_owned(), "tests".to_owned()];
        let paths = proposed.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        crate::store::work::personal::write_limits::resolve([raw], Some(&policy), &paths)
    };
    for (message, expected) in [
        (
            "只允许修改 src/Alpha.rs 和 tests/B.rs",
            vec!["src/Alpha.rs", "tests/B.rs"],
        ),
        (
            "Modify only src/Alpha.rs, tests/B.rs.",
            vec!["src/Alpha.rs", "tests/B.rs"],
        ),
        ("仅可写入“src/Alpha.rs”。", vec!["src/Alpha.rs"]),
        ("Only edit 'src/Alpha.rs'.", vec!["src/Alpha.rs"]),
        ("两边分别只允许修改 src/Alpha.rs。", vec!["src/Alpha.rs"]),
        (
            "Only edit \"src/Alpha notes.rs\".",
            vec!["src/Alpha notes.rs"],
        ),
        (
            "Only modify src/Alpha.rs. Do not edit tests/B.rs.",
            vec!["src/Alpha.rs"],
        ),
        (
            "不要改 tests/B.rs，只改 src/Alpha.rs。",
            vec!["src/Alpha.rs"],
        ),
    ] {
        assert_eq!(
            resolve(message, &[])
                .unwrap_or_else(|why| panic!("{message} {why}"))
                .unwrap(),
            expected,
            "{message}"
        );
    }
    for raw in [
        "Only modify src/Alpha notes.rs.",
        "Only modify docs.",
        "只允许修改 docs。",
        "Only edit src/a.rs or tests/b.rs.",
        "Only edit src/*.rs.",
        "Only edit src/../etc.",
        "只允许修改 src/报告.rs。",
        "只允许修改 src/a.rs 或 tests/b.rs。",
        "Only modify src/ except src/private.",
        "Do not edit src/a.rs.",
        "千万别动 src/a.rs。",
        "不要改 src/a.rs。",
    ] {
        assert!(resolve(raw, &[]).is_err(), "{raw}");
    }
    assert_eq!(
        resolve("Only modify src/ except src/private.", &["src/public.rs"])
            .unwrap()
            .unwrap(),
        ["src/public.rs"]
    );
    assert_eq!(
        resolve("Example: “please. Only edit src/a.rs.”", &[]).unwrap(),
        None
    );
    assert_eq!(resolve("Example: “Only edit src.”", &[]).unwrap(), None);
    assert_eq!(resolve("Example: “Only edit docs.”", &[]).unwrap(), None);
    for raw in [
        "只把按钮文案改成“Export”。",
        "Only change the button label to 'Export'.",
        "请只把“导出”改成“Export”。",
    ] {
        assert_eq!(resolve(raw, &[]).unwrap(), None, "{raw}");
    }
}

#[test]
fn explicit_write_limits_apply_even_to_a_complete_or_narrower_model_plan() {
    for (raw, proposed, expected) in [
        (REQUEST, json!([]), "src/a.rs"),
        (REQUEST, json!(["src", "tests"]), "src/a.rs"),
        (REQUEST, json!(["src/a.rs", "src/a.rs.bak"]), "src/a.rs"),
        (
            "Please fix export for project delta. Only edit src/a.rs.",
            json!(["."]),
            "src/a.rs",
        ),
        (
            "请给 delta 项目修复导出，改动仅限 src/。",
            json!(["src/parser.rs"]),
            "src/parser.rs",
        ),
        (
            "Please fix export for delta. Modify only src/.",
            json!(["src/a.rs"]),
            "src/a.rs",
        ),
    ] {
        let mut s = ready(false);
        ask(&s.db, "long", raw);
        let mut input = args("delta");
        input["scope"] = json!("export");
        input["acceptance"] = json!("works");
        input["verification"] = json!("tests");
        input["write_paths"] = proposed;
        issue(&mut s, input, false);
        let b = current(&s, "delta");
        assert_eq!(b.orders[0].write_paths, [expected], "{raw}");
    }
}

#[test]
fn an_empty_intersection_never_reverts_to_all_project_writes() {
    for (raw, proposed) in [
        (REQUEST, "tests/b.rs"),
        (REQUEST, "src/a.rs.bak"),
        ("请给 delta 项目修复导出，只允许修改 docs/a.rs", "docs/a.rs"),
        (
            "请给 delta 项目修复导出，只允许修改 src/../tests/b.rs",
            "tests/b.rs",
        ),
        ("请给 delta 项目修复导出，只允许修改 src/*.rs", "src"),
        ("请给 delta 项目修复导出，只允许修改相关文件", "src"),
    ] {
        for managed in [true, false] {
            let s = ready(managed);
            ask(&s.db, "long", raw);
            let mut input = args("delta");
            input["write_paths"] = json!([proposed]);
            let result = propose(&s.db, "long", input);
            assert_eq!(result["state"], "unavailable", "{raw} {result}");
            assert!(current(&s, "delta").orders.is_empty());
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        }
    }
}

#[test]
fn each_project_receives_only_its_own_limit_even_when_asked_in_reverse_order() {
    let mut s = ready(true);
    second_team(&mut s, true);
    grant(&s, "omega", &["src", "tests"]);
    ask(&s.db,"long","请给 delta 项目修复导出，只允许修改 src/a.rs。另给 omega 项目修复导入，只允许修改 tests/b.rs。");
    for (n, (name, allowed, denied)) in [
        ("omega", "tests/b.rs", "src/a.rs"),
        ("delta", "src/a.rs", "tests/b.rs"),
    ]
    .into_iter()
    .enumerate()
    {
        if n > 0 {
            launch(&s.db, "long").unwrap();
        }
        let result = issue(&mut s, args(name), true);
        assert_eq!(result["result"]["items"], 2, "{result}");
        assert_plan(&s, name, &[allowed], denied);
    }
}

#[test]
fn an_explicit_file_limit_blocks_real_child_work_outside_the_root() {
    let mut s = ready(false);
    ask(&s.db, "long", REQUEST);
    issue(&mut s, args("delta"), false);
    let job = s.next_work(None).unwrap().value;
    let run = field(&job, "run").unwrap().to_owned();
    let result = json!({"action":"wait","note":"member work",
            "plan":{"scope":"export","acceptance":"valid","verification":"cargo test","write_paths":["tests/b.rs"]},
            "actions":[{"action":"create","owner":"8382","outcome":"work","scope":"fixture","acceptance":"report","write_paths":["tests/b.rs"]}]});
    s.execute_control(ControlCommand::Work(WorkCommand::Stage {
        run: run.clone(),
        result,
    }))
    .unwrap();
    let receipt = s.finish_work(&run, false).unwrap().value;
    assert_eq!(receipt["state"], "FAILED", "{receipt}");
    assert_eq!(current(&s, "delta").orders.len(), 1);
}

#[test]
fn mentioning_a_file_without_a_limit_leaves_technical_planning_to_the_leader() {
    let mut s = ready(false);
    ask(
        &s.db,
        "long",
        "请给 delta 项目修复导出，参考 src/a.rs 并补上测试。",
    );
    issue(&mut s, args("delta"), false);
    assert_eq!(current(&s, "delta").orders[0].write_paths, ["src", "tests"]);
}
