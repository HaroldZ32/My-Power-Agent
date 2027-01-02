//! Opaque protocol inputs, no model turns. The controlled clock below
//! covers the synchronous mailbox, not host processes or Git.
use super::*;

fn pair(level: i64) -> (Store, Value) {
    let mut s = configured_manager();
    director::coordination::priority::initialize(&s.db).unwrap();
    s.cross_priority = true;
    s.move_once = false;
    s.schedule_replay = Some(Default::default());
    add_project(&mut s, "omega");
    let m = local(
        &mut s,
        &json!({"action":"appoint","epoch":0,"agent":"8921",
        "level":level,"projects":["delta","omega"],"expires_ms":now_ms()+60_000}),
    );
    let request = json!({"action":"coordination.priority.preview","epoch":m["epoch"],
        "owner":"8381","instances":[m["policy"]["projects"]["delta"],m["policy"]["projects"]["omega"]],
        "expires_ms":now_ms()+30_000,"strategy":"shared_heads_once"});
    (s, request)
}

fn local(s: &mut Store, req: &Value) -> Value {
    s.director(req, None, None).unwrap().value
}

fn confirm(preview: &Value) -> Value {
    json!({"action":"coordination.priority.grant","review_id":preview["review_id"]})
}

fn grant(s: &mut Store, req: &Value) -> Value {
    let preview = local(s, req);
    assert_eq!(preview["status"], "preview");
    assert_eq!(preview["scope"]["claims"], 1);
    let active = local(s, &confirm(&preview));
    assert_eq!(active["status"], "active");
    assert_eq!(local(s, &confirm(&preview)), active);
    active
}

fn permissions(s: &mut Store) -> Value {
    local(s, &json!({"action":"coordination.priority.list"}))["items"].clone()
}

fn review(s: &mut Store) -> (Value, Value) {
    competing_goals(s, &["delta", "omega"], false);
    let view = local(s, &json!({"action":"coordination.list"}));
    let request = json!({"action":"coordination.review","problem":view["conflicts"][0]["problem"],
        "epoch":view["epoch"]});
    let ticket = s
        .director(
            &request,
            Some(json!({"reserve":true,"installed":["pi","codex"]})),
            None,
        )
        .unwrap()
        .value;
    (request, ticket)
}

fn prefer(s: &mut Store, r: &Value, t: &Value) -> Value {
    prefer_project(s, r, t, "omega")
}

fn prefer_project(s: &mut Store, r: &Value, t: &Value, project: &str) -> Value {
    let uid = knowledge::uid(&s.db, project).unwrap();
    assert_eq!(
        t["input"]["conflict"]["options"]["cross_once"]["protocol"], 1,
        "{t}"
    );
    s.director(
        r,
        Some(
            json!({"ticket":t["ticket"],"reply":{"choice":"cross_once","project_ref":uid},
        "installed":["pi","codex"]}),
        ),
        None,
    )
    .unwrap()
    .value
}

#[test]
fn cross_once_does_not_spend_or_report_a_swap_when_the_preference_already_wins() {
    let (mut s, req) = pair(2);
    let active = grant(&mut s, &req);
    let (r, t) = review(&mut s);
    let advice = prefer_project(&mut s, &r, &t, "delta");
    assert_eq!(advice["next"], "next_claim");
    let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
    assert_eq!(probe["project"], "delta");
    let work = schedule(&mut s, Some(&probe)).unwrap();
    assert_eq!(work["project"], "delta");
    assert_eq!(work["order_id"], advice["candidate"]["preferred"]["order"]);
    assert_eq!(permissions(&mut s), json!([active]));
    assert_ne!(read(&mut s, &r)["status"], "applied");
}

