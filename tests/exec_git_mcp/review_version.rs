// Exercise real hub commits and the staged-reply recovery path. The trigger
// pauses only the old review. The member's second submission can still finish.
use super::*;

#[test]
fn verified_resume_fences_old_drafts_to_one_checked_successor() {
    for mode in [
        "intact",
        "changed",
        "revision",
        "missing_pin",
        "empty_receipt",
        "pending_receipt",
        "requested_effort",
        "requested_model",
        "metadata",
        "chain",
        "revoked_after_start",
    ] {
        let p = TestProject::new();
        let draft = agent_channel::store::mint_random_hex(12).unwrap();
        p.assignment(&format!(r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        return wait() if children else wait(create("code",write_paths=["src"]))
    Path("src/data").write_text("{draft}")
    saved=call("project_work",action="checkpoint",request_id="draft")
    assert saved["status"]=="saved",saved
    os._exit(7)"#));
        let _daemon = p.start();
        p.init("resume");
        let board = p.until(|b| {
            let child = &b["orders"][1];
            child["reconciliation"].is_string()
                || child["state"] == "FAILED"
                || b["orders"][0]["state"] == "FAILED"
        });
        let child = &board["orders"][1];
        assert_eq!(child["state"], "WAITING", "{board}");
        let run = child["reconciliation"].as_str().unwrap();
        let history = || p.work(json!({"action":"run.history","order_id":child["id"]}));
        let reconcile = |current: &Value| {
            let run = current["orders"][1]["reconciliation"].as_str().unwrap();
            let request = json!({"action":"run.reconcile","expected_instance":current["instance"],
                "version":current["version"],"id":child["id"],"run":run,"request_id":format!("checked-{run}"),
                "no_effect":true,"note":run});
            let decision = p.work(request.clone());
            assert_eq!(decision["state"], "READY");
            assert_eq!(decision, p.work(request));
        };
        let initial = history();
        let first = &initial["items"][0];
        assert_eq!(first["attempt"]["state"], "unknown");
        let original_charge = &first["attempt"]["retry"];
        assert_eq!(original_charge["phase"], "unknown");
        assert_eq!(original_charge["extra"], false);
        assert!(original_charge["spent_micros"].is_null());
        let file = &first["attempt"]["file_checkpoint"];
        assert_eq!(file["pinned"], true);
        let db = p.db();
        let workspace =
            p.ws.data_dir()
                .join("snapshots/runs")
                .join(board["instance"].as_str().unwrap())
                .join(run);
        match mode {
            "changed" => fs::write(workspace.join("src/data"), "different").unwrap(),
            "revision" => {
                assert_eq!(
                    db.execute(
                        "UPDATE snapshot_runs SET claim=json_set(claim,'$.revision',0) WHERE run=?",
                        [run]
                    )
                    .unwrap(),
                    1
                );
            }
            "missing_pin" => {
                assert_eq!(
                    db.execute(
                        "DELETE FROM snapshot_pins WHERE kind='checkpoint' AND binding=?",
                        [run]
                    )
                    .unwrap(),
                    1
                );
            }
            "empty_receipt" | "pending_receipt" => {
                let receipt = if mode == "empty_receipt" {
                    ""
                } else {
                    r#"{"status":"reserved"}"#
                };
                assert_eq!(db.execute(
                    "INSERT INTO work_interactions(run,request_id,ticket,kind,digest,body,receipt,created_ms)
                     SELECT run,lower(hex(randomblob(16))),lower(hex(randomblob(16))),kind,digest,body,?,created_ms+1
                     FROM work_interactions WHERE run=? AND kind='checkpoint'",
                    [receipt,run],
                ).unwrap(), 1);
                assert_eq!(history()["items"][0]["attempt"]["file_checkpoint"], *file);
            }
            "requested_effort" | "requested_model" => {
                let value = if mode == "requested_effort" {
                    "high"
                } else {
                    draft.as_str()
                };
                assert_eq!(
                    db.execute(
                        "UPDATE run_environments SET claim=json_set(claim,?,?) WHERE run=?",
                        rusqlite::params![format!("$.{mode}"), value, run],
                    )
                    .unwrap(),
                    1
                );
            }
            "metadata" => {
                // Keep both the checkpoint pin and the immutable archive intact.
                assert_eq!(db.execute(
                    "UPDATE snapshots SET created_ms=created_ms+1 WHERE id=? AND purpose='checkpoint'",
                    [file["draft"].as_str().unwrap()],
                ).unwrap(), 1);
                assert_eq!(
                    history()["items"][0]["attempt"]["file_checkpoint"]["pinned"],
                    true
                );
            }
            "revoked_after_start" => {
                db.execute_batch(
                    "CREATE TRIGGER revoke_draft AFTER UPDATE OF host ON run_environments
                     WHEN OLD.host IS NULL AND NEW.host IS NOT NULL
                       AND NEW.claim->>'$.file_resume.status'='restored'
                     BEGIN DELETE FROM snapshot_pins WHERE kind='checkpoint'
                       AND binding=NEW.claim->>'$.file_resume.from_run'
                       AND id=NEW.claim->>'$.file_resume.draft'; END;",
                )
                .unwrap();
            }
            "chain" => {
                let retain = json!({"action":"retain","project":"snap","id":file["draft"]});
                assert_eq!(
                    p.cli(MPA_PROJECT_BIN, &["snapshots", &retain.to_string()])["manual"],
                    true
                );
                p.assignment(r#"    if info["is_leader"]:return wait()
    data=Path("src/data")
    data.write_text(data.read_text()*2)
    assert call("project_work",action="checkpoint",request_id=os.urandom(12).hex())["status"]=="saved"
    os._exit(7)"#);
                reconcile(&board);
                let second = p.until(|b| {
                    let order = &b["orders"][1];
                    order["state"] == "FAILED"
                        || order["reconciliation"].as_str().is_some_and(|v| v != run)
                });
                let middle = history();
                let a = &middle["items"][0];
                let b = &middle["items"][1];
                assert_eq!(b["attempt"]["state"], "unknown", "{middle}");
                assert_eq!(second["orders"][1]["reconciliation"], b["run"]);
                assert_eq!(b["claim"]["file_resume"]["from_run"], run);
                assert_eq!(b["claim"]["file_resume"]["draft"], file["draft"]);
                assert_eq!(a["attempt"]["file_checkpoint"]["pinned"], true);
                assert_eq!(b["attempt"]["file_checkpoint"]["pinned"], true);
                assert_ne!(b["attempt"]["file_checkpoint"]["draft"], file["draft"]);
            }
            _ => {}
        }
        p.assignment(
            r#"    if info["is_leader"]:return wait()
    incoming=Path("src/data").read_text()
    Path("src/data").write_text("final")
    return dict(action="submit",evidence=incoming)"#,
        );
        let current = p.board();
        let prior = current["orders"][1]["reconciliation"].as_str().unwrap();
        reconcile(&current);
        if mode == "revoked_after_start" {
            // The scheduler may authorize a separate retry. Inspect the
            // restored attempt itself, independent of that retry's timing.
            p.until(|_| db.query_row(
                "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE order_id=? AND run<>? AND ended_ms IS NOT NULL)",
                [child["id"].as_str().unwrap(),run], |r| r.get(0),
            ).unwrap());
            let record = history();
            let unsent = &record["items"][1];
            assert_eq!(
                record["items"][0]["attempt"]["file_checkpoint"]["pinned"],
                false
            );
            assert_eq!(unsent["claim"]["file_resume"]["status"], "restored");
            assert!(
                unsent["host"].is_object() && unsent["session"].is_null(),
                "{record}"
            );
            assert_eq!(unsent["attempt"]["retry"]["phase"], "unsent", "{record}");
            assert!(unsent["attempt"]["heartbeat_ms"].is_null());
            continue;
        }
        let done = p.until(|b| {
            matches!(
                b["orders"][1]["state"].as_str(),
                Some("SUBMITTED" | "FAILED")
            ) || b["orders"][1]["reconciliation"]
                .as_str()
                .is_some_and(|v| v != prior)
        });
        let record = history();
        let attempts = record["items"].as_array().unwrap();
        assert_eq!(
            attempts.len(),
            if mode == "chain" { 3 } else { 2 },
            "{record}"
        );
        assert_eq!(attempts[0]["attempt"]["retry"], *original_charge);
        let successor = attempts.last().unwrap();
        let resumed = &successor["attempt"]["retry"];
        assert_eq!(resumed["phase"], "finished");
        assert_eq!(resumed["extra"], false);
        assert_ne!(successor["run"], prior);
        assert_eq!(successor["claim"]["input"], file["input"]);
        let receipt = &successor["claim"]["file_resume"];
        let expected = match mode {
            "intact" | "empty_receipt" | "pending_receipt" | "chain" => {
                let previous = &attempts[attempts.len() - 2];
                assert_eq!(receipt["from_run"], prior, "{record}");
                assert_eq!(
                    receipt["draft"],
                    previous["attempt"]["file_checkpoint"]["draft"]
                );
                assert_eq!(receipt["status"], "restored");
                assert_eq!(attempts[0]["attempt"]["file_checkpoint"]["pinned"], false);
                if mode == "chain" {
                    assert_eq!(attempts[1]["attempt"]["file_checkpoint"]["pinned"], false);
                    assert!(db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM snapshot_pins WHERE id=? AND kind='manual' AND binding='0')",
                        [file["draft"].as_str().unwrap()], |r| r.get::<_,bool>(0),
                    ).unwrap());
                    draft.repeat(2)
                } else {
                    draft
                }
            }
            "requested_effort" | "requested_model" => {
                assert_ne!(attempts[0]["claim"][mode], successor["claim"][mode]);
                assert!(receipt.is_null(), "{record}");
                "old".to_owned()
            }
            changed => {
                assert_eq!(receipt["status"], "original_input", "{record}");
                assert_eq!(
                    receipt["reason"],
                    match changed {
                        "changed" => "files_changed",
                        "revision" => "input_changed",
                        _ => "draft_unavailable",
                    }
                );
                "old".to_owned()
            }
        };
        assert_eq!(done["orders"][1]["result"], expected, "{mode}: {done}");
    }
}

impl TestProject {
    fn git_assignment(&self, script: &str) {
        let (start, _) = HOST.split_once("    assert os.environ").unwrap();
        let end = HOST.rfind("for line in sys.stdin:").unwrap();
        fs::write(
            self.ws.root.join("stub-bin/codex"),
            format!(
                "{start}    info=call('project_info')\n    job=info['order']\n{script}\n{}",
                &HOST[end..]
            ),
        )
        .unwrap();
    }

    fn git_setup(&self, outcome: &str) {
        self.cli(
            MPA_PROJECT_BIN,
            &[
                "--json",
                "new",
                "--name",
                "snap",
                "--location",
                self.source.to_str().unwrap(),
            ],
        );
        self.write(json!({"action":"enable"}));
        for id in ["61", "62"] {
            self.join(id);
        }
        self.write(json!({"action":"leader","agent":"61"}));
        self.write(json!({"action":"create","outcome":outcome,"require_independent":outcome=="must-verify","scope":"source","write_paths":["src"],"acceptance":"verified"}));
    }
}

const REVIEW: &str = r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            return wait(dict(create("work",ref="first",write_paths=["src"]),outcome=job["outcome"]),create("downstream",depends_on=["first"]))
        c=children[0]
        if c["state"]!="SUBMITTED":return wait()
        if c["result"]=="tests FAILED v2":return dict(action="wait",note="reviewed v2")
        review=dict(action="rework" if job["outcome"]=="report" else "accept",id=c["id"],note="reviewed v1")
        if job["outcome"]=="forged":
            proof=call("project_candidate",action="evidence",order_id=c["id"])
            review["review_ref"]=proof["review_ref"]+"-changed"
        if job["outcome"]=="cite":
            return dict(action="submit",actions=[dict(action="cancel",id=children[1]["id"]),review],commit=c["commit"],evidence="v1")
        return wait(create("sibling",hold=True),review)
    assert job["scope"]=="work"
    second=job["note"]=="repair"
    result=dict(action="submit",evidence="tests FAILED v2" if second else "tests passed v1")
    if job["outcome"]!="report":
        Path("src").mkdir(exist_ok=True)
        Path("src/check.py").write_text("assert "+str(not second))
        assert (subprocess.run([sys.executable,"src/check.py"],capture_output=True).returncode!=0)==second
        pushed=call("mpa_git_sync",action="push",paths=["src/check.py"])
        assert pushed.get("updated"),pushed
        result["commit"]=pushed["commit"]
    return result"#;

#[test]
fn git_review_replays_only_the_seen_submission() {
    for mode in ["accept", "cite", "report", "legacy", "unrelated", "forged"] {
        let p = TestProject::new();
        p.git_assignment(REVIEW);
        let mut daemon = p.start();
        p.git_setup(mode);
        let db = p.db();
        db.execute_batch(
            "CREATE TRIGGER pause_review BEFORE UPDATE OF ended_ms ON work_runs
            WHEN new.owner='61' AND new.ended_ms IS NOT NULL AND instr(new.result,'reviewed v1')>0
            BEGIN SELECT RAISE(ABORT,'test interruption'); END;",
        )
        .unwrap();
        p.write(json!({"action":"automatic","on":true}));
        let first=p.until(|b| b["orders"].as_array().unwrap().iter().any(|o| o["state"]=="FAILED") ||
            db.query_row("SELECT EXISTS(SELECT 1 FROM work_runs WHERE owner='61' AND ended_ms IS NULL AND instr(result,'reviewed v1')>0)",[],|r|r.get::<_,bool>(0)).unwrap());
        let original = &first["orders"][1];
        assert_eq!(original["result"], "tests passed v1", "{first}");
        if !matches!(mode, "legacy" | "unrelated" | "forged") {
            p.write(json!({"action":"rework","id":original["id"],"note":"repair"}));
            p.until(|b| {
                b["orders"][1]["state"] == "SUBMITTED"
                    && b["orders"][1]["delivery_run"] != original["delivery_run"]
            });
        } else {
            p.write(json!({"action":"create","outcome":"elsewhere","scope":"other","hold":true,"acceptance":"other"}));
        }
        p.write(json!({"action":"automatic","on":false}));
        daemon.stop();
        db.execute("DROP TRIGGER pause_review", []).unwrap();
        if mode == "legacy" {
            db.execute("UPDATE run_environments SET claim=json_remove(claim,'$.reviews') WHERE run IN (SELECT id FROM work_runs WHERE ended_ms IS NULL)",[]).unwrap();
        }
        let _daemon = p.start();
        let b = p.until(|b| b["active_runs"] == json!([]));
        let child = &b["orders"][1];
        if mode == "unrelated" {
            assert_eq!(child["state"], "ACCEPTED", "{b}");
            assert_eq!(child["note"], "reviewed v1");
            continue;
        }
        eprintln!(
            "{mode} {} {} -> {} {} {}",
            original["delivery_run"],
            original["commit"],
            child["delivery_run"],
            child["commit"],
            child["state"]
        );
        assert_eq!(child["state"], "SUBMITTED", "{b}");
        assert_eq!(b["orders"][2]["state"], "LOCKED");
        assert_eq!(
            b["orders"].as_array().unwrap().len(),
            if matches!(mode, "legacy" | "forged") {
                4
            } else {
                3
            }
        );
        assert_eq!(b["orders"][0]["note"], "stale_child_review");
        assert_eq!(b["orders"][0]["state"], "READY");
        if !matches!(mode, "legacy" | "forged") {
            assert_eq!(child["result"], "tests FAILED v2");
            if mode == "report" {
                assert!(child["commit"].is_null() && original["commit"].is_null());
            } else {
                assert_ne!(child["commit"], original["commit"]);
                for (o, expected) in [(original, "assert True"), (child, "assert False")] {
                    let rev = format!("{}:src/check.py", o["commit"].as_str().unwrap());
                    let shown = run_git_cmd(
                        &p.ws.data_dir().join("workspaces/snap/hub.git"),
                        &["show", &rev],
                    );
                    assert_eq!(shown.stdout, expected.as_bytes());
                }
            }
            p.write(json!({"action":"automatic","on":true}));
            p.until(|b| {
                b["orders"][0]["note"] == "reviewed v2" && b["orders"][0]["state"] == "WAITING"
            });
        }
    }
}

#[test]
fn candidate_inspection_returns_only_authorized_content_and_durable_review_references() {
    const INSPECT: &str = r#"    def see(action, **kwargs):
        return call("project_candidate", action=action, **kwargs)
    denied=see("file",path="../src/data")
    assert not denied["ok"],denied
    assert not see("evidence",order_id="other-order")["ok"]
    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:return wait(create("inspect",write_paths=["src"]))
        c=children[0]
        if c["state"]!="SUBMITTED":return wait()
        args=dict(order_id=c["id"],version=c["version"])
        result=see("evidence",**args)
        assert result.get("evidence")=="verified 2 lines",result
        ref=result["review_ref"]
        assert not see("tree",order_id=c["id"],version=c["version"]+1)["ok"]
        assert not see("file",path=".env",**args)["ok"]
        assert not see("file",path="src/example",id="0"*40,**args)["ok"]
        assert not see("file",side="baseline",path="src/example",**args)["ok"]
        tree=see("tree",path="src",**args)
        assert any(f["path"]=="src/example" for f in tree["data"]["items"]),tree
        changed=see("diff",**args)
        assert changed["data"]["items"]==[dict(kind="add",path="src/example")],changed
        contents=see("file",path="src/example",limit=1,**args)
        assert contents["data"]["items"][0]["text"]=="first\n" and contents["data"]["next"]==1,contents
        lines=see("diff",path="src/example",limit=1,offset=1,**args)
        assert lines["data"]["items"][0]==dict(kind="add",text="second",line=2,truncated=False),lines
        assert lines["data"]["next"] is None and lines["review_ref"]==ref
        return wait(dict(action="accept",id=c["id"],review_ref=ref,note="read both lines"))
    assert not see("evidence",order_id=job["parent"])["ok"]
    Path("src").mkdir(exist_ok=True)
    Path("src/example").write_text("first\nsecond")
    reply=dict(action="submit",evidence="verified 2 lines")
    if "snapshot" not in info:
        pushed=call("mpa_git_sync",action="push",paths=["src/example"])
        assert pushed.get("updated"),pushed
        reply["commit"]=pushed["commit"]
    return reply"#;
    for snapshot in [false, true] {
        let p = TestProject::new();
        if snapshot {
            p.assignment(INSPECT)
        } else {
            p.git_assignment(INSPECT)
        }
        let _daemon = p.start();
        if snapshot {
            p.setup("review")
        } else {
            p.git_setup("review")
        }
        p.write(json!({"action":"automatic","on":true}));
        let board = p.until(|b| {
            b["orders"][1]["state"] == "ACCEPTED"
                || b["orders"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|o| o["state"] == "FAILED")
        });
        assert_eq!(
            board["orders"][1]["state"], "ACCEPTED",
            "{snapshot} {board}"
        );
        let count: i64 = p
            .db()
            .query_row(
                "SELECT count(*) FROM work_log WHERE actor='inspection'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }
}

fn git_verification(checks: &str) -> Value {
    let p = TestProject::new();
    assert!(run_git_cmd(&p.source, &["init", "-b", "develop"])
        .status
        .success());
    assert!(
        run_git_cmd(&p.source, &["add", "README.md", "src/data", "src/deleted"])
            .status
            .success()
    );
    git_commit_file(
        &p.source,
        "verifier_input.py",
        "VALUE = 42\n",
        "Add module for verification",
    );
    p.git_assignment(&format!(r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:return wait(create("source",write_paths=["src"]))
        src=children[0]
        if len(children)==1:
            if src["state"]!="SUBMITTED":return wait()
            test=dict(create("verify",verify_order=src["id"],verify_run=src["delivery_run"],independent=True),owner="63")
            return wait(dict(action="accept",id=src["id"],note="inspected"),test)
        check=children[1]
        if check["state"]!="SUBMITTED":return wait()
        assert check["git_check"]["passed"] and check["git_check"]["independent"]
        assert not check.get("commit")
        def inspect(action,**args):
            result=call("project_candidate",action=action,order_id=check["id"],version=check["version"],**args)
            assert result["ok"] and result["candidate"]==src["commit"]==result["baseline"],result
            assert result["evidence"]=="peer test"
            return result
        proof=inspect("tree",path="src")
        paths=[f["path"] for f in proof["data"]["items"]]
        assert "src/test" in paths and "src/private" not in paths,paths
        assert inspect("file",path="src/test")["data"]["items"][0]["text"]=="pass"
        assert inspect("diff")["data"]["items"]==[]
        return dict(action="submit",actions=[dict(action="accept",id=check["id"],note="reviewed tests",review_ref=proof["review_ref"])],commit=src["commit"],evidence="verified")
    if job["owner"]=="62":
        Path("src").mkdir(exist_ok=True)
        Path("src/test").write_text("pass")
        Path("src/private").write_text("not committed")
        push=call("mpa_git_sync",action="push",paths=["src/test"])
        return dict(action="submit",evidence="self test",commit=push["commit"])
    assert job["owner"]=="63" and job["git_check"]["author"]=="62"
    assert not Path(".git").exists() and not Path("src/private").exists()
    assert not Path("src/test").stat().st_mode & 0o222
    assert Path("src/test").read_text()=="pass"
    assert not call("mpa_git_sync",action="push")["ok"]
    assert not Path("verifier_input.py").stat().st_mode & 0o222
{checks}
    Path("target").mkdir()
    Path("target/check.txt").write_text("pass")
    return dict(action="submit",evidence="peer test",passed=True)"#));
    let _daemon = p.start();
    p.git_setup("must-verify");
    p.join("63");
    p.write(json!({"action":"automatic","on":true}));
    p.until(|b| {
        b["orders"][0]["state"] == "SUBMITTED"
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["state"] == "FAILED")
    })
}

#[test]
fn git_verifier_gets_a_clean_read_only_copy_and_cannot_publish_a_commit() {
    let board = git_verification(
        r#"    assert os.environ["MPA_VERIFICATION_RUN"]=="1" and os.environ["MPA_SNAPSHOT_RUN"]=="0"
    tmp=Path(os.environ["TMPDIR"])
    assert tmp.is_absolute() and tmp.stat().st_mode & 0o077 == 0
    assert tmp!=Path.cwd() and Path.cwd() not in tmp.parents
    for key in ["PYTHONPYCACHEPREFIX","PIP_CACHE_DIR","npm_config_cache","NODE_COMPILE_CACHE"]:
        assert Path(os.environ[key]).parent==tmp
    for args in [[],["-B"]]:
        subprocess.run(["python3",*args,"-c","import verifier_input; assert verifier_input.VALUE == 42"],check=True)
        assert not Path("__pycache__").exists()"#,
    );
    assert_eq!(board["orders"][0]["state"], "SUBMITTED", "{board}");
    assert_eq!(
        board["orders"][2]["git_check"]["commit"],
        board["orders"][1]["commit"]
    );
    assert_eq!(board["orders"][2]["result"], "peer test");
}

#[test]
fn git_verifier_rejects_unmanaged_cache_files_in_the_candidate() {
    let board = git_verification(
        r#"    Path("__pycache__").mkdir()
    Path("__pycache__/unexpected.pyc").write_bytes(b"unmanaged")"#,
    );
    let check = &board["orders"][2];
    assert_eq!(check["state"], "FAILED", "{board}");
    assert!(
        check["note"]
            .as_str()
            .is_some_and(|note| note.contains("verification_tree_changed")),
        "{board}"
    );
    assert_ne!(board["orders"][0]["state"], "SUBMITTED");
}

#[test]
fn scope_checkpoint_and_review_resume_the_same_git_or_snapshot_assignment() {
    let script = r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:return wait(create("limited",write_paths=["src/before"]))
        c=children[0]
        if c["state"]=="WAITING":
            request=c["scope_request"]
            assert not request["requires_user"]
            if "snapshot" in info:assert request["checkpoint"]==c["snapshot_id"]
            else:assert request["baseline"]["commit"]
            return wait(dict(action="scope.decide",scope_id=request["scope_id"],id=c["id"],approve=True,note="approved"))
        if c["state"]=="SUBMITTED":return wait(dict(action="accept",id=c["id"],note="checked both"))
        return wait()
    if "scope_request" not in job:
        Path("src").mkdir(exist_ok=True)
        Path("src/before").write_text("checkpoint")
        if "snapshot" not in info:
            assert call("mpa_git_sync",action="push",paths=["src/after"])["error"]=="outside_write_paths"
        return dict(action="scope.request",reason="also need src/after",write_paths=["src/after"],checkpoint="first part")
    assert job["note"]=="approved" and Path("src/before").read_text()=="checkpoint"
    assert job["write_paths"]==["src/before","src/after"]
    Path("src/after").write_text("continued")
    reply=dict(action="submit",evidence="resumed the same assignment")
    if "snapshot" not in info:
        sent=call("mpa_git_sync",action="push",paths=["src/before","src/after"])
        assert sent.get("updated"),sent
        reply["commit"]=sent["commit"]
    return reply"#;
    for snapshot in [true, false] {
        let p = TestProject::new();
        if snapshot {
            p.assignment(script)
        } else {
            p.git_assignment(script)
        }
        let _daemon = p.start();
        if snapshot {
            p.setup("resume")
        } else {
            p.git_setup("resume")
        }
        p.write(json!({"action":"automatic","on":true}));
        let board = p.until(|b| {
            b["orders"][1]["state"] == "ACCEPTED"
                || b["orders"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["state"] == "FAILED")
        });
        assert_eq!(board["orders"][1]["state"], "ACCEPTED", "{board}");
        assert_eq!(board["orders"].as_array().unwrap().len(), 2);
        assert_eq!(board["orders"][1]["scope_request"]["status"], "approved");
    }
}

#[test]
fn scope_git_sync_checks_intermediate_commits_even_when_final_diff_is_inside_the_grant() {
    let p = TestProject::new();
    p.git_assignment(r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:return wait(create("one",write_paths=["src"]))
        if children[0]["state"]=="WAITING":
            return wait(dict(action="answer",id=children[0]["id"],note="check on restart"))
        return wait()
    if job.get("note")=="check on restart":
        assert call("mpa_git_sync",action="push")["error"]=="outside_write_paths"
        return dict(action="submit",evidence="rejected full history")
    def git(*args):
        return subprocess.run(["git","-c","user.name=fixture","-c","user.email=fixture@example.invalid",*args],capture_output=True,check=True)
    Path("outside").write_text("not part of the assignment")
    git("add","outside")
    git("commit","-m","out of scope")
    Path("outside").unlink()
    Path("src").mkdir(exist_ok=True)
    Path("src/only").write_text("ok")
    git("add","-A")
    git("commit","-m","final file")
    result=call("mpa_git_sync",action="push")
    assert result["error"]=="outside_write_paths",result
    return dict(action="wait",note="retry in another run")"#);
    let _daemon = p.start();
    p.git_setup("outside");
    p.write(json!({"action":"automatic","on":true}));
    let board = p.until(|b| {
        b["orders"][1]["state"] == "SUBMITTED"
            || b["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["state"] == "FAILED")
    });
    assert_eq!(
        board["orders"][1]["result"], "rejected full history",
        "{board}"
    );
}

#[test]
fn interactive_tools_commit_the_confirmed_result_only_after_shutdown_and_recheck_the_source() {
    for (snapshot, late) in [(true, false), (true, true), (false, false)] {
        let p = TestProject::new();
        let script=r#"    def work(action,**kw):return call("project_work",action=action,**kw)
    assert work("read")["assigned_order"]==job["id"]
    if info["is_leader"]:
        assert "error" in work("checkpoint",request_id="no_root_draft")
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if children:return wait()
        result=wait(create("code",write_paths=["src"]))
    else:
        assert work("progress",text="observed input",request_id="p")["status"]=="recorded"
        assert "error" in work("preview",result={"action":"submit"})
        assert "error" in work("checkpoint",request_id="unchanged")
        Path("src/data").write_text("new")
        result=dict(action="submit",evidence="verified")
        if "snapshot" not in info:
            assert "error" in work("checkpoint",request_id="not_snapshot")
            result["commit"]=call("mpa_git_sync",action="push",paths=["src/data"])["commit"]
        else:
            Path("elsewhere").write_text("unexpected")
            assert "error" in work("checkpoint",request_id="bad_scope")
            assert "error" in work("preview",result=result)
            Path("elsewhere").unlink()
            assert "error" in work("checkpoint",request_id="forged",draft="outside")
            Path("target").mkdir(exist_ok=True)
            Path("target/cache").write_text("build")
            Path("target/link").hardlink_to("target/cache")
            saved=work("checkpoint",request_id="draft")
            assert saved["status"]=="saved" and saved["file_checkpoint"]["changed"]==1,saved
            assert saved["file_checkpoint"]["artifact_excluded"] is True
            assert "error" in work("preview",result=result)
            assert work("receipt",ticket=saved["ticket"])==saved
            assert work("checkpoint",request_id="alias")["file_checkpoint"]==saved["file_checkpoint"]
            Path("target/link").unlink()
            Path("target/cache").unlink()
            Path("target").rmdir()
            Path("src/data").write_text("second")
            assert work("checkpoint",request_id="draft")==saved
            fresh=work("checkpoint",request_id="changed")
            assert fresh["file_checkpoint"]["draft"]!=saved["file_checkpoint"]["draft"]
            Path("src/data").write_text("new")
    if "snapshot" in info:
        missing_action={k:v for k,v in result.items() if k!="action"}
        assert "error" in work("preview",result=missing_action)
    checked=work("preview",result=result)
    assert checked["status"]=="preflight",checked
    if "snapshot" in info:
        changed=dict(result,handoff=job["id"])
        assert work("confirm",result=changed,review_id=checked["review_id"],request_id="changed_result")["error"]=="work_preview_changed"
    if "snapshot" in info and not info["is_leader"]:
        Path("src/data").write_text("between")
        assert work("confirm",result=result,review_id=checked["review_id"],request_id="once")["error"]=="work_preview_changed"
        Path("src/data").write_text("new")
    request=dict(result=result,review_id=checked["review_id"],request_id="once")
    accepted=work("confirm",**request)
    assert accepted["status"]=="accepted" and work("confirm",**request)==accepted,accepted
    assert work("receipt",ticket=accepted["ticket"])==accepted
    assert work("progress",text="too late",request_id="late")["error"]=="run_submission_locked"
    assert "error" in work("checkpoint",request_id="late_checkpoint")
    if not info["is_leader"]:
        if LATE:Path("src/data").write_text("after")
    return dict(action="submit",evidence="legacy result must not override tool")"#.replace("LATE",if late{"True"}else{"False"});
        if snapshot {
            p.assignment(&script)
        } else {
            p.git_assignment(&script)
        }
        let _daemon = p.start();
        if snapshot {
            p.setup("interactive")
        } else {
            p.git_setup("interactive")
        }
        p.write(json!({"action":"automatic","on":true}));
        let b = p.until(|b| {
            b["orders"][0]["state"] == "FAILED"
                || matches!(
                    b["orders"][1]["state"].as_str(),
                    Some("SUBMITTED" | "FAILED")
                )
        });
        if late {
            assert_eq!(b["orders"][1]["state"], "FAILED", "{b}");
            assert!(
                b["orders"][1]["note"]
                    .as_str()
                    .unwrap()
                    .contains("submission_changed_after_accept"),
                "{b}"
            );
        } else {
            assert_eq!(b["orders"][1]["result"], "verified", "{b}");
        }
        let history = p.work(json!({"action":"run.history","order_id":b["orders"][1]["id"]}));
        let file = &history["items"][0]["attempt"]["file_checkpoint"];
        if snapshot {
            assert_eq!(file["changed"], 1, "{history}");
            assert!(file["saved_ms"].is_i64());
            assert!(file["manifest"].is_string());
            assert_eq!(file["pinned"], late, "{file}");
            assert_eq!(file["artifact_excluded"], false);
            assert_eq!(file["input"], history["items"][0]["claim"]["input"]);
        } else {
            assert!(file.is_null());
        }
    }
}

#[test]
fn excerpt_helper_has_no_channel_admin_or_exec_credentials_and_cannot_choose_another_source() {
    let p = TestProject::new();
    p.assignment(r#"
    if job["outcome"]!="probe":return dict(action="submit",evidence="setup")
    req=dict(action="reviewer",request_id="one",source=dict(action="file",path="src/data"),question="read test")
    assert not call("project_work",action="assistant.reserve",role="reviewer",digest="chosen",request_id="bypass")["ok"]
    assert not call("project_context",**dict(req,source=dict(action="file",path="../other")))["ok"]
    result=call("project_context",**req)
    assert result.get("status")=="completed" and "excerpt checked" in result["answer"],result
    assert call("project_context",**req)==result and "seat" not in result
    for key in ("twice", "third"):
        new = call("project_context",**dict(req, request_id=key, question="read " + key))
        assert new["status"]=="completed" and new["ticket"] != result["ticket"],new
    return dict(action="submit",evidence="three isolated reviews")
"#);
    let host = p.ws.root.join("stub-bin/codex");
    let script=fs::read_to_string(&host).unwrap().replace("def assignment():",r#"def assignment():
    if os.environ.get("MPA_EXCERPT_ONLY")=="1":
        assert os.environ["MPA_ROLE"]=="subagent"
        for k in ["AGENT_CHANNEL_ID","AGENT_CHANNEL_TOKEN","AGENT_CHANNEL_CREDENTIALS_FILE","MPA_ADMIN_TOKEN",
                 "MPA_ADMIN_SOCKET","MPA_EXEC_SOCKET","MPA_SESSION_NONCE","MPA_WORK_RUN","MPA_SNAPSHOT_RUN"]:
            assert not os.environ.get(k),k
        assert not Path("src").exists()
        return dict(note="excerpt checked")"#);
    fs::write(&host, script).unwrap();
    let _daemon = p.start();
    p.setup("one");
    p.write(json!({"action":"create","outcome":"probe","scope":"reader","acceptance":"identity"}));
    p.write(json!({"action":"automatic","on":true}));
    let board = p.until(|b| {
        matches!(
            b["orders"][1]["state"].as_str(),
            Some("SUBMITTED" | "FAILED")
        )
    });
    assert_eq!(
        board["orders"][1]["result"], "three isolated reviews",
        "{board}"
    );
    let count: i64 = p
        .db()
        .query_row(
            "SELECT count(*) FROM work_interactions WHERE kind='assistant'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 3);
}

#[test]
fn reviewer_receives_the_selected_child_evidence_without_a_review_capability() {
    let p = TestProject::new();
    p.assignment(r#"
    if not info["is_leader"]:return dict(action="submit", evidence="observed value 731")
    if job["outcome"]!="check evidence":return dict(action="submit",evidence="setup")
    children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
    if not children:return wait(create("measure"))
    c=children[0]
    if c["state"]!="SUBMITTED":return wait()
    req=dict(action="reviewer",request_id="evidence-1",source=dict(action="evidence",order_id=c["id"]),question="report the observation")
    result=call("project_context",**req)
    assert "saw the measurement" in result.get("answer",""),result
    assert call("project_context",**req)==result
    return dict(action="submit",evidence="reviewed",actions=[dict(action="accept",id=c["id"],note="checked")])
"#);
    let host = p.ws.root.join("stub-bin/codex");
    let script = fs::read_to_string(&host).unwrap().replace(
        "def assignment():",
        r#"def assignment():
    if os.environ.get("MPA_EXCERPT_ONLY")=="1":
        msg=str(r["params"])
        assert "observed value 731" in msg and "verification" in msg
        assert "review_ref" not in msg and "observed_ms" not in msg
        return dict(note="saw the measurement")"#,
    );
    fs::write(&host, script).unwrap();
    let _daemon = p.start();
    p.setup("setup");
    p.write(json!({"action":"create","outcome":"check evidence","scope":"validate","acceptance":"read the measurement"}));
    p.write(json!({"action":"automatic","on":true}));
    let b = p.until(|b| {
        matches!(
            b["orders"][1]["state"].as_str(),
            Some("SUBMITTED" | "FAILED")
        ) || b["orders"][2]["state"] == "FAILED"
    });
    assert_eq!(b["orders"][1]["result"], "reviewed", "{b}");
}
