//! Explicit short wall-clock check against a candidate daemon. The store API
//! prepares signed-in test identities and staged results before the daemon
//! starts. No harness, conversation, clock override or notification consumer.
use super::*;
use agent_channel::orchestrator::ManagedPaths;
use reqwest::Client;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

const SHORT: Duration = Duration::from_secs(6);
const LOCAL: &str = "http://localhost/api/v1";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn prepare(home: &Path) -> Store {
    let state = home.join("state");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&state)
        .unwrap();
    let paths = ManagedPaths {
        data_root: home.join("data"),
    };
    let mut s = Store::open(&state.join("mailbox.sqlite3"), 64, Default::default()).unwrap();
    for (name, id) in [("a", "8811"), ("b", "8812"), ("c", "8813"), ("d", "8814")] {
        let location = home.join(name);
        std::fs::create_dir(&location).unwrap();
        let hub = paths.hub_git_dir(name).unwrap();
        assert!(std::process::Command::new("git")
            .env_clear()
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(home)
            .args(["init", "--bare", "-q"])
            .arg(&hub)
            .status()
            .unwrap()
            .success());
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(&opaque()),
            credentials_path: state
                .join(format!("credentials/agent-{id}.json"))
                .display()
                .to_string(),
        })
        .unwrap();
        s.execute_control(ControlCommand::CreateProject {
            name: name.into(),
            location: location.display().to_string(),
            hub_git_path: hub.display().to_string(),
        })
        .unwrap();
        for r in [
            json!({"action":"enable"}),
            json!({"action":"join","agent":id,"harness":"codex"}),
            json!({"action":"leader","agent":id}),
            json!({"action":"automatic","on":true}),
        ] {
            write(&mut s, name, r);
        }
    }
    s
}

struct Use {
    name: &'static str,
    link: Value,
    read: Value,
    input: Value,
    status: Value,
    accept: Value,
}

fn bind(s: &mut Store, name: &str, link: &Value, doc: &Value) -> (Value, Value) {
    let step = write(
        s,
        name,
        json!({"action":"create","outcome":opaque(),"scope":opaque(),"acceptance":opaque()}),
    );
    let board = list(s, name);
    let index = board["orders"]
        .as_array()
        .unwrap()
        .iter()
        .position(|o| o["id"] == step["id"])
        .unwrap();
    let adoption = user(s, name, binding(&board, index, link, doc));
    (board, adoption)
}

fn submitted(s: &mut Store, name: &'static str, doc: &Value, expires: u64) -> Use {
    let link = write(
        s,
        name,
        json!({"action":"relation.grant","provider":"b","module":"login",
        "applies_to":"v1","permissions":["contract"],"expires_ms":expires}),
    )["id"]
        .clone();
    publish(s, &link, doc, json!(["content"]));
    let (board, adoption) = bind(s, name, &link, doc);
    let order = &board["orders"][0]["id"];
    let input = json!({"action":"relation.input.get","expected_instance":board["instance"],"order_id":order});
    let review = user(
        s,
        name,
        json!({"action":"relation.input.review","expected_instance":board["instance"],
        "order_id":order,"id":adoption["id"]}),
    );
    assert_eq!(review["entry"], json!({"content":doc["entry"]["content"]}));
    assert_eq!(review["expires_ms"], expires);
    let set = json!({"action":"relation.input.set","order_id":order,"expected_instance":board["instance"],
        "id":adoption["id"],"review_id":review["review_id"],"version":review["version"],"request_id":opaque()});
    assert_eq!(user(s, name, set)["required"], true);
    let claim = internal(s, W::Next);
    assert_eq!(claim["order_id"], *order);
    assert_eq!(
        complete(s, &claim, json!({"action":"submit","evidence":opaque()}))["state"],
        "SUBMITTED"
    );
    let status = json!({"action":"relation.adoption.status","expected_instance":board["instance"],"id":adoption["id"]});
    let accept = json!({"action":"accept","id":order,"note":opaque(),"request_id":opaque(),
        "expected_instance":board["instance"]});
    Use {
        name,
        link,
        read: Value::Null,
        input,
        status,
        accept,
    }
}

