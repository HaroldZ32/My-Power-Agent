use super::*;

struct Host {
    child: Child,
    root: PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Host {
    fn start(p: &TestProject, bare: &Path) -> Self {
        let mut child = Command::new("python3")
            .arg("tests/fixtures/github.py")
            .arg(bare)
            .stdout(Stdio::piped())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .spawn()
            .unwrap();
        let mut port = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        let port = port.trim().parse::<u16>().unwrap();
        let config = p.ws.state_dir().join("credentials.github.json");
        fs::write(
            &config,
            json!([{"repository":"fixture/example","id":481,"test_port":port,
            "token":"mpa-loopback-fixture"}])
            .to_string(),
        )
        .unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        Host {
            child,
            root: p.ws.root.clone(),
        }
    }
    fn scenario(&self, s: &str) {
        fs::write(self.root.join("scenario"), s).unwrap()
    }
    fn count(&self, action: &str) -> usize {
        let calls = fs::read_to_string(self.root.join("calls")).unwrap_or_default();
        assert!(!calls.contains("unexpected"));
        calls.lines().filter(|line| *line == action).count()
    }
}

fn github(p: &TestProject, v: &Value, bare: &Path, base: &str) -> Value {
    let mut req = spec(p, v, bare, base);
    req["method"] = json!("github");
    req["destination"]["repository"] = json!("fixture/example");
    req["destination"]["pull_request"] = json!({"title":"Review verified v2"});
    req
}

#[tokio::test]
async fn v10_local_only_leader_cannot_propose_another_approved_version() {
    let (p, _daemon, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let proposal = github(&p, &v, &bare, &base);
    p.assignment(&format!(
        "    return dict(action='submit',evidence='v10',actions=[{proposal}])"
    ));
    let (local, mut request) = enable_dispatch(&p).await;
    for delivery in ["local_only", "policy"] {
        let n = p.board()["orders"].as_array().unwrap().len();
        request["request_id"] = json!(delivery);
        request["operation"] = json!({"kind":"create","work_kind":"read_only","delivery":delivery,
            "outcome":"v10","scope":"s","acceptance":"a","verification":"v"});
        let issued = local.conversation(request.clone()).await.unwrap();
        assert!(issued["order_id"].is_string(), "{issued}");
        let board = p.until(|b| {
            matches!(
                b["orders"][n]["state"].as_str(),
                Some("SUBMITTED" | "FAILED")
            )
        });
        let root = &board["orders"][n];
        assert_eq!(root["id"], issued["order_id"]);
        let list = p.work(json!({"action":"delivery.list"}));
        if delivery == "local_only" {
            assert_eq!(root["state"], "FAILED", "{root}");
            assert_eq!(root["note"], "local_delivery_only");
            assert_eq!(list["items"], json!([]));
            let steps: i64 = p
                .db()
                .query_row("SELECT count(*) FROM delivery_steps", [], |r| r.get(0))
                .unwrap();
            assert_eq!(steps, 0);
        } else {
            assert_eq!(root["state"], "SUBMITTED", "{root}");
            let orders = list["items"].as_array().unwrap();
            assert_eq!(orders.len(), 1);
            assert_eq!(orders[0]["requested_by"], "61");
            assert_eq!(
                orders[0]["actions"],
                json!(["create_branch", "push", "open_pr"])
            );
            assert_eq!(orders[0]["state"], "WAITING_APPROVAL");
            assert_eq!(orders[0]["source"]["snapshot_id"], v["snapshot_id"]);
        }
        assert_eq!(local.conversation(request.clone()).await.unwrap(), issued);
        assert_eq!(h.count("push"), 0);
        assert_eq!(h.count("open_pr"), 0);
        assert!(git(&bare, &["for-each-ref", TARGET]).is_empty());
    }
}

#[test]
fn github_finds_closed_pr_after_lost_response_without_any_republication() {
    let (p, mut d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    assert_eq!(o["actions"], json!(["create_branch", "push", "open_pr"]));
    let preview = p.work(request(&o, "preview"));
    assert_eq!(preview["plan"]["changed_paths"], json!(["src/a"]));
    assert_eq!(
        preview["plan"]["pull_request"]["title"],
        "Review verified v2"
    );
    let q = p.write(authorization(&p, &o));
    assert_eq!(h.count("push"), 0);
    let base_v = p.work(json!({"action":"version.get","revision":1}));
    p.write(json!({"action":"version.restore","target_revision":1,"revision":2,"snapshot_id":base_v["snapshot_id"],
        "expected_instance":v["uid"],"note":"advance head"}));
    h.scenario("lose-pr");
    let unknown = p.work(request(&q, "execute"));
    assert_eq!(unknown["state"], "UNCERTAIN", "{unknown}");
    assert_eq!(unknown["step"], "open_pr");
    let steps = p.work(request(&o, "steps"));
    assert_eq!(steps["items"][0]["action"], "push");
    assert_eq!(steps["items"][0]["state"], "SUCCEEDED");
    assert_eq!(steps["items"][1]["state"], "UNCERTAIN");
    assert_ne!(
        steps["items"][1]["operation_id"],
        steps["items"][0]["operation_id"]
    );
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 1);
    d.stop();
    let _d = p.start();
    drift::deny(&p, request(&unknown, "retry"));
    for scenario in ["other", "fork", "duplicate"] {
        h.scenario(scenario);
        assert_eq!(p.work(request(&q, "reconcile"))["state"], "UNCERTAIN");
    }
    h.scenario("closed");
    let done = p.work(request(&q, "reconcile"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(done["receipt"]["revision"], 2);
    assert_eq!(done["receipt"]["pull_request"]["number"], 9);
    assert_eq!(
        done["receipt"]["pull_request"]["url"],
        "https://github.com/fixture/example/pull/9"
    );
    assert_eq!(
        done["receipt"]["pull_request"]["operation_id"],
        steps["items"][1]["operation_id"]
    );
    assert_eq!(
        done["receipt"]["commit"],
        git(&bare, &["rev-parse", TARGET])
    );
    assert_eq!(git(&bare, &["diff", "--name-only", &base, TARGET]), "src/a");
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]), base);
    assert_eq!(p.work(request(&q, "execute")), done);
    assert_eq!(p.work(request(&q, "verify"))["matches"], true);
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 1);
}

