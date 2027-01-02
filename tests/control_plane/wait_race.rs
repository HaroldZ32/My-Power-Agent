//! Two independent local clients, one authoritative mailbox writer. Both
//! submissions carry the pre-race revisions of their respective boards.
use super::*;
use agent_channel::store::mint_random_hex;
use tokio::sync::Barrier;

const PROJECTS: [&str; 2] = ["alpha", "beta"];

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

async fn board(client: &AdminClient, name: &str) -> Value {
    client.work(name, json!({"action":"list"})).await.unwrap()
}

fn fenced(board: &Value, mut r: Value) -> Value {
    r["expected_instance"] = board["instance"].clone();
    r["version"] = board["version"].clone();
    r["request_id"] = json!(opaque());
    r
}

async fn write(client: &AdminClient, name: &str, r: Value) -> Value {
    let request = fenced(&board(client, name).await, r);
    client.work(name, request).await.unwrap()
}

async fn report(client: &AdminClient, name: &str, provider: &str) -> Value {
    let link = write(
        client,
        name,
        json!({"action":"relation.grant","provider":provider,
        "module":opaque(),"applies_to":opaque(),"permissions":["report","receipt"],
        "expires_ms":4102444800000_i64}),
    )
    .await;
    let root = write(
        client,
        name,
        json!({"action":"create","scope":opaque(),
        "outcome":opaque(),"acceptance":opaque(),"meeting_first":false}),
    )
    .await;
    let child = write(
        client,
        name,
        json!({"action":"create","scope":opaque(),
        "outcome":opaque(),"acceptance":opaque(),"parent":root["id"],"owner":"8522",
        "hold":true}),
    )
    .await;
    write(
        client,
        name,
        json!({"action":"issue.report","relation":link["id"],
        "category":"schema","reproduce":opaque(),"expected":opaque(),"actual":opaque(),
        "impact":opaque(),"blocked":[child["id"]]}),
    )
    .await
}

fn bind(issue: &Value, provider: &Value) -> Value {
    fenced(
        provider,
        json!({"action":"issue.bind","id":issue["id"],"round":issue["round"],
        "serial":issue["serial"],"goal":provider["orders"][0]["id"]}),
    )
}

async fn race(ws: &TempWorkspace, requests: &[Value; 2]) -> [Value; 2] {
    let gate = Arc::new(Barrier::new(2));
    let submit = |i: usize| {
        let client = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
        let request = requests[i].clone();
        let gate = Arc::clone(&gate);
        tokio::spawn(async move {
            gate.wait().await;
            client.work(PROJECTS[1 - i], request).await.unwrap()
        })
    };
    let (left, right) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(submit(0), submit(1))
    })
    .await
    .expect("both bind requests must finish")
    .unwrap();
    [left, right]
}

// Index by caller. The bind itself always runs on the opposite board.
async fn audit(client: &AdminClient, before: &[Value; 2], results: &[Value; 2]) {
    for (i, caller) in PROJECTS.into_iter().enumerate() {
        let result = &results[i];
        let after = board(client, caller).await;
        assert_eq!(after["version"], before[i]["version"].as_u64().unwrap() + 1);
        assert_eq!(after["orders"], before[i]["orders"]);
        let child = &after["orders"][1];
        assert_eq!(child["state"], "LOCKED");
        assert_eq!(
            child["blockers"],
            json!([
                format!("issue:{}", result["id"].as_str().unwrap()),
                "manual"
            ])
        );
        let history = json!({"action":"issue.history","id":result["id"]});
        let error = client.work("observer", history.clone()).await.unwrap_err();
        assert!(error.contains("unknown_issue"), "{error}");
        for name in [caller, PROJECTS[1 - i]] {
            let log = client.work(name, history.clone()).await.unwrap();
            let events = log["events"].as_array().unwrap();
            assert_eq!(events.len(), 2);
            assert_eq!(events[0]["action"], "report");
            let action = if result["state"] == "FIXING" {
                "issue.bind"
            } else {
                "cycle_rejected"
            };
            assert_eq!(events[1]["action"], action);
            let last = &events[1]["issue"];
            assert_eq!(last["id"], result["id"]);
            assert_eq!(last["serial"], 2);
            assert_eq!(last["state"], result["state"]);
            if name == caller {
                assert_eq!(last["blocked"], json!([child["id"]]));
                assert!(events.iter().all(|e| e["issue"].get("repair").is_none()));
            } else {
                assert_eq!(last["repair"], result["repair"]);
                assert!(events.iter().all(|e| e["issue"].get("blocked").is_none()));
            }
        }
    }
    assert_eq!(board(client, "observer").await["issues"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reverse_binds_serialize_and_preserve_locks_through_restart_and_replay() {
    let ws = TempWorkspace::new("wait");
    let path = create_stub_harness_bin_dir(&ws.root, &["dsh", "codex", "agy", "pi"]);
    let start = || {
        HttpDaemonProcess::spawn_with_features(
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            Some(&path),
            &["MPA_EFFECTIVE_WAITS"],
        )
    };
    let mut daemon = start();
    let client = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    for id in ["8521", "8522"] {
        client.spawn_orchestrator_agent(id, id).await.unwrap();
    }
    for name in ["alpha", "beta", "observer"] {
        client
            .create_project(name, &ws.repo_dir(name), false)
            .await
            .unwrap();
        write(&client, name, json!({"action":"enable"})).await;
        if name != "observer" {
            for id in ["8521", "8522"] {
                write(
                    &client,
                    name,
                    json!({"action":"join","agent":id,"harness":"codex"}),
                )
                .await;
            }
            write(&client, name, json!({"action":"leader","agent":"8521"})).await;
        }
    }
    let left = report(&client, "alpha", "beta").await;
    let right = report(&client, "beta", "alpha").await;
    let before = [board(&client, "alpha").await, board(&client, "beta").await];
    let requests = [bind(&left, &before[1]), bind(&right, &before[0])];
    let results = race(&ws, &requests).await;
    let first = results
        .iter()
        .position(|v| v["state"] == "FIXING")
        .expect("one legal bind");
    let other = 1 - first;
    assert_eq!(results[first]["repair"], requests[first]["goal"]);
    assert_eq!(results[other]["state"], "DISPUTED");
    assert_eq!(results[other]["reason"], "circular_wait");
    assert!(results[other].get("repair").is_none());
    audit(&client, &before, &results).await;
    daemon.stop();
    let _restarted = start();
    // Check recovery *before* replay, so a retry cannot conceal a lost write.
    audit(&client, &before, &results).await;
    for (i, request) in requests.into_iter().enumerate() {
        assert_eq!(
            client.work(PROJECTS[1 - i], request).await.unwrap(),
            results[i]
        );
    }
    audit(&client, &before, &results).await;

    // Prove that the losing target is legal in isolation. Release exactly
    // the accepted edge by explicit user action and retry the same target.
    let winner = &results[first];
    let name = PROJECTS[first];
    write(
        &client,
        name,
        json!({"action":"issue.risk","id":winner["id"],
        "round":winner["round"],"serial":winner["serial"],"note":opaque()}),
    )
    .await;
    let current = board(&client, name).await;
    assert_eq!(current["orders"][1]["blockers"], json!(["manual"]));
    let retried = client
        .work(name, bind(&results[other], &current))
        .await
        .unwrap();
    assert_eq!(retried["state"], "FIXING");
    assert_eq!(retried["repair"], before[first]["orders"][0]["id"]);
    assert_eq!(
        board(&client, PROJECTS[other]).await["orders"],
        before[other]["orders"]
    );
}
