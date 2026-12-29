use super::*;

fn setup() -> (TestProject, DaemonGuard, Value, Value) {
    let mut p = TestProject::new();
    p.ws.root = p.ws.root.canonicalize().unwrap();
    p.source = p.source.canonicalize().unwrap();
    p.assignment(&VERIFY.replace("key=job[\"outcome\"]", "key='a'"));
    let daemon = p.start();
    for id in ["61", "62", "63"] {
        p.cli(
            MPA_AGENT_BIN,
            &["--json", "spawn", "--name", id, "--id", id],
        );
    }
    let preview = p.cli(
        MPA_PROJECT_BIN,
        &[
            "snapshots",
            &json!({"action":"preview_import","project":"snap","location":p.source}).to_string(),
        ],
    );
    let configure = json!({"action":"configure","version":0,"policy":{"roots":{"snap":p.source},
        "team":[{"agent":"61","harness":"codex"},{"agent":"62","harness":"codex"},{"agent":"63","harness":"codex"}],
        "snapshots":{"snap":{"digest":preview["digest"],"write_paths":["src"]}},
        "allow":["import","team","create"]}});
    p.cli(MPA_PROJECT_BIN, &["secretary", &configure.to_string()]);
    let receipt = p.cli(
        MPA_PROJECT_BIN,
        &[
            "secretary",
            &json!({"action":"send","request_id":"plan",
        "text":"接管这个项目，让团队补齐登录测试。通过后给我一个源码包，再向 develop 提一个 PR，先别合并。"})
            .to_string(),
        ],
    );
    assert_eq!(receipt["status"], "confirm", "{receipt}");
    let receipt=p.cli(MPA_PROJECT_BIN,&["secretary",&json!({"action":"confirm","operation_id":receipt["operation_id"],"version":receipt["version"],"approve":true}).to_string()]);
    assert_eq!(receipt["status"], "done", "{receipt}");
    // The confirmed assignment already has its own dispatch. A second
    // project-wide start races its first claim and can use a stale version.
    let b = submitted(&p, 0);
    assert_eq!(b["orders"][0]["id"], receipt["order_id"]);
    assert_eq!(b["orders"][0]["owner"], "61");
    assert_ne!(b["orders"][0]["planning"], true);
    assert_eq!(b["orders"][0]["write_paths"], json!(["src/a"]));
    p.write(json!({"action":"automatic","on":false}));
    let v = p.work(approve(&p.board(), 0));
    let initial = p.work(json!({"action":"version.get","revision":1}));
    let plan = json!({"action":"delivery.plan","expected_instance":v["uid"],"version":p.board()["version"],
        "request_id":"destinations","order_id":receipt["order_id"],"revision":v["revision"],"snapshot_id":v["snapshot_id"],
        "targets":[{"method":"archive","destination":p.ws.root.join("private-name.tar")},
            {"method":"github","destination":{"repository":"private-owner/project","base_ref":"refs/heads/develop",
                "target_ref":"refs/heads/delivery/login","pull_request":{"title":"Login tests"}},
              "baseline":{"revision":1,"snapshot_id":initial["snapshot_id"],"commit":"a".repeat(40)}}]});
    (p, daemon, plan, receipt)
}

const PROPOSE: &str = r#"    plan=job["delivery_plan"]
    assert info["is_leader"] and not snap["write_paths"]
    assert plan["snapshot_id"]==snap["input"] and plan["revision"]==2
    assert Path("src/a").read_text()=="a"
    assert "private-owner" not in str(info) and "private-name" not in str(info)
    assert [d["method"] for d in plan["requests"]]==["archive","github"]
    assert not plan["requests"][1]["merge"]
    return dict(action="submit",evidence="ready for separate approvals",actions=[dict(action="delivery.propose")])"#;

