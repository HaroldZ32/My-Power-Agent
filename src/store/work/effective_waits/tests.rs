//! Real mailbox transactions with opaque structured fields. Keep the
//! opt-in local to the test thread without changing the process environment.
use super::*;

thread_local! {
    pub(super) static ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(in crate::store::work) fn isolated<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ENABLED.set(self.0)
        }
    }
    let _restore = Restore(ENABLED.replace(Some(on)));
    f()
}

fn board(s: &Store, p: &str) -> Board {
    Board::load(&s.db, &Store::query_project(&s.db, p).unwrap().unwrap()).unwrap()
}

fn request(s: &mut Store, p: &str, mut r: Value) -> Result<Value> {
    r["version"] = json!(board(s, p).version);
    r["expected_instance"] = json!(knowledge::uid(&s.db, p)?);
    r["request_id"] = json!(mint_random_hex(10)?);
    Ok(s.work_request(p, "0", &r)?.value)
}

fn setup() -> Store {
    let mut s = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
    for id in ["8521", "8522"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
    for project in ["alpha", "beta"] {
        s.execute_control(ControlCommand::CreateProject {
            name: project.into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        for r in [
            json!({"action":"enable"}),
            json!({"action":"join","agent":"8521","harness":"codex"}),
            json!({"action":"join","agent":"8522","harness":"codex"}),
            json!({"action":"leader","agent":"8521"}),
        ] {
            request(&mut s, project, r).unwrap();
        }
    }
    s
}

fn order(s: &mut Store, p: &str, root: Option<&str>, deps: &[&str]) -> String {
    let mut r = json!({"action":"create","depends_on":deps,"scope":mint_random_hex(8).unwrap(),
        "outcome":mint_random_hex(8).unwrap(),"acceptance":mint_random_hex(8).unwrap()});
    if let Some(parent) = root {
        r["parent"] = json!(parent);
        r["owner"] = json!("8522");
    } else {
        r["meeting_first"] = json!(false);
    }
    request(s, p, r).unwrap()["id"].as_str().unwrap().to_owned()
}

#[test]
fn effective_waits_rejects_an_added_or_reopened_sibling_cycle_without_any_issue() {
    isolated(true, || {
        let mut s = setup();
        let root = order(&mut s, "alpha", None, &[]);
        let first = order(&mut s, "alpha", Some(&root), &[]);
        let next = order(&mut s, "alpha", Some(&root), &[&first]);
        let before = board(&s, "alpha");
        let mut candidate = before.clone();
        let index = candidate.index(&first).unwrap();
        candidate.orders[index].depends_on.push(next);
        // Stage the last edge at the common writer boundary. The public
        // create method separately allows only already existing siblings.
        {
            let tx = s.db.transaction().unwrap();
            assert_eq!(
                candidate.save(&tx, "alpha").unwrap_err().code(),
                "circular_wait"
            );
        }
        assert_eq!(json!(board(&s, "alpha")), json!(before));
        // A historical dependency on an accepted sibling is not a wait.
        candidate.orders[index].state = "ACCEPTED".into();
        let tx = s.db.transaction().unwrap();
        candidate.save(&tx, "alpha").unwrap();
        tx.commit().unwrap();
        let saved = board(&s, "alpha");
        let revision = json!({"action":"revise","id":first,"outcome":mint_random_hex(8).unwrap(),
            "acceptance":mint_random_hex(8).unwrap()});
        assert_eq!(
            request(&mut s, "alpha", revision).unwrap_err().code(),
            "circular_wait"
        );
        assert_eq!(json!(board(&s, "alpha")), json!(saved));
        assert_eq!(
            s.db.query_row("SELECT count(*) FROM project_issues", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        // Neither the rejected change nor a disconnected component should
        // prevent unrelated work on this board.
        order(&mut s, "alpha", None, &[]);
    });
}

#[test]
fn effective_waits_separates_readiness_from_parent_acceptance_and_other_instances() {
    isolated(true, || {
        let mut s = setup();
        let root = order(&mut s, "alpha", None, &[]);
        let task = order(&mut s, "alpha", Some(&root), &[]);
        let tx = s.db.transaction().unwrap();
        let uid = knowledge::uid(&tx, "alpha").unwrap();
        let other = knowledge::uid(&tx, "beta").unwrap();
        let check = Point::order(&uid, &task);
        let goal = Point::order(&uid, &root);
        let input = Point::step(&uid, "candidate", &root);
        let use_step = Point::step(&other, "use", &task);
        let link = Wait(check.clone(), use_step.clone());
        assert!(Check::new(&tx)
            .cyclic(&[link.clone(), Wait(use_step.clone(), goal.clone())])
            .unwrap());
        let mut live = Check::new(&tx);
        live.require(link.clone());
        assert!(live.cyclic(&[Wait(use_step.clone(), goal)]).unwrap());
        assert!(!Check::new(&tx)
            .cyclic(&[link.clone(), Wait(use_step.clone(), input)])
            .unwrap());
        assert!(!Check::new(&tx)
            .cyclic(&[link, Wait(use_step, Point::order(&other, &root))])
            .unwrap());
        assert!(Check::new(&tx)
            .cyclic(&[Wait(check.clone(), check)])
            .unwrap());
    });
}

fn report(s: &mut Store, here: &str, other: &str, blocked: &str) -> Value {
    let random = || mint_random_hex(8).unwrap();
    let relation = request(
        s,
        here,
        json!({"action":"relation.grant","provider":other,
        "module":random(),"applies_to":random(),"permissions":["report","receipt"],
        "expires_ms":now_ms()+120_000}),
    )
    .unwrap();
    request(
        s,
        here,
        json!({"action":"issue.report","relation":relation["id"],"category":"schema",
        "reproduce":random(),"expected":random(),"actual":random(),"impact":random(),
        "blocked":[blocked]}),
    )
    .unwrap()
}

fn bind(s: &mut Store, project: &str, v: &Value, goal: &str) -> Value {
    request(
        s,
        project,
        json!({"action":"issue.bind","id":v["id"],"round":v["round"],
        "serial":v["serial"],"goal":goal}),
    )
    .unwrap()
}

#[test]
fn effective_waits_tracks_the_verification_order_then_releases_only_the_resolved_lock() {
    isolated(true, || {
        let mut s = setup();
        let goal = order(&mut s, "alpha", None, &[]);
        let blocked = order(&mut s, "alpha", Some(&goal), &[]);
        let test = order(&mut s, "alpha", Some(&goal), &[]);
        let repair = order(&mut s, "beta", None, &[]);
        let issue = report(&mut s, "alpha", "beta", &blocked);
        let open = bind(&mut s, "beta", &issue, &repair);
        let other = report(&mut s, "alpha", "beta", &blocked);
        let a = knowledge::uid(&s.db, "alpha").unwrap();
        let b = knowledge::uid(&s.db, "beta").unwrap();
        let reverse =
            |uid: &str, id: &str| [Wait(Point::order(uid, id), Point::order(&a, &blocked))];
        assert!(Check::new(&s.db).cyclic(&reverse(&b, &repair)).unwrap());
        // Only the provider's accepted state is staged. Delivery and
        // selection of the independent test use the ordinary issue API.
        let mut provider = board(&s, "beta");
        let i = provider.index(&repair).unwrap();
        provider.orders[i].state = "ACCEPTED".into();
        provider.orders[i].version += 1;
        provider.version += 1;
        let tx = s.db.transaction().unwrap();
        provider.save(&tx, "beta").unwrap();
        tx.commit().unwrap();
        let version = mint_random_hex(8).unwrap();
        let digest = mint_random_hex(32).unwrap();
        let delivered = request(
            &mut s,
            "beta",
            json!({"action":"issue.deliver","id":open["id"],
            "serial":open["serial"],"round":open["round"],"release":version,"digest":digest,
            "tests":mint_random_hex(8).unwrap()}),
        )
        .unwrap();
        assert!(!Check::new(&s.db).cyclic(&reverse(&b, &repair)).unwrap());
        // A subsequent edit of the provider's order must not revive the
        // delivered repair as a wait during a dispute about that release.
        let tx = s.db.transaction().unwrap();
        assert_eq!(
            tx.execute(
                "UPDATE project_issues SET body=json_set(body,'$.state','DISPUTED') WHERE id=?",
                [delivered["id"].as_str().unwrap()],
            )
            .unwrap(),
            1
        );
        provider.orders[i].state = "READY".into();
        provider.orders[i].version += 1;
        provider.version += 1;
        provider.save(&tx, "beta").unwrap();
        assert!(!Check::new(&tx).cyclic(&reverse(&b, &repair)).unwrap());
        tx.rollback().unwrap();
        let review = request(
            &mut s,
            "alpha",
            json!({"action":"issue.verify","id":delivered["id"],
            "serial":delivered["serial"],"round":delivered["round"],"release":version,
            "digest":digest,"order":test,"environment":mint_random_hex(8).unwrap()}),
        )
        .unwrap();
        assert_eq!(review["state"], "VERIFYING");
        assert!(Check::new(&s.db).cyclic(&reverse(&a, &test)).unwrap());
        assert!(!Check::new(&s.db).cyclic(&reverse(&b, &repair)).unwrap());
        request(
            &mut s,
            "alpha",
            json!({"action":"issue.risk","id":review["id"],"round":review["round"],
            "serial":review["serial"],"note":mint_random_hex(8).unwrap()}),
        )
        .unwrap();
        assert!(!Check::new(&s.db).cyclic(&reverse(&a, &test)).unwrap());
        let after = board(&s, "alpha");
        assert_eq!(
            after.orders[after.index(&blocked).unwrap()].issues,
            BTreeSet::from([other["id"].as_str().unwrap().to_owned()])
        );
    });
}

#[test]
fn effective_waits_reverse_bind_keeps_the_original_locks_and_dispute_protocol() {
    for on in [false, true] {
        isolated(on, || {
            let mut s = setup();
            let a = order(&mut s, "alpha", None, &[]);
            let a1 = order(&mut s, "alpha", Some(&a), &[]);
            let b = order(&mut s, "beta", None, &[]);
            let b1 = order(&mut s, "beta", Some(&b), &[]);
            let left = report(&mut s, "alpha", "beta", &a1);
            let right = report(&mut s, "beta", "alpha", &b1);
            // Two-way contact and unbound reports alone impose no order.
            let first = bind(&mut s, "beta", &left, &b);
            assert_eq!(first["state"], "FIXING");
            let second = bind(&mut s, "alpha", &right, &a);
            assert_eq!(second["state"], "DISPUTED");
            assert_eq!(second["reason"], "circular_wait");
            assert!(second["repair"].is_null());
            for (p, child, v) in [("alpha", &a1, &left), ("beta", &b1, &right)] {
                let after = board(&s, p);
                assert!(after.orders[after.index(child).unwrap()]
                    .issues
                    .contains(v["id"].as_str().unwrap()));
            }
            // Only an explicit, independently runnable alternative can
            // replace the rejected binding. It does not erase the locks.
            let alternate = order(&mut s, "alpha", None, &[]);
            let rebound = bind(&mut s, "alpha", &second, &alternate);
            assert_eq!(rebound["state"], "FIXING");
            assert_eq!(rebound["repair"], alternate);
        });
    }
}