#[test]
fn github_retries_only_a_rejected_pr_with_its_original_operation_id() {
    let (p, _d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let q = p.write(authorization(&p, &o));
    h.scenario("denied");
    let failed = p.work(request(&q, "execute"));
    assert_eq!(failed["state"], "FAILED", "{failed}");
    assert_eq!(failed["step"], "open_pr");
    assert!(!p
        .work(request(&q, "history"))
        .to_string()
        .contains("mpa-loopback-fixture"));
    let first = p.work(request(&q, "steps"));
    let retry = p.write(request(&failed, "retry"));
    h.scenario("drop");
    let done = p.work(request(&retry, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    let second = p.work(request(&q, "steps"));
    assert_eq!(first["items"][0], second["items"][0]);
    assert_eq!(
        second["items"][1]["operation_id"],
        first["items"][1]["operation_id"]
    );
    assert_eq!(second["items"][1]["attempt"], 2);
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 2);
}

#[test]
fn github_uses_an_absent_target_and_the_specific_project_credential_only() {
    let (p, _d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let mut req = github(&p, &v, &bare, &base);
    let mut bad = req.clone();
    for invalid in [
        "owner/repo/other",
        "owner/../other",
        "owner/.git",
        "https://user@host/r",
        "owner/repo?ref",
    ] {
        bad["destination"]["repository"] = json!(invalid);
        drift::deny(&p, bad.clone());
    }
    for key in ["token", "endpoint", "merge", "deploy"] {
        let mut bad = req.clone();
        bad["destination"][key] = json!(true);
        drift::deny(&p, bad);
    }
    req["destination"]
        .as_object_mut()
        .unwrap()
        .remove("pull_request");
    let o = p.write(req);
    let config = p.ws.state_dir().join("credentials.github.json");
    let preview = request(&o, "preview");
    for scenario in ["moved", "redirect"] {
        h.scenario(scenario);
        reject(&p, &preview);
    }
    h.scenario("");
    fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
    reject(&p, &preview);
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let value = fs::read_to_string(&config).unwrap();
    fs::write(&config, value.replace("mpa-loopback-fixture", "arbitrary")).unwrap();
    reject(&p, &preview);
    fs::write(&config, &value).unwrap();
    assert_eq!(o["actions"], json!(["create_branch", "push"]));
    let auth = authorization(&p, &o);
    for actions in [
        json!(["push"]),
        json!(["create_branch"]),
        json!(["create_branch", "push", "open_pr"]),
        json!(["create_branch", "push", "merge"]),
        json!(["create_branch", "push", "deploy"]),
    ] {
        let mut bad = auth.clone();
        bad["actions"] = actions;
        drift::deny(&p, bad);
    }
    let q = p.write(auth);
    git(&bare, &["update-ref", TARGET, &base]);
    let blocked = p.work(request(&q, "execute"));
    assert_eq!(blocked["state"], "FAILED", "{blocked}");
    assert_eq!(git(&bare, &["rev-parse", TARGET]), base);
    assert_eq!(h.count("push"), 0);
    git(&bare, &["update-ref", "-d", TARGET]);
    let queued = p.write(request(&blocked, "retry"));
    let success = p.work(request(&queued, "execute"));
    assert_eq!(success["state"], "SUCCEEDED", "{success}");
    assert_eq!(
        p.work(request(&q, "steps"))["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 0);
}

#[test]
fn github_lost_push_response_and_revocation_never_open_a_pull_request() {
    let (p, mut d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let q = p.write(authorization(&p, &o));
    h.scenario("lose-push");
    let paused = p.work(request(&q, "execute"));
    assert_eq!(paused["state"], "UNCERTAIN", "{paused}");
    assert_eq!(paused["step"], "push");
    assert_eq!(
        git(&bare, &["rev-parse", TARGET]),
        q["authorization"]["plan"]["commit"]
    );
    p.write(request(&paused, "revoke"));
    d.stop();
    let _d = p.start();
    h.scenario("");
    let revoked = p.work(request(&q, "reconcile"));
    assert_eq!(revoked["state"], "REVOKED", "{revoked}");
    assert_eq!(revoked["step"], "open_pr");
    assert_eq!(p.work(request(&q, "reconcile")), revoked);
    assert_eq!(
        p.work(request(&q, "steps"))["items"][0]["state"],
        "SUCCEEDED"
    );
    assert_eq!(p.work(request(&q, "execute"))["state"], "REVOKED");
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 0);
}

#[test]
fn github_base_moved_between_push_and_pr_requires_new_integration_and_grant() {
    let (p, _d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let tip = drift::advance(&p, &bare, "src/peer", "peer");
    fs::write(h.root.join("next"), &tip).unwrap();
    git(&bare, &["update-ref", "refs/heads/develop", &base, &tip]);
    let o = p.write(github(&p, &v, &bare, &base));
    let q = p.write(authorization(&p, &o));
    h.scenario("advance");
    let paused = p.work(request(&q, "execute"));
    assert_eq!(paused["state"], "DRIFTED", "{paused}");
    assert_eq!(paused["external"]["commit"], tip, "{paused}");
    assert_eq!(paused["external"]["changed_paths"], json!(["src/peer"]));
    assert_eq!(paused["step"], "open_pr");
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 0);
    let first = git(&bare, &["rev-parse", TARGET]);
    h.scenario("");
    p.write(drift::integrate(&paused, &v));
    p.write(json!({"action":"automatic","on":true}));
    submitted(&p, 3);
    p.write(json!({"action":"automatic","on":false}));
    let v3 = p.work(approve(&p.board(), 3));
    let mut next = drift::revise(&paused, &v3);
    next["method"] = json!("github");
    next["destination"]["target_ref"] = json!("refs/heads/delivery/rebased");
    let revised = p.write(next);
    let approved = p.write(authorization(&p, &revised));
    let done = p.work(request(&approved, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(done["receipt"]["revision"], 3);
    assert_eq!(done["receipt"]["base_commit"], tip);
    assert_eq!(git(&bare, &["rev-parse", TARGET]), first);
    assert_eq!(
        git(
            &bare,
            &["diff", "--name-only", &tip, "refs/heads/delivery/rebased"]
        ),
        "src/a"
    );
    assert_eq!(h.count("push"), 2);
    assert_eq!(h.count("open_pr"), 1);
}

#[test]
fn github_revocation_while_preparing_pr_keeps_first_receipt_and_ref() {
    let (p, _d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let q = p.write(authorization(&p, &o));
    h.scenario("pause");
    std::thread::scope(|s| {
        let worker = s.spawn(|| p.work(request(&q, "execute")));
        let start = Instant::now();
        while h.count("list") == 0 {
            assert!(start.elapsed() < Duration::from_secs(15));
            std::thread::sleep(Duration::from_millis(25));
        }
        let active = p.work(request(&o, "get"));
        assert_eq!(active["step"], "open_pr");
        let revoked = p.write(request(&active, "revoke"));
        h.scenario("");
        let stopped = worker.join().unwrap();
        assert_eq!(stopped["state"], "REVOKED", "{stopped}");
        assert_eq!(stopped["pushed"], revoked["pushed"]);
    });
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 0);
    let stopped = p.work(request(&q, "get"));
    let mut next_grant = authorization(&p, &stopped);
    assert_eq!(
        p.work(request(&stopped, "preview"))["actions"],
        json!(["open_pr"])
    );
    drift::deny(&p, next_grant.clone());
    next_grant["actions"] = json!(["open_pr"]);
    let next = p.write(next_grant);
    let done = p.work(request(&next, "execute"));
    assert_eq!(done["state"], "SUCCEEDED", "{done}");
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 1);
}

#[test]
fn github_removing_the_credential_before_issue_stops_the_remaining_step() {
    let (p, _d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let q = p.write(authorization(&p, &o));
    h.scenario("pause");
    std::thread::scope(|s| {
        let worker = s.spawn(|| p.work(request(&q, "execute")));
        let start = Instant::now();
        while h.count("list") == 0 {
            assert!(start.elapsed() < Duration::from_secs(15));
            std::thread::sleep(Duration::from_millis(25));
        }
        fs::remove_file(p.ws.state_dir().join("credentials.github.json")).unwrap();
        h.scenario("");
        let stopped = worker.join().unwrap();
        assert_eq!(stopped["state"], "FAILED", "{stopped}");
        assert_eq!(stopped["reason"], "github_credential_unavailable");
    });
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 0);
}

#[test]
fn github_remote_operations_survive_two_missing_local_receipts_without_issuing_again() {
    let (p, mut d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let mut q = p.write(authorization(&p, &o));
    let db = p.db();
    for (index, step) in ["push", "open_pr"].into_iter().enumerate() {
        db.execute_batch(
            "CREATE TRIGGER no_receipt BEFORE INSERT ON delivery_publications
            BEGIN SELECT RAISE(ABORT,'lost receipt'); END;",
        )
        .unwrap();
        reject(&p, &request(&q, "execute"));
        d.stop();
        db.execute("DROP TRIGGER no_receipt", []).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_publications", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            index as i64
        );
        d = p.start();
        let pending = p.work(request(&o, "get"));
        assert_eq!(pending["step"], step);
        assert_eq!(pending["state"], "UNCERTAIN");
        assert_eq!(p.work(request(&o, "verify"))["matches"], true);
        assert_eq!(h.count("push"), 1);
        assert_eq!(h.count("open_pr"), index);
        q = p.work(request(&o, "reconcile"));
        assert_eq!(q["state"], if index == 0 { "QUEUED" } else { "SUCCEEDED" });
        assert_eq!(p.work(request(&o, "reconcile")), q);
        let rows = p.work(request(&o, "steps"));
        assert_eq!(rows["items"][index]["attempt"], 1);
        let row = &rows["items"][index];
        assert_eq!(row["receipt"]["reconciled"], true);
        assert_eq!(row["receipt"]["operation_id"], row["operation_id"]);
        assert_eq!(row["receipt"]["attempt"], row["attempt"]);
    }
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 1);
    assert_eq!(q["receipt"]["pull_request"]["number"], 9);
    git(&bare, &["update-ref", TARGET, &base]);
    assert_eq!(p.work(request(&o, "verify"))["matches"], false);
    assert_eq!(p.work(request(&o, "get"))["receipt"], q["receipt"]);
}

#[test]
fn github_cancellation_before_push_cancels_the_dependent_pr_without_contacting_github() {
    let (p, _d, v, bare, base) = fixture("sha1");
    let o = p.write(github(&p, &v, &bare, &base));
    p.write(request(&o, "cancel"));
    let steps = p.work(request(&o, "steps"));
    assert_eq!(steps["items"].as_array().unwrap().len(), 2);
    for step in steps["items"].as_array().unwrap() {
        assert_eq!(step["state"], "CANCELLED", "{step}");
        assert_eq!(step["attempt"], 0);
        assert!(step["receipt"].is_null());
    }
}

#[test]
fn github_issue_handoff_requires_both_steps_and_leaves_the_caller_locked() {
    let (p, _d, v, fixing) = handoff::repair();
    git(
        &p.source,
        &[
            "init",
            "--template=",
            "-b",
            "develop",
            "--object-format=sha1",
        ],
    );
    git(&p.source, &["add", "-A"]);
    git(&p.source, &["commit", "-m", "baseline"]);
    let bare = p.ws.root.join("example.git");
    git(
        &p.ws.root,
        &[
            "clone",
            "--bare",
            "--no-local",
            p.source.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let base = git(&bare, &["rev-parse", "HEAD"]);
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let q = p.write(authorization(&p, &o));
    let mut offer = handoff::issue(&fixing, "deliver");
    offer["tests"] = json!("login");
    offer["delivery_id"] = o["id"].clone();
    h.scenario("lose-pr");
    let pending = p.work(request(&q, "execute"));
    assert_eq!(pending["state"], "UNCERTAIN");
    assert_eq!(pending["step"], "open_pr");
    handoff::refuse(&p, &offer);
    h.scenario("closed");
    let done = p.work(request(&q, "reconcile"));
    assert_eq!(done["state"], "SUCCEEDED");
    let db = p.db();
    for action in ["push", "open_pr"] {
        db.execute(
            "UPDATE delivery_publications SET receipt='{}' WHERE action=?",
            [action],
        )
        .unwrap();
        handoff::refuse(&p, &offer);
        db.execute("UPDATE delivery_publications SET receipt=(SELECT receipt FROM delivery_steps WHERE action=?1) WHERE action=?1",[action]).unwrap();
    }
    let release = p.write(offer);
    assert_eq!(release["state"], "AWAITING_VERSION");
    assert_eq!(release["release"]["digest"], v["root"]);
    let caller = p.cli(
        MPA_PROJECT_BIN,
        &["work", "--name", "caller", r#"{"action":"list"}"#],
    );
    assert_eq!(caller["orders"][1]["issues"], json!([fixing["id"]]));
    let view = caller["issues"][0].to_string();
    assert!(!view.contains("fixture/example") && !view.contains("pull_request"));
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 1);
}

#[tokio::test]
async fn cards_after_push_review_only_the_remaining_pr_and_preserve_the_receipt() {
    let (p, d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let (phone, pair) = cards::pair(
        &p,
        &d,
        "mobile",
        json!(["read", "delivery_read", "delivery_confirm"]),
    )
    .await;
    let first = phone.conversation(cards::preview(&o)).await.unwrap();
    assert_eq!(
        first["actions"],
        json!(["create_branch", "push", "open_pr"])
    );
    assert_eq!(first["plan"]["base_commit"], base);
    assert!(!first.to_string().contains("mpa-loopback-fixture"));
    phone
        .conversation(cards::decide(&first, true))
        .await
        .unwrap();
    let q = p.work(request(&o, "get"));
    assert_eq!(q["authorization"]["device_id"], pair["device_id"]);
    h.scenario("denied");
    let failed = p.work(request(&q, "execute"));
    assert_eq!(failed["state"], "FAILED");
    assert_eq!(h.count("push"), 1);
    let messages = cards::messages(&phone).await;
    assert!(!messages.to_string().contains("mpa-loopback-fixture"));
    let card = &messages["messages"].as_array().unwrap().last().unwrap()["body"];
    assert_eq!(card["receipt"]["commit"], first["plan"]["commit"]);
    assert_eq!(card["actions"], json!(["open_pr"]));
    h.scenario("");
    let second = phone.conversation(cards::preview(&failed)).await.unwrap();
    assert_eq!(second["actions"], json!(["open_pr"]));
    assert_ne!(second["review_id"], first["review_id"]);
    phone
        .conversation(cards::decide(&second, true))
        .await
        .unwrap();
    let queued = p.work(request(&o, "get"));
    let done = p.work(request(&queued, "execute"));
    assert_eq!(done["state"], "SUCCEEDED");
    let messages = cards::messages(&phone).await;
    let receipt = &messages["messages"].as_array().unwrap().last().unwrap()["body"]["receipt"];
    assert_eq!(
        receipt["pull_request"],
        "https://github.com/fixture/example/pull/9"
    );
    assert_eq!(receipt["commit"], first["plan"]["commit"]);
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 2);
}

#[tokio::test]
async fn cards_unpair_while_checking_the_pr_stops_the_last_step() {
    let (p, d, v, bare, base) = fixture("sha1");
    let h = Host::start(&p, &bare);
    let o = p.write(github(&p, &v, &bare, &base));
    let local = cards::admin(&p);
    let (phone, pair) = cards::pair(
        &p,
        &d,
        "mobile",
        json!(["read", "delivery_read", "delivery_confirm"]),
    )
    .await;
    let review = phone.conversation(cards::preview(&o)).await.unwrap();
    phone
        .conversation(cards::decide(&review, true))
        .await
        .unwrap();
    let queued = p.work(request(&o, "get"));
    h.scenario("pause");
    let unpair = async {
        let start = Instant::now();
        while h.count("list") == 0 {
            assert!(start.elapsed() < Duration::from_secs(15));
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        local
            .conversation(json!({"action":"unpair","project":"snap","device_id":pair["device_id"]}))
            .await
            .unwrap();
        h.scenario("");
    };
    let (out, ()) = tokio::join!(local.work("snap", request(&queued, "execute")), unpair);
    assert_eq!(out.unwrap()["state"], "REVOKED");
    let log = cards::messages(&local).await;
    let latest = &log["messages"].as_array().unwrap().last().unwrap()["body"];
    assert_eq!(latest["state"], "REVOKED");
    assert_eq!(latest["revoked"], "delivery_device_revoked");
    assert_eq!(latest["receipt"]["commit"], review["plan"]["commit"]);
    assert_eq!(h.count("push"), 1);
    assert_eq!(h.count("open_pr"), 0);
}

#[path = "roadmap.rs"]
mod roadmap;
