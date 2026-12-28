const VERIFY: &str = r#"    if info["is_leader"]:
        children=[o for o in call("project_plan",action="queue")["orders"] if o["parent"]==job["id"]]
        if not children:
            key=job["outcome"]
            child=create(key,write_paths=["src/"+key])
            reply=wait(child)
            if job.get("planning"):
                assert not snap["write_paths"]
                reply["plan"]=dict(scope="update "+key,acceptance="verified "+key,
                    verification="combined suite",write_paths=child["write_paths"])
            return reply
        actions=[dict(action="accept",id=o["id"],note="reviewed") for o in children if o["state"]=="SUBMITTED"]
        if job.get("integration"):
            g=job["integration"]
            if g["state"]=="conflict":return wait(*actions)
            assert g["state"]=="ready" and snap["input"]==g["snapshot_id"]
            test=next(o for o in children if o["id"]==g["check_id"])
            assert test["integration_check"]["snapshot_id"]==snap["input"]
            if test["state"] not in ("ACCEPTED","SUBMITTED"):return wait()
            if not test["integration_check"]["passed"]:return wait()
            return dict(action="submit",actions=actions,integration_id=g["id"],evidence="peer reviewed",
                project_handoff=dict(progress="tested",remaining="approve",verify="combined suite"))
        if children[0]["state"] not in ("ACCEPTED","SUBMITTED"):return wait()
        return dict(wait(*actions),integrate=dict(orders=[children[0]["id"]],verifier="63",checks="combined suite"))
    if job.get("resolution"):
        resolution=job["resolution"]
        assert resolution["left"]["outcome"]=="left" and resolution["left"]["revision"]==2
        assert resolution["left"]["order_id"]!=job["parent"]
        sides=call("project_snapshot",action="conflict",path="src/data")
        assert sides["left"]["text"]=="left" and sides["right"]["text"]=="right"
        Path("src/data").write_text("both")
        return dict(action="submit",evidence="combined")
    if job.get("integration_check"):
        test=job["integration_check"]
        assert job["owner"]=="63" and not snap["write_paths"] and snap["input"]==test["snapshot_id"]
        assert job["acceptance"]=="combined suite" and not Path("target").exists()
        assert not Path("src/data").stat().st_mode & 0o222
        assert not Path("src").stat().st_mode & 0o222
        Path("target").mkdir()
        Path("target/checked").write_text("temporary output")
        if snap["revision"]==2 and Path("src/data").read_text()!="old":
            assert Path("src/data").read_text()=="both"
            return dict(action="submit",passed=True,evidence="tested resolution")
        files=sorted(p.name for p in Path("src").iterdir() if p.name in ("a","b","bad"))
        result=subprocess.run([sys.executable,"-c","from pathlib import Path; assert not Path('src/bad').exists()"])
        return dict(action="submit",passed=result.returncode==0,evidence="tested "+",".join(files))
    Path("src",job["scope"]).write_text(job["scope"])
    return dict(action="submit",evidence="unit tests passed")"#;

fn submitted(p: &TestProject, n: usize) -> Value {
    let b = p.until(|b| {
        b["orders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["state"] == "FAILED")
            || b["orders"][n]["state"] == "SUBMITTED"
    });
    assert_eq!(b["orders"][n]["state"], "SUBMITTED", "{b}");
    b
}

fn approve(b: &Value, n: usize) -> Value {
    let o = &b["orders"][n];
    let g = &o["integration"];
    json!({"action":"version.promote","id":o["id"],"expected_instance":b["instance"],
           "integration_id":g["id"],"snapshot_id":g["snapshot_id"],"revision":b["project_version"]["revision"],
           "order_version":o["version"],"verification_run":g["verification"]["run"],
           "version":b["version"],"request_id":format!("approve-{}",o["id"]),"note":"verified and approved"})
}

fn reject(p: &TestProject, r: &Value) {
    let ws = &p.ws;
    let out = run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["work", "--name", "snap", &r.to_string()],
        Some(&p.path),
    );
    assert!(
        !out.status.success(),
        "unexpectedly approved {r}: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}