#[test]
fn delivery_plan_pins_the_promoted_goal_and_leader_proposes_once() {
    let (p, mut daemon, plan, _) = setup();
    let goal = p.work(plan.clone());
    let id = &goal["id"];
    assert!(id.is_string());
    assert_eq!(p.work(plan.clone()), goal);
    let mut duplicate = plan.clone();
    duplicate["version"] = p.board()["version"].clone();
    duplicate["request_id"] = json!("duplicate");
    reject(&p, &duplicate);
    assert_eq!(p.board()["deliveries"], json!([]));
    let b = p.board();
    assert_eq!(
        b["orders"][3]["delivery_plan"]["order_id"],
        plan["order_id"]
    );
    assert!(!b.to_string().contains("private-owner"));
    p.write(json!({"action":"version.restore","target_revision":1,"revision":2,
        "snapshot_id":plan["targets"][1]["baseline"]["snapshot_id"],"expected_instance":plan["expected_instance"],"note":"older"}));
    p.write(json!({"action":"leader","agent":"63"}));
    daemon.stop();
    p.assignment(PROPOSE);
    let _daemon = p.start();
    p.write(json!({"action":"automatic","on":true}));
    let b = submitted(&p, 3);
    let ids = &b["orders"][3]["delivery_plan"]["delivery_ids"];
    assert_eq!(ids.as_array().unwrap().len(), 2);
    let list = p.work(json!({"action":"delivery.list"}));
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (idx, o) in items.iter().enumerate() {
        assert_eq!(o["id"], ids[idx]);
        assert_eq!(o["source"]["revision"], 2);
        assert_eq!(o["source"]["snapshot_id"], plan["snapshot_id"]);
        assert_eq!(o["source"]["order_id"], plan["order_id"]);
        assert_eq!(o["destination"], plan["targets"][idx]["destination"]);
        assert_eq!(o["requested_by"], "63");
        assert_eq!(o["state"], "WAITING_APPROVAL");
        assert!(o.get("authorization").is_none());
    }
    assert_eq!(p.work(plan), goal);
    assert!(!p.ws.root.join("private-name.tar").exists());
    reject(
        &p,
        &json!({"action":"rework","id":id,"note":"repeat","version":b["version"],"request_id":"repeat"}),
    );
    p.write(authorization(&p, &items[0]));
    p.until(|_| p.work(request(&items[0], "get"))["state"] == "SUCCEEDED");
    assert!(p.ws.root.join("private-name.tar").exists());
    assert_eq!(
        p.work(request(&items[1], "get"))["state"],
        "WAITING_APPROVAL"
    );
}

#[test]
fn delivery_plan_rejects_changes_to_the_request_and_closed_matters() {
    let (p, _daemon, plan, receipt) = setup();
    for (path, value) in [
        ("/expected_instance", json!("other")),
        ("/order_id", p.board()["orders"][1]["id"].clone()),
        ("/revision", json!(1)),
        (
            "/snapshot_id",
            plan["targets"][1]["baseline"]["snapshot_id"].clone(),
        ),
        ("/targets/1/destination/base_ref", json!("refs/heads/main")),
        ("/targets/1/destination/pull_request", Value::Null),
        (
            "/targets/1/destination/pull_request",
            json!({"title":"Login tests","merge":true}),
        ),
        (
            "/targets/1/baseline/snapshot_id",
            plan["snapshot_id"].clone(),
        ),
        ("/targets/1", plan["targets"][0].clone()),
        ("/targets/0/method", json!("directory")),
        ("/targets/0/destination", json!("../relative.tar")),
        ("/targets", json!([])),
    ] {
        let mut wrong = plan.clone();
        *wrong.pointer_mut(path).unwrap() = value;
        reject(&p, &wrong);
    }
    let mut approval = plan.clone();
    approval["targets"][0]["actions"] = json!(["archive"]);
    reject(&p, &approval);
    assert_eq!(p.board()["orders"].as_array().unwrap().len(), 3);
    let mut single = plan.clone();
    single["targets"].as_array_mut().unwrap().pop();
    let first = p.work(single);
    p.write(json!({"action":"cancel","id":first["id"],"note":"wrong path"}));
    let mut again = plan;
    again["version"] = p.board()["version"].clone();
    again["request_id"] = json!("corrected");
    let second = p.work(again);
    assert_ne!(first["id"], second["id"]);
    let cancel = json!({"action":"cancel","matter_id":receipt["matter_id"],"revision":1,"request_id":"stop"});
    let updated = p.cli(MPA_PROJECT_BIN, &["secretary", &cancel.to_string()]);
    assert_eq!(updated["state"], "cancelled", "{updated}");
    p.assignment(PROPOSE);
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| b["orders"][4]["state"] == "FAILED");
    assert_eq!(b["orders"][4]["note"], "delivery_request_closed", "{b}");
    assert_eq!(b["deliveries"], json!([]));
}

