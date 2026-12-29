use super::*;

#[tokio::test]
async fn accepted_git_dependency_is_input_but_scope_still_checks_member_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = root.join(".git");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "user.name=fixture",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let commit = |path: &str, data: &str| {
        std::fs::write(root.join(path), data).unwrap();
        git(&["add", path]);
        git(&["commit", "-qm", path]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "-qb", "worker"]);
    let common = commit("feature", "old");
    git(&["checkout", "-qb", "source"]);
    let dependency = commit("feature", "accepted");
    git(&["checkout", "-q", "worker"]);
    let base = commit("readme", "prior work");
    git(&[
        "merge",
        "-q",
        "--no-ff",
        "-m",
        "incorporate accepted work",
        &dependency,
    ]);
    let candidate = commit("tests", "ok");
    let mut job = json!({"order":{"write_paths":["tests"]},"dependencies":[{"state":"ACCEPTED","commit":dependency}]});
    let check = |job: Value, base: String, id: String| {
        let repo = repo.clone();
        async move { delivered(&job, &repo, &base, &id, "worker").await }
    };
    assert_eq!(
        check(job.clone(), base.clone(), candidate.clone())
            .await
            .unwrap(),
        json!(["tests"])
    );
    job["dependencies"][0]["state"] = json!("SUBMITTED");
    assert_eq!(
        check(job.clone(), base.clone(), candidate.clone())
            .await
            .unwrap_err(),
        "outside_write_paths"
    );
    job["dependencies"][0]["state"] = json!("ACCEPTED");
    job["dependencies"][0]["commit"] = json!(common);
    assert_eq!(
        check(job.clone(), base.clone(), candidate.clone())
            .await
            .unwrap_err(),
        "outside_write_paths"
    );
    job["dependencies"][0]["commit"] = json!(dependency);
    let changed = commit("feature", "local rewrite");
    assert_eq!(
        check(job.clone(), base.clone(), changed).await.unwrap_err(),
        "outside_write_paths"
    );
    let restored = commit("feature", "accepted");
    assert_eq!(
        check(job.clone(), base.clone(), restored)
            .await
            .unwrap_err(),
        "outside_write_paths"
    );
    git(&["checkout", "-qb", "rewrite", &base]);
    git(&["merge", "--no-commit", "--no-ff", &dependency]);
    let rewrite = commit("feature", "edited in merge");
    assert_eq!(
        delivered(&job, &repo, &base, &rewrite, "rewrite")
            .await
            .unwrap_err(),
        "outside_write_paths"
    );
    git(&["checkout", "-qb", "downstream", &dependency]);
    let fast = commit("tests", "more");
    assert_eq!(
        delivered(&job, &repo, &common, &fast, "downstream")
            .await
            .unwrap(),
        json!(["tests"])
    );

    job["order"] = json!({"write_paths":["."],"dispatch_scope":{"exclude":["future","blocked"]}});
    let changed = commit("future", "f1");
    assert_eq!(
        delivered(&job, &repo, &fast, &changed, "downstream")
            .await
            .unwrap_err(),
        "outside_write_paths"
    );
    git(&["mv", "future", "approved"]);
    git(&["commit", "-qm", "r1"]);
    let renamed = git(&["rev-parse", "HEAD"]);
    for baseline in [&fast, &changed] {
        assert_eq!(
            delivered(&job, &repo, baseline, &renamed, "downstream")
                .await
                .unwrap_err(),
            "outside_write_paths"
        );
    }
    std::os::unix::fs::symlink("approved", root.join("link")).unwrap();
    git(&["add", "link"]);
    git(&["commit", "-qm", "l1"]);
    git(&["rm", "-q", "link"]);
    git(&["commit", "-qm", "l2"]);
    let no_link = git(&["rev-parse", "HEAD"]);
    assert_eq!(
        delivered(&job, &repo, &renamed, &no_link, "downstream")
            .await
            .unwrap_err(),
        "outside_write_paths"
    );
}
