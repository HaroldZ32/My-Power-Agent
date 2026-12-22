use super::*;
use agent_channel::admin_client::AdminClient;
use axum::{routing::post, Json, Router};
use tokio::sync::{mpsc, Notify};

struct Fixture {
    project: TestProject,
    daemon: DaemonGuard,
    client: AdminClient,
    requests: mpsc::UnboundedReceiver<Value>,
    url: String,
    resume: Arc<Notify>,
    database: PathBuf,
    run: Value,
    selection: Value,
}

impl Fixture {
    async fn new(delay: bool) -> Self {
        let project = TestProject::new();
        let daemon = project.start();
        project.assignment(
            r#"
    return dict(action="submit",evidence="verified privately")
"#,
        );
        project.init("once");
        let board = project.until(|b| b["orders"][0]["state"] == "SUBMITTED");
        let run = board["orders"][0]["delivery_run"].clone();
        project.write(json!({"action":"automatic","on":false}));
        let key: String = project
            .db()
            .query_row(
                "SELECT memory_key FROM project_instances WHERE project='snap'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let database = project
            .ws
            .memory_dir()
            .join("work/snap")
            .join(key)
            .join("61/memory.sqlite3");
        project
            .until(|_| project.work(json!({"action":"run.capture","run":run}))["state"] == "saved");
        assert!(database.is_file());
        let client = AdminClient::connect_unix(project.ws.state_dir().join("admin.sock"));
        let (tx, requests) = mpsc::unbounded_channel();
        let resume = Arc::new(Notify::new());
        let signal = resume.clone();
        let app = Router::new().route(
            "/v1/embeddings",
            post(move |Json(body): Json<Value>| {
                let signal = signal.clone();
                tx.send(body.clone()).unwrap();
                async move {
                    if delay {
                        signal.notified().await;
                    }
                    let rows: Vec<Value> = body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .enumerate()
                        .map(|(i, _)| json!({"index":i,"embedding":[1,0,0,0]}))
                        .collect();
                    Json(json!({"data":rows}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let selection = json!({"expected_instance":board["instance"],"agent_id":"61","mode":"repair","after_id":0,"limit":1});
        Self {
            project,
            daemon,
            client,
            requests,
            url,
            resume,
            database,
            run,
            selection,
        }
    }
    async fn enable(&self, on: bool) {
        self.client.update_config(&serde_json::from_value(json!({"embedding":{"base_url":self.url,"enabled":true,"dimensions":4,"model":"work-only"},
            "consolidation":{"work_embedding":on}})).unwrap()).await.unwrap();
    }
    fn preview_request(&self) -> Value {
        json!({"action":"embedding.preview","selection":self.selection})
    }
    async fn preview(&self) -> Value {
        self.client
            .work("snap", self.preview_request())
            .await
            .unwrap()["preview"]
            .clone()
    }
    fn text(&self) -> String {
        Connection::open(&self.database)
            .unwrap()
            .query_row("SELECT content FROM memories WHERE id=1", [], |r| r.get(0))
            .unwrap()
    }
    fn count(&self) -> i64 {
        Connection::open(&self.database).unwrap().query_row("SELECT count(*) FROM memories WHERE embedding IS NOT NULL AND embedding_space IS NOT NULL",[],|r|r.get(0)).unwrap()
    }
    async fn http_denied(&self, request: &Value) {
        let token = fs::read_to_string(self.project.ws.state_dir().join("admin.token")).unwrap();
        let response = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/projects/snap/work",
                self.daemon.admin_http
            ))
            .bearer_auth(token.trim())
            .json(request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 403);
    }

    fn step_down(&self) {
        self.project.write(json!({"action":"leader","agent":"62"}));
        self.project.write(json!({"action":"leave","agent":"61"}));
    }

    async fn replace_leader(&self) {
        self.step_down();
        self.client
            .kill_orchestrator_agent("61", "61")
            .await
            .unwrap();
        self.project.join("61");
        self.project.write(json!({"action":"leader","agent":"61"}));
    }

    fn check_recall(&self, outcome: &str, expected: &[&str]) {
        let p = &self.project;
        // A leader can also see old evidence on the board. Inspect only the
        // automatic recall in the actual first turn, including recent fillers.
        p.assignment(&format!(
            r#"
    prompt=json.loads(r["params"]["input"][0]["text"])
    assert prompt["owner"]=="61" and prompt["leader"]
    memory=prompt["memory"]
    assert isinstance(memory,list)
    expected={}
    assert len(memory)==len(expected),memory
    assert all(any(marker in row for row in memory) for marker in expected),memory
    return dict(action="submit",evidence="checked "+job["outcome"])
"#,
            json!(expected)
        ));
        let index = p.board()["orders"].as_array().unwrap().len();
        p.write(
            json!({"action":"create","scope":"checks","outcome":outcome,"acceptance":"report"}),
        );
        p.write(json!({"action":"automatic","on":true}));
        let board = p.until(|b| {
            matches!(
                b["orders"][index]["state"].as_str(),
                Some("SUBMITTED" | "FAILED")
            )
        });
        p.write(json!({"action":"automatic","on":false}));
        let order = &board["orders"][index];
        assert_eq!(order["state"], "SUBMITTED", "{order}");
        assert_eq!(order["result"], format!("checked {outcome}"));
    }

    async fn check_no_export(&mut self, old: &Value) {
        assert_eq!(old["request"]["runs"], json!([self.run]));
        let replay = self.client.work("snap", rebuild(old)).await;
        assert!(replay.is_err(), "{replay:?}");
        let fresh = self.preview().await;
        check_skipped_capture(&fresh);
        assert_eq!(fresh["done"], true);
        assert!(self.requests.try_recv().is_err());
    }
}

fn check_skipped_capture(page: &Value) {
    assert_eq!(page["ids"], json!([]));
    assert_eq!(page["request"]["runs"], json!([]));
    assert_eq!(page["bytes"], 0);
    assert_eq!(page["next_after_id"], 1);
}

fn rebuild(p: &Value) -> Value {
    json!({"action":"embedding.rebuild","preview":p})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_recall_follows_a_returning_leader_but_not_a_reused_number() {
    let f = Fixture::new(false).await;
    f.step_down();
    f.project
        .write(json!({"action":"join","agent":"61","harness":"codex"}));
    f.project.write(json!({"action":"leader","agent":"61"}));
    f.check_recall("measure latency", &["verified privately"]);

    f.replace_leader().await;
    f.check_recall("audit navigation", &[]);
    f.check_recall("compare colors", &["checked audit navigation"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_embeddings_exclude_a_previous_holder_of_the_same_number() {
    let mut f = Fixture::new(false).await;
    f.enable(true).await;
    let old = f.preview().await;
    f.replace_leader().await;
    f.check_no_export(&old).await;

    f.enable(false).await;
    f.check_recall("audit navigation", &[]);
    let run = f.project.board()["orders"][1]["delivery_run"].clone();
    assert_ne!(run, f.run);
    f.enable(true).await;

    // A skipped row consumes the first page. The next page must still
    // reach the new leader's capture in the same database.
    assert_eq!(f.selection["limit"], 1);
    let first = f.preview().await;
    check_skipped_capture(&first);
    assert_eq!(first["done"], false);
    f.selection["after_id"] = first["next_after_id"].clone();
    let next = f.preview().await;
    assert_eq!(next["ids"], json!([2]));
    assert_eq!(next["request"]["runs"], json!([run]));
    assert_eq!(next["next_after_id"], 2);
    assert_eq!(next["done"], true);
    assert!(f.requests.try_recv().is_err());

    let reply = f.client.work("snap", rebuild(&next)).await.unwrap();
    assert_eq!(reply["report"]["updated"], 1);
    assert_eq!(f.count(), 1);
    let request = f.requests.try_recv().unwrap();
    assert_eq!(request["input"].as_array().unwrap().len(), 1);
    assert!(request["input"][0]
        .as_str()
        .unwrap()
        .contains("checked audit navigation"));
    assert!(!request.to_string().contains("verified privately"));
    assert!(f.requests.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_memory_requires_a_verified_run_owner_for_recall_and_export() {
    let mut f = Fixture::new(false).await;
    f.enable(true).await;
    let old = f.preview().await;
    let changed = f
        .project
        .db()
        .execute(
            "UPDATE run_environments SET claim=json_remove(claim,'$.owner_identity')
             WHERE run=? AND json_extract(claim,'$.owner_identity') IS NOT NULL",
            [f.run.as_str().unwrap()],
        )
        .unwrap();
    assert_eq!(changed, 1);
    f.check_no_export(&old).await;
    f.enable(false).await;
    f.check_recall("inspect icons", &[]);
    f.check_recall("measure spacing", &["checked inspect icons"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_embeddings_bind_authorized_seat_content_and_run_and_send_only_once() {
    let mut f = Fixture::new(false).await;
    f.enable(false).await;
    assert!(f.client.work("snap", f.preview_request()).await.is_err());
    f.enable(true).await;
    let original = f.text();
    assert!(original.contains("verified privately"));
    let p = f.preview().await;
    assert_eq!(p["request"]["selection"], f.selection);
    assert_eq!(p["request"]["project"], "snap");
    assert_eq!(p["request"]["runs"], json!([f.run]));
    assert_eq!(p["request"]["board_version"], f.project.board()["version"]);
    assert_eq!(p["endpoint"], format!("{}/embeddings", f.url));
    assert_eq!(p["ids"], json!([1]));
    assert_eq!(p["bytes"], original.len());
    assert!(!p.to_string().contains("verified privately"));
    f.http_denied(&f.preview_request()).await;
    f.http_denied(&rebuild(&p)).await;
    for (k, v) in [
        ("expected_instance", json!("obsolete")),
        ("agent_id", json!("62")),
        ("agent_id", json!("63")),
        ("agent_id", json!("../61")),
        ("limit", json!(65)),
        ("memory_key", json!("forged")),
    ] {
        let mut q = f.preview_request();
        q["selection"][k] = v;
        assert!(f.client.work("snap", q).await.is_err());
    }
    let mut fake = p.clone();
    fake["request"]["runs"] = json!(["forged"]);
    assert!(f.client.work("snap", rebuild(&fake)).await.is_err());
    f.enable(false).await;
    f.enable(true).await;
    assert!(f.client.work("snap", rebuild(&p)).await.is_err());
    assert!(f.requests.try_recv().is_err());
    let p = f.project.work(f.preview_request())["preview"].clone();
    let (a, b) = tokio::join!(
        f.client.work("snap", rebuild(&p)),
        f.client.work("snap", rebuild(&p))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(a.or(b).unwrap()["report"]["updated"], 1);
    assert_eq!(f.requests.try_recv().unwrap()["input"], json!([original]));
    assert_eq!(f.count(), 1);
    assert_eq!(f.preview().await["ids"], json!([]));
    f.selection["mode"] = json!("rebuild");
    assert_eq!(f.preview().await["ids"], json!([1]));
    assert!(f.requests.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_embeddings_reject_changed_text_foreign_runs_and_rejoined_seats() {
    let mut f = Fixture::new(false).await;
    f.enable(true).await;
    let p = f.preview().await;
    let db = Connection::open(&f.database).unwrap();
    let text = f.text();
    db.execute(
        "UPDATE memories SET content=replace(content,'verified','modified')",
        [],
    )
    .unwrap();
    assert_ne!(f.text(), text);
    assert_eq!(f.text().len(), text.len());
    assert!(f.client.work("snap", rebuild(&p)).await.is_err());
    db.execute("UPDATE memories SET content=?1,session_id='fake',request_id='fake',metadata=json_set(metadata,'$.run','fake')",[text]).unwrap();
    assert!(f.client.work("snap", f.preview_request()).await.is_err());
    db.execute(
        "UPDATE memories SET session_id=?1,request_id=?1,task_id='wrong-order',
         metadata=json_set(metadata,'$.run',?1,'$.order','wrong-order')",
        [f.run.as_str().unwrap()],
    )
    .unwrap();
    assert!(f.client.work("snap", f.preview_request()).await.is_err());
    db.execute(
        "UPDATE memories SET task_id=?1,metadata=json_set(metadata,'$.order',?1)",
        [f.project.board()["orders"][0]["id"].as_str().unwrap()],
    )
    .unwrap();
    let p = f.preview().await;
    f.project.write(json!({"action":"leader","agent":"62"}));
    f.project.write(json!({"action":"leave","agent":"61"}));
    assert!(f.client.work("snap", f.preview_request()).await.is_err());
    f.project
        .write(json!({"action":"join","agent":"61","harness":"codex"}));
    assert!(f.client.work("snap", rebuild(&p)).await.is_err());
    assert!(f.requests.try_recv().is_err());
    assert_eq!(f.count(), 0);
    assert_eq!(f.preview().await["ids"], json!([1]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_embeddings_release_control_and_storage_and_discard_late_results() {
    let mut f = Fixture::new(true).await;
    f.enable(true).await;
    let p = f.preview().await;
    let (out, ()) = tokio::join!(f.client.work("snap", rebuild(&p)), async {
        tokio::time::timeout(Duration::from_secs(5), f.requests.recv())
            .await
            .unwrap()
            .unwrap();
        f.project.write(json!({"action":"leader","agent":"62"}));
        f.project.write(json!({"action":"leave","agent":"61"}));
        f.resume.notify_one();
    });
    assert!(out.is_err());
    assert_eq!(f.count(), 0);
    f.project
        .write(json!({"action":"join","agent":"61","harness":"codex"}));
    let p = f.preview().await;
    let (out, ()) = tokio::join!(f.client.work("snap", rebuild(&p)), async {
        tokio::time::timeout(Duration::from_secs(5), f.requests.recv())
            .await
            .unwrap()
            .unwrap();
        Connection::open(&f.database)
            .unwrap()
            .execute("UPDATE memories SET content='replacement'", [])
            .unwrap();
        f.resume.notify_one();
    });
    assert_eq!(out.unwrap()["report"]["skipped"], 1);
    assert_eq!(f.count(), 0);
    assert!(f.requests.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_embeddings_refuse_redirected_files_and_outdated_filtering() {
    let mut f = Fixture::new(false).await;
    f.enable(true).await;
    let p = f.preview().await;
    let dir = f.database.parent().unwrap().parent().unwrap();
    let moved = dir.with_extension("elsewhere");
    fs::rename(dir, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, dir).unwrap();
    assert!(f.client.work("snap", rebuild(&p)).await.is_err());
    assert!(f.client.work("snap", f.preview_request()).await.is_err());
    fs::remove_file(dir).unwrap();
    fs::rename(moved, dir).unwrap();
    let extra = f.database.with_extension("another");
    fs::hard_link(&f.database, &extra).unwrap();
    assert!(f.client.work("snap", f.preview_request()).await.is_err());
    fs::remove_file(extra).unwrap();
    let db = Connection::open(&f.database).unwrap();
    db.execute("UPDATE memories SET content='password=redact-this'", [])
        .unwrap();
    assert!(f.client.work("snap", f.preview_request()).await.is_err());
    assert!(f.requests.try_recv().is_err());
    assert_eq!(f.count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_embeddings_revalidate_storage_lease_before_export() {
    let mut f = Fixture::new(false).await;
    f.enable(true).await;
    let p = f.preview().await;
    let base = f.project.ws.memory_dir();
    let old = base.with_extension("old");
    fs::rename(&base, &old).unwrap();
    fs::create_dir(&base).unwrap();
    fs::rename(old.join("work"), base.join("work")).unwrap();
    // The database matches exactly, but the daemon no longer holds its parent lock.
    let rejected = f.client.work("snap", rebuild(&p)).await;
    fs::rename(base.join("work"), old.join("work")).unwrap();
    fs::remove_dir(&base).unwrap();
    fs::rename(old, base).unwrap();
    assert!(rejected.is_err());
    assert!(f.requests.try_recv().is_err());
    assert_eq!(f.count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_embeddings_require_one_preview_per_page_and_recheck_the_configuration() {
    let mut f = Fixture::new(true).await;
    let p = &f.project;
    p.write(json!({"action":"create","scope":"b","outcome":"second","acceptance":"verify"}));
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| b["orders"][1]["state"] == "SUBMITTED");
    p.write(json!({"action":"automatic","on":false}));
    f.enable(true).await;
    let first = f.preview().await;
    assert_eq!(first["done"], false);
    assert_eq!(first["ids"], json!([1]));
    let (out, ()) = tokio::join!(f.client.work("snap", rebuild(&first)), async {
        tokio::time::timeout(Duration::from_secs(5), f.requests.recv())
            .await
            .unwrap()
            .unwrap();
        for on in [false, true] {
            let update =
                serde_json::from_value(json!({"consolidation":{"work_embedding":on}})).unwrap();
            f.client.update_config(&update).await.unwrap();
        }
        f.resume.notify_one();
    });
    assert!(out.is_err());
    assert_eq!(f.count(), 0);
    let p = f.preview().await;
    f.resume.notify_one();
    let report = f.client.work("snap", rebuild(&p)).await.unwrap()["report"].clone();
    assert_eq!(report["updated"], 1);
    assert_eq!(report["done"], false);
    assert_eq!(report["next_after_id"], 1);
    f.selection["after_id"] = report["next_after_id"].clone();
    let last = f.preview().await;
    assert_eq!(last["ids"], json!([2]));
    assert_eq!(
        last["request"]["runs"],
        json!([b["orders"][1]["delivery_run"]])
    );
    assert_eq!(last["done"], true);
    f.resume.notify_one();
    assert_eq!(
        f.client.work("snap", rebuild(&last)).await.unwrap()["report"]["updated"],
        1
    );
    assert_eq!(f.count(), 2);
    assert_eq!(f.requests.len(), 2);
}

#[test]
fn unavailable_work_memory_never_blocks_the_next_run_and_replays_the_final_result_once() {
    let p = TestProject::new();
    p.assignment(
        r#"
    return dict(action="submit",evidence="tested while offline")
"#,
    );
    let mut daemon = p.start();
    p.setup("one");
    let dir = p.ws.memory_dir().join("work/snap");
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    fs::write(&dir, "temporarily unavailable").unwrap();
    p.write(json!({"action":"automatic","on":true}));
    let first = p.until(|b| b["orders"][0]["state"] == "SUBMITTED");
    let capture = |run: &Value| p.work(json!({"action":"run.capture","run":run}));
    let first_run = &first["orders"][0]["delivery_run"];
    p.until(|_| capture(first_run)["reason"] == "memory_unavailable");
    p.write(json!({"action":"create","outcome":"second","scope":"more","acceptance":"verify"}));
    let second = p.until(|b| b["orders"][1]["state"] == "SUBMITTED");
    let second_run = &second["orders"][1]["delivery_run"];
    p.until(|_| capture(second_run)["reason"] == "memory_unavailable");
    daemon.stop();
    fs::rename(&dir, dir.with_extension("fixture")).unwrap();
    let _daemon = p.start();
    p.until(|_| capture(first_run)["state"] == "saved" && capture(second_run)["state"] == "saved");
    let key: String = p
        .db()
        .query_row(
            "SELECT memory_key FROM project_instances WHERE project='snap'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let db = Connection::open(dir.join(key).join("61/memory.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM memories", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    for run in [first_run, second_run] {
        let row: String = db
            .query_row(
                "SELECT content FROM memories WHERE session_id=?",
                [run.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        let body: Value = serde_json::from_str(&row).unwrap();
        assert_eq!(body["final"]["state"], "SUBMITTED");
        assert_eq!(body["evidence"], "tested while offline");
        assert!(capture(run)["attempts"].as_i64().unwrap() >= 2);
    }
}