#[test]
fn cross_once_needs_both_decisions_in_either_order_and_consumes_only_on_commit() {
    for user_first in [true, false] {
        let (mut s, req) = pair(2);
        let mut active = Value::Null;
        if user_first {
            active = grant(&mut s, &req);
        }
        let (r, t) = review(&mut s);
        let before = queue(&s);
        let advice = prefer(&mut s, &r, &t);
        assert_eq!(advice["status"], "suggestion", "{advice}");
        if !user_first {
            assert_eq!(advice["next"], "local_delegation");
            assert_eq!(
                schedule(&mut s, None).unwrap()["probe_git"]["project"],
                "delta"
            );
            active = grant(&mut s, &req);
        }
        assert_eq!(read(&mut s, &r)["next"], "next_claim");
        let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
        assert_eq!(probe["project"], "omega", "{probe}");
        assert_eq!(permissions(&mut s), json!([active]));
        s.db.execute_batch(
            "CREATE TEMP TRIGGER cut BEFORE INSERT ON work_runs
             BEGIN SELECT raise(ABORT,'rollback'); END",
        )
        .unwrap();
        assert!(schedule(&mut s, Some(&probe)).is_err());
        s.db.execute_batch("DROP TRIGGER cut").unwrap();
        assert_eq!(read(&mut s, &r)["status"], "suggestion");
        let work = schedule(&mut s, Some(&probe)).unwrap();
        assert_eq!(work["project"], "omega");
        assert_eq!(work["owner"], "8381");
        assert_eq!(work["order_id"], advice["candidate"]["preferred"]["order"]);
        assert_eq!(queue(&s), before);
        assert_eq!(permissions(&mut s), json!([]));
        assert!(s.director(&confirm(&active), None, None).is_err());
        let receipt = read(&mut s, &r);
        assert_eq!(receipt["mode"], "automatic_cross_once");
        assert_eq!(receipt["status"], "applied");
        assert_eq!(read(&mut s, &r), receipt);
        let page = local(&mut s, &json!({"action":"coordination.replay"}));
        let turn = &page["turns"][0];
        assert_eq!(turn["attempt"], receipt["attempt"]);
        assert_eq!(turn["heads"][0]["project"], "delta");
        assert_eq!(turn["actual"], turn["heads"][1]["key"]);
        assert!(turn.get("move_once").is_none());
        assert!(schedule(&mut s, None).unwrap().is_null());
    }
}

#[test]
fn cross_once_is_local_opt_in_and_does_not_upgrade_other_mandates() {
    for level in [0, 1, 2] {
        let (mut s, req) = pair(level);
        s.cross_priority = level != 2;
        assert!(s.director(&req, None, None).is_err());
        let (_, ticket) = review(&mut s);
        assert!(ticket["input"]["conflict"]["options"]
            .get("cross_once")
            .is_none());
    }
    let (mut s, req) = pair(2);
    assert!(s.director(&req, None, Some("device")).is_err());
    assert!(s.director(&req, Some(json!({})), None).is_err());
    for (key, bad) in [
        (
            "instances",
            json!([req["instances"][0], req["instances"][0]]),
        ),
        ("instances", json!([req["instances"][1], "unrelated"])),
        ("expires_ms", json!(now_ms() + 120_000)),
        ("expires_ms", json!(now_ms())),
        ("epoch", json!(0)),
        ("owner", json!("8921")),
        ("strategy", json!("move")),
        ("claims", json!(2)),
    ] {
        let mut altered = req.clone();
        altered[key] = bad;
        assert!(s.director(&altered, None, None).is_err(), "{altered}");
    }
    let preview = local(&mut s, &req);
    let latest = local(&mut s, &req);
    assert!(s.director(&confirm(&preview), None, None).is_err());
    let (r, t) = review(&mut s);
    assert_eq!(prefer(&mut s, &r, &t)["next"], "local_delegation");
    assert_eq!(
        schedule(&mut s, None).unwrap()["probe_git"]["project"],
        "delta"
    );
    assert_eq!(local(&mut s, &latest["revoke"])["status"], "revoked");
    assert!(s.director(&confirm(&latest), None, None).is_err());
}

#[test]
fn cross_once_only_lists_confirmable_previews_and_keeps_old_grants_revocable() {
    test_clock::at(1_800_000_000_000, || {
        for expired in [false, true] {
            let (mut s, mut req) = pair(2);
            let preview = local(&mut s, &req);
            assert_eq!(permissions(&mut s), json!([preview]));
            let invalidate = |s: &mut Store| {
                if expired {
                    test_clock::advance(std::time::Duration::from_secs(30));
                } else {
                    s.db.execute(
                        "UPDATE secretary_service SET version=version+1 WHERE slot=1",
                        [],
                    )
                    .unwrap();
                }
            };
            invalidate(&mut s);
            assert_eq!(permissions(&mut s), json!([]));
            assert!(s.director(&confirm(&preview), None, None).is_err());
            req["expires_ms"] = json!(now_ms() + 15_000);
            let active = grant(&mut s, &req);
            assert_eq!(local(&mut s, &preview["revoke"])["status"], "inactive");
            assert_eq!(permissions(&mut s), json!([active]));
            invalidate(&mut s);
            let listed = permissions(&mut s);
            assert_eq!(listed[0]["review_id"], active["review_id"]);
            assert_eq!(
                listed[0]["status"],
                if expired { "expired" } else { "stale" }
            );
            assert_eq!(local(&mut s, &active["revoke"])["status"], "revoked");
            assert_eq!(permissions(&mut s), json!([]));
        }
    });
}

