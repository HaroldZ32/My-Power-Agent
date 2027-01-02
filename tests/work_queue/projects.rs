use super::*;
#[path = "projects/adoption.rs"]
mod adoption;

fn seat(s: &mut Store, p: &str, id: &str) {
    if s.execute_control(ControlCommand::GetAgent { id: id.into() })
        .is_err()
    {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
    write(s, p, json!({"action":"join","agent":id,"harness":"codex"}));
}
fn payment() -> Value {
    json!({"kind":"decision","title":"支付回调","modules":["payments"],"paths":["src/pay.rs"],"content":"同一交易只入账一次","basis":"并发回归已通过","alternatives":"进程内去重无法覆盖重启","tests":"cargo test callback","applies_to":"v1"})
}
#[test]
fn project_knowledge_survives_replacement_and_isolates_instances() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    for p in ["a", "b"] {
        automatic(&mut s, p);
    }
    let entry = write(
        &mut s,
        "a",
        json!({"action":"knowledge.seed","entry":payment()}),
    );
    let query = json!({"action":"knowledge.search","module":"payments","query":"入账"});
    for id in ["3", "7"] {
        seat(&mut s, "a", id);
        let hit = user(&mut s, "a", query.clone());
        assert_eq!(hit["items"][0]["id"], entry["id"]);
        write(&mut s, "a", json!({"action":"leave","agent":id}));
    }
    seat(&mut s, "b", "7");
    assert_eq!(user(&mut s, "b", query.clone())["items"], json!([]));
    assert_eq!(
        user(
            &mut s,
            "b",
            json!({"action":"knowledge.get","id":entry["id"]})
        )["items"],
        json!([])
    );
    s.execute_control(ControlCommand::DeleteProject {
        project_name: "a".into(),
        force: true,
    })
    .unwrap();
    automatic(&mut s, "a");
    assert_eq!(user(&mut s, "a", query)["items"], json!([]));
}

fn setup() -> (Fixture, Store) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    (f, s)
}
fn query(job: &Value, request: Value) -> ControlCommand {
    ControlCommand::Work(W::Knowledge {
        run: job["run"].as_str().unwrap().into(),
        actor: job["owner"].as_str().unwrap().into(),
        request,
    })
}
fn next(s: &mut Store, owner: &str) -> Value {
    let job = internal(s, W::Next);
    assert_eq!(job["owner"], owner, "{job}");
    job
}
fn end(s: &mut Store, job: &Value, reply: Value) {
    let result = complete(s, job, reply);
    assert!(result["error"].is_null(), "{result}");
}
fn deny(s: &mut Store, p: &str, mut r: Value) -> String {
    r["version"] = user(s, p, json!({"action":"list"}))["version"].clone();
    r["request_id"] = json!(mint_random_hex(8).unwrap());
    s.execute_control(ControlCommand::Work(W::User {
        project: p.into(),
        request: r,
    }))
    .unwrap_err()
    .code()
    .into()
}

fn queued_git_verification() -> (Fixture, Store) {
    let (f, mut s) = setup();
    seat(&mut s, "a", "3");
    seat(&mut s, "a", "4");
    let mut root = goal();
    root["require_independent"] = json!(true);
    write(&mut s, "a", root);
    let lead = next(&mut s, "1");
    end(
        &mut s,
        &lead,
        json!({"action":"wait","note":"dispatch","actions":[
        {"action":"create","owner":"2","scope":"source","outcome":"source","acceptance":"tests"}]}),
    );
    let author = next(&mut s, "2");
    let sha = "a".repeat(40);
    end(
        &mut s,
        &author,
        json!({"action":"submit","evidence":"self test","commit":sha}),
    );
    let lead = next(&mut s, "1");
    end(
        &mut s,
        &lead,
        json!({"action":"wait","note":"verify","actions":[
        {"action":"accept","id":author["order_id"],"note":"inspected"},
        {"action":"create","owner":"3","scope":"check","outcome":"verify","acceptance":"test",
         "verify_order":author["order_id"],"verify_run":author["run"],"independent":true}]}),
    );
    (f, s)
}

#[test]
fn git_verifier_reassignment_during_leader_handover_requires_reissue() {
    let (_f, mut s) = queued_git_verification();
    let before = list(&mut s, "a");
    let check = &before["orders"][2];
    let preview = user(
        &mut s,
        "a",
        json!({"action":"leader.preview","agent":"3",
        "expected_instance":before["instance"]}),
    );
    assert_eq!(preview["handover"][0]["action"], "reissue_verification");
    assert_eq!(
        deny(
            &mut s,
            "a",
            json!({"action":"leader","agent":"3",
        "expected_instance":before["instance"],"transfers":[{"id":check["id"],"owner":"4"}]})
        ),
        "reissue_verification_required"
    );
    assert_eq!(list(&mut s, "a"), before);

    write(&mut s, "a", json!({"action":"leader","agent":"3"}));
    let moved = list(&mut s, "a");
    assert_eq!(
        moved["orders"][2]["assignment_required"]["action"],
        "reissue_verification"
    );
    let detail = super::overview::overview(
        &mut s,
        json!({"view":"order","project":"a",
        "instance":before["instance"],"order_id":check["id"]}),
    );
    assert_eq!(detail["order"]["next"], "reissue_verification");
    assert_eq!(detail["order"]["actor"], "leader");
}

#[test]
fn git_verifier_reassignment_keeps_the_original_binding_before_claim() {
    let (_f, mut s) = queued_git_verification();
    let before = list(&mut s, "a");
    let check = &before["orders"][2];
    assert_eq!(check["state"], "READY");
    assert_eq!(check["git_check"]["verifier"], "3");
    let sha = &before["orders"][1]["commit"];
    for recipient in ["4", "2"] {
        assert_eq!(
            deny(
                &mut s,
                "a",
                json!({"action":"reassign","id":check["id"],"owner":recipient})
            ),
            "reissue_verification_required"
        );
        assert_eq!(list(&mut s, "a"), before);
    }
    let job = next(&mut s, "3");
    assert_eq!(job["order_id"], check["id"]);
    end(
        &mut s,
        &job,
        json!({"action":"submit","passed":true,"evidence":"independent check"}),
    );
    let lead = next(&mut s, "1");
    end(
        &mut s,
        &lead,
        json!({"action":"submit","commit":sha,"evidence":"verified",
        "actions":[{"action":"accept","id":check["id"],"note":"checked"}]}),
    );
    assert_eq!(list(&mut s, "a")["orders"][0]["state"], "SUBMITTED");
}

#[test]
fn latest_handover_repairs_a_legacy_submission_on_reassignment_without_a_run_replay() {
    let (f, mut s) = setup();
    seat(&mut s, "a", "3");
    write(&mut s, "a", goal());
    let leader = next(&mut s, "1");
    end(
        &mut s,
        &leader,
        json!({"action":"wait","note":"review","actions":[
        {"action":"create","owner":"2","scope":"x","acceptance":"verified","outcome":"test"}]}),
    );
    let worker = next(&mut s, "2");
    end(
        &mut s,
        &worker,
        json!({"action":"submit","evidence":"new evidence","commit":"b".repeat(40)}),
    );
    let old = json!({"run":"old","author":"2","progress":"old report","commit":"a".repeat(40)});
    f.db().execute("UPDATE work_boards SET body=json_set(body,'$.orders[1].handover',json(?)) WHERE project='a'",[old.to_string()]).unwrap();
    write(
        &mut s,
        "a",
        json!({"action":"reassign","owner":"3","id":worker["order_id"]}),
    );
    let b = user(&mut s, "a", json!({"action":"list"}));
    let report = &b["orders"][1]["handover"];
    assert_eq!(report["commit"], "b".repeat(40));
    assert_eq!(report["run"], worker["run"]);
    assert_eq!(report["evidence"], "new evidence");
    assert_eq!(report["previous"]["progress"], "old report");
}