#[test]
fn delivery_plan_rejects_a_forged_proposal_and_retry_is_atomic() {
    let (p, _daemon, plan, _) = setup();
    let goal = p.work(plan);
    p.assignment(r#"    return dict(action="submit",evidence="proposal",actions=[dict(action="delivery.propose",merge=True)])"#);
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| b["orders"][3]["state"] == "FAILED");
    assert_eq!(b["deliveries"], json!([]));
    p.assignment(r#"    return dict(action="submit",evidence="proposal",actions=[dict(action="delivery.propose"),dict(action="delivery.propose")])"#);
    p.write(json!({"action":"retry","id":goal["id"]}));
    p.until(|b| b["orders"][3]["state"] == "FAILED");
    assert_eq!(
        p.work(json!({"action":"delivery.list"}))["items"],
        json!([])
    );
    // The two drafts are inserted before the final evidence check. The
    // completion savepoint must roll back their cards and operation IDs too.
    p.assignment(&PROPOSE.replace("ready for separate approvals", ""));
    p.write(json!({"action":"retry","id":goal["id"]}));
    let failed = p.until(|b| b["orders"][3]["state"] == "FAILED");
    assert_eq!(failed["orders"][3]["note"], "invalid_evidence");
    assert_eq!(failed["deliveries"], json!([]));
    assert!(failed["orders"][3]["delivery_plan"]["delivery_ids"].is_null());
    assert_eq!(
        p.db()
            .query_row(
                "SELECT count(*) FROM secretary_messages WHERE kind='delivery'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    p.assignment(PROPOSE);
    p.write(json!({"action":"retry","id":goal["id"]}));
    let b = submitted(&p, 3);
    assert_eq!(b["deliveries"].as_array().unwrap().len(), 2);
}

#[test]
fn delivery_plan_can_split_the_request_and_wait_for_the_user() {
    let (p, _daemon, plan, _) = setup();
    let mut single = plan.clone();
    single["targets"] = json!([plan["targets"][0]]);
    let goal = p.work(single);
    p.assignment(
        r#"    assert len(job["delivery_plan"]["requests"])==1
    if not job["note"]:return wait()
    return dict(action="submit",evidence="reviewed",actions=[dict(action="delivery.propose")])"#,
    );
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| b["orders"][3]["state"] == "WAITING");
    assert_eq!(b["deliveries"], json!([]));
    p.write(json!({"action":"answer","id":goal["id"],"note":"review the pinned version"}));
    let b = submitted(&p, 3);
    assert_eq!(b["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(b["deliveries"][0]["method"], "archive");
    let mut later = plan.clone();
    later["targets"] = json!([plan["targets"][1]]);
    p.assignment(
        r#"    assert job["delivery_plan"]["requests"][0]["method"]=="github"
    return dict(action="submit",evidence="reviewed",actions=[dict(action="delivery.propose")])"#,
    );
    p.write(later);
    let b = submitted(&p, 4);
    assert_eq!(b["deliveries"].as_array().unwrap().len(), 2);
    assert_eq!(b["deliveries"][0]["method"], "github");
    assert!(!p.ws.root.join("private-name.tar").exists());
}

#[tokio::test]
async fn devices_can_page_work_events_without_private_delivery_data() {
    use agent_channel::admin_client::AdminClient;
    let (p, mut daemon, plan, _) = setup();
    p.work(plan);
    daemon.stop();
    // A legacy Run can include actions nested in a response or request.
    {
        let db = p.db();
        for n in 0..51 {
            db.execute("INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
                        VALUES('snap','61',?1,?2,?3,1)",
                rusqlite::params![format!("internal:sample-{n}"),
                    json!({"action":"finish","actions":[{"action":"delivery.create","destination":"private-run"}]}).to_string(),
                    json!({"nested":{"destination":"private-response"}}).to_string()]).unwrap();
        }
    }
    p.assignment(PROPOSE);
    let d = p.start();
    p.write(json!({"action":"automatic","on":true}));
    let b = submitted(&p, 3);
    let delivery = b["orders"][3]["delivery_plan"]["delivery_ids"][0]
        .as_str()
        .unwrap();
    // A progress query and later message replay also use the project board.
    let (ordinary, _) = cards::pair(&p, &d, "ordinary", json!(["read"])).await;
    let result = ordinary
        .conversation(json!({"action":"send","project":"snap",
        "request_id":"probe","text":"进度怎么样？"}))
        .await
        .unwrap();
    assert!(result["board"]["orders"][3].is_object());
    assert!(!result.to_string().contains(delivery));
    let receipt = ordinary
        .conversation(json!({"action":"receipt","project":"snap","request_id":"probe"}))
        .await
        .unwrap();
    assert_eq!(receipt["board"], result["board"]);
    assert!(!cards::messages(&ordinary)
        .await
        .to_string()
        .contains(delivery));

    let admin = cards::admin(&p);
    let paired = admin
        .director(json!({"action":"pair","project":"snap","label":"tablet"}))
        .await
        .unwrap();
    let device = AdminClient::connect_http(
        &d.admin_http,
        Some(paired["token"].as_str().unwrap().to_owned()),
    )
    .unwrap();
    let inbox = json!({"action":"inbox","project":"snap"});
    let full = admin.director(inbox.clone()).await.unwrap();
    assert!(full["history"].to_string().contains("private-owner"));
    assert_eq!(full["board"]["deliveries"].as_array().unwrap().len(), 2);
    let mut next = inbox.clone();
    let expected: i64 = p
        .db()
        .query_row(
            "SELECT count(*) FROM work_log WHERE project='snap'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut count = 0;
    loop {
        let page = device.director(next.clone()).await.unwrap();
        let local = admin.director(next.clone()).await.unwrap();
        let events = page["history"]["events"].as_array().unwrap();
        assert!(!page.to_string().contains("private-"));
        assert!(!page.to_string().contains(delivery));
        assert!(page["board"].get("deliveries").is_none());
        assert_eq!(page["board"]["orders"][0]["id"], b["orders"][0]["id"]);
        assert_eq!(page["history"]["cursor"], local["history"]["cursor"]);
        assert_eq!(
            events.len(),
            local["history"]["events"].as_array().unwrap().len()
        );
        for (i, event) in events.iter().enumerate() {
            let raw = &local["history"]["events"][i];
            assert_eq!(
                event,
                &json!({"seq":raw["seq"],"created_ms":raw["created_ms"],"actor":raw["actor"],
                "request":{"action":raw["request"]["action"]}})
            );
        }
        count += events.len() as i64;
        assert!(count <= expected, "history failed to advance");
        if events.len() < 50 {
            assert!(next["after"].is_number());
            break;
        }
        next["after"] = page["history"]["cursor"].clone();
    }
    assert_eq!(count, expected);
    assert_eq!(admin.director(inbox).await.unwrap(), full);

    // Replies to both administrators and devices enter the same proposal feed.
    fs::write(
        p.ws.root.join("stub-bin/codex"),
        r#"#!/usr/bin/env python3
import json,sys
board=json.load(sys.stdin)["context"]["context"]
assert "deliveries" not in board and "delivery_plan" not in board["orders"][3]
print(json.dumps({"summary":"checked","operation":None}))
"#,
    )
    .unwrap();
    for (id, client) in [("admin", &admin), ("device", &device)] {
        let answer = client
            .director(json!({"action":"ask","project":"snap",
            "text":"progress","request_id":id}))
            .await
            .unwrap();
        assert_eq!(answer["reply"]["summary"], "checked");
    }
}