#[test]
fn cross_once_revocation_invalidates_in_flight_and_already_staged_replies() {
    for in_flight in [true, false] {
        let (mut s, req) = pair(2);
        let active = grant(&mut s, &req);
        let (r, t) = review(&mut s);
        if !in_flight {
            assert_eq!(prefer(&mut s, &r, &t)["next"], "next_claim");
        }
        assert_eq!(local(&mut s, &active["revoke"])["status"], "revoked");
        let new = grant(&mut s, &req);
        assert_ne!(new["review_id"], active["review_id"]);
        assert_eq!(local(&mut s, &active["revoke"])["status"], "inactive");
        if in_flight {
            assert_eq!(prefer(&mut s, &r, &t)["status"], "stale");
        }
        assert_eq!(read(&mut s, &r)["status"], "stale");
        assert_eq!(
            schedule(&mut s, None).unwrap()["probe_git"]["project"],
            "delta"
        );
        assert_eq!(permissions(&mut s), json!([new]));
    }
}

#[test]
fn cross_once_cleanup_preserves_unbound_tickets_and_suggestions() {
    test_clock::at(1_800_000_000_000, || {
        for expired in [false, true] {
            for in_flight in [false, true] {
                let (mut s, mut req) = pair(2);
                let mut old = Value::Null;
                if expired {
                    old = grant(&mut s, &req);
                    test_clock::advance(std::time::Duration::from_secs(30));
                    assert_eq!(permissions(&mut s)[0]["status"], "expired");
                    req["expires_ms"] = json!(now_ms() + 15_000);
                }
                let (r, t) = review(&mut s);
                if !in_flight {
                    assert_eq!(prefer(&mut s, &r, &t)["next"], "local_delegation");
                }
                if !expired {
                    old = local(&mut s, &req);
                    assert_eq!(old["status"], "preview");
                }
                assert_eq!(local(&mut s, &old["revoke"])["status"], "revoked");
                grant(&mut s, &req);
                if in_flight {
                    assert_eq!(prefer(&mut s, &r, &t)["next"], "next_claim");
                }
                assert_eq!(read(&mut s, &r)["next"], "next_claim");
                let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
                assert_eq!(probe["project"], "omega");
                assert_eq!(schedule(&mut s, Some(&probe)).unwrap()["project"], "omega");
                assert_eq!(read(&mut s, &r)["mode"], "automatic_cross_once");
            }
        }
    });
}

#[test]
fn cross_once_ignores_an_uninstalled_alternative_at_review_and_claim() {
    let (mut s, req) = pair(2);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    change(
        &mut s,
        "delta",
        json!({"action":"runtime.set","agent":"8382",
            "expected_instance":uid,"harness":"dsh","model":null}),
    );
    competing_goals(&mut s, &["delta", "omega"], true);
    let r = review_request(&mut s);
    grant(&mut s, &req);
    let t = reserve(&mut s, &r, &["pi", "codex"]);
    assert!(t["input"]["conflict"]["options"]["move"]["candidate"].is_null());
    assert_eq!(prefer(&mut s, &r, &t)["next"], "next_claim");
    let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
    assert_eq!(probe["project"], "omega");
    assert_eq!(schedule(&mut s, Some(&probe)).unwrap()["project"], "omega");
    assert_eq!(read(&mut s, &r)["mode"], "automatic_cross_once");
}

#[test]
fn cross_once_respects_a_pending_move_once_on_the_other_project() {
    let (mut s, req) = pair(2);
    s.move_once = true;
    competing_goals(&mut s, &["delta", "omega"], true);
    change(&mut s, "omega", json!({"action":"priority","priority":3}));
    let active = grant(&mut s, &req);
    let r = review_request(&mut s);
    let t = reserve(&mut s, &r, &["pi", "codex"]);
    assert_eq!(
        t["input"]["conflict"]["options"]["cross_once"]["protocol"],
        1
    );
    let hint = submit(&mut s, &r, &t, "move_once").unwrap();
    assert_eq!(hint["candidate"]["project"], "delta");
    // The current conflict has one review, even with both choices offered.
    assert_eq!(reserve(&mut s, &r, &["pi", "codex"]), read(&mut s, &r));
    let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
    assert_eq!(probe["project"], "omega");
    assert_eq!(read(&mut s, &r)["status"], "suggestion");
    assert_eq!(schedule(&mut s, Some(&probe)).unwrap()["project"], "omega");
    assert_eq!(permissions(&mut s), json!([active]));
    assert_eq!(read(&mut s, &r)["status"], "suggestion");
}

