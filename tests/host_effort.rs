//! Process-level tests of the host boundary. Use wire snapshots so old state
//! and new overrides both pass through the real deserializers.
use agent_channel::orchestrator::{
    dsh::DshHost,
    host::{HarnessHost, HostConfig, HostRole, SessionSpec},
};
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use tokio::sync::Mutex;

static ENV: Mutex<()> = Mutex::const_new(());

fn config(base: &Path, harness: &str, model: &str, level: Option<&str>) -> HostConfig {
    serde_json::from_value(json!({
        "harness": harness, "role": "subagent", "agent_id": "8721", "project": "effort",
        "working_dir": base, "state_dir": base.join("state"), "data_dir": base.join("data"),
        "model": model, "sub_model": model, "effort": "high", "sub_effort": level,
        "mcp_bin": env!("CARGO_BIN_EXE_agent-channel"), "exec_socket": base.join("exec.sock"),
        "channel_env": {}
    }))
    .unwrap()
}

fn spec(base: &Path, level: Option<&str>) -> SessionSpec {
    serde_json::from_value(json!({
        "session_id":"sample", "role":"subagent", "subagent_role":"reader",
        "effort": level, "working_dir": base, "system_prompt":"", "initial_prompt":""
    }))
    .unwrap()
}

fn fixture(base: &Path, key: &str, script: &str) {
    let path = base.join("fixture");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    std::env::set_var("HOME", base);
    std::env::set_var(key, path);
    std::env::remove_var("MPA_FORCE_HEADLESS");
}

#[test]
fn host_and_session_snapshots_keep_independent_effort_choices() {
    let base = Path::new(".");
    let cfg = json!(config(base, "codex", "bench", Some("low")));
    assert_eq!(cfg["effort"], "high");
    assert_eq!(cfg["sub_effort"], "low");
    assert_eq!(json!(spec(base, Some("low")))["effort"], "low");
    let mut old = cfg;
    old.as_object_mut().unwrap().remove("effort");
    old.as_object_mut().unwrap().remove("sub_effort");
    let restored = serde_json::from_value::<HostConfig>(old.clone()).unwrap();
    assert_eq!(json!(restored), old);
}

#[tokio::test]
async fn dsh_uses_the_new_models_options_on_start_and_resume() {
    let _guard = ENV.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fixture(
        base,
        "MPA_DSH_BIN",
        r#"#!/usr/bin/env python3
import json, sys
def options(model, value, levels):
    return [
        dict(id="select", category="model", currentValue=model, options=[
            dict(value="one"), dict(value="two")]),
        dict(id="thinking", category="thought_level", currentValue=value,
             options=[dict(value=x) for x in levels])]
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg: continue
    method, p = msg["method"], msg["params"]
    result = {}
    if method == "initialize":
        result = dict(protocolVersion=1)
    if method in ["session/new", "session/resume"]:
        result = dict(sessionId="local", configOptions=options("one", "low", ["high", "low"]))
    if method == "session/set_config_option":
        with open("options", "a") as log: print(p["configId"], p["value"], file=log)
        value = "off" if p["value"] == "two" else p["value"]
        result = dict(configOptions=options("two", value, ["off", "low"]))
    print(json.dumps(dict(jsonrpc="2.0",id=msg["id"],result=result)), flush=True)
"#,
    );
    std::env::set_var("MPA_DSH_SOURCE_HOME", base);
    std::env::set_var("MPA_DSH_REASONING_EFFORT", "high");
    let host = DshHost::new(HostRole::Subagent);
    let cfg = config(base, "dsh", "two", Some("low"));
    host.start_host(&cfg).await.unwrap();
    host.start_session(&spec(base, Some("low"))).await.unwrap();
    host.resume_session("sample", None, "").await.unwrap();
    host.stop_host().await.unwrap();
    let log = fs::read_to_string(base.join("options")).unwrap();
    assert_eq!(log, "select two\nthinking low\n".repeat(2));
}
