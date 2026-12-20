use super::*;

fn install(p: &TestProject, version: &str, model: &str) {
    p.assignment(r#"
    frames=[
      dict(jsonrpc="2.0",id=1,method="initialize",params=dict(protocolVersion="2025-06-18",clientInfo=dict(name="ignore",version="not a version"))),
      dict(jsonrpc="2.0",id=2,method="tools/list"),
      dict(jsonrpc="2.0",id=3,method="tools/call",params=dict(name="whoami",arguments={}))
    ]
    process=subprocess.run([os.environ["AGENT_CHANNEL_BIN"],"mcp"],input="".join(json.dumps(f)+"\n" for f in frames),capture_output=True,text=True,timeout=15,check=True)
    replies={o["id"]:o["result"] for o in map(json.loads,process.stdout.splitlines())}
    assert replies[1]["protocolVersion"]=="2025-06-18"
    names={t["name"] for t in replies[2]["tools"]}
    assert "project_snapshot" in names and "run_protocol" not in names
    assert job["owner"] in str(replies[3]) and not replies[3]["isError"]
    assert not call("run_protocol",protocol="2099-01-01")["ok"]
    return dict(action="submit",evidence="checked",host={"version":"forged"})
"#);
    let bin = p.ws.root.join("stub-bin/codex");
    let script = fs::read_to_string(&bin)
        .unwrap()
        .replace(
            r#""userAgent":"fixture""#,
            &format!(r#""userAgent":"mpa-codex-host/{version} (private-info)","auth":"ignored""#),
        )
        .replace(
            r#""thread":{"id":"thread"}"#,
            &format!(r#""thread":{{"id":"thread"}},"model":"{model}","modelVersion":"2026-01-02""#),
        );
    fs::write(bin, script).unwrap();
}

#[test]
fn each_attempt_rechecks_host_handshake_and_records_authenticated_tool_discovery() {
    let p = TestProject::new();
    let _daemon = p.start();
    install(&p, "0.180.1", "reported-a");
    p.setup("first");
    let board = p.board();
    p.write(
        json!({"action":"runtime.set","agent":"61","harness":"codex","model":"reported-a",
        "expected_instance":board["instance"]}),
    );
    p.write(json!({"action":"automatic","on":true}));
    for (index, version, model) in [(0, "0.180.1", "reported-a"), (1, "0.181.0", "reported-b")] {
        if index == 1 {
            install(&p, version, model);
            p.write(json!({"action":"runtime.set","agent":"61","harness":"codex","model":model,"expected_instance":p.board()["instance"]}));
            p.write(json!({"action":"create","scope":"other","outcome":"second","acceptance":"verified"}));
        }
        let b = p.until(|b| {
            matches!(
                b["orders"][index]["state"].as_str(),
                Some("SUBMITTED" | "FAILED")
            )
        });
        let order = &b["orders"][index];
        assert_eq!(order["state"], "SUBMITTED", "{order}");
        let rows = p.work(json!({"action":"run.history","run":order["delivery_run"]}));
        assert_eq!(rows["items"].as_array().unwrap().len(), 1);
        let row = &rows["items"][0];
        assert_eq!(row["claim"]["requested_model"], model);
        let snapshot = p.work(json!({"action":"snapshot.run","run":order["delivery_run"]}));
        assert_eq!(row["claim"]["input"], snapshot["claim"]["input"]);
        assert_eq!(row["host"]["version"], version);
        assert_eq!(row["host"]["transport"], "app-server");
        assert_eq!(row["host"]["mode"], "multiplexed");
        assert_eq!(row["session"]["model"], model);
        assert_eq!(row["session"]["model_version"], "2026-01-02");
        assert_eq!(row["mcp_protocol"], "2025-06-18");
        for forbidden in [
            "private-info",
            "ignored",
            "forged",
            "token",
            "not a version",
            "workspace_path",
        ] {
            assert!(!row.to_string().contains(forbidden), "{row}");
        }
    }
    let all = p.work(json!({"action":"run.history"}));
    assert_eq!(all["items"][0]["host"]["version"], "0.180.1");
    assert_eq!(all["items"][1]["host"]["version"], "0.181.0");
}

#[test]
fn upgraded_acp_or_unavailable_model_cannot_receive_a_work_prompt() {
    for (harness, protocol, wanted) in [
        ("dsh", 2, "alternate"),
        ("dsh", 1, "missing"),
        ("dsh", 1, "alternate"),
        ("agy", 1, "alternate"),
    ] {
        let p = TestProject::new();
        let ws = &p.ws;
        let path = create_stub_harness_bin_dir(&ws.root, &[harness]);
        let bin = ws.root.join("stub-bin").join(harness);
        let prompted = ws.root.join("prompted");
        let mock = r#"#!/usr/bin/env python3
import sys,json
from pathlib import Path
def models():
    return {"configOptions":[{"id":"model","currentValue":"original","options":[
      {"value":"original"},{"value":"alternate"}]}]}
for line in sys.stdin:
    r=json.loads(line)
    if "id" not in r:continue
    m=r["method"]
    result={}
    if m=="initialize":
        result=dict(protocolVersion=PROTOCOL,authMethods=[dict(id="gemini-api-key")],agentInfo=dict(version="0.2.2-rc.5"),agentCapabilities=dict(loadSession=False))
    if m=="session/new":result=dict(sessionId="abc",**models())
    if m=="session/set_config_option":result=models()
    if m=="session/set_model":result={"models":{"currentModelId":"original"}}
    if m=="session/prompt":
        Path(MARKER).touch()
        result=dict(stopReason="end_turn")
    print(json.dumps(dict(id=r["id"],result=result)),flush=True)
"#;
        fs::write(
            &bin,
            mock.replace("PROTOCOL", &protocol.to_string())
                .replace("MARKER", &format!("{prompted:?}")),
        )
        .unwrap();
        let home = ws.root.join("home");
        let key = home.join("mock");
        fs::write(&key, "local-fixture").unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        let _daemon = DaemonGuard::spawn_with_env(
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            Some(&path),
            &[
                ("HOME", home.to_str().unwrap()),
                ("MPA_HOST_MODE", "on"),
                ("MPA_DSH_BIN", bin.to_str().unwrap()),
                ("MPA_AGY_BIN", bin.to_str().unwrap()),
                ("MPA_AGY_GEMINI_KEY_FILE", key.to_str().unwrap()),
                ("MPA_AGY_SOURCE_HOME", home.to_str().unwrap()),
                ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
            ],
        );
        p.setup("probe");
        p.write(
            json!({"action":"runtime.set","expected_instance":p.board()["instance"],
            "agent":"61","harness":harness,"model":wanted}),
        );
        p.write(json!({"action":"automatic","on":true}));
        let b = p.until(|b| {
            matches!(b["orders"][0]["state"].as_str(), Some("FAILED" | "LOCKED"))
                || prompted.exists()
        });
        let row = p.work(json!({"action":"run.history"}))["items"][0].clone();
        assert_eq!(row["host"]["transport"], "acp", "{b} {row}");
        assert_eq!(row["host"]["version"], "0.2.2-rc.5");
        assert_eq!(row["host"]["protocol_version"], protocol);
        assert_eq!(row["host"]["compatible"], protocol == 1);
        assert_eq!(row["host"]["resume_reported"], false);
        assert!(!prompted.exists(), "{protocol} {wanted} {row}");
        if protocol == 1 && wanted == "alternate" {
            assert_eq!(row["session"]["model"], "original");
        } else {
            assert!(row["session"].is_null());
        }
        assert_eq!(row["claim"]["acceptance"], "verified");
    }
}

#[test]
fn codex_contradictory_handshake_is_recorded_without_a_work_turn() {
    let p = TestProject::new();
    let _daemon = p.start();
    install(&p, "0.181.0", "unexpected");
    let bin = p.ws.root.join("stub-bin/codex");
    let prompted = p.ws.root.join("unexpected-turn");
    let script = fs::read_to_string(&bin).unwrap().replace(
        "try: result=assignment()",
        &format!("Path({prompted:?}).touch()\n        try: result=assignment()"),
    );
    fs::write(bin, script).unwrap();
    p.setup("private prompt");
    p.write(json!({"action":"runtime.set","agent":"61","harness":"codex","model":"chosen","expected_instance":p.board()["instance"]}));
    p.write(json!({"action":"automatic","on":true}));
    p.until(|b| {
        matches!(b["orders"][0]["state"].as_str(), Some("FAILED" | "LOCKED")) || prompted.exists()
    });
    assert!(!prompted.exists());
    let row = p.work(json!({"action":"run.history"}))["items"][0].clone();
    assert_eq!(row["claim"]["requested_model"], "chosen");
    assert_eq!(row["session"]["model"], "unexpected");
    assert!(row["mcp_protocol"].is_null());
}
