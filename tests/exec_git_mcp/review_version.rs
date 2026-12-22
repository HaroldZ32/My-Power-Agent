// Exercise real hub commits and the staged-reply recovery path. The trigger
// pauses only the old review. The member's second submission can still finish.
use super::*;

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
        self.write(json!({"action":"create","outcome":outcome,"scope":"source","write_paths":["src"],"acceptance":"verified"}));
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
    for mode in ["accept", "cite", "report", "legacy", "unrelated"] {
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
        if !matches!(mode, "legacy" | "unrelated") {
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
            if mode == "legacy" { 4 } else { 3 }
        );
        assert_eq!(b["orders"][0]["note"], "stale_child_review");
        assert_eq!(b["orders"][0]["state"], "READY");
        if mode != "legacy" {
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
