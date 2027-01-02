//! Structured mailbox protocol only. The Git probe is an opaque input
//! receipt and the controlled clock covers only this store thread.
use super::*;
use crate::store::test_clock;
mod cross;

fn lab(enabled: bool, level: i64, other_first: bool) -> (Store, Value, Value) {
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
    competing_goals(&mut s, &["delta", "omega"], true);
    if other_first {
        change(&mut s, "omega", json!({"action":"priority","priority":3}));
    }
    let view = s
        .director(&json!({"action":"coordination.list"}), None, None)
        .unwrap()
        .value;
    let review = json!({"action":"coordination.review","epoch":view["epoch"],
        "problem":view["conflicts"][0]["problem"]});
    let ticket = s
        .director(
            &review,
            Some(json!({"reserve":true,"installed":["pi","codex"]})),
            None,
        )
        .unwrap()
        .value;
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
    Ok(s.work_control(WorkCommand::Schedule {
        deferred: vec![],
        reserved: None,
        installed: vec!["pi", "codex"],
        git_input: target
            .map(|t| json!({"target":t,"input":{"tree":mint_random_hex(20).unwrap()}})),
    })?
    .value)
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
        for fault in ["dismiss", "renew", "expiry", "hold", "restart"] {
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
