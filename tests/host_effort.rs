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
    for (harness, bad) in [
        ("dsh", "medium"),
        ("codex", "off"),
        ("pi", "ultra"),
        ("agy", "max"),
    ] {
        let cfg = config(base, harness, "bench", Some(bad));
        assert_eq!(
            cfg.validate().unwrap_err().to_string(),
            "invalid_host_effort"
        );
    }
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
from pathlib import Path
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
        if p["configId"] == "thinking" and Path("reject").exists():
            print(json.dumps(dict(jsonrpc="2.0",id=msg["id"],error=dict(
                code=-32602, message="fixture-private"))), flush=True)
            continue
        result = dict(configOptions=options("two", value, ["off", "low"]))
        if p["configId"] == "thinking" and Path("mismatch").exists():
            result = dict(configOptions=options("two", "off", ["off", "low"]))
    if method == "session/prompt":
        Path("unexpected").touch()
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
    assert_eq!(report(&host)["effort"], "low");
    assert_eq!(report(&host)["sent_effort"], "low");
    let log = fs::read_to_string(base.join("options")).unwrap();
    assert_eq!(log, "select two\nthinking low\n".repeat(2));
    for (mode, status) in [("reject", "rejected"), ("mismatch", "mismatch")] {
        fs::write(base.join(mode), "").unwrap();
        let err = host
            .resume_session("sample", None, "do not run")
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("fixture-private"));
        assert_eq!(report(&host)["effort_status"], status);
        assert!(host.send_prompt("sample", "blocked").await.is_err());
        fs::remove_file(base.join(mode)).unwrap();
        host.resume_session("sample", None, "").await.unwrap();
        assert_eq!(report(&host)["effort_status"], "verified");
    }
    let mut denied = spec(base, Some("high"));
    denied.initial_prompt = "do not run".into();
    assert!(host.start_session(&denied).await.is_err());
    assert_eq!(report(&host)["effort_status"], "rejected");
    assert!(!fs::read_to_string(base.join("options"))
        .unwrap()
        .contains("high"));
    assert!(!base.join("unexpected").exists());
    host.stop_host().await.unwrap();
    std::env::set_var("MPA_FORCE_HEADLESS", "1");
    host.start_host(&cfg).await.unwrap();
    let result = host
        .start_session(&spec(base, Some("low")))
        .await
        .unwrap_err();
    assert_eq!(result.to_string(), "host_effort_requires_managed_session");
    host.stop_host().await.unwrap();
    std::env::remove_var("MPA_FORCE_HEADLESS");
}

fn report(host: &dyn HarnessHost) -> serde_json::Value {
    json!(host.runtime_probe().unwrap().report())
}

