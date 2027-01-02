//! Phase one of a managed Git claim. Inspect only local object IDs here.
//! Fetching, checking out and starting a host still require an actual claim.
use super::*;

fn revision(repo: &Path, rev: &str) -> Result<String, String> {
    let out = run_git(&["rev-parse", "--verify", "--quiet", rev], Some(repo))?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || !candidate::oid(&id) {
        return Err("unverified_git_revision".into());
    }
    Ok(id)
}

pub(super) fn read(paths: &ManagedPaths, target: &Value) -> Result<Value, String> {
    let project = target["project"].as_str().ok_or("missing_project")?;
    let owner = target["owner"].as_str().ok_or("missing_owner")?;
    let hub = paths.hub_git_dir(project)?;
    let workspace = paths.agent_workspace_dir(project, owner)?;
    let branch = ManagedPaths::agent_branch_name(owner);
    let repo = if workspace.try_exists().map_err(|e| e.to_string())? {
        crate::orchestrator::git::verify_origin_matches_hub(&workspace, &hub)?;
        let current = run_git(&["branch", "--show-current"], Some(&workspace))?;
        if !current.status.success() || String::from_utf8_lossy(&current.stdout).trim() != branch {
            return Err("unexpected_work_branch".into());
        }
        &workspace
    } else {
        // clone_agent_workspace creates the agent branch at the hub HEAD.
        &hub
    };
    let Ok(head) = revision(repo, "HEAD^{commit}") else {
        // Only a verified unborn branch represents an empty input. An
        // unreadable or damaged object must not mint a new retry budget.
        let symbolic = run_git(&["symbolic-ref", "-q", "HEAD"], Some(repo))?;
        let name = String::from_utf8_lossy(&symbolic.stdout);
        if !symbolic.status.success()
            || !name.starts_with("refs/heads/")
            || run_git(
                &["show-ref", "--verify", "--quiet", name.trim()],
                Some(repo),
            )?
            .status
            .code()
                != Some(1)
        {
            return Err("git_input_unavailable".into());
        }
        return Ok(json!({"head":null,"base":null,"tree":"unborn"}));
    };
    let base = if target["leader"] == true {
        head.clone()
    } else {
        scope::trusted(&hub, &branch)?
    };
    let tree = revision(repo, &format!("{head}^{{tree}}"))?;
    Ok(json!({"head":head,"base":base,"tree":tree}))
}

#[test]
fn retry_git_probe_tracks_the_actual_checkout_and_rejects_unrelated_workspaces() {
    let root = tempfile::tempdir().unwrap();
    let paths = ManagedPaths {
        data_root: root.path().to_owned(),
    };
    let hub = paths.hub_git_dir("a").unwrap();
    let target = json!({"project":"a","owner":"1","leader":true});
    let agent = paths.agent_workspace_dir("a", "1").unwrap();
    let branch = ManagedPaths::agent_branch_name("1");
    let git =
        |dir: &Path, args: &[&str]| assert!(run_git(args, Some(dir)).unwrap().status.success());
    std::fs::create_dir_all(&hub).unwrap();
    git(&hub, &["init", "-q"]);
    assert_eq!(read(&paths, &target).unwrap()["tree"], "unborn");
    let change = |dir: &Path| {
        std::fs::write(dir.join("data"), mint_random_hex(4).unwrap()).unwrap();
        git(dir, &["add", "data"]);
        git(
            dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--no-gpg-sign",
                "-qm",
                "test",
            ],
        );
    };
    change(&hub);
    let first = read(&paths, &target).unwrap();
    assert!(!agent.exists());
    crate::orchestrator::git::clone_agent_workspace(&hub, &agent, &branch).unwrap();
    assert_eq!(first, read(&paths, &target).unwrap());
    change(&agent);
    assert_ne!(first["tree"], read(&paths, &target).unwrap()["tree"]);
    let member = json!({"project":"a","owner":"2","leader":false});
    let member_dir = paths.agent_workspace_dir("a", "2").unwrap();
    let member_branch = ManagedPaths::agent_branch_name("2");
    git(&hub, &["branch", &member_branch]);
    change(&hub);
    let next = read(&paths, &member).unwrap();
    assert_eq!(next["base"], first["head"]);
    assert_ne!(next["base"], next["head"]);
    crate::orchestrator::git::clone_agent_workspace(&hub, &member_dir, &member_branch).unwrap();
    assert_eq!(next, read(&paths, &member).unwrap());
    change(&member_dir);
    let unpublished = read(&paths, &member).unwrap();
    assert_eq!(unpublished["base"], first["head"]);
    assert_ne!(unpublished["tree"], next["tree"]);
    git(
        &agent,
        &["remote", "set-url", "origin", root.path().to_str().unwrap()],
    );
    assert!(read(&paths, &target).is_err());
}