async fn launch(home: &Path) -> (Child, Client, String) {
    let bin = PathBuf::from(
        std::env::var_os("MPA_E2E_BIN_DIR").expect("set MPA_E2E_BIN_DIR to the candidate package"),
    )
    .join("agent-channel")
    .canonicalize()
    .unwrap();
    let mut child = Command::new(bin)
        .kill_on_drop(true)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("MPA_HOST_MODE", "off")
        .env("MPA_PUBLICATION_PREVIEW", "on")
        .env("MPA_VERSION_EVIDENCE", "on")
        .env("MPA_REQUIRED_INPUTS", "on")
        .current_dir(home)
        .arg("--state-dir")
        .arg(home.join("state"))
        .arg("serve")
        .arg("--memory-dir")
        .arg(home.join("memory"))
        .arg("--data-dir")
        .arg(home.join("data"))
        .args(["--admin-http", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let line = lines.next_line().await.unwrap().unwrap();
    assert!(line.starts_with("Listening on "), "{line}");
    let http = line
        .split_once("admin_http=")
        .unwrap()
        .1
        .split_once(',')
        .unwrap()
        .0
        .to_owned();
    assert!(http.starts_with("http://127.0.0.1:"));
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    let client = Client::builder()
        .no_proxy()
        .unix_socket(home.join("state/admin.sock"))
        .build()
        .unwrap();
    (child, client, http)
}

async fn call(req: reqwest::RequestBuilder, body: &Value, code: u16) -> Value {
    let response = req.json(body).send().await.unwrap();
    let actual = response.status().as_u16();
    let reply: Value = response.json().await.unwrap();
    assert_eq!(actual, code, "{} {}", body["action"], reply["error"]);
    reply
}

impl Use {
    async fn work(&self, client: &Client, r: &Value, code: u16) -> Value {
        call(
            client.post(format!("{LOCAL}/projects/{}/work", self.name)),
            r,
            code,
        )
        .await
    }
    async fn denied(&self, client: &Client, reason: &str) {
        // Make the first operation a sign-off with the last valid parameters,
        // without a preceding refresh, status wait or subscription callback.
        assert_eq!(
            self.work(client, &self.accept, 409).await["error"],
            "required_input_review"
        );
        assert_eq!(
            self.work(client, &self.read, 409).await["error"],
            "publication_unavailable"
        );
        let input = self.work(client, &self.input, 200).await;
        assert_eq!(input["state"], "requires_review");
        assert_eq!(input["order_state"], "SUBMITTED");
        assert_eq!(self.work(client, &self.status, 200).await["reason"], reason);
    }
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let mut s = prepare(&home);
    let doc = seed(&mut s, &opaque());
    let long = now() + 60_000;
    let mut revoked = submitted(&mut s, "c", &doc, long);
    let mut valid = submitted(&mut s, "d", &doc, long);
    let begin = Instant::now();
    let expiry = now() + SHORT.as_millis() as u64;
    let mut short = submitted(&mut s, "a", &doc, expiry);
    // SUBMITTED also precludes a new read. Use a separate READY step
    // under each same link and prove it can read before testing denial.
    for branch in [&mut short, &mut revoked, &mut valid] {
        let (board, adoption) = bind(&mut s, branch.name, &branch.link, &doc);
        branch.read = check(&board, &adoption);
        branch.accept["version"] = board["version"].clone();
    }
    drop(s);
    let (mut daemon, client, http) = launch(&home).await;
    let entry = json!({"content":doc["entry"]["content"]});
    for branch in [&short, &revoked, &valid] {
        let input = branch.work(&client, &branch.input, 200).await;
        assert_eq!(input["state"], "active");
        assert_eq!(input["order_state"], "SUBMITTED");
        assert_eq!(input["version"], branch.accept["version"]);
        assert_eq!(
            branch.work(&client, &branch.read, 200).await["entry"],
            entry
        );
    }
    let pair = json!({"action":"pair","project":"a","permissions":["read"],"label":opaque(),"expires_ms":expiry});
    let device = call(client.post(format!("{LOCAL}/conversation")), &pair, 200).await;
    assert_eq!(device["expires_ms"], expiry);
    let remote = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let access = || {
        remote
            .post(format!("{http}/api/v1/conversation"))
            .bearer_auth(device["token"].as_str().unwrap())
    };
    let capabilities = json!({"action":"capabilities","project":"a"});
    assert_eq!(
        call(access(), &capabilities, 200).await["instance"],
        short.input["expected_instance"]
    );
    let remove = json!({"action":"relation.revoke","id":revoked.link,
        "version":revoked.accept["version"],"expected_instance":revoked.input["expected_instance"],"request_id":opaque()});
    let receipt = revoked.work(&client, &remove, 200).await;
    revoked.accept["version"] = receipt["version"].clone();
    revoked.denied(&client, "relation_revoked").await;
    assert!(now() < expiry, "setup exceeded the short grant lifetime");
    // There is no other request, store write or notification subscription
    // between these observations. Neither clock nor daemon is advanced.
    tokio::time::sleep((SHORT + Duration::from_millis(10)).saturating_sub(begin.elapsed())).await;
    assert!(now() >= expiry);
    short.denied(&client, "expired").await;
    assert_eq!(
        call(access(), &capabilities, 401).await["error"],
        "device_not_authorized"
    );
    assert_eq!(valid.work(&client, &valid.read, 200).await["entry"], entry);
    valid.work(&client, &valid.accept, 200).await;
    assert_eq!(
        valid.work(&client, &valid.input, 200).await["order_state"],
        "ACCEPTED"
    );
    let elapsed = begin.elapsed();
    daemon.kill().await.unwrap();

    let (mut restarted, client, _) = launch(&home).await;
    short.denied(&client, "expired").await;
    revoked.denied(&client, "relation_revoked").await;
    assert_eq!(valid.work(&client, &valid.read, 200).await["entry"], entry);
    assert_eq!(
        valid.work(&client, &valid.input, 200).await["order_state"],
        "ACCEPTED"
    );
    restarted.kill().await.unwrap();
    eprintln!("elapsed={elapsed:?} expiry_ms={expiry} denied=expired,relation_revoked device=200,401 control=ACCEPTED restart=verified");
}

#[tokio::test]
#[ignore = "explicit short wall-clock check, requires MPA_E2E_BIN_DIR and local sockets"]
async fn required_input_natural_expiry_without_notification() {
    tokio::time::timeout(Duration::from_secs(20), exercise())
        .await
        .expect("candidate check timed out");
}