#[test]
fn latest_handover_preserves_the_new_git_evidence_but_not_private_notes() {
    let (f, mut s) = setup();
    seat(&mut s, "a", "3");
    write(&mut s, "a", goal());
    let leader = next(&mut s, "1");
    end(
        &mut s,
        &leader,
        json!({"action":"wait","note":"review","actions":[
        {"action":"create","owner":"2","scope":"payments","acceptance":"repro","outcome":"regression"}]}),
    );
    let first = next(&mut s, "2");
    let id = &first["order_id"];
    end(
        &mut s,
        &first,
        json!({"action":"submit","evidence":"old","commit":"a".repeat(40),
        "project_handoff":{"progress":"v1","remaining":"test","verify":"check one"}}),
    );
    let leader = next(&mut s, "1");
    end(
        &mut s,
        &leader,
        json!({"action":"wait","note":"again","actions":[
        {"action":"rework","id":id,"note":"repeat tests"}]}),
    );
    let second = next(&mut s, "2");
    end(
        &mut s,
        &second,
        json!({"action":"submit","evidence":"new checks","commit":"b".repeat(40),
        "handoff":"PRIVATE CHECKPOINT"}),
    );
    let prior = user(&mut s, "a", json!({"action":"list"}))["orders"][1].clone();
    drop(s);
    let mut s = f.open();
    let leader = next(&mut s, "1");
    end(
        &mut s,
        &leader,
        json!({"action":"wait","note":"review","actions":[
        {"action":"reassign","id":id,"owner":"3"}]}),
    );
    let job = next(&mut s, "3");
    let h = &job["order"]["handover"];
    assert_eq!(h["run"], second["run"]);
    assert_eq!(h["order_version"], prior["version"]);
    assert_eq!(h["commit"], "b".repeat(40));
    assert_eq!(h["evidence"], "new checks");
    assert_eq!(h["previous"]["run"], first["run"]);
    assert_eq!(h["previous"]["historical"], true);
    assert_eq!(h["previous"]["progress"], "v1");
    assert!(h["remaining"].as_str().unwrap().contains("Unknown"));
    assert!(!job.to_string().contains("PRIVATE CHECKPOINT"));
    let mut current = job;
    for pass in 0..3 {
        let mut wait = json!({"action":"wait","note":"need detail"});
        if pass == 2 {
            wait["project_handoff"] =
                json!({"progress":"investigated","remaining":"check","verify":"rerun"});
        }
        end(&mut s, &current, wait);
        let leader = next(&mut s, "1");
        end(
            &mut s,
            &leader,
            json!({"action":"wait","note":"answered","actions":[
            {"action":"answer","id":id,"note":"continue"}]}),
        );
        current = next(&mut s, "3");
        let h = &current["order"]["handover"];
        assert_eq!(h["commit"], "b".repeat(40));
        assert_eq!(h["delivery_run"], second["run"]);
        assert_eq!(h["evidence"], "new checks");
        if pass < 2 {
            assert_eq!(h["run"], second["run"]);
        } else {
            assert_eq!(h["progress"], "investigated");
        }
    }
}

#[test]
fn replacement_leader_reviews_durable_candidate_and_new_member_resumes() {
    let (f, mut s) = setup();
    seat(&mut s, "a", "3");
    let root = write(&mut s, "a", goal());
    let leader = next(&mut s, "1");
    end(
        &mut s,
        &leader,
        json!({"action":"wait","note":"review","actions":[
        {"action":"create","owner":"3","scope":"payments","acceptance":"repro","outcome":"regression"}]}),
    );
    let old = next(&mut s, "3");
    let run = old["run"].as_str().unwrap().to_string();
    let search = query(&old, json!({"op":"project_kb_search","query":"支付回调"}));
    assert_eq!(
        s.execute_control(search.clone()).unwrap().value["items"],
        json!([])
    );
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"wait","note":"needs help","handoff":"PRIVATE","project_handoff":{"progress":"reproduced","remaining":"test","verify":"cargo test"},"knowledge":[{"entry":payment()}]}),
        },
    );
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    internal(&mut s, W::Finish { run: run.clone() });
    assert!(s.execute_control(search).is_err());
    assert!(s
        .execute_control(ControlCommand::Work(W::Finish { run }))
        .is_err());
    seat(&mut s, "a", "7");
    seat(&mut s, "a", "8");
    write(&mut s, "a", json!({"action":"leader","agent":"8"}));
    for id in ["1", "2", "3"] {
        write(&mut s, "a", json!({"action":"leave","agent":id}));
    }
    let successor = next(&mut s, "8");
    assert_eq!(successor["order_id"], root["id"]);
    assert_eq!(
        successor["knowledge"]["PENDING"].as_array().unwrap().len(),
        1
    );
    assert!(!successor.to_string().contains("PRIVATE"));
    let id = &successor["knowledge"]["PENDING"][0]["id"];
    end(
        &mut s,
        &successor,
        json!({"action":"wait","note":"testing","actions":[
        {"action":"knowledge.approve","id":id,"revision":1,"note":"verified"},
        {"action":"reassign","id":old["order_id"],"owner":"7"}]}),
    );
    let new = next(&mut s, "7");
    assert_eq!(new["order"]["handover"]["remaining"], "test");
    assert_eq!(new["knowledge"]["items"][0]["id"], *id);
    assert_eq!(s.execute_control(query(&new,json!({"op":"project_kb_search","query":"支付回调","module":"payments","path":"src/pay.rs"}))).unwrap().value["items"][0]["id"],*id);
    end(
        &mut s,
        &new,
        json!({"action":"submit","evidence":"callback passed"}),
    );
    let review = next(&mut s, "8");
    end(
        &mut s,
        &review,
        json!({"action":"submit","evidence":"verified","actions":[{"action":"accept","id":new["order_id"],"note":"ok"}]}),
    );
    automatic(&mut s, "b");
    seat(&mut s, "b", "7");
    write(&mut s, "b", json!({"action":"leader","agent":"7"}));
    write(&mut s, "b", goal());
    let other = next(&mut s, "7");
    for req in [
        json!({"op":"project_kb_get","id":id,"project":"a"}),
        json!({"op":"project_kb_history","id":id}),
        json!({"op":"project_kb_search","query":"支付回调"}),
    ] {
        assert_eq!(
            s.execute_control(query(&other, req)).unwrap().value["items"],
            json!([])
        );
    }
}