#[test]
fn cross_once_retires_stale_moves_on_either_head_without_spending_the_probe() {
    for (ordinary, chosen, hold) in [
        ("omega", "delta", true),
        ("omega", "delta", false),
        ("delta", "omega", true),
    ] {
        let (mut s, req) = pair(2);
        s.move_once = true;
        competing_goals(&mut s, &["delta", "omega"], true);
        let first = review_request(&mut s);
        let ticket = reserve(&mut s, &first, &["pi", "codex"]);
        let hint = submit(&mut s, &first, &ticket, "move_once").unwrap();
        assert_eq!(hint["candidate"]["project"], "delta");
        assert_eq!(
            schedule(&mut s, None).unwrap()["probe_git"]["owner"],
            "8382"
        );
        if hold {
            change(
                &mut s,
                "delta",
                json!({"action":"hold","id":hint["candidate"]["order"]}),
            );
        }
        // Priority is part of the reviewed demand. Even without a hold,
        // the previous recommendation no longer covers the new conflict.
        change(&mut s, ordinary, json!({"action":"priority","priority":3}));
        let active = grant(&mut s, &req);
        let r = review_request(&mut s);
        assert_ne!(r["problem"], first["problem"]);
        let t = reserve(&mut s, &r, &["pi", "codex"]);
        let advice = prefer_project(&mut s, &r, &t, chosen);
        assert_eq!(advice["next"], "next_claim");
        let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
        assert_eq!(probe["project"], chosen);
        assert_eq!(probe["owner"], "8381");
        assert_eq!(read(&mut s, &first)["status"], "stale");
        assert_eq!(
            count(&s.db, "SELECT count(*) FROM temp.next_claim_preferences"),
            0
        );
        assert_eq!(permissions(&mut s), json!([active]));
        assert_eq!(read(&mut s, &r)["next"], "next_claim");
        let work = schedule(&mut s, Some(&probe)).unwrap();
        assert_eq!(work["project"], chosen);
        assert_eq!(work["order_id"], advice["candidate"]["preferred"]["order"]);
        assert_eq!(permissions(&mut s), json!([]));
        let receipt = read(&mut s, &r);
        assert_eq!(receipt["mode"], "automatic_cross_once");
        let page = local(&mut s, &json!({"action":"coordination.replay"}));
        let turn = &page["turns"][0];
        assert_eq!(turn["attempt"], receipt["attempt"]);
        assert_eq!(turn["heads"][0]["project"], ordinary);
        assert_eq!(turn["actual"], turn["heads"][1]["key"]);
        assert!(turn.get("move_once").is_none());
    }
}

#[test]
fn cross_once_cannot_bypass_another_project_or_a_ready_meeting() {
    for third in ["idle", "ready", "meeting"] {
        let (mut s, req) = pair(2);
        // This project is outside the manager's fixed directory. Ordinary
        // arbitration must still see its real candidates.
        add_project(&mut s, "zulu");
        if third != "idle" {
            competing_goals(&mut s, &["zulu"], false);
        }
        if third == "meeting" {
            let board = s
                .work_request("zulu", "0", &json!({"action":"list"}))
                .unwrap()
                .value;
            let opaque = || mint_random_hex(12).unwrap();
            let mut spec = json!({"action":"meeting.preview","goal":board["orders"][0]["id"],
                "expected_instance":board["instance"],"kind":"reserved","topic":opaque(),
                "question":opaque(),"impact":opaque(),"options":[opaque(),opaque()]});
            let preview = s.work_request("zulu", "0", &spec).unwrap().value;
            spec["action"] = json!("meeting.open");
            spec["preview"] = preview["preview"].clone();
            change(&mut s, "zulu", spec);
            let p = Store::query_project(&s.db, "zulu").unwrap().unwrap();
            let b = Board::load(&s.db, &p).unwrap();
            assert!(meetings::candidate(&s.db, &p, &b, &b.dispatch)
                .unwrap()
                .is_some());
            assert!(!b.blockers(&b.orders[0], &p).is_empty());
        }
        let active = grant(&mut s, &req);
        let (r, t) = review(&mut s);
        assert!(!t["input"].to_string().contains("zulu"));
        assert_eq!(prefer(&mut s, &r, &t)["next"], "next_claim");
        let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
        assert_eq!(
            probe["project"],
            if third == "idle" { "omega" } else { "delta" },
            "{third}"
        );
        assert_eq!(permissions(&mut s), json!([active]));
    }
}

