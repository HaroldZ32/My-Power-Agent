//! Structured mailbox protocol only. The Git probe is an opaque input
//! receipt and the controlled clock covers only this store thread.
use super::*;
use crate::store::test_clock;
mod cross;
mod queue_advice;

fn projects(enabled: bool, level: i64) -> Store {
    let mut s = configured_manager();
    s.move_once = enabled;
    s.schedule_replay = Some(Default::default());
    add_project(&mut s, "omega");
    s.director(
        &json!({"action":"appoint","epoch":0,"agent":"8921","level":level,
        "projects":["delta","omega"],"expires_ms":now_ms()+60_000}),
        None,
        None,
    )
    .unwrap();
    s
}

fn review_request(s: &mut Store) -> Value {
    let view = s
        .director(&json!({"action":"coordination.list"}), None, None)
        .unwrap()
        .value;
    json!({"action":"coordination.review","epoch":view["epoch"],
        "problem":view["conflicts"][0]["problem"]})
}

fn reserve(s: &mut Store, review: &Value, installed: &[&str]) -> Value {
    s.director(
        review,
        Some(json!({"reserve":true,"installed":installed})),
        None,
    )
    .unwrap()
    .value
}

fn lab(enabled: bool, level: i64, other_first: bool) -> (Store, Value, Value) {
    let mut s = projects(enabled, level);
    competing_goals(&mut s, &["delta", "omega"], true);
    if other_first {
        change(&mut s, "omega", json!({"action":"priority","priority":3}));
    }
    let review = review_request(&mut s);
    let ticket = reserve(&mut s, &review, &["pi", "codex"]);
    assert_eq!(
        ticket["input"]["conflict"]["options"]["move"]["candidate"]["project"], "delta",
        "{ticket}"
    );
    assert_eq!(
        ticket["input"]["conflict"]["options"]["move_once"]["protocol"] == 1,
        enabled && level == 2
    );
    (s, review, ticket)
}

fn submit(s: &mut Store, review: &Value, ticket: &Value, choice: &str) -> Result<Value> {
    Ok(s.director(
        review,
        Some(json!({"ticket":ticket["ticket"],"installed":["pi","codex"],
        "reply":{"choice":choice}})),
        None,
    )?
    .value)
}

fn read(s: &mut Store, review: &Value) -> Value {
    s.director(
        &json!({"action":"coordination.receipt","problem":review["problem"]}),
        None,
        None,
    )
    .unwrap()
    .value
}

fn schedule(s: &mut Store, target: Option<&Value>) -> Result<Value> {
    schedule_with(s, target, vec!["pi", "codex"])
}

fn schedule_with(
    s: &mut Store,
    target: Option<&Value>,
    installed: Vec<&'static str>,
) -> Result<Value> {
    Ok(s.work_control(WorkCommand::Schedule {
        deferred: vec![],
        reserved: None,
        installed,
        git_input: target
            .map(|t| json!({"target":t,"input":{"tree":mint_random_hex(20).unwrap()}})),
    })?
    .value)
}

fn host_lab(worker: &str) -> (Store, Value) {
    let mut s = projects(true, 2);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    change(
        &mut s,
        "delta",
        json!({"action":"runtime.set","agent":"8382",
        "expected_instance":uid,"harness":worker,"model":null}),
    );
    competing_goals(&mut s, &["delta", "omega"], true);
    let review = review_request(&mut s);
    (s, review)
}

#[test]
fn move_once_requires_current_manager_and_worker_hosts_before_offering() {
    for worker in ["codex", "dsh"] {
        let (mut s, r) = host_lab(worker);
        let installed = if worker == "dsh" {
            schedule_with(&mut s, None, vec!["pi", "codex", "dsh"]).unwrap();
            vec!["pi", "codex"]
        } else {
            vec!["codex"]
        };
        let cached = environment::installed_hosts(&s.db).unwrap();
        let ticket = reserve(&mut s, &r, &installed);
        let options = &ticket["input"]["conflict"]["options"];
        assert_eq!(
            options["move"]["candidate"].is_object(),
            worker == "codex",
            "{ticket}"
        );
        assert!(options["move_once"].is_null(), "{ticket}");
        let result = s
            .director(
                &r,
                Some(json!({"ticket":ticket["ticket"],
            "installed":installed,"reply":{"choice":"wait"}})),
                None,
            )
            .unwrap()
            .value;
        assert_eq!(result["choice"], "wait", "{result}");
        assert_eq!(environment::installed_hosts(&s.db).unwrap(), cached);
    }
}

