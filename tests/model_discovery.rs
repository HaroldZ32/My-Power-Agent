use agent_channel::{admin::ADMIN_SOCK_FILE, admin_client::AdminClient};
use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
};

struct Stop(Child);
impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn isolated_discovery_is_bounded_coalesced_and_cannot_assign_or_authenticate() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let bin = root.join("codex");
    let log = root.join("calls");
    fs::write(&bin,r#"#!/bin/sh
set -eu
test -z "${MPA_SESSION_NONCE:-}" && test -z "${AGENT_CHANNEL_TOKEN:-}" || exit 6
if [ "$1" = "--version" ]; then echo "codex-cli 0.180.1"; exit; fi
test "$1" = app-server
test "$HOME" = "$CODEX_HOME"
echo start >> "$(dirname "$0")/calls"
sleep 0.2
read -r first
echo '{"id":1,"result":{"codexHome":"/secret/home","privateKey":"IGNORE"}}'
read -r notification
read -r second
case "$second" in
    *model/list*) echo '{"id":2,"result":{"data":[{"model":"sample","displayName":"IGNORE","supportedReasoningEfforts":[{"reasoningEffort":"low"},{"reasoningEffort":"high","description":"IGNORE"},{"reasoningEffort":"sk-hidden"}],"defaultReasoningEffort":"low"},{"id":"sample"},{"id":"sk-hidden"},{"id":"/private/home"}]}}' ;;
    *) exit 9 ;;
esac
"#).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let state = root.join("state");
    let mut server = Stop(
        Command::new(env!("CARGO_BIN_EXE_agent-channel"))
            .env_clear()
            .current_dir(root)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", root)
            .env("MPA_CODEX_BIN", &bin)
            .env("MPA_PI_BIN", root.join("missing"))
            .env("MPA_NODE_BIN", root.join("missing"))
            .env("MPA_PI_HOST_SCRIPT", &bin)
            .env("PI_PACKAGE_DIR", root.join("package"))
            .env("MPA_PI_SOURCE_AGENT_DIR", root.join("daily"))
            .env("MPA_SESSION_NONCE", "never-export")
            .env("AGENT_CHANNEL_TOKEN", "never-export")
            .env("AGENT_CHANNEL_STATE_DIR", &state)
            .env("AGENT_MEMORY_DIR", root.join("memory"))
            .env("MPA_DATA_DIR", root.join("data"))
            .arg("serve")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    let mut errors = BufReader::new(server.0.stderr.take().unwrap());
    errors.read_line(&mut line).unwrap();
    assert!(line.starts_with("Listening"), "{line}");
    let local = AdminClient::connect_unix(state.join(ADMIN_SOCK_FILE));
    let before = local.models(json!({"action":"list"})).await.unwrap();
    assert!(before["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("models.discover.v1")));
    let req = json!({"action":"discover","harness":"codex","scene":"work","role":"member"});
    let (a, b) = tokio::join!(local.models(req.clone()), local.models(req.clone()));
    let result = a.unwrap();
    assert_eq!(result, b.unwrap());
    assert_eq!(result["scope"], "partial");
    assert_eq!(result["host_version"], "0.180.1");
    assert_eq!(result["models"].as_array().unwrap().len(), 1);
    assert_eq!(result["models"][0]["selection"], "sample");
    let capability = &result["models"][0]["effort"];
    assert_eq!(capability["kind"], "parameter");
    assert_eq!(capability["levels"], json!(["low", "high"]));
    assert_eq!(capability["default"], "low");
    assert_eq!(capability["evidence"], "codex.model/list");
    assert_eq!(result["models"][0]["verified_ms"], json!(null));
    for secret in ["IGNORE", "/secret", "/private", "sk-hidden", "never-export"] {
        assert!(!result.to_string().contains(secret))
    }
    assert_eq!(fs::read_to_string(&log).unwrap(), "start\n");
    let source = root.join(".codex");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("config.toml"),
        "model_provider = \"fixture\"\nmodel = \"configured\"\n",
    )
    .unwrap();
    let changed = local.models(req.clone()).await.unwrap();
    assert_eq!(changed["models"][0]["provider"], "fixture");
    assert_eq!(changed["models"][0]["selection"], "configured");
    assert_eq!(changed["models"][0]["effort"]["kind"], "unknown");
    assert_eq!(fs::read_to_string(&log).unwrap(), "start\nstart\n");
    let missing = local
        .models(json!({"action":"discover","harness":"pi"}))
        .await
        .unwrap();
    assert_eq!(missing["reason"], "host_not_installed");
    // A separately installed launcher needs both SDK override lookups.
    // They must not redirect the isolated auth store or receive a nonce.
    let launcher = root.join("missing");
    fs::write(
        &launcher,
        r#"#!/bin/sh
set -eu
if [ "$1" = "--version" ]; then echo 1.10.0; exit; fi
test "$2" = --discover-models
test "$PI_PACKAGE_DIR" = "$(dirname "$0")/package"
test "$MPA_PI_SOURCE_AGENT_DIR" = "$(dirname "$0")/daily"
test "$PI_CODING_AGENT_DIR" = "$HOME"
test "$PI_CODING_AGENT_DIR" != "$MPA_PI_SOURCE_AGENT_DIR"
test -z "${MPA_SESSION_NONCE:-}"
echo '{"models":[{"provider":"custom","id":"choice"}]}'
"#,
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let split = local
        .models(json!({"action":"discover","harness":"pi"}))
        .await
        .unwrap();
    assert_eq!(split["models"][0]["selection"], "custom/choice");
    assert!(local
        .models(json!({"action":"discover","harness":"pi","source_ref":{}}))
        .await
        .is_err());
    assert!(local
        .models(json!({"action":"discover","harness":"pi","role":"subagent","scene":"meeting"}))
        .await
        .is_err());
    let files = root.join("input");
    fs::create_dir(&files).unwrap();
    fs::write(files.join("doc"), "snapshot").unwrap();
    let preview = local
        .snapshots(json!({"action":"preview_import","project":"sample","location":files}))
        .await
        .unwrap();
    local.snapshots(json!({"action":"import","project":"sample","location":files,"request_id":"discovery-import","digest":preview["digest"]})).await.unwrap();
    let board = local
        .work("sample", json!({"action":"list"}))
        .await
        .unwrap();
    assert!(board["project_version"].is_object());
    for (role, scene, expected) in [
        ("captain", "resident", "resident"),
        ("subagent", "resident", "resident"),
        ("member", "work", "snapshot"),
    ] {
        let mut request = json!({"action":"discover","project":"sample","instance":board["instance"],
            "harness":"pi","role":role,"scene":scene});
        let response = local.models(request.clone()).await.unwrap();
        assert_eq!(response["scene"], expected);
        assert_eq!(response["models"][0]["selection"], "custom/choice");
        request["instance"] = json!("replaced");
        assert!(local.models(request).await.is_err());
    }
    fs::write(&bin, "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(local.models(req).await.unwrap()["scope"], "current_only");
    assert_eq!(
        before,
        local.models(json!({"action":"list"})).await.unwrap()
    );
    assert!(local.list_orchestrator_agents().await.unwrap().is_empty());
}