#[test]
fn cross_once_binds_the_review_to_the_exact_term_member_and_project_instances() {
    for fault in ["epoch", "appointment", "instance", "manager_profile"] {
        let (mut s, req) = pair(2);
        let preview = local(&mut s, &req);
        match fault {
            "epoch" => {
                local(
                    &mut s,
                    &json!({"action":"appoint","agent":"8921","level":2,
                    "epoch":req["epoch"],"projects":["delta","omega"]}),
                );
            }
            "appointment" => {
                let mut other = req.clone();
                other["owner"] = json!("8382");
                let member = local(&mut s, &other);
                change(&mut s, "omega", json!({"action":"leave","agent":"8382"}));
                change(
                    &mut s,
                    "omega",
                    json!({"action":"join","agent":"8382","harness":"codex"}),
                );
                assert!(s.director(&confirm(&member), None, None).is_err());
                continue;
            }
            "instance" => {
                s.db.execute("DELETE FROM projects WHERE name='omega'", [])
                    .unwrap();
                add_project(&mut s, "omega");
            }
            "manager_profile" => {
                s.db.execute(
                    "UPDATE secretary_service SET version=version+1 WHERE slot=1",
                    [],
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        assert!(
            s.director(&confirm(&preview), None, None).is_err(),
            "{fault}"
        );
        assert_eq!(local(&mut s, &preview["revoke"])["status"], "revoked");
    }
}

#[test]
fn cross_once_rechecks_scope_and_falls_back_after_probe_without_rearming() {
    test_clock::at(1_800_000_000_000, || {
        for fault in [
            "revoke", "expires", "dismiss", "leader", "hold", "restart", "git",
        ] {
            let (mut s, req) = pair(2);
            let active = grant(&mut s, &req);
            let (r, t) = review(&mut s);
            let suggestion = prefer(&mut s, &r, &t);
            let probe = schedule(&mut s, None).unwrap()["probe_git"].clone();
            assert_eq!(probe["project"], "omega", "{fault}");
            let dir = tempfile::tempdir().unwrap();
            match fault {
                "revoke" => {
                    local(&mut s, &active["revoke"]);
                }
                "expires" => {
                    test_clock::advance(std::time::Duration::from_secs(30));
                }
                "dismiss" => {
                    local(&mut s, &json!({"action":"dismiss","epoch":r["epoch"]}));
                }
                "leader" => {
                    change(&mut s, "omega", json!({"action":"leader","agent":"8382"}));
                    assert_eq!(permissions(&mut s)[0]["status"], "stale");
                    assert_eq!(read(&mut s, &r)["status"], "stale");
                }
                "hold" => {
                    change(
                        &mut s,
                        "omega",
                        json!({"action":"hold","id":suggestion["candidate"]["preferred"]["order"]}),
                    );
                }
                "restart" => {
                    let path = dir.path().join("mailbox.sqlite3");
                    s.db.execute("VACUUM INTO ?", [path.to_str().unwrap()])
                        .unwrap();
                    drop(s);
                    s = Store::open(&path, 16, Default::default()).unwrap();
                    director::coordination::priority::initialize(&s.db).unwrap();
                    s.cross_priority = true;
                    assert_eq!(permissions(&mut s), json!([]));
                    assert!(s.director(&confirm(&active), None, None).is_err());
                    grant(&mut s, &req);
                    assert_eq!(read(&mut s, &r)["status"], "stale");
                }
                "git" => {
                    let failed = s
                        .work_control(WorkCommand::Schedule {
                            deferred: vec![],
                            reserved: None,
                            installed: vec!["pi", "codex"],
                            git_input: Some(json!({"target":probe,"input":null})),
                        })
                        .unwrap()
                        .value;
                    assert_eq!(failed["reason"], "git_input_unavailable");
                    assert_eq!(permissions(&mut s), json!([active]));
                }
                _ => unreachable!(),
            }
            let fallback = schedule(&mut s, Some(&probe)).unwrap()["probe_git"].clone();
            assert_eq!(fallback["project"], "delta", "{fault}");
            let actual = schedule(&mut s, Some(&fallback)).unwrap();
            assert_eq!(actual["project"], "delta", "{fault}");
            assert_ne!(read(&mut s, &r)["status"], "applied");
        }
    });
}