#[tokio::test]
async fn codex_isolates_concurrent_overrides_and_restores_frozen_sessions() {
    let _guard = ENV.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fixture(
        base,
        "MPA_CODEX_BIN",
        r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg: continue
    method, p = msg["method"], msg["params"]
    result = {}
    if method == "initialize":
        result = dict(userAgent="codex-cli/0.179.0")
    if method == "model/list":
        result = dict(data=[dict(model="bench", supportedReasoningEfforts=[
            dict(reasoningEffort=v) for v in ["low", "medium", "high"]])])
    if method in ["thread/start", "thread/resume"]:
        level = p["config"].get("model_reasoning_effort")
        with open("levels", "a") as log: print(method, level, file=log)
        result = dict(model=p["model"],thread=dict(id="local"))
        if not Path("missing").exists():
            result["reasoningEffort"] = "medium" if Path("mismatch").exists() else level
    if method == "turn/start":
        with open("turns", "a") as log: print(p.get("effort"), file=log)
        result = dict(turn=dict(id="turn"))
    print(json.dumps(dict(id=msg["id"],result=result)), flush=True)
"#,
    );
    let source = base.join("daily");
    fs::create_dir(&source).unwrap();
    let original = "model_reasoning_effort = \"medium\"\n";
    fs::write(source.join("config.toml"), original).unwrap();
    std::env::set_var("MPA_CODEX_SOURCE_HOME", &source);
    std::env::set_var("MPA_CODEX_SUBAGENT_REASONING_EFFORT", "max");
    let first = agent_channel::orchestrator::CodexHost::new(HostRole::Subagent);
    let second = agent_channel::orchestrator::CodexHost::new(HostRole::Subagent);
    let cfg = config(base, "codex", "bench", Some("low"));
    let mut other = config(base, "codex", "bench", Some("high"));
    other.agent_id = "8722".into();
    tokio::try_join!(first.start_host(&cfg), second.start_host(&other)).unwrap();
    let a = spec(base, None);
    let b = spec(base, None);
    tokio::try_join!(first.start_session(&a), second.start_session(&b)).unwrap();
    for (host, value) in [(&first, "low"), (&second, "high")] {
        let config = fs::read_to_string(host.config_toml_path().unwrap()).unwrap();
        assert!(config.contains(&format!("model_reasoning_effort = \"{value}\"")));
        assert_eq!(report(host)["sent_effort"], value);
        assert_eq!(report(host)["effort"], value);
        assert_eq!(report(host)["effort_status"], "verified");
    }
    second.stop_host().await.unwrap();
    first.stop_host().await.unwrap();
    std::env::remove_var("MPA_CODEX_SUBAGENT_REASONING_EFFORT");
    let reset = config(base, "codex", "bench", None);
    first.start_host(&reset).await.unwrap();
    let config = fs::read_to_string(first.config_toml_path().unwrap()).unwrap();
    assert!(config.contains(original));
    first
        .resume_session("sample", None, "continue")
        .await
        .unwrap();
    assert_eq!(report(&first)["effort"], "low");
    first.send_prompt("sample", "again").await.unwrap();
    fs::write(base.join("missing"), "").unwrap();
    first
        .start_session(&spec(base, Some("high")))
        .await
        .unwrap();
    assert_eq!(report(&first)["sent_effort"], "high");
    assert!(report(&first)["effort"].is_null());
    assert_eq!(report(&first)["effort_status"], "unverified");
    fs::remove_file(base.join("missing")).unwrap();
    fs::write(base.join("mismatch"), "").unwrap();
    let mut mismatch = spec(base, Some("low"));
    mismatch.initial_prompt = "must not be sent".into();
    assert!(first.start_session(&mismatch).await.is_err());
    assert_eq!(report(&first)["effort_status"], "mismatch");
    assert!(first.send_prompt("sample", "blocked").await.is_err());
    let mut unlisted = spec(base, Some("max"));
    unlisted.initial_prompt = "must not be sent".into();
    assert!(first.start_session(&unlisted).await.is_err());
    assert_eq!(report(&first)["effort_status"], "rejected");
    first.stop_host().await.unwrap();
    assert_eq!(
        fs::read_to_string(base.join("turns")).unwrap(),
        "low\nlow\n"
    );
    assert_eq!(
        fs::read_to_string(source.join("config.toml")).unwrap(),
        original
    );
}