#[test]
fn move_once_submit_rejects_a_lost_worker_host_before_another_schedule() {
    let (mut s, r) = host_lab("dsh");
    let installed = vec!["pi", "codex", "dsh"];
    let original = schedule_with(&mut s, None, installed.clone()).unwrap();
    let ticket = reserve(&mut s, &r, &installed);
    assert_eq!(
        ticket["input"]["conflict"]["options"]["move_once"]["protocol"], 1,
        "{ticket}"
    );
    // Submit observes only pi and codex. The next scheduling pass sees
    // the worker again, but cannot resurrect the rejected preference.
    let result = submit(&mut s, &r, &ticket, "move_once").unwrap();
    assert_eq!(result["status"], "stale", "{result}");
    assert_eq!(read(&mut s, &r), result);
    assert_eq!(schedule_with(&mut s, None, installed).unwrap(), original);
}

#[test]
fn move_once_review_uses_recovered_hosts_without_changing_scheduler_observation() {
    for during_review in [false, true] {
        let (mut s, r) = host_lab("pi");
        if !during_review {
            schedule_with(&mut s, None, vec!["codex"]).unwrap();
        }
        let ticket = reserve(&mut s, &r, &["pi", "codex"]);
        assert_eq!(
            ticket["input"]["conflict"]["options"]["move_once"]["protocol"], 1,
            "{ticket}"
        );
        if during_review {
            schedule_with(&mut s, None, vec!["codex"]).unwrap();
        }
        let hint = submit(&mut s, &r, &ticket, "move_once").unwrap();
        assert_eq!(hint["status"], "suggestion", "{hint}");
        assert_eq!(
            environment::installed_hosts(&s.db).unwrap(),
            Some(vec!["codex".to_owned()])
        );
        let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
        assert_eq!(probe["order"], hint["candidate"]["order"], "{probe}");
        let claim = schedule(&mut s, Some(&probe)).unwrap();
        assert_eq!(claim["owner"], "8382", "{claim}");
        assert_eq!(read(&mut s, &r)["status"], "applied");
    }
}

#[test]
fn move_once_and_ordinary_claims_honor_database_admission_without_board_edits() {
    for enabled in [false, true] {
        let mut s = projects(enabled, 2);
        let opaque = competing_goals(&mut s, &["delta", "omega"], false);
        let first = board(&s.db).orders[0].id.clone();
        let second = change(
            &mut s,
            "delta",
            json!({"action":"create","outcome":opaque,
            "scope":opaque,"acceptance":opaque}),
        );
        let child = change(
            &mut s,
            "delta",
            json!({"action":"create","outcome":opaque,
            "scope":opaque,"acceptance":opaque,"parent":second["id"],"owner":"8382"}),
        );
        let r = review_request(&mut s);
        if enabled {
            let t = reserve(&mut s, &r, &["pi", "codex"]);
            assert_eq!(
                submit(&mut s, &r, &t, "move_once").unwrap()["status"],
                "suggestion"
            );
        }
        let original = schedule(&mut s, None).unwrap()["probe_git"].clone();
        let second = field(&second, "id").unwrap();
        let (blocked, fallback) = if enabled {
            assert_eq!(original["order"], child["id"]);
            (second, first.as_str())
        } else {
            assert_eq!(original["order"], first);
            (first.as_str(), second)
        };
        // Change only the root's dispatch intent. No serialized hold,
        // order revision or board version can account for this fallback.
        let before = board(&s.db);
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        assert_eq!(
            s.db.execute(
                "UPDATE order_dispatch SET intent='hold' WHERE uid=? AND order_id=?",
                params![uid, blocked]
            )
            .unwrap(),
            1
        );
        let after = board(&s.db);
        assert_eq!(json!(before), json!(after));
        let denied = &after.orders[after.index(field(&original, "order").unwrap()).unwrap()];
        assert_eq!(denied.state, "READY");
        assert!(!after.dispatch.order(&after, denied));
        let probe = schedule(&mut s, Some(&original)).unwrap()["probe_git"].clone();
        assert_eq!(probe["order"], fallback, "{probe}");
        if enabled {
            assert_eq!(read(&mut s, &r)["status"], "stale");
        }
        let work = schedule(&mut s, Some(&probe)).unwrap();
        assert_eq!(work["order_id"], fallback, "{work}");
    }
}