fn grant(s: &mut Store, a: &str, b: &str) -> Value {
    write(s,a,json!({"action":"relation.grant","provider":b,"module":"login","applies_to":"v1","permissions":["report","receipt","contract"],"expires_ms":4102444800000_i64}))["id"].clone()
}
fn report(link: &Value, orders: Value) -> Value {
    json!({"action":"issue.report","relation":link,"category":"schema","reproduce":"GET /login","expected":"int","actual":"string","impact":"integration","blocked":orders})
}
fn command(v: &Value, op: &str) -> Value {
    json!({"action":format!("issue.{op}"),"id":v["id"],"round":v["round"],"serial":v["serial"]})
}
fn list(s: &mut Store, p: &str) -> Value {
    user(s, p, json!({"action":"list"}))
}
fn child(scope: &str) -> Value {
    json!({"action":"create","owner":"2","scope":scope,"outcome":scope,"acceptance":"test passes"})
}
#[test]
fn directional_exports_are_live_projections_only() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    automatic(&mut s, "c");
    let link = grant(&mut s, "a", "b");
    grant(&mut s, "b", "a");
    grant(&mut s, "c", "a");
    let entry = json!({"kind":"contract","title":"Login","content":"int","basis":"private","source":"secret","modules":["login"],"applies_to":"v1"});
    let doc = write(
        &mut s,
        "b",
        json!({"action":"knowledge.seed","entry":entry}),
    );
    let id = &doc["id"];
    let mut publish = json!({"action":"relation.publish","relation":link,"id":id,"revision":1,"fields":["source"]});
    assert_eq!(deny(&mut s, "b", publish.clone()), "private_field");
    publish["fields"] = json!(["title", "content"]);
    write(&mut s, "b", publish);
    let get = json!({"action":"knowledge.get","relation":link,"id":id});
    let public = user(&mut s, "a", get.clone());
    assert_eq!(public["items"][0]["entry"]["content"], "int");
    assert!(!public.to_string().contains("secret"));
    assert_eq!(deny(&mut s, "c", get.clone()), "relation_not_authorized");
    write(
        &mut s,
        "b",
        json!({"action":"knowledge.seed","id":id,"base":1,"entry":entry}),
    );
    assert_eq!(user(&mut s, "a", get.clone())["items"], json!([]));
    write(&mut s, "a", json!({"action":"relation.revoke","id":link}));
    assert_eq!(deny(&mut s, "a", get), "relation_not_authorized");
}
#[test]
fn two_rounds_verify_actual_release_before_unlocking_and_survive_restart() {
    release_workflow(false);
}

#[test]
fn revocation_prevents_pending_verification_from_reusing_release() {
    release_workflow(true);
}

fn release_workflow(revoke: bool) {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    seat(&mut s, "b", "4");
    write(&mut s, "b", json!({"action":"leader","agent":"4"}));
    let link = grant(&mut s, "a", "b");
    write(&mut s, "a", goal());
    let start = next(&mut s, "1");
    let mut publish = child("release");
    publish["approval"] = json!(true);
    end(
        &mut s,
        &start,
        json!({"action":"wait","note":"go","actions":[child("login"),publish,child("docs")]}),
    );
    let a = next(&mut s, "2");
    end(
        &mut s,
        &a,
        json!({"action":"wait","note":"string instead of int"}),
    );
    let leader = next(&mut s, "1");
    let mut r = report(
        &link,
        json!([a["order_id"], leader["board"]["orders"][2]["id"]]),
    );
    r["consume_wait"] = a["order_id"].clone();
    end(
        &mut s,
        &leader,
        json!({"action":"wait","note":"provider","actions":[r]}),
    );
    assert_eq!(
        deny(
            &mut s,
            "a",
            json!({"action":"answer","id":a["order_id"],"note":"bypass"})
        ),
        "issue_locked"
    );
    let docs = next(&mut s, "2");
    assert_eq!(docs["order"]["scope"], "docs");
    end(&mut s, &docs, json!({"action":"submit","evidence":"done"}));
    let lead = next(&mut s, "1");
    end(
        &mut s,
        &lead,
        json!({"action":"wait","note":"blocked","actions":[{"action":"accept","id":docs["order_id"],"note":"ok"}]}),
    );
    let mut stale = Value::Null;
    for round in 1..=2 {
        let issue = list(&mut s, "b")["issues"][0].clone();
        assert_eq!(issue["round"], round);
        let bound = write(&mut s, "b", command(&issue, "authorize"));
        let job = next(&mut s, "4");
        assert_eq!(job["order_id"], bound["repair"]);
        end(
            &mut s,
            &job,
            json!({"action":"submit","evidence":"provider tests passed"}),
        );
        let mut deliver = command(&bound, "deliver");
        deliver["release"] = json!(format!("v1.{round}"));
        deliver["digest"] = json!(format!("artifact-{round}"));
        deliver["tests"] = json!("passed");
        assert_eq!(deny(&mut s, "b", deliver.clone()), "repair_not_accepted");
        write(
            &mut s,
            "b",
            json!({"action":"accept","id":job["order_id"],"note":"verified"}),
        );
        let pending = write(&mut s, "b", deliver.clone());
        let mut verify = command(&pending, "verify");
        verify["environment"] = json!("test");
        verify["release"] = json!("v1.0");
        verify["digest"] = deliver["digest"].clone();
        assert_eq!(deny(&mut s, "a", verify.clone()), "wrong_release");
        assert_eq!(list(&mut s, "a")["orders"][1]["state"], "WAITING");
        verify["release"] = deliver["release"].clone();
        verify["order"] = json!("check");
        let mut check = child("regression");
        check["ref"] = json!("check");
        let lead = next(&mut s, "1");
        end(
            &mut s,
            &lead,
            json!({"action":"wait","note":"test","actions":[check,verify]}),
        );
        if revoke {
            let before = availability::people(&mut s);
            let prior = availability::person(&before, "2");
            assert_eq!(prior["queued"], 1);
            write(&mut s, "a", json!({"action":"relation.revoke","id":link}));
            assert!(internal(&mut s, W::Next).is_null());
            let board = list(&mut s, "a");
            assert_eq!(
                board["orders"][4]["blockers"],
                json!(["verification_requires_coordination"])
            );
            let screen = availability::people(&mut s);
            assert_eq!(availability::person(&screen, "2")["queued"], 0);
            assert_eq!(
                availability::person(&screen, "2")["blocked"],
                prior["blocked"].as_u64().unwrap() + 1
            );
            assert!(!board.to_string().contains("artifact-1"));
            return;
        }
        let test = next(&mut s, "2");
        assert_eq!(test["order"]["verifying"]["round"], round);
        end(
            &mut s,
            &test,
            json!({"action":"submit","evidence":"replayed","observed":{"version":deliver["release"],"digest":deliver["digest"],"passed":round==2}}),
        );
        let lead = next(&mut s, "1");
        let mut verdict = command(
            &lead["knowledge"]["issues"][0],
            if round == 1 { "reopen" } else { "resolve" },
        );
        verdict["note"] = json!("checked");
        if round == 1 {
            stale = verdict.clone();
        } else {
            assert_eq!(deny(&mut s, "a", stale.clone()), "stale_issue");
        }
        end(
            &mut s,
            &lead,
            json!({"action":"wait","note":"reviewed","actions":[{"action":"accept","id":test["order_id"],"note":"replayed"},verdict]}),
        );
        drop(s);
        s = f.open();
        if round == 1 {
            assert!(internal(&mut s, W::Next).is_null());
        }
    }
    let board = list(&mut s, "a");
    assert_eq!(board["issues"][0]["state"], "RESOLVED");
    let audit = user(
        &mut s,
        "a",
        json!({"action":"issue.history","id":board["issues"][0]["id"]}),
    );
    assert!(audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["issue"]["state"] == "REOPENED"));
    assert!(!audit.to_string().contains("implementers"));
    assert_eq!(board["orders"][2]["blockers"], json!(["approval"]));
    assert_eq!(next(&mut s, "2")["order_id"], a["order_id"]);
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn cycle_rejection_preserves_existing_locks_and_revocation_requires_human() {
    let (_f, mut s) = setup();
    for p in ["b", "c"] {
        automatic(&mut s, p);
    }
    let mut roots = vec![];
    let mut children = vec![];
    for p in ["a", "b", "c"] {
        let root = write(&mut s, p, goal());
        roots.push(root["id"].clone());
        let job = next(&mut s, "1");
        let mut task = child("login");
        task["hold"] = json!(true);
        end(
            &mut s,
            &job,
            json!({"action":"wait","note":"setup","actions":[task]}),
        );
        children.push(list(&mut s, p)["orders"][1]["id"].clone());
    }
    for (i, (a, b)) in [("a", "b"), ("b", "c"), ("c", "a")].into_iter().enumerate() {
        let link = grant(&mut s, a, b);
        let v = write(&mut s, a, report(&link, json!([children[i]])));
        let err=_f.db().execute("UPDATE work_boards SET body=json_remove(body,'$.orders[1].issues') WHERE project=?",[a]).unwrap_err();
        assert!(err.to_string().contains("unresolved_issue_lock"));
        let mut bind = command(&v, "bind");
        bind["goal"] = roots[(i + 1) % 3].clone();
        let bound = write(&mut s, b, bind);
        assert_eq!(bound["state"], if i == 2 { "DISPUTED" } else { "FIXING" });
        if i == 2 {
            assert_eq!(bound["reason"], "circular_wait");
            assert!(bound["repair"].is_null());
            let v2 = write(&mut s, a, report(&link, json!([children[i]])));
            write(&mut s, a, json!({"action":"relation.revoke","id":link}));
            assert_eq!(list(&mut s, a)["issues"][0]["state"], "MANUAL");
            let mut risk = command(&v2, "risk");
            risk["note"] = json!("independent workaround");
            write(&mut s, a, risk);
            write(&mut s, a, json!({"action":"release","id":children[i]}));
            assert_eq!(
                list(&mut s, a)["orders"][1]["blockers"],
                json!([format!("issue:{}", v["id"].as_str().unwrap())])
            );
        }
    }
}