#[tokio::test]
async fn agy_requires_exact_native_ids_for_this_login_and_version() {
    let _guard = ENV.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fixture(
        base,
        "MPA_AGY_BIN",
        r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg: continue
    method, p = msg["method"], msg["params"]
    result = {}
    if method == "initialize":
        version = "1.6.0" if Path("older").exists() else "1.6.1"
        result = dict(protocolVersion=1,agentInfo=dict(version=version),
                      authMethods=[dict(id="gemini-api-key")])
    if method in ["session/new","session/resume"]:
        result = dict(sessionId="local",models=dict(currentModelId="gemini-3.1-pro-high",
            availableModels=[dict(modelId=v) for v in [
                "gemini-3.1-pro-high", "gemini-3.1-pro-low", "standalone-low"]]))
    if method == "session/set_model":
        with open("choices","a") as log: print(p["modelId"],file=log)
        if Path("mismatch").exists(): result = dict(modelId="gemini-3.1-pro-high")
        elif not Path("missing").exists(): result = dict(modelId=p["modelId"])
    if method == "session/prompt":
        Path("unexpected").touch()
    print(json.dumps(dict(jsonrpc="2.0",id=msg["id"],result=result)), flush=True)
"#,
    );
    let key = base.join("key");
    fs::write(&key, "test-disposable").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    std::env::set_var("MPA_AGY_GEMINI_KEY_FILE", key);
    std::env::set_var("MPA_AGY_SOURCE_HOME", base);
    let host = agent_channel::orchestrator::AgyHost::new(HostRole::Subagent);
    let cfg = config(base, "agy", "gemini-3.1-pro-low", Some("low"));
    host.start_host(&cfg).await.unwrap();
    host.start_session(&spec(base, None)).await.unwrap();
    assert_eq!(report(&host)["effort"], "low");
    assert_eq!(report(&host)["sent_effort"], "low");
    host.stop_host().await.unwrap();
    host.start_host(&cfg).await.unwrap();
    host.resume_session("sample", None, "").await.unwrap();
    for (model, level) in [
        ("standalone-low", "low"),
        ("gemini-3.1-pro-low", "high"),
        ("gemini-4-neon-low", "low"),
    ] {
        let mut invalid = spec(base, Some(level));
        invalid.model = Some(model.into());
        invalid.initial_prompt = "do not run".into();
        assert!(host.start_session(&invalid).await.is_err());
        assert_eq!(report(&host)["effort_status"], "rejected");
    }
    fs::write(base.join("missing"), "").unwrap();
    host.start_session(&spec(base, None)).await.unwrap();
    assert_eq!(report(&host)["effort_status"], "unverified");
    assert!(report(&host)["effort"].is_null());
    assert_eq!(report(&host)["sent_effort"], "low");
    fs::write(base.join("mismatch"), "").unwrap();
    assert!(host
        .resume_session("sample", None, "do not run")
        .await
        .is_err());
    assert_eq!(report(&host)["effort_status"], "mismatch");
    assert!(host.send_prompt("sample", "blocked").await.is_err());
    host.stop_host().await.unwrap();
    assert_eq!(
        fs::read_to_string(base.join("choices")).unwrap(),
        "gemini-3.1-pro-low\n".repeat(4)
    );
    assert!(!base.join("unexpected").exists());
    fs::write(base.join("older"), "").unwrap();
    host.start_host(&cfg).await.unwrap();
    assert!(host.start_session(&spec(base, None)).await.is_err());
    host.stop_host().await.unwrap();
    fs::remove_file(base.join("mismatch")).unwrap();
    let legacy = config(base, "agy", "gemini-3.1-pro-low", None);
    host.start_host(&legacy).await.unwrap();
    host.start_session(&spec(base, None)).await.unwrap();
    assert!(report(&host)["effort"].is_null());
    host.stop_host().await.unwrap();
}

#[test]
fn pi_bridge_rejects_conflicting_or_clamped_levels_before_any_prompt() {
    let result = std::process::Command::new("python3")
        .arg("-B")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/e2e/pi_effort.py"))
        .status()
        .unwrap();
    assert!(result.success());
}

#[tokio::test]
async fn pi_checks_the_sdk_reply_for_legacy_spec_explicit_levels_and_resume() {
    let _guard = ENV.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fixture(
        base,
        "MPA_PI_HOST_SCRIPT",
        r#"
const fs = require("node:fs");
const readline = require("node:readline");
console.log(JSON.stringify({type:"ready"}));
readline.createInterface({input:process.stdin}).on("line", line => {
  const q = JSON.parse(line);
  const reply = {type:"response",id:q.id,ok:true};
  if (q.type === "start_session" || q.type === "resume_session") {
    const sent = q.effort ?? (q.model === "example/bench:low" ? "low" : null);
    if (!fs.existsSync("old")) reply.sent_effort = sent;
    Object.assign(reply, {model:"bench",provider:"example",external_session_id:"fixture",
       effort:fs.existsSync("mismatch") ? "off" : sent ?? "medium"});
  }
  if (q.type === "send_prompt") fs.writeFileSync("unexpected", "");
  console.log(JSON.stringify(reply));
  if (q.type === "shutdown") process.exit(0);
});
"#,
    );
    std::env::set_var("MPA_PI_SOURCE_AGENT_DIR", base);
    let host = agent_channel::orchestrator::PiHost::new(HostRole::Subagent);
    let cfg = config(base, "pi", "example/bench", None);
    host.start_host(&cfg).await.unwrap();
    host.start_session(&spec(base, None)).await.unwrap();
    assert_eq!(report(&host)["effort"], "medium");
    assert!(report(&host)["sent_effort"].is_null());
    let mut legacy = spec(base, None);
    legacy.model = Some("example/bench:low".into());
    host.start_session(&legacy).await.unwrap();
    assert_eq!(report(&host)["sent_effort"], "low");
    host.start_session(&spec(base, Some("high"))).await.unwrap();
    assert_eq!(report(&host)["effort"], "high");
    host.stop_host().await.unwrap();
    host.start_host(&cfg).await.unwrap();
    host.resume_session("sample", None, "").await.unwrap();
    assert_eq!(report(&host)["sent_effort"], "high");
    fs::write(base.join("mismatch"), "").unwrap();
    assert!(host
        .resume_session("sample", None, "do not run")
        .await
        .is_err());
    assert_eq!(report(&host)["effort_status"], "mismatch");
    assert!(host.send_prompt("sample", "blocked").await.is_err());
    fs::remove_file(base.join("mismatch")).unwrap();
    fs::write(base.join("old"), "").unwrap();
    assert!(host
        .resume_session("sample", None, "do not run")
        .await
        .is_err());
    assert_eq!(report(&host)["effort_status"], "rejected");
    assert!(!base.join("unexpected").exists());
    host.stop_host().await.unwrap();
}