fn queue(s: &Store) -> Value {
    let b = board(&s.db);
    json!([
        b.priority,
        b.seats,
        b.orders
            .iter()
            .map(|o| (&o.id, &o.owner))
            .collect::<Vec<_>>()
    ])
}

#[test]
fn move_once_only_consumes_on_commit_and_keeps_real_and_original_heads() {
    let (mut s, r, t) = lab(true, 2, false);
    let before = queue(&s);
    let hint = submit(&mut s, &r, &t, "move_once").unwrap();
    assert_eq!(hint["status"], "suggestion", "{hint}");
    assert_eq!(before, queue(&s));
    let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
    assert_eq!(probe["owner"], "8382", "{probe}");
    assert_eq!(read(&mut s, &r), hint);
    s.db.execute_batch(
        "CREATE TEMP TRIGGER cut BEFORE INSERT ON work_runs
        BEGIN SELECT raise(ABORT,'rollback'); END",
    )
    .unwrap();
    assert!(schedule(&mut s, Some(&probe)).is_err());
    s.db.execute_batch("DROP TRIGGER cut").unwrap();
    assert_eq!(read(&mut s, &r), hint);
    let work = schedule(&mut s, Some(&probe)).unwrap();
    assert_eq!(work["order_id"], hint["candidate"]["order"], "{work}");
    assert_eq!(work["owner"], "8382");
    assert_eq!(queue(&s), before);
    let receipt = read(&mut s, &r);
    assert_eq!(receipt["status"], "applied");
    assert_eq!(receipt["mode"], "automatic_once");
    assert_eq!(receipt["proposal_id"], hint["proposal_id"]);
    assert_eq!(read(&mut s, &r), receipt);
    assert!(submit(&mut s, &r, &t, "move_once").is_err());
    let page = s
        .director(&json!({"action":"coordination.replay"}), None, None)
        .unwrap()
        .value;
    let turn = &page["turns"][0];
    assert_eq!(turn["attempt"], receipt["attempt"]);
    assert_eq!(turn["heads"][0]["owner"], "8381");
    assert_eq!(turn["heads"][0]["order"], hint["candidate"]["before"]);
    assert_eq!(turn["move_once"]["owner"], "8382");
    assert_eq!(turn["actual"], turn["move_once"]["key"]);
    assert_eq!(
        schedule(&mut s, None).unwrap()["probe_git"]["owner"],
        "8381"
    );
}

