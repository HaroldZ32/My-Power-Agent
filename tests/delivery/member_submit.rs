//! Disposable ACP peer and the real snapshot, channel, MCP and work ledgers.
use super::*;

const TRIAL: &str = r#"    reference = os.environ["TRIAL"] == "reference"
    enabled = os.environ["TRIAL"] != "off" and not reference
    offered = reference or os.environ["TRIAL"] == "single"
    independent = os.environ["TRIAL"] == "independent"
    test = job.get("integration_check")
    eligible = enabled and not info["is_leader"] and not (test and independent)
    result = dict(action="submit", evidence=job["id"])
    if test:
        assert not snap["write_paths"] and snap["input"] == test["snapshot_id"]
        assert test["independent"] == independent
        assert not Path("src/result").stat().st_mode & 0o222
        result["passed"] = Path("src/result").read_text() == job["acceptance"]
        assert result["passed"]
    elif not info["is_leader"]:
        Path("src/result").write_text(job["outcome"])
    request = dict(action="submit_once", request_id="once", result=result)
    def work(**args):
        return call("project_work", **args)
    def by_reference(result, writable=False):
        field="note" if result["action"]=="wait" else "evidence"
        other=dict(result)
        other[field]+="-old"
        old=work(action="preview",result=other,request_id="pick")
        page=work(action="preview",result=result,request_id="pick")
        assert page["confirm_preview"] and old["review_id"]!=page["review_id"],page
        assert work(action="preview",result=result)["review_id"]==page["review_id"]
        for invalid in [None,0,True,{},[], " ", "x\ny", "x"*129, "界"*43]:
            assert work(action="preview",result=other,request_id=invalid)["error"]=="invalid_request_id"
        for extra in [dict(review_id=page["review_id"]),dict(text=job["id"]),dict(extra=None)]:
            assert work(action="preview",result=other,request_id="pick",**extra)["error"]=="invalid_work_preview"
        accept=dict(action="confirm",review_id=page["review_id"],request_id="pick")
        assert work(**dict(accept,review_id=old["review_id"]))["error"]=="work_preview_changed"
        assert work(**dict(accept,text=job["id"]))["error"]=="invalid_work_confirmation"
        assert work(**dict(accept,result=None))["error"]=="invalid_work_result"
        assert work(**dict(accept,result=other))["error"]=="work_preview_changed"
        assert call("project_question",**accept)["error"]=="invalid_work_question"
        if field=="note":
            partial=dict(result)
            del partial[field]
            assert work(**dict(accept,result=partial))["error"]=="invalid_note"
            assert not [o for o in work(action="read")["orders"] if o["parent"]==job["id"]]
        if writable:
            path=Path("src/result")
            saved=path.read_bytes()
            path.write_bytes(saved+b"x")
            assert work(**accept)["error"]=="work_preview_changed"
            path.write_bytes(saved)
        receipt=work(**accept)
        assert receipt["status"]=="accepted",receipt
        if writable: path.write_bytes(saved+b"x")
        assert work(**accept)==receipt
        assert work(**dict(accept,result=result))==receipt
        assert work(**dict(accept,result=other))["error"]=="request_id_conflict"
        assert work(**dict(accept,request_id="duplicate"))["error"]=="run_submission_locked"
        if writable: path.write_bytes(saved)
        return receipt
    if eligible:
        for bad in [dict(request,review_id="forged"), dict(request,result=dict(result,actions=[])),
                    dict(request,result=dict(result,action="wait",note=job["id"]))]:
            assert work(**bad)["error"] == "invalid_member_submission"
        if not test:
            Path("outside").touch()
            assert "error" in work(**request)
            Path("outside").unlink()
    # A client environment alone can neither enable discovery nor authorize execution.
    os.environ["MPA_MEMBER_SUBMIT_ONCE"]="on"
    os.environ["MPA_CONFIRM_PREVIEW"]="on"
    def discover(version, submit=False):
        frames=[("initialize",dict(protocolVersion=version)), ("tools/list",{})]
        if submit:
            frames.append(("tools/call",dict(name="project_work",arguments=request)))
        lines="".join(json.dumps(dict(jsonrpc="2.0",id=i,method=m,params=p))+"\n" for i,(m,p) in enumerate(frames))
        proc=subprocess.run([os.environ["AGENT_CHANNEL_BIN"],"mcp"],input=lines,capture_output=True,text=True,timeout=12,check=True)
        replies={r["id"]:r["result"] for r in map(json.loads,proc.stdout.splitlines())}
        assert replies[0]["protocolVersion"]==version
        tool=next(t for t in replies[1]["tools"] if t["name"]=="project_work")
        assert ("submit_once" in tool["inputSchema"]["properties"]["action"]["enum"]) == eligible
        assert ("confirm_preview" in tool["description"]) == offered
        assert ("confirm_preview" in tool["inputSchema"]["properties"]["result"]["description"]) == offered
        return replies
    if not info["is_leader"]:
        discover("2025-03-26")
        assert call("run_protocol",protocol="2099-01-01")["error"]=="unknown_mcp_protocol"
        assert call("run_protocol",protocol="2025-06-18",member_submit_once=True)["error"]=="run_operation_denied"
        assert call("run_protocol",protocol="2025-06-18",confirm_preview=True)["error"]=="run_operation_denied"
    # A fresh MCP process on the same Run must discover the same capabilities.
    receipt=discover("2025-06-18",submit=True)[2]["structuredContent"]
    if not eligible:
        assert receipt["error"]=="invalid_work_tool_action",receipt
        if info["is_leader"]:
            items=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
            if not items:
                assert bool(job.get("single_review_available"))==(enabled and not independent),job
                child=create(job["id"],write_paths=["src/result"])
                checks=[job["outcome"],job["id"]] if os.environ["TRIAL"]=="list" else job["outcome"]
                child["outcome"]="\n".join(checks) if isinstance(checks,list) else checks
                reply=wait(child)
                if os.environ["TRIAL"]!="on" and not reference:
                    reply["single_review"]=dict(verifier="62",checks=checks)
                if job.get("planning"):
                    reply["plan"]=dict(scope=job["id"],acceptance=job["id"],verification=job["id"],write_paths=child["write_paths"])
                if reference:
                    receipt=by_reference(reply)
                    Path(os.environ["ACKS"],job["id"]).write_text(receipt["ticket"])
                    return dict(action="submit",evidence=job["id"])
                return reply
            if items[-1]["state"]!="SUBMITTED":return wait()
            review=dict(action="accept",id=items[-1]["id"],note=job["id"])
            if os.environ["TRIAL"] in ("single","list"):
                assert len(items)==2 and all(c["state"]=="SUBMITTED" for c in items),items
                group=job["integration"]
                assert group["kind"]=="single_review" and group["check_id"]==items[1]["id"]
                assert snap["input"]==group["snapshot_id"] and not snap["write_paths"]
                assert items[1]["integration_check"]["passed"] and not items[1]["integration_check"]["independent"]
                actions=[dict(review,id=c["id"]) for c in items]
                submit=dict(result,actions=actions,integration_id=group["id"])
                for c,a in zip(items,actions):
                    assert work(action="preview",result=submit)["error"]=="stale_child_review"
                    observation=call("project_candidate",action="file",path="src/result",order_id=c["id"],version=c["version"])
                    a["review_ref"]=observation["review_ref"]
                assert actions[0]["review_ref"]!=actions[1]["review_ref"]
                for batch in ([actions[1]],actions):
                    premature=dict(action="wait",note=job["id"],actions=batch)
                    assert work(action="preview",result=premature)["error"]=="stale_child_review"
                forged=dict(submit,actions=[dict(actions[0],review_ref=actions[1]["review_ref"]),actions[1]])
                assert work(action="preview",result=forged)["error"]=="stale_child_review"
                preview=work(action="preview",result=submit)
                assert preview.get("review_id"),preview
                assert all(o["state"]=="SUBMITTED" for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"])
                return submit
            if not job.get("integration"):
                return dict(wait(review),integrate=dict(orders=[items[0]["id"]],verifier="63" if independent else "62",
                    independent=independent,checks=job["outcome"]))
            return dict(result,actions=[review],integration_id=job["integration"]["id"])
        if reference:
            receipt=by_reference(result,not test)
        else:
            preview=work(action="preview",result=result)
            assert "confirm_preview" not in preview
            assert work(action="confirm",request_id="regular",review_id=preview["review_id"])["error"]=="invalid_work_result"
            receipt=work(action="confirm",request_id="regular",review_id=preview["review_id"],result=result)
    else:
        assert receipt["submission_mode"]=="submit_once" and receipt["status"]=="accepted", receipt
        if os.environ["TRIAL"]=="late": Path("src/result").write_text(job["id"])
        assert work(**request)==receipt
        assert work(**dict(request,result=dict(result,evidence="other")))["error"]=="request_id_conflict"
        assert work(**dict(request,request_id="next"))["error"]=="run_submission_locked"
    assert work(action="receipt",ticket=receipt["ticket"])==receipt
    # Fail the test even if the durable confirmation supersedes a later peer error.
    Path(os.environ["ACKS"],job["id"]).write_text(receipt["ticket"])
    return dict(action="submit",evidence="superseded")

for line in sys.stdin:
    r=json.loads(line)
    if "id" not in r:continue
    method=r["method"]
    answer={}
    if method=="initialize": answer=dict(protocolVersion=1,agentInfo=dict(version="0.2.2-rc.5"))
    if method=="session/new": answer=dict(sessionId="trial")
    if method=="session/prompt":
        # DSH 0.3.0-rc.5 sends the exact tool title only on the first frame.
        # Emit the same visible result twice with new IDs, before the first
        # authenticated work call. Both must refer to one durable checkpoint.
        if os.environ["TRIAL"] == "off":
            for index in ["a","b"]:
                begin=dict(sessionUpdate="tool_call",toolCallId=index,title="bash",
                           kind="other",status="in_progress",rawInput={})
                end=dict(sessionUpdate="tool_call_update",toolCallId=index,status="completed",
                         content=[dict(type="content",content=dict(type="text",text="491"))])
                for step in (begin,end):
                    emit(method="session/update",params=dict(sessionId="trial",update=step))
        try: reply=assignment()
        except Exception: reply=dict(error=traceback.format_exc())
        update=dict(sessionUpdate="agent_message_chunk",content=dict(type="text",text=json.dumps(reply)))
        emit(method="session/update",params=dict(sessionId="trial",update=update))
        answer=dict(stopReason="end_turn")
    emit(id=r["id"],result=answer)
"#;

#[tokio::test]
async fn member_submit_once_preserves_snapshot_checks_and_the_single_receipt() {
    for mode in [
        "reference",
        "single",
        "list",
        "on",
        "off",
        "independent",
        "late",
    ] {
        let p = TestProject::new();
        let ws = &p.ws;
        let path = create_stub_harness_bin_dir(&ws.root, &["dsh"]);
        let bin = ws.root.join("stub-bin/dsh");
        let (start, _) = HOST.split_once("    if info[\"is_leader\"]:").unwrap();
        fs::write(&bin, format!("{start}{TRIAL}")).unwrap();
        let home = ws.root.join("home");
        let _daemon = DaemonGuard::spawn_with_env(
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            Some(&path),
            &[
                (
                    "MPA_CONFIRM_PREVIEW",
                    if matches!(mode, "reference" | "single") {
                        "on"
                    } else {
                        "off"
                    },
                ),
                ("MPA_HOST_MODE", "on"),
                ("MPA_FORCE_HEADLESS", "0"),
                ("MPA_DSH_BIN", bin.to_str().unwrap()),
                ("MPA_DSH_SOURCE_HOME", home.to_str().unwrap()),
                ("HOME", home.to_str().unwrap()),
                ("ACKS", home.to_str().unwrap()),
                (
                    "MPA_SINGLE_REVIEW",
                    if matches!(mode, "off" | "reference") {
                        "off"
                    } else {
                        "on"
                    },
                ),
                (
                    "MPA_MEMBER_SUBMIT_ONCE",
                    if matches!(mode, "off" | "reference") {
                        "off"
                    } else {
                        "on"
                    },
                ),
                ("TRIAL", mode),
                ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
            ],
        );
        let opaque = || agent_channel::store::mint_random_hex(12).unwrap();
        p.setup(&opaque());
        p.write(json!({"action":"cancel","id":p.board()["orders"][0]["id"]}));
        if mode == "independent" {
            p.join("63");
        }
        for agent in p.board()["seats"].as_object().unwrap().keys() {
            p.write(json!({"action":"join","agent":agent,"harness":"dsh"}));
        }
        let (local, mut dispatch) = enable_dispatch(&p).await;
        dispatch["request_id"] = json!(opaque());
        dispatch["operation"] = json!({"kind":"create","work_kind":"change","delivery":"local_only",
            "write_scope":{"mode":"restricted","allow":["src"]},
            "outcome":opaque(),"scope":opaque(),"acceptance":opaque(),"verification":opaque()});
        let issued = local.conversation(dispatch).await.unwrap();
        assert!(issued["order_id"].is_string(), "{issued}");
        let board = p.until(|b| {
            b["orders"][1]["state"] == "SUBMITTED"
                || b["orders"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|o| o["state"] == "FAILED")
        });
        assert_eq!(board["project_version"]["revision"], 1, "{mode}: {board}");
        let root = &board["orders"][1];
        assert_eq!(root["id"], issued["order_id"]);
        if mode == "reference" {
            let ticket = fs::read_to_string(home.join(root["id"].as_str().unwrap())).unwrap();
            let receipt = p.work(json!({"action":"run.receipt","ticket":ticket}));
            assert_eq!(receipt["order_id"], root["id"]);
            assert_eq!(receipt["status"], "completed");
            assert_eq!(board["orders"].as_array().unwrap().len(), 4);
        }
        for child in &board["orders"].as_array().unwrap()[2..] {
            let history = p.work(json!({"action":"run.history","order_id":child["id"]}));
            assert_eq!(history["items"][0]["mcp_protocol"], "2025-03-26");
            if mode == "off" {
                use agent_channel::store::{sha256_bytes, sha256_hex};
                let db = rusqlite::Connection::open_with_flags(
                    ws.state_dir().join("mailbox.sqlite3"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .unwrap();
                let key = format!("tool:{}", sha256_hex(&sha256_hex("491")));
                let count: i64 = db
                    .query_row(
                        "SELECT count(*) FROM order_checkpoints WHERE run=? AND digest=?",
                        rusqlite::params![
                            child["delivery_run"].as_str().unwrap(),
                            sha256_bytes(&key)
                        ],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(count, 1);
            }
            let ticket = fs::read_to_string(home.join(child["id"].as_str().unwrap())).unwrap();
            let receipt = p.work(json!({"action":"run.receipt","ticket":ticket}));
            assert_eq!(receipt["order_id"], child["id"]);
            let single = !matches!(mode, "off" | "reference")
                && !(mode == "independent" && child["integration_check"].is_object());
            assert_eq!(receipt["submission_mode"] == "submit_once", single);
            if mode == "late" {
                assert_eq!(receipt["status"], "failed");
                assert!(child["note"]
                    .as_str()
                    .unwrap()
                    .contains("submission_changed_after_accept"));
            } else {
                assert_eq!(receipt["status"], "completed");
                assert_eq!(child["result"], child["id"]);
            }
        }
        if mode == "late" {
            assert_eq!(board["orders"][2]["state"], "FAILED", "{board}");
            assert!(root["integration"].is_null());
        } else {
            assert_eq!(root["state"], "SUBMITTED", "{mode}: {board}");
            let history = p.work(json!({"action":"run.history","order_id":root["id"]}));
            assert_eq!(
                history["items"].as_array().unwrap().len(),
                if matches!(mode, "single" | "list") {
                    2
                } else {
                    3
                },
                "{mode}: {board}"
            );
            assert_eq!(root["integration"]["kind"], "goal");
            assert_eq!(board["orders"][2]["state"], "ACCEPTED");
            assert_eq!(board["orders"][3]["state"], "ACCEPTED");
            let v = p.work(approve(&board, 1));
            assert_eq!(v["local_only"], true);
            assert_eq!(v["verification"]["independent"], mode == "independent");
            assert_eq!(v["verification"]["run"], board["orders"][3]["delivery_run"]);
        }
    }
}