/// The opt-in launcher starts two subprocesses of this test with fresh
/// environments. Neither the test nor the CLI needs an operator login.
#[tokio::test]
#[ignore = "set MPA_TEST_HOST to an installed CLI and run with --ignored"]
async fn real_subagent_effort() {
    use agent_channel::orchestrator::{
        host::{DefaultHostFactory, HostEvent, HostFactory},
        sources::{import_source, SourceKind},
    };
    use std::{env, process::Command, time::Duration};

    let kind = env::var("MPA_TEST_HOST").expect("MPA_TEST_HOST=codex|dsh|pi|agy");
    let source = match kind.as_str() {
        "codex" => SourceKind::Codex,
        "dsh" => SourceKind::Dsh,
        "pi" => SourceKind::Pi,
        "agy" => SourceKind::AgyGemini,
        _ => panic!("unsupported test harness"),
    };
    let Ok(fixture) = env::var("MPA_TEST_FIXTURE") else {
        let binary = env::current_exe().unwrap();
        let tmp = tempfile::tempdir_in(binary.parent().unwrap()).unwrap();
        let status = Command::new("python3")
            .arg("-B")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/e2e/subagent_effort.py"))
            .arg(kind)
            .arg(binary)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", tmp.path())
            .current_dir(tmp.path())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };

    let input: serde_json::Value = serde_json::from_str(&fixture).unwrap();
    let model = input["model"].as_str().unwrap();
    let level = input["level"].as_str().unwrap();
    let shorthand = input["shorthand"] == true;
    let root = env::current_dir().unwrap();
    let mut cfg = config(&root, &kind, model, (!shorthand).then_some(level));
    cfg.agent_id = input["owner"].as_str().unwrap().into();
    // The test loads the exec tool list in process. No operator daemon is contacted.
    cfg.exec_socket = None;
    cfg.working_dir = root.join("workspace");
    fs::create_dir(&cfg.working_dir).unwrap();
    cfg.model = Some("captain-only".into());
    cfg.effort = Some(if level == "low" { "high" } else { "low" }.into());
    cfg.source_ref = Some(
        import_source(
            &cfg.state_dir,
            source,
            "loopback",
            &root.join("login"),
            None,
        )
        .unwrap()
        .source_ref,
    );
    let host = DefaultHostFactory::new().create(cfg.harness, HostRole::Subagent);
    let mut session = spec(&cfg.working_dir, None);
    session.initial_prompt = "Reply briefly. Do not call tools.".into();
    for resume in [false, true] {
        if resume {
            // The saved session must beat a new, incompatible host default.
            if shorthand {
                cfg.sub_model = Some(format!("fixture/bench:{}", cfg.effort.as_deref().unwrap()));
            } else {
                cfg.sub_effort.clone_from(&cfg.effort);
            }
        }
        host.start_host(&cfg).await.unwrap();
        let mut events = host.subscribe_events();
        if resume {
            host.resume_session("sample", None, "Continue briefly.")
                .await
                .unwrap();
        } else {
            host.start_session(&session).await.unwrap();
        }
        let evidence = report(host.as_ref());
        if matches!(kind.as_str(), "codex" | "pi") || !evidence["sent_effort"].is_null() {
            assert_eq!(evidence["sent_effort"], level);
        }
        if evidence["effort_status"] == "unverified" {
            assert_eq!(kind, "agy");
            assert!(evidence["effort"].is_null());
            assert_eq!(evidence["sent_effort"], level);
        } else {
            assert_eq!(evidence["effort_status"], "verified");
            assert_eq!(evidence["effort"], level);
            assert_eq!(evidence["model"], input["native"]);
        }
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.unwrap() {
                    HostEvent::Completed { .. } => return,
                    HostEvent::Failed { .. } | HostEvent::HostExited { .. } => {
                        panic!("turn failed")
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        host.stop_host().await.unwrap();
    }
}