#[test]
fn manager_watch_binds_repair_to_pending_issue_grant_term_and_service_version() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let issue = write(&mut s, "a", report(&link, json!([])));
    s.execute_control(ControlCommand::SpawnAgent {
        id: "9".into(),
        name: "manager".into(),
        token_hash: sha256_hex("9"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    let term = internal(
        &mut s,
        direct(
            json!({"action":"appoint","agent":"9","projects":["a","b"],"epoch":0,
        "watch":true,"level":3,"expires_ms":4102444800000_i64,
        "delegation":{"provider":"b","relation":link,"category":"schema"}}),
        ),
    );
    let view = internal(&mut s, direct(json!({"action":"coordination.list"})));
    let project = view["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["project"] == "b")
        .unwrap();
    let req = json!({"action":"advise","request_id":"watch","project":"b","pending":project["pending"],
        "expected_instance":project["instance"],"expected_epoch":term["epoch"]});
    let check = |gen: Value| W::Director {
        request: req.clone(),
        generated: Some(gen),
        device: None,
    };
    assert!(s
        .execute_control(ControlCommand::Work(direct(req.clone())))
        .is_err());
    let mut prepared = internal(&mut s, check(json!({"issue_watch":true})));
    let candidate = &prepared["context"]["issues"][0];
    assert_eq!(candidate["id"], issue["id"]);
    assert_eq!(candidate.as_object().unwrap().len(), 5);
    let version: i64 = f
        .db()
        .query_row(
            "SELECT version FROM secretary_service WHERE slot=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    prepared["reply"] =
        json!({"choice":"repair","summary":"repair","operation":command(&issue,"authorize")});
    prepared["manager_version"] = json!(version + 1);
    assert!(s
        .execute_control(ControlCommand::Work(check(prepared.clone())))
        .is_err());
    prepared["manager_version"] = json!(version);
    let mut forged = prepared.clone();
    forged["reply"]["operation"]["serial"] = json!(-1);
    assert!(s
        .execute_control(ControlCommand::Work(check(forged)))
        .is_err());
    assert_eq!(list(&mut s, "b")["orders"], json!([]));
    let result = internal(&mut s, check(prepared.clone()));
    assert_eq!(result["status"], "delegated");
    assert_eq!(internal(&mut s, check(prepared))["seq"], result["seq"]);
    assert_eq!(list(&mut s, "b")["orders"].as_array().unwrap().len(), 1);
    internal(
        &mut s,
        direct(json!({"action":"dismiss","epoch":term["epoch"]})),
    );
    assert!(s
        .execute_control(ControlCommand::Work(check(json!({"issue_watch":true}))))
        .is_err());
}

#[test]
fn delegated_repair_checks_each_issue_and_stops_after_revocation() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let v = write(&mut s, "a", report(&link, json!([])));
    let auth = command(&v, "authorize");
    s.execute_control(ControlCommand::SpawnAgent {
        id: "9".into(),
        name: "manager".into(),
        token_hash: sha256_hex("9"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    let mut appointment = json!({"action":"appoint","agent":"9","projects":["b"],"epoch":0,"level":3,"expires_ms":4102444800000_i64,"delegation":{"provider":"b","relation":link,"category":"schema","quota":1}});
    assert!(s
        .execute_control(ControlCommand::Work(direct(appointment.clone())))
        .is_err());
    appointment["projects"] = json!(["a", "b"]);
    assert!(s
        .execute_control(ControlCommand::Work(direct(appointment.clone())))
        .is_err());
    appointment["delegation"]
        .as_object_mut()
        .unwrap()
        .remove("quota");
    let mut outside = appointment.clone();
    outside["projects"] = json!(["b"]);
    assert!(s
        .execute_control(ControlCommand::Work(direct(outside)))
        .is_err());
    internal(&mut s, direct(appointment));
    let mut advise = json!({"action":"advise","request_id":"fix","project":"b","text":"review"});
    let cmd = proposal(&mut s, &advise, auth);
    let result = internal(&mut s, cmd.clone());
    assert_eq!(result["status"], "delegated");
    assert_eq!(internal(&mut s, cmd)["seq"], result["seq"]);
    assert_eq!(list(&mut s, "b")["orders"][0]["issuer"], "manager:9");
    let v = write(&mut s, "a", report(&link, json!([])));
    advise["request_id"] = json!("fix2");
    let cmd = proposal(&mut s, &advise, command(&v, "authorize"));
    let second = internal(&mut s, cmd.clone());
    assert_eq!(second["status"], "delegated");
    assert_ne!(result["seq"], second["seq"]);
    assert_eq!(internal(&mut s, cmd)["seq"], second["seq"]);
    let v = write(&mut s, "a", report(&link, json!([])));
    advise["request_id"] = json!("fix3");
    let cmd = proposal(&mut s, &advise, command(&v, "authorize"));
    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
    assert!(s.execute_control(ControlCommand::Work(cmd)).is_err());
    assert_eq!(list(&mut s, "b")["orders"].as_array().unwrap().len(), 2);
}

#[test]
fn delivery_approval_is_independent_and_invalidates_only_affected_paths() {
    let (_f, mut s) = setup();
    let v1 = write(
        &mut s,
        "a",
        json!({"action":"knowledge.seed","entry":payment()}),
    );
    let mut other = payment();
    other["paths"] = json!(["src/other.rs"]);
    write(
        &mut s,
        "a",
        json!({"action":"knowledge.seed","entry":other}),
    );
    write(&mut s, "a", goal());
    let lead = next(&mut s, "1");
    end(
        &mut s,
        &lead,
        json!({"action":"wait","note":"work","actions":[child("payments")]}),
    );
    let member = next(&mut s, "2");
    end(
        &mut s,
        &member,
        json!({"action":"submit","evidence":"passed","commit":"a".repeat(40),"_changed_paths":["src/pay.rs"],
        "knowledge":[{"id":v1["id"],"base":1,"entry":payment()}]}),
    );
    let approve =
        json!({"action":"knowledge.approve","id":v1["id"],"revision":2,"note":"confirmed"});
    assert_eq!(
        deny(&mut s, "a", approve.clone()),
        "unaccepted_knowledge_evidence"
    );
    let review = next(&mut s, "1");
    end(
        &mut s,
        &review,
        json!({"action":"submit","actions":[{"action":"accept","id":member["order_id"],"note":"ok"}],"evidence":"accepted"}),
    );
    let get = json!({"action":"knowledge.get","id":v1["id"]});
    assert_eq!(user(&mut s, "a", get.clone())["items"], json!([]));
    assert_eq!(
        user(&mut s, "a", json!({"action":"knowledge.search"}))["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let history = json!({"action":"knowledge.history","id":v1["id"]});
    let revisions = user(&mut s, "a", history.clone());
    assert_eq!(revisions["items"][0]["state"], "PENDING");
    assert_eq!(revisions["items"][1]["state"], "NEEDS_REVIEW");
    write(&mut s, "a", approve.clone());
    assert_eq!(deny(&mut s, "a", approve), "invalid_knowledge_review");
    assert_eq!(user(&mut s, "a", get)["items"][0]["revision"], 2);
    assert_eq!(
        user(&mut s, "a", history)["items"][1]["state"],
        "SUPERSEDED"
    );
}

#[test]
fn invalid_run_batch_cannot_partially_publish_or_self_review() {
    let (_f, mut s) = setup();
    let goal = write(&mut s, "a", goal());
    let job = next(&mut s, "1");
    let fail = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"hold","knowledge":[{"entry":payment()},{"entry":{}}]}),
    );
    assert_eq!(fail["state"], "FAILED");
    let pending = json!({"action":"knowledge.search","state":"PENDING"});
    assert_eq!(user(&mut s, "a", pending.clone())["items"], json!([]));
    write(&mut s, "a", json!({"action":"retry","id":goal["id"]}));
    let job = next(&mut s, "1");
    end(
        &mut s,
        &job,
        json!({"action":"wait","note":"hold","knowledge":[{"entry":payment()}]}),
    );
    let doc = user(&mut s, "a", pending.clone())["items"][0].clone();
    write(
        &mut s,
        "a",
        json!({"action":"answer","id":goal["id"],"note":"review"}),
    );
    let job = next(&mut s, "1");
    let fail = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"hold","actions":[{"action":"knowledge.approve","id":doc["id"],"revision":1,"note":"mine"}]}),
    );
    assert_eq!(fail["error"], "invalid_knowledge_review");
    assert_eq!(user(&mut s, "a", pending)["items"][0], doc);
}

#[test]
fn legacy_instance_backfill_is_stable_and_old_devices_cannot_reconnect() {
    let (f, mut s) = setup();
    let token = internal(
        &mut s,
        direct(json!({"action":"pair","project":"a","label":"desk"})),
    )["token"]
        .clone();
    drop(s);
    let db = f.db();
    db.execute("DELETE FROM project_instances WHERE project='a'", [])
        .unwrap();
    let mut s = f.open();
    let id = list(&mut s, "a")["instance"].clone();
    drop(s);
    let mut s = f.open();
    assert_eq!(list(&mut s, "a")["instance"], id);
    s.execute_control(ControlCommand::DeleteProject {
        project_name: "a".into(),
        force: true,
    })
    .unwrap();
    automatic(&mut s, "a");
    assert_ne!(list(&mut s, "a")["instance"], id);
    assert!(s
        .execute_control(ControlCommand::Work(W::Director {
            device: Some(sha256_hex(token.as_str().unwrap())),
            request: json!({"action":"inbox","project":"a"}),
            generated: None
        }))
        .is_err());
}

#[test]
fn index_outage_never_loses_delivery_or_requires_rerunning_a_host() {
    let (f, mut s) = setup();
    write(&mut s, "a", goal());
    let job = next(&mut s, "1");
    f.db().execute("DROP TABLE project_index", []).unwrap();
    end(
        &mut s,
        &job,
        json!({"action":"wait","note":"test","knowledge":[{"entry":payment()}]}),
    );
    let q = json!({"action":"knowledge.search","query":"支付回调","state":"PENDING"});
    let items = user(&mut s, "a", q.clone())["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    drop(s);
    let mut s = f.open();
    assert_eq!(user(&mut s, "a", q)["items"], items);
    assert_eq!(
        f.db()
            .query_row(
                "SELECT count(*) FROM project_index WHERE project_index MATCH '支付回调'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn project_device_cannot_confirm_cross_project_proposal() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let issue = write(&mut s, "a", report(&link, json!([])));
    let token = internal(
        &mut s,
        direct(json!({"action":"pair","project":"b","label":"desk"})),
    );
    let ask = json!({"action":"ask","project":"b","request_id":"approve","text":"propose"});
    let cmd = proposal(&mut s, &ask, command(&issue, "authorize"));
    let v = internal(&mut s, cmd);
    let decision = json!({"action":"decide","approve":true,"seq":v["seq"],"project":"b"});
    let cmd = W::Director {
        request: decision.clone(),
        generated: None,
        device: Some(sha256_hex(token["token"].as_str().unwrap())),
    };
    assert_eq!(
        s.execute_control(ControlCommand::Work(cmd))
            .unwrap_err()
            .code(),
        "device_not_authorized"
    );
    assert!(list(&mut s, "b")["orders"].as_array().unwrap().is_empty());
    let result = internal(&mut s, direct(decision.clone()));
    assert_eq!(result["status"], "approved");
    assert_eq!(internal(&mut s, direct(decision)), result);
    assert_eq!(list(&mut s, "b")["orders"].as_array().unwrap().len(), 1);
}

#[test]
fn snapshot_composition_requires_provenance_and_releases_the_scheduler() {
    let f = Fixture::new();
    let db = f.db();
    db.execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    let baseline = snapshot_project(&f, &mut s, "a");
    let a = write(&mut s, "a", goal())["id"].clone();
    let b = write(&mut s, "a", goal())["id"].clone();
    let mut combined = goal();
    combined["depends_on"] = json!([a, b]);
    write(&mut s, "a", combined);
    let separate = write(&mut s, "a", goal())["id"].clone();
    // An available project snapshot on the board cannot stand in for two
    // different deliveries without their Runs or migration proofs.
    db.execute(
        "UPDATE work_boards SET body=json_set(body,
       '$.orders[0].state','ACCEPTED','$.orders[0].snapshot_id',?1,
       '$.orders[1].state','ACCEPTED','$.orders[1].snapshot_id',?1)
       WHERE project='a'",
        [baseline],
    )
    .unwrap();
    assert_eq!(
        internal(&mut s, W::Next)["blocked"],
        "unproved_integration_source"
    );
    assert_eq!(internal(&mut s, W::Next)["order_id"], separate);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshot_pins WHERE kind='composition'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshot_compositions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

// Use the same daemon and filesystem fixtures as the Run and composition tests.
// Both approvals and restarts go through the public control plane.
mod promotion {
    use rusqlite::Connection;
    use serde_json::{json, Value};
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    include!("../fixtures/daemon.rs");
    include!("../fixtures/snapshot_project.rs");

    include!("../fixtures/verified.rs");

    #[test]
    fn refreshed_verifier_review_survives_preview_confirmation_and_promotion() {
        let p = TestProject::new();
        // Only the test controller can return the verifier's first delivery.
        // Wait until the running Leader has inspected it before doing so.
        let script = VERIFY.replace(
            r#"            return dict(action="submit",actions=actions,integration_id=g["id"],evidence="peer reviewed",
                project_handoff=dict(progress="tested",remaining="approve",verify="combined suite"))"#,
            r#"            import time
            def inspect():
                return call("project_candidate",action="evidence",order_id=test["id"])["review_ref"]
            first=inspect()
            deadline=time.monotonic()+35
            while not Path(__file__).with_name("redelivered").exists():
                assert time.monotonic()<deadline
                time.sleep(.05)
            assert actions[0]["id"]==test["id"]
            submit=dict(action="submit",actions=actions,integration_id=g["id"],evidence="peer reviewed")
            def preview():
                return call("project_work",action="preview",result=submit)
            prior=preview()
            assert prior["error"]=="stale_child_review",prior
            actions[0]["review_ref"]=first
            prior=preview()
            assert prior["error"]=="stale_child_review",prior
            actions[0]["review_ref"]=inspect()
            assert first!=actions[0]["review_ref"]
            ticket=preview()
            assert ticket.get("status")=="preflight",ticket
            result=call("project_work",action="confirm",result=submit,review_id=ticket["review_id"],request_id="new-check")
            assert result["status"]=="accepted",result
            return dict(action="wait",note="ignored legacy reply")"#,
        );
        p.assignment(&script);
        let _daemon = p.start();
        p.setup("a");
        p.join("63");
        p.write(json!({"action":"automatic","on":true}));
        let db = p.db();
        let before = p.until(|_| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_log WHERE actor='inspection')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
        });
        let check = &before["orders"][2];
        assert_eq!(check["state"], "SUBMITTED");
        p.write(json!({"action":"rework","id":check["id"],"note":"repeat on the same input"}));
        let second = submitted(&p, 2);
        let latest = &second["orders"][2]["delivery_run"];
        assert_ne!(*latest, check["delivery_run"]);
        assert_eq!(second["orders"][0]["run"], before["orders"][0]["run"]);
        fs::write(p.ws.root.join("stub-bin/redelivered"), "").unwrap();
        let ready = submitted(&p, 0);
        assert_eq!(ready["orders"][2]["state"], "ACCEPTED");
        assert_eq!(
            ready["orders"][0]["delivery_run"],
            before["orders"][0]["run"]
        );
        let request = approve(&ready, 0);
        assert_eq!(request["verification_run"], *latest);
        let receipt = p.work(request.clone());
        assert_eq!(receipt["verification"]["run"], *latest);
        assert_eq!(p.work(request), receipt);
    }

    #[test]
    fn v15_submitted_integration_survives_post_work_reopen_and_close() {
        let p = TestProject::new();
        // Stop new claims at the final review so the test controller can
        // reopen the meeting without an outstanding participant Run.
        let script = VERIFY.replace(
            r#"            return dict(action="submit",actions=actions,integration_id=g["id"],"#,
            r#"            import time
            marker=Path(__file__).with_name("in-review")
            marker.touch()
            deadline=time.monotonic()+15
            while marker.exists():
                assert time.monotonic()<deadline
                time.sleep(.05)
            return dict(action="submit",actions=actions,integration_id=g["id"],
                meeting=dict(topic="t",question="q",options=["a","b"],impact="i"),"#,
        );
        p.assignment(&script);
        let _daemon = p.start();
        p.setup("a");
        p.join("63");
        let id = p.board()["orders"][0]["id"].clone();
        p.write(json!({"action":"revise","id":id,"outcome":"a","acceptance":"verified","meeting_when":"after_work"}));
        p.write(json!({"action":"automatic","on":true}));
        let marker = p.ws.root.join("stub-bin/in-review");
        p.until(|_| marker.exists());
        p.write(json!({"action":"automatic","on":false}));
        fs::remove_file(marker).unwrap();
        let start = submitted(&p, 0);
        let order = &start["orders"][0];
        let proof = &order["integration"]["verification"];
        assert!(order["delivery_run"].is_string());
        assert_eq!(order["handover"]["progress"], "tested");
        assert_eq!(proof["passed"], true);
        assert_eq!(order["integration"]["submission_version"], order["version"]);
        reject(&p, &approve(&start, 0));
        let old = p.work(
            json!({"action":"meeting.get","expected_instance":start["instance"],
            "meeting_id":order["meeting_waits"][0]}),
        );
        let opened = p.work(json!({"action":"meeting.reopen","expected_instance":start["instance"],
            "meeting_id":old["meeting_id"],"meeting_revision":old["revision"],"request_id":"reopen"}));
        assert_ne!(opened["meeting_id"], old["meeting_id"]);
        let middle = p.board();
        let held = &middle["orders"][0];
        assert_eq!(held["integration"]["submission_version"], held["version"]);
        assert_eq!(held["meeting_waits"], json!([opened["meeting_id"]]));
        let closed = p.work(json!({"action":"meeting.takeover","expected_instance":start["instance"],
            "meeting_id":opened["meeting_id"],"meeting_revision":opened["revision"],"request_id":"close",
            "basis":"b","conclusion":"c","conditions":"d"}));
        assert_eq!(closed["phase"], "CLOSED");
        p.write(json!({"action":"automatic","on":true}));
        let ready = p.board();
        let final_order = &ready["orders"][0];
        assert_eq!(
            final_order["integration"]["submission_version"],
            final_order["version"]
        );
        assert_eq!(final_order["integration"]["verification"], *proof);
        let receipt = p.work(approve(&ready, 0));
        assert_eq!(receipt["delivery_run"], order["delivery_run"]);
        assert_eq!(receipt["verification"], *proof);
        assert_eq!(receipt["revision"], 2);
    }

    #[test]
    fn status_guides_snapshot_goals_to_integration_review() {
        let p = TestProject::new();
        p.assignment(VERIFY);
        let _daemon = p.start();
        p.setup("a");
        p.join("63");
        p.write(json!({"action":"automatic","on":true}));
        let board = submitted(&p, 0);
        let goal = &board["orders"][0];
        assert_eq!(goal["integration"]["kind"], "goal");
        let id = goal["id"].as_str().unwrap();
        let cli = |lang: &str, args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_mpa"))
                .env_clear()
                .env("PATH", &p.path)
                .env("HOME", p.ws.root.join("home"))
                .env("AGENT_CHANNEL_STATE_DIR", p.ws.state_dir())
                .args(["--lang", lang, "-p", "snap"])
                .args(args)
                .output()
                .unwrap()
        };
        let rejected = cli("en", &["accept", id, "checked"]);
        assert!(!rejected.status.success());
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains("integration_verification_required"),
            "{rejected:?}"
        );
        for (lang, section) in [("en", "Tasks and evidence"), ("zh", "工单和证据")] {
            let out = cli(lang, &["status"]);
            assert!(out.status.success(), "{out:?}");
            let status = String::from_utf8(out.stdout).unwrap();
            assert!(!status.contains(&format!("accept {id}")), "{status}");
            assert!(status.contains(section), "{status}");
            assert!(
                status.contains(&format!("mpa -p snap rework {id}")),
                "{status}"
            );
        }
    }

    #[test]
    fn parallel_versions_retest_on_new_head_and_restore_with_a_new_receipt() {
        let p = TestProject::new();
        p.assignment(VERIFY);
        let mut daemon = p.start();
        p.setup("a");
        p.join("63");
        p.write(json!({"action":"create","outcome":"b","scope":"second","write_paths":["src"],"acceptance":"verified"}));
        p.write(json!({"action":"automatic","on":true}));
        submitted(&p, 0);
        submitted(&p, 1);
        p.write(json!({"action":"automatic","on":false}));
        let mut entry = super::payment();
        entry["paths"] = json!(["src"]);
        let doc = p.write(json!({"action":"knowledge.seed","entry":entry}));
        let board = p.board();
        let a = approve(&board, 0);
        let mut stale = approve(&board, 1);
        let db = p.db();
        db.execute_batch(
            "CREATE TRIGGER stop_version BEFORE INSERT ON snapshot_versions WHEN new.revision=2
            BEGIN SELECT RAISE(ABORT,'injected failure'); END;",
        )
        .unwrap();
        reject(&p, &a);
        assert_eq!(p.board(), board);
        db.execute("DROP TRIGGER stop_version", []).unwrap();
        drop(db);
        let first = std::thread::scope(|scope| {
            let one = scope.spawn(|| p.work(a.clone()));
            let two = p.work(a.clone());
            assert_eq!(one.join().unwrap(), two);
            two
        });
        assert_eq!(first["revision"], 2);
        assert_eq!(first["snapshot_id"], a["snapshot_id"]);
        assert_eq!(first["verification"]["evidence"], "tested a");
        assert_eq!(first["changed_paths"], json!(["src/a"]));
        assert_eq!(
            board["orders"][0]["handover"]["integration"]["snapshot_id"],
            a["snapshot_id"]
        );
        assert_eq!(
            p.work(json!({"action":"knowledge.get","id":doc["id"],"state":"NEEDS_REVIEW"}))
                ["items"][0]["state"],
            "NEEDS_REVIEW"
        );
        assert_eq!(p.board()["orders"][1]["state"], "READY");
        daemon.stop();
        let _daemon = p.start();
        assert_eq!(p.work(a.clone()), first);
        stale["version"] = p.board()["version"].clone();
        reject(&p, &stale);
        p.write(json!({"action":"automatic","on":true}));
        let fresh = submitted(&p, 1);
        let b = approve(&fresh, 1);
        assert_ne!(b["verification_run"], stale["verification_run"]);
        assert_ne!(b["snapshot_id"], stale["snapshot_id"]);
        let mut replay = b.clone();
        replay["verification_run"] = stale["verification_run"].clone();
        reject(&p, &replay);
        let second = p.work(b);
        assert_eq!(second["revision"], 3);
        assert_eq!(second["verification"]["evidence"], "tested a,b");
        assert_eq!(second["changed_paths"], json!(["src/b"]));
        let restore = json!({"action":"version.restore","revision":3,"target_revision":2,"snapshot_id":first["snapshot_id"],
              "version":second["version"],"expected_instance":board["instance"],"note":"return to approved v2","request_id":"rollback"});
        let back = p.work(restore.clone());
        assert_eq!(back["revision"], 4);
        assert_eq!(back["snapshot_id"], first["snapshot_id"]);
        assert_eq!(back["changed_paths"], json!(["src/b"]));
        assert_eq!(p.work(restore), back);
        assert_eq!(p.work(json!({"action":"version.get","revision":3})), second);
        assert_eq!(
            p.work(json!({"action":"version.list"}))["items"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        assert_eq!(p.board()["project_version"]["revision"], 4);
        assert!(!p.source.join("src/a").exists());
    }

    #[test]
    fn overlapping_goals_resolve_against_the_promoted_revision_before_retesting() {
        let p = TestProject::new();
        p.assignment(
            &VERIFY
                .replace("\"src/\"+key", "\"src/data\"")
                .replace("Path(\"src\",job[\"scope\"])", "Path(\"src/data\")"),
        );
        let _daemon = p.start();
        p.setup("left");
        p.join("63");
        p.write(json!({"action":"create","outcome":"right","scope":"second","write_paths":["src"],"acceptance":"verified"}));
        p.write(json!({"action":"automatic","on":true}));
        submitted(&p, 0);
        submitted(&p, 1);
        let b = p.board();
        let earlier = approve(&b, 1);
        p.work(approve(&b, 0));
        let fresh = submitted(&p, 1);
        let new = approve(&fresh, 1);
        let g = p.work(json!({"action":"integration.get","id":new["integration_id"]}));
        assert_eq!(g["resolutions"].as_array().unwrap().len(), 1);
        assert_ne!(earlier["verification_run"], new["verification_run"]);
        let receipt = p.work(new);
        assert_eq!(receipt["verification"]["evidence"], "tested resolution");
        assert_eq!(receipt["revision"], 3);
    }

    #[test]
    fn approval_fails_closed_without_the_leaders_record_of_the_verified_run() {
        let p = TestProject::new();
        p.assignment(VERIFY);
        let _daemon = p.start();
        p.setup("a");
        p.join("63");
        p.write(json!({"action":"automatic","on":true}));
        let b = submitted(&p, 0);
        let run = b["orders"][0]["delivery_run"].as_str().unwrap();
        p.db()
            .execute(
                "UPDATE snapshot_runs SET claim=json_remove(claim,'$.reviews') WHERE run=?",
                [run],
            )
            .unwrap();
        reject(&p, &approve(&b, 0));
        assert_eq!(p.board()["project_version"]["revision"], 1);
    }

    #[test]
    fn snapshot_repair_receipt_requires_the_promoted_order_and_digest() {
        let p = TestProject::new();
        p.assignment(VERIFY);
        let _daemon = p.start();
        p.setup("a");
        p.join("63");
        let mut import = json!({"action":"preview_import","project":"caller","location":p.ws.repo_dir("caller")});
        let digest = p.cli(MPA_PROJECT_BIN, &["snapshots", &import.to_string()])["digest"].clone();
        import["action"] = json!("import");
        import["request_id"] = json!("import-caller");
        import["digest"] = digest;
        p.cli(MPA_PROJECT_BIN, &["snapshots", &import.to_string()]);
        let caller = |mut request: Value| {
            let version = p.cli(
                MPA_PROJECT_BIN,
                &["work", "--name", "caller", r#"{"action":"list"}"#],
            )["version"]
                .clone();
            request["request_id"] = json!(format!("caller-{version}"));
            request["version"] = version;
            p.cli(
                MPA_PROJECT_BIN,
                &["work", "--name", "caller", &request.to_string()],
            )
        };
        let link = caller(
            json!({"action":"relation.grant","provider":"snap","module":"login","applies_to":"v1",
            "permissions":["report","receipt","contract"],"expires_ms":4102444800000_i64}),
        );
        let issue = caller(super::report(&link["id"], json!([])));
        let mut bind = super::command(&issue, "bind");
        bind["goal"] = p.board()["orders"][0]["id"].clone();
        let fixing = p.write(bind);
        p.write(json!({"action":"automatic","on":true}));
        let receipt = p.work(approve(&submitted(&p, 0), 0));
        let mut deliver = super::command(&fixing, "deliver");
        deliver["release"] = json!("v1.2");
        deliver["tests"] = json!("regression");
        deliver["snapshot_id"] = receipt["snapshot_id"].clone();
        deliver["revision"] = receipt["revision"].clone();
        deliver["version"] = receipt["version"].clone();
        deliver["request_id"] = json!("offer");
        deliver["digest"] = json!("wrong");
        reject(&p, &deliver);
        deliver["digest"] = receipt["root"].clone();
        let pending = p.work(deliver);
        assert_eq!(pending["state"], "AWAITING_VERSION");
        assert_eq!(pending["release"]["snapshot_id"], receipt["snapshot_id"]);
        assert_eq!(pending["release"]["revision"], 2);
        assert!(pending["release"]["verification"].is_null());
    }

    #[test]
    fn previously_submitted_unverified_composition_requires_a_new_check() {
        let p = TestProject::new();
        let script = VERIFY
            .replace(",verifier=\"63\",checks=\"combined suite\"", "")
            .replace(
                "test=next(o for o in children if o[\"id\"]==g[\"check_id\"])",
                "return dict(action='submit',integration_id=g['id'],evidence='not checked')",
            );
        p.assignment(&script);
        let _daemon = p.start();
        p.init("a");
        let board = submitted(&p, 0);
        let mut approval = approve(&board, 0);
        approval["verification_run"] = board["orders"][1]["delivery_run"].clone();
        reject(&p, &approval);
        reject(
            &p,
            &json!({"action":"accept","id":approval["id"],"version":board["version"],"request_id":"plain","note":"bypass"}),
        );
        assert_eq!(p.board()["project_version"]["revision"], 1);
    }

    #[test]
    fn failed_combined_test_cannot_be_accepted_or_promoted() {
        let p = TestProject::new();
        p.assignment(VERIFY);
        let _daemon = p.start();
        p.setup("bad");
        p.join("63");
        p.write(json!({"action":"automatic","on":true}));
        let b = p.until(|b| {
            b["orders"][0]["state"] == "FAILED"
                || b["orders"][2]["state"] == "SUBMITTED" && b["orders"][0]["state"] == "WAITING"
        });
        let check = &b["orders"][2];
        assert_eq!(check["integration_check"]["passed"], false, "{b}");
        assert_eq!(check["result"], "tested bad");
        reject(
            &p,
            &json!({"action":"accept","id":check["id"],"version":b["version"],"note":"override","request_id":"override"}),
        );
        reject(&p, &approve(&b, 0));
        assert_eq!(p.board()["project_version"]["revision"], 1);
        assert_eq!(
            p.work(json!({"action":"snapshot.run","run":check["delivery_run"]}))["claim"]["input"],
            b["orders"][0]["integration"]["snapshot_id"]
        );
    }

    #[test]
    fn leader_replacement_or_revision_invalidates_an_outstanding_approval() {
        for change in ["leader", "revise"] {
            let p = TestProject::new();
            p.assignment(VERIFY);
            let _daemon = p.start();
            p.setup("a");
            p.join("63");
            p.join("64");
            p.write(json!({"action":"automatic","on":true}));
            submitted(&p, 0);
            p.write(json!({"action":"automatic","on":false}));
            let mut r = approve(&p.board(), 0);
            let goal = r["id"].clone();
            p.write(json!({"action":change,"agent":"64","id":goal,"outcome":"different","acceptance":"again"}));
            let b = p.board();
            r["version"] = b["version"].clone();
            r["order_version"] = b["orders"][0]["version"].clone();
            reject(&p, &r);
            assert_eq!(b["orders"][0]["state"], "READY");
            assert_eq!(b["project_version"]["revision"], 1);
            assert_eq!(
                p.work(json!({"action":"integration.get","id":r["integration_id"]}))["state"],
                "stale"
            );
        }
    }
}

#[test]
fn delivery_rejects_unapproved_baselines_and_legacy_work() {
    let (f, mut s) = setup();
    let baseline = snapshot_project(&f, &mut s, "provider");
    let mut r = json!({"action":"delivery.create","method":"directory","destination":"/unused",
        "acceptance":"reviewed","revision":1,"snapshot_id":baseline});
    for (project, reason) in [
        ("provider", "unapproved_version"),
        ("a", "requires_snapshot_project"),
    ] {
        r["expected_instance"] = list(&mut s, project)["instance"].clone();
        assert_eq!(deny(&mut s, project, r.clone()), reason);
    }
}

#[test]
fn git_verifier_sees_the_bound_source_baseline_without_a_sibling_review() {
    let (f, mut s) = queued_git_verification();
    let job = next(&mut s, "3");
    let proof = &job["order"]["git_check"];
    let db = f.db();
    let base = "b".repeat(40);
    let record = |run: &Value, sha: &Value| {
        assert_eq!(
            db.execute(
                "UPDATE run_environments SET host=json_object('workspace_commit',?) WHERE run=?",
                params![sha.as_str(), run.as_str()]
            )
            .unwrap(),
            1
        );
    };
    record(&job["run"], &proof["commit"]);
    record(&proof["run"], &json!(base));
    let inspect = |s: &mut Store, order: Option<String>, opened: Option<Value>| {
        s.execute_control(ControlCommand::Work(W::InspectCandidate {
            run: job["run"].as_str().unwrap().into(),
            actor: "3".into(),
            direct: true,
            order,
            opened,
        }))
        .map(|r| r.value)
    };
    let view = inspect(&mut s, None, None).unwrap();
    assert_eq!(view["order"], job["order_id"]);
    assert_eq!(view["candidate"], proof["commit"]);
    assert_eq!(view["baseline"], base);
    assert_eq!(inspect(&mut s, None, Some(view.clone())).unwrap(), view);
    for key in ["review_ref", "observed_ms", "delivery", "evidence"] {
        assert!(view.get(key).is_none(), "{key}");
    }
    assert_eq!(
        inspect(&mut s, Some(proof["target"].as_str().unwrap().into()), None)
            .unwrap_err()
            .code(),
        "candidate_not_in_run"
    );
    record(&proof["run"], &Value::Null);
    assert_eq!(
        inspect(&mut s, None, None).unwrap_err().code(),
        "missing_delivery_proof"
    );
    record(&proof["run"], &json!("c".repeat(40)));
    assert_eq!(
        inspect(&mut s, None, Some(view)).unwrap_err().code(),
        "stale_child_review"
    );
    record(&job["run"], &json!("d".repeat(40)));
    assert_eq!(
        inspect(&mut s, None, None).unwrap_err().code(),
        "invalid_verification_source"
    );
    record(&job["run"], &proof["commit"]);
    db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.orders[1].version',99) WHERE project='a'",
        [],
    )
    .unwrap();
    assert_eq!(
        inspect(&mut s, None, None).unwrap_err().code(),
        "invalid_verification_source"
    );
}
