use super::*;
use agent_channel::admin_client::AdminClient;

async fn role_project() -> (TestProject, DaemonGuard, AdminClient) {
    let p = TestProject::new();
    let script = HOST.replace(
        r#"if method=="thread/start":emit(id=r["id"],result={"thread":{"id":"thread"}})"#,
        r#"if method=="model/list":
        levels=[] if Path(__file__).with_name("reject").exists() else ["high"]
        emit(id=r["id"],result=dict(data=[dict(model="bench",supportedReasoningEfforts=[dict(reasoningEffort=v) for v in levels])]))
    elif method=="thread/start":
        level="low" if Path(__file__).with_name("mismatch").exists() else "high"
        emit(id=r["id"],result=dict(thread=dict(id="thread"),model="bench",reasoningEffort=level))"#,
    ).replace("try: result=assignment()",r#"with Path(__file__).with_name("prompts").open("a") as f: print("prompt",file=f)
        try: result=dict(answer="opaque",suggestions=["opaque"]) if os.environ.get("MPA_PROJECT_ROLE")=="secretary" else dict(choice="staff")"#);
    fs::write(p.ws.root.join("stub-bin/codex"), script).unwrap();
    let daemon = p.start();
    let client = AdminClient::connect_unix(p.ws.state_dir().join("admin.sock"));
    client
        .create_project("team", &p.source, false)
        .await
        .unwrap();
    (p, daemon, client)
}

#[tokio::test]
async fn manager_rechecks_appointment_after_handshake_before_sending_project_data() {
    use tokio::io::AsyncWriteExt;

    let (p, _daemon, c) = role_project().await;
    let bin = p.ws.root.join("stub-bin");
    let gate = tokio::net::UnixListener::bind(bin.join("gate")).unwrap();
    // Hold the initialize reply until the administration request has committed.
    let script = fs::read_to_string(bin.join("codex")).unwrap().replace(
        r#"    method=r.get("method")"#,
        r#"    method=r.get("method")
    if method=="initialize":
        import socket
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as gate:
            gate.settimeout(10)
            gate.connect(str(Path(__file__).with_name("gate")))
            assert gate.recv(1)==b"1"
    elif method=="thread/start":
        Path(__file__).with_name("opened").touch()
    elif method=="turn/start" and Path(__file__).with_name("recommend").exists():
        assert os.environ["MPA_PROJECT_ROLE"]=="manager_coordination"
        assert call("whoami")["agent_id"]=="91"
        assert call("secretary_context")["error"]=="service_operation_denied"
        assert call("manager_submit",choice="repair",issue_id="other")["error"]=="service_operation_denied"
        assert call("manager_submit",choice="wait")["status"]=="recommended"
        assert call("manager_submit",choice="move")["error"]=="service_operation_denied""#,
    );
    fs::write(bin.join("codex"), script).unwrap();
    c.spawn_orchestrator_agent("91", "advisor").await.unwrap();
    // Surface a real two-project demand without enabling the worker loop.
    c.create_project("other", &p.ws.repo_dir("other"), false)
        .await
        .unwrap();
    c.spawn_orchestrator_agent("92", "leader").await.unwrap();
    for project in ["team", "other"] {
        for (version, mut command) in [
            json!({"action":"enable"}),
            json!({"action":"join","agent":"92","harness":"codex"}),
            json!({"action":"leader","agent":"92"}),
            json!({"action":"create","outcome":"fixture","scope":"fixture","acceptance":"fixture"}),
        ]
        .into_iter()
        .enumerate()
        {
            command["version"] = json!(version);
            command["request_id"] = json!(format!("setup-{project}-{version}"));
            c.work(project, command).await.unwrap();
        }
    }
    // One already-claimed order keeps the worker occupied while the
    // manager observes its competing demand. No worker shares the gate.
    p.db().execute_batch("BEGIN;
        INSERT INTO work_runs(id,project,owner,order_id,started_ms)
          SELECT 'claimed',project,'92',body->>'$.orders[0].id',0 FROM work_boards WHERE project='team';
        UPDATE work_boards SET body=json_set(body,'$.orders[0].state','RUNNING','$.orders[0].run','claimed')
          WHERE project='team';
        UPDATE order_dispatch SET intent='execute' WHERE intent='queued';
        COMMIT;").unwrap();
    let configure = || async {
        let status = c.secretary(json!({"action":"status"})).await.unwrap();
        c.secretary(
            json!({"action":"profile","role":"manager","version":status["version"],
            "profile":{"harness":"codex","model":"bench","effort":"high"}}),
        )
        .await
        .unwrap();
    };
    configure().await;
    for case in [
        "reappoint",
        "dismiss",
        "expire",
        "identity",
        "policy",
        "current",
        "recommend",
    ] {
        let manager = c.director(json!({"action":"manager"})).await.unwrap();
        let mut appoint = json!({"action":"appoint","agent":"91","projects":["team","other"],
            "epoch":manager["epoch"],"level":1,"expires_ms":4102444800000i64});
        let term = c.director(appoint.clone()).await.unwrap();
        let old = json!({"action":"advise","project":"team","request_id":case,"text":case});
        assert_eq!(
            c.director(old).await.unwrap_err(),
            "HTTP 409: upgrade_required_use_project_assistant"
        );
        let refresh = json!({"action":"refresh","project":"team","request_id":case,"seq":1});
        assert_eq!(
            c.director(refresh).await.unwrap_err(),
            "HTTP 409: upgrade_required_use_project_assistant"
        );
        let list = c
            .director(json!({"action":"coordination.list"}))
            .await
            .unwrap();
        let problem = &list["conflicts"][0]["problem"];
        assert!(problem.is_string(), "{list}");
        let advice = c.director(
            json!({"action":"coordination.review","epoch":term["epoch"],"problem":problem}),
        );
        let during_handshake = async {
            let (mut host, _) = tokio::time::timeout(Duration::from_secs(10), gate.accept())
                .await
                .expect("manager did not initialize")
                .unwrap();
            match case {
                "reappoint" => {
                    appoint["epoch"] = term["epoch"].clone();
                    c.director(appoint).await.unwrap();
                }
                "dismiss" => {
                    c.director(json!({"action":"dismiss","epoch":term["epoch"]})).await.unwrap();
                }
                "expire" => assert_eq!(p.db().execute(
                    "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1)", []
                ).unwrap(), 1),
                "identity" => assert_eq!(p.db().execute(
                    "UPDATE person_profiles SET identity=lower(hex(randomblob(16))) WHERE agent='91'", []
                ).unwrap(), 1),
                "policy" => configure().await,
                "current" => {},
                "recommend" => fs::write(bin.join("recommend"),"").unwrap(),
                _ => unreachable!(),
            }
            host.write_all(b"1").await.unwrap();
        };
        let (reply, ()) = tokio::join!(advice, during_handshake);
        if case == "recommend" {
            let reply = reply.unwrap();
            assert_eq!(reply["status"], "suggestion", "{reply}");
            assert_eq!(reply["choice"], "wait");
            assert_eq!(
                fs::read_to_string(bin.join("prompts")).unwrap(),
                "prompt\nprompt\n"
            );
        } else if case == "current" {
            let reply = reply.unwrap();
            // A JSON-shaped final answer without an authenticated tool call
            // does not become a recommendation.
            assert_eq!(reply["status"], "unavailable", "{reply}");
            assert_eq!(reply["reason"], "manager_recommendation_required");
            assert!(bin.join("opened").exists());
            assert_eq!(fs::read_to_string(bin.join("prompts")).unwrap(), "prompt\n");
        } else {
            assert!(!bin.join("prompts").exists(), "{case}: stale prompt sent");
            assert!(!bin.join("opened").exists(), "{case}: stale session opened");
            if let Ok(row) = reply {
                assert_eq!(row["status"], "unavailable", "{case}: {row}");
            }
        }
        let sessions = p.ws.state_dir().join("service-hosts/manager");
        assert_eq!(fs::read_dir(sessions).unwrap().count(), 0, "{case}");
    }
}

#[tokio::test]
async fn service_effort_failure_supersedes_previous_verification_without_a_prompt() {
    let (p, _daemon, c) = role_project().await;
    let status = c.secretary(json!({"action":"status"})).await.unwrap();
    c.secretary(
        json!({"action":"profile","role":"secretary","version":status["version"],
        "profile":{"harness":"codex","model":"bench","effort":"high"}}),
    )
    .await
    .unwrap();
    let caps = c
        .conversation(json!({"action":"capabilities","project":"team"}))
        .await
        .unwrap();
    for expected in ["verified", "mismatch", "rejected"] {
        if expected != "verified" {
            fs::write(
                p.ws.root.join("stub-bin").join(if expected == "rejected" {
                    "reject"
                } else {
                    "mismatch"
                }),
                "",
            )
            .unwrap();
        }
        let reply = c
            .conversation(
                json!({"action":"chat","use_host":true,"project":"team","text":expected,"request_id":expected,
                "expected_instance":caps["instance"],"expected_policy_version":caps["policy_version"],
                "team_read":true,"project_read":true}),
            )
            .await.unwrap();
        if expected == "verified" {
            assert_eq!(reply["status"], "done", "{reply}");
            assert!(reply["suggestions"].is_null());
            // Even a well-formed legacy suggestions envelope is plain text.
            assert_eq!(
                serde_json::from_str::<Value>(reply["summary"].as_str().unwrap()).unwrap(),
                json!({"answer":"opaque","suggestions":["opaque"]})
            );
        } else {
            assert_eq!(reply["status"], "interrupted", "{reply}");
            let reason = if expected == "mismatch" {
                "host_effort_mismatch"
            } else {
                "host_effort_not_offered"
            };
            assert_eq!(reply["reason"], reason);
        }
        let state = c.models(json!({"action":"service.list"})).await.unwrap();
        let obs = &state["runtime_observations"]["secretary"];
        assert_eq!(obs["requested_effort"], "high");
        assert_eq!(obs["effort_status"], expected, "{obs}");
        if expected == "rejected" {
            assert!(obs["sent_effort"].is_null() && obs["effort"].is_null());
        } else {
            assert_eq!(obs["sent_effort"], "high");
            assert_eq!(
                obs["effort"],
                if expected == "verified" {
                    "high"
                } else {
                    "low"
                }
            );
        }
        assert_eq!(
            fs::read_to_string(p.ws.root.join("stub-bin/prompts")).unwrap(),
            "prompt\n"
        );
    }
}

#[tokio::test]
async fn resident_effort_failure_records_the_current_launch_without_a_prompt() {
    let (p, _daemon, c) = role_project().await;
    c.spawn_orchestrator_agent("91", "lead").await.unwrap();
    p.cli(
        MPA_AGENT_BIN,
        &[
            "--json",
            "hire",
            "--harness",
            "codex",
            "--id",
            "91",
            "--project",
            "team",
            "--leader",
            "--model",
            "bench",
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while p.cli(MPA_AGENT_BIN, &["--json", "status", "--id", "91"])["agent"]["lifecycle_status"]
        != "idle"
    {
        assert!(Instant::now() < deadline, "resident did not return to idle");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let list = json!({"action":"resident.list","project":"team"});
    let before = c.models(list.clone()).await.unwrap();
    let original = &before["runtime_observations"]["91"];
    assert_eq!(original["effort_status"], "verified", "{original}");
    fs::write(p.ws.root.join("stub-bin/mismatch"), "").unwrap();
    let mut request = json!({"action":"resident.preview","project":"team","expected_instance":before["instance"],
        "version":before["version"],"changes":[{"agent":"91","harness":"codex","model":"bench","effort":"high"}]});
    let preview = c.models(request.clone()).await.unwrap();
    assert!(preview["effects"][0].get("observation").is_none());
    let review = request.clone();
    request["action"] = json!("resident.apply");
    request["preview"] = preview["preview"].clone();
    request["request_id"] = json!("resident-mismatch");
    let receipt = c.models(request.clone()).await.unwrap();
    assert_eq!(receipt["effects"][0]["result"], "degraded", "{receipt}");
    let state = c.models(list.clone()).await.unwrap();
    let obs = &state["runtime_observations"]["91"];
    assert_eq!(obs["effort_status"], "mismatch", "{obs}");
    assert_ne!(obs["run"], original["run"]);
    assert_eq!(obs["requested_effort"], "high");
    assert_eq!(obs["sent_effort"], "high");
    assert_eq!(obs["effort"], "low");
    assert_eq!(receipt["effects"][0]["observation"], *obs);
    let bin = p.ws.root.join("stub-bin");
    fs::write(bin.join("reject"), "").unwrap();
    assert!(c.restart_orchestrator_agent("91").await.is_err());
    let rejected = c.models(list.clone()).await.unwrap();
    let last = &rejected["runtime_observations"]["91"];
    assert_eq!(last["effort_status"], "rejected", "{last}");
    assert_eq!(last["requested_effort"], "high");
    assert!(last["sent_effort"].is_null() && last["effort"].is_null());
    assert_ne!(last["run"], obs["run"]);
    assert_eq!(fs::read_to_string(bin.join("prompts")).unwrap(), "prompt\n");
    fs::remove_file(bin.join("mismatch")).unwrap();
    fs::remove_file(bin.join("reject")).unwrap();
    let mut retry = review;
    retry["version"] = rejected["version"].clone();
    let preview = c.models(retry.clone()).await.unwrap();
    assert!(preview["effects"][0].get("observation").is_none());
    retry["action"] = json!("resident.apply");
    retry["preview"] = preview["preview"].clone();
    retry["request_id"] = json!("resident-recover");
    let success = c.models(retry.clone()).await.unwrap();
    assert_eq!(success["effects"][0]["result"], "started", "{success}");
    let recovered = c.models(list.clone()).await.unwrap();
    let current = &recovered["runtime_observations"]["91"];
    assert_eq!(current["effort_status"], "verified");
    assert_eq!(current["sent_effort"], "high");
    assert_eq!(current["effort"], "high");
    assert_eq!(success["effects"][0]["observation"], *current);
    c.restart_orchestrator_agent("91").await.unwrap();
    let restarted = c.models(list).await.unwrap();
    let latest = &restarted["runtime_observations"]["91"];
    assert_eq!(latest["effort_status"], "verified");
    assert_eq!(latest["sent_effort"], "high");
    assert_eq!(latest["effort"], "high");
    assert_ne!(latest["run"], current["run"]);
    assert_eq!(c.models(request).await.unwrap(), receipt);
    assert_eq!(c.models(retry).await.unwrap(), success);
    assert_eq!(
        fs::read_to_string(bin.join("prompts")).unwrap(),
        "prompt\nprompt\nprompt\n"
    );
}

// The peer sends only protocol frames. Discovery and execution use the
// installed test binary, the daemon's Run lease and the real channel socket.
#[test]
fn calculation_discovery_and_call_follow_the_live_read_only_order() {
    let p = TestProject::new();
    p.assignment(r#"
    version="2025-06-18"
    args=dict(action="calculate",steps=[
        dict(op="multiply",left="9007199254740993",right="3"),
        dict(op="subtract",left=dict(step=1),right="2")])
    frames=[("initialize",dict(protocolVersion=version)),("tools/list",{})]
    for params in (args,dict(args,query=""),dict(args,agent_id=job["owner"])):
        frames.append(("tools/call",dict(name="project_context",arguments=params)))
    lines="".join(json.dumps(dict(jsonrpc="2.0",id=i,method=m,params=v))+"\n" for i,(m,v) in enumerate(frames))
    proc=subprocess.run([os.environ["AGENT_CHANNEL_BIN"],"mcp"],input=lines,capture_output=True,text=True,timeout=12,check=True)
    replies={r["id"]:r for r in map(json.loads,proc.stdout.splitlines())}
    tools=replies[1]["result"]["tools"]
    ctx=next(t for t in tools if t["name"]=="project_context")["inputSchema"]["properties"]
    assert replies[4]["error"]["code"]==-32602
    assert call("run_protocol",protocol=version,calculate=True)["error"]=="run_operation_denied"
    if not job.get("read_only"):
        assert "calculate" not in ctx["action"]["enum"] and "steps" not in ctx
        assert replies[2]["error"]["code"]==-32602
        assert call("project_context",**args)["error"]=="run_operation_denied"
        return dict(action="submit",evidence=job["id"])
    assert "calculate" in ctx["action"]["enum"] and "steps" in ctx
    assert replies[3]["result"]["structuredContent"]["error"]=="invalid_calculation"
    actual=replies[2]["result"]["structuredContent"]
    assert actual==dict(ok=True,results=[dict(step=1,value="27021597764222979"),dict(step=2,value="27021597764222977")])
    assert call("project_context",**args)==actual
    assert call("project_context",**dict(args,action="reader"))["error"]=="invalid_calculation"
    assert call("project_context",action="continuation")["ok"]
    answer=actual["results"][-1]["value"]
    if not info["is_leader"]:
        return dict(action="submit",evidence=answer)
    children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
    if not children:
        return wait(dict(action="create",owner="62",scope=job["id"],outcome=job["id"],acceptance=job["id"],write_paths=[]))
    child=children[0]
    review=call("project_candidate",action="evidence",order_id=child["id"])
    assert review["evidence"]==answer
    return dict(action="submit",evidence=answer,actions=[
        dict(action="accept",id=child["id"],note=job["id"],review_ref=review["review_ref"])])
"#);
    let _daemon = p.start();
    let opaque = || agent_channel::store::mint_random_hex(12).unwrap();
    p.setup(&opaque());
    p.write(json!({"action":"create","work_kind":"read_only",
        "outcome":opaque(),"scope":opaque(),"acceptance":opaque()}));
    p.write(json!({"action":"automatic","on":true}));
    let board = p.until(|b| {
        (b["orders"][0]["state"] == "SUBMITTED" && b["orders"][1]["state"] == "SUBMITTED")
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED")
    });
    let orders = &board["orders"];
    assert_eq!(orders[0]["state"], "SUBMITTED", "{board}");
    assert_eq!(orders[1]["state"], "SUBMITTED", "{board}");
    assert_eq!(orders[2]["state"], "ACCEPTED", "{board}");
    for index in [1, 2] {
        assert_eq!(orders[index]["result"], "27021597764222977");
    }
    // Typed checks leave the original final-message path and ledger intact.
    let interactions: i64 = p
        .db()
        .query_row("SELECT count(*) FROM work_interactions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(interactions, 0);
}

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

#[tokio::test]
async fn direct_message_waits_for_resident_turn_then_releases_the_next_work_prompt() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (p, _daemon, c) = role_project().await;
    let folder = p.ws.root.join("stub-bin");
    let gate = tokio::net::UnixListener::bind(folder.join("gate")).unwrap();
    let script = fs::read_to_string(folder.join("codex")).unwrap().replace(
        r#"        emit(method="turn/started",params=msg)"#,
        r#"        emit(method="turn/started",params=msg)
        import socket
        private=os.environ.get("MPA_PROJECT_ROLE")=="meeting"
        if private: assert call("whoami")["agent_id"]=="91"
        with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as gate:
            gate.settimeout(20)
            gate.connect(str(Path(__file__).with_name("gate")))
            gate.sendall(b"D" if private else b"R")
            assert gate.recv(1)==b"1"
        if private:
            result=dict(action="reply",text="available now")"#,
    );
    fs::write(folder.join("codex"), script).unwrap();
    let next = async |expected: u8| {
        let (mut host, _) = tokio::time::timeout(Duration::from_secs(18), gate.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(host.read_u8().await.unwrap(), expected);
        host
    };
    c.spawn_orchestrator_agent("91", "lead").await.unwrap();
    p.cli(
        MPA_AGENT_BIN,
        &[
            "--json",
            "hire",
            "--harness",
            "codex",
            "--id",
            "91",
            "--project",
            "team",
            "--leader",
            "--model",
            "bench",
        ],
    );
    let mut resident = next(b'R').await;
    let people = c.contacts(json!({"id":"91"})).await.unwrap();
    let to = &people["contacts"][0]["address"];
    let from = &people["me"]["address"];
    let scope = json!({"action":"policy.preview","project":"team","to":to,"from":from});
    let seen = c.direct_messages(scope.clone()).await.unwrap();
    c.direct_messages(
        json!({"action":"policy.set","project":"team","to":to,"from":from,"version":seen["version"],
        "scope":seen["scope"],"seconds":180,"request_id":"allow"}),
    )
    .await
    .unwrap();
    c.direct_messages(json!({"action":"send","to":[to],"text":"question","request_id":"pending"}))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(220), gate.accept())
            .await
            .is_err()
    );
    let active = c.direct_messages(scope.clone()).await.unwrap();
    assert_eq!(active["current"]["from"], *from);
    assert!(active["current"]["deadline_ms"].is_number());
    assert!(active["current"].get("remaining").is_none());
    resident.write_all(b"1").await.unwrap();
    let mut private = next(b'D').await;
    assert_eq!(c.direct_messages(scope).await.unwrap(), active);
    let board = c.work("team", json!({"action":"list"})).await.unwrap();
    c.work(
        "team",
        json!({"action":"create","scope":"docs","outcome":"work","acceptance":"read",
           "request_id":"next","version":board["version"]}),
    )
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(220), gate.accept())
            .await
            .is_err()
    );
    private.write_all(b"1").await.unwrap();
    let mut after = next(b'R').await;
    after.write_all(b"1").await.unwrap();
    let messages = c.direct_messages(json!({"action":"list"})).await.unwrap();
    assert_eq!(messages["items"][1]["text"], "available now");
}

#[tokio::test]
async fn v22_restart_restores_only_current_resident_inbox_and_respects_a_user_stop() {
    let (p, daemon, c) = role_project().await;
    c.spawn_orchestrator_agent("91", "lead").await.unwrap();
    p.cli(
        MPA_AGENT_BIN,
        &[
            "--json",
            "hire",
            "--harness",
            "codex",
            "--id",
            "91",
            "--project",
            "team",
            "--leader",
            "--model",
            "bench",
        ],
    );
    let idle = async |previous: Option<String>| {
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let status = c.get_orchestrator_agent_status("91").await.unwrap();
                let agent = status.agent;
                if status.host_running
                    && agent.lifecycle_status == "idle"
                    && agent.host_session_id.is_some()
                    && agent.host_session_id != previous
                {
                    return agent;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap()
    };
    let first = idle(None).await;
    drop(daemon);

    let offline = DaemonGuard::spawn(
        &p.ws.state_dir(),
        &p.ws.memory_dir(),
        &p.ws.data_dir(),
        Some(&p.path),
    );
    let board = c.work("team", json!({"action":"list"})).await.unwrap();
    let issued = c
        .work(
            "team",
            json!({"action":"create","scope":"s","outcome":"o","acceptance":"a",
        "request_id":"issue","dispatch_intent":"execute","version":board["version"]}),
        )
        .await
        .unwrap();
    let prompts = || {
        fs::read_to_string(p.ws.root.join("stub-bin/prompts"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(prompts(), 1);
    drop(offline);

    let online = p.start();
    let restored = idle(first.host_session_id).await;
    assert_eq!(restored.identity, first.identity);
    assert_eq!(prompts(), 2);
    let current = c.work("team", json!({"action":"list"})).await.unwrap();
    assert_eq!(current["orders"][0]["id"], issued["id"]);
    assert_eq!(current["orders"][0]["state"], "READY");
    assert!(!current["enabled"].as_bool().unwrap());
    assert_eq!(
        p.db()
            .query_row("SELECT count(*) FROM work_runs", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );

    let local = reqwest::Client::builder()
        .unix_socket(p.ws.state_dir().join("admin.sock"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let path = "http://localhost/api/v1/orchestrator/agents/91";
    let live: Value = local
        .get(format!("{path}/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let stopped: Value = local.post(format!("{path}/stop")).json(&json!({
        "confirm_id":"91","expected_identity":restored.identity,"expected_project":"team",
        "expected_instance":current["instance"],"expected_host_session_id":restored.host_session_id,
        "expected_pid":live["captain_pid"],"expected_status":"idle"
    })).send().await.unwrap().json().await.unwrap();
    assert_eq!(stopped["status"], "stopped", "{stopped}");
    drop(online);
    let _restarted = p.start();
    let status = c.get_orchestrator_agent_status("91").await.unwrap();
    assert_eq!(status.agent.lifecycle_status, "stopped");
    assert!(!status.host_running);
    assert_eq!(prompts(), 2);
}