#[test]
fn move_once_expires_on_revocation_replacement_hold_or_restart_between_probe_and_claim() {
    test_clock::at(1_800_000_000_000, || {
        for fault in ["dismiss", "renew", "expiry", "hold", "input", "restart"] {
            let (mut s, r, t) = lab(true, 2, false);
            let hint = submit(&mut s, &r, &t, "move_once").unwrap();
            let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
            assert_eq!(probe["owner"], "8382", "{fault}: {probe}");
            let home = tempfile::tempdir().unwrap();
            match fault {
                "dismiss" => {
                    s.director(&json!({"action":"dismiss","epoch":r["epoch"]}), None, None)
                        .unwrap();
                }
                "renew" => {
                    s.director(
                        &json!({"action":"appoint","agent":"8921","level":2,
                    "epoch":r["epoch"],"projects":["delta","omega"]}),
                        None,
                        None,
                    )
                    .unwrap();
                }
                "expiry" => {
                    test_clock::advance(std::time::Duration::from_secs(60));
                }
                "hold" => {
                    change(
                        &mut s,
                        "delta",
                        json!({"action":"hold","id":hint["candidate"]["order"]}),
                    );
                }
                "input" => {
                    // Restore a retired prerequisite after the Git probe,
                    // leaving the board version and order IDs unchanged.
                    let order = field(&hint["candidate"], "order").unwrap();
                    let retired = json!({(order): {
                        "id":"a".repeat(32), "receipt":"b".repeat(32),
                        "step":"c".repeat(64), "proof":"d".repeat(64),
                        "expires_ms":now_ms()-1, "retired":true
                    }});
                    assert_eq!(
                        s.db.execute(
                            "UPDATE work_boards SET body=json_set(body,'$.required_inputs',json(?))
                         WHERE project='delta'",
                            [retired.to_string()],
                        )
                        .unwrap(),
                        1
                    );
                    let b = board(&s.db);
                    assert!(b.input_blocked(&b.orders[b.index(order).unwrap()]));
                }
                "restart" => {
                    let path = home.path().join("mailbox.sqlite3");
                    s.db.execute("VACUUM INTO ?", [path.to_str().unwrap()])
                        .unwrap();
                    drop(s);
                    s = Store::open(&path, 16, Default::default()).unwrap();
                    s.move_once = true;
                    assert_eq!(read(&mut s, &r)["status"], "stale");
                    let prior = s
                        .director(&r, Some(json!({"reserve":true})), None)
                        .unwrap()
                        .value;
                    assert!(prior["ticket"].is_null());
                }
                _ => unreachable!(),
            }
            let fallback = schedule(&mut s, Some(&probe)).unwrap()["probe_git"].clone();
            assert_eq!(fallback["owner"], "8381", "{fault}: {fallback}");
            let normal = schedule(&mut s, Some(&fallback)).unwrap();
            assert_eq!(
                normal["order_id"], hint["candidate"]["before"],
                "{fault}: {normal}"
            );
            assert_eq!(read(&mut s, &r)["status"], "stale", "{fault}");
        }
    });
}

#[test]
fn move_once_probe_failures_preserve_the_board_and_retire_the_preference() {
    for missing_git in [false, true] {
        let (mut s, r, t) = lab(true, 2, false);
        let before = board(&s.db).version;
        let hint = submit(&mut s, &r, &t, "move_once").unwrap();
        let target = schedule(&mut s, None).unwrap()["probe_git"].clone();
        assert_eq!(target["owner"], "8382");
        let result = s
            .work_control(WorkCommand::Schedule {
                deferred: vec![],
                reserved: None,
                installed: if missing_git {
                    vec!["pi", "codex"]
                } else {
                    vec!["codex"]
                },
                git_input: Some(json!({"target":target, "input":null})),
            })
            .unwrap()
            .value;
        let fallback = if missing_git {
            assert_eq!(result["reason"], "git_input_unavailable", "{result}");
            schedule(&mut s, None).unwrap()["probe_git"].clone()
        } else {
            // The manager's host is back at the next check. This must not
            // restore the invalidated preference after the fallback probe.
            result["probe_git"].clone()
        };
        assert_eq!(read(&mut s, &r)["status"], "stale");
        assert_eq!(board(&s.db).version, before);
        assert_eq!(fallback["owner"], "8381");
        let work = schedule(&mut s, Some(&fallback)).unwrap();
        assert_eq!(work["order_id"], hint["candidate"]["before"], "{work}");
    }
}

#[test]
fn move_once_requires_negotiation_and_preserves_project_arbitration_and_legacy_move() {
    for (enabled, level) in [(false, 2), (true, 0), (true, 1)] {
        let (mut s, r, t) = lab(enabled, level, false);
        let before = queue(&s);
        assert_eq!(
            submit(&mut s, &r, &t, "move_once").unwrap()["reason"],
            "invalid_choice"
        );
        assert_eq!(before, queue(&s));
        assert_eq!(
            schedule(&mut s, None).unwrap()["probe_git"]["owner"],
            "8381"
        );
    }
    let (mut s, r, t) = lab(true, 2, true);
    assert_eq!(
        submit(&mut s, &r, &t, "move_once").unwrap()["status"],
        "suggestion"
    );
    let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
    assert_eq!(probe["project"], "omega");
    assert_eq!(schedule(&mut s, Some(&probe)).unwrap()["project"], "omega");
    let (mut s, r, t) = lab(true, 2, false);
    let before = queue(&s);
    let legacy = submit(&mut s, &r, &t, "move").unwrap();
    assert_eq!(legacy["mode"], "automatic", "{legacy}");
    assert_ne!(before, queue(&s));
}
