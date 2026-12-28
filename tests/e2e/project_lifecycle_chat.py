"""M68 E1 (O20-O23, O47): Live default home-screen TUI + real Pi host verification
for ordinary project creation (managed empty workspace & user-supplied local Git source
with create-to-staffing continuation), pause/resume/abort status transitions (distinct
from grant_stop & process kill), project deletion & same-name recreation UID cascade
invalidation, digest-pinned GitAction branch operations (git_apply, git_revoke,
git_reconcile + git_operations lookup without raw paths), and formal snapshot version
queries & version_restore."""
from contextlib import ExitStack
import json
from pathlib import Path
import subprocess
import tempfile

from goal_chat import integrated, PROJECT as SNAP_PROJECT
from intake_chat import git
from model_meeting import MODULE
from personal_tools import model_input, setup, turns
from plan_lab import pending, proposed
from roadmap_lab import Lab
from terminal_lab import Terminal


def approve_plan(lab, tty, req, done_marker):
    tty.keys("1", "Enter")
    tty.wait(done_marker, absent=("正在回复",), timeout=40)
    saved = lab.api("secretary", action="personal.request", id=req["id"])
    assert saved["state"] == "done", saved
    return saved["receipt"]


def parse_tool_msgs(messages):
    out = []
    for m in messages:
        if m.get("role") != "tool":
            continue
        c = m.get("content")
        if isinstance(c, list):
            c = "".join(p.get("text", "") for p in c if isinstance(p, dict))
        if isinstance(c, str) and c.strip():
            try:
                out.append(json.loads(c))
            except json.JSONDecodeError:
                out.append({"raw_text": c})
        elif isinstance(c, dict):
            out.append(c)
    return out


# ---------------------------------------------------------------------------
# 1. O21 + O22: Empty project create (refusal, edit, create->staffing continuation),
#    local Git source create, pause/resume/abort (status drift & grant distinction),
#    delete & same-name recreation invalidating all old UID approvals + receipt recheck
# ---------------------------------------------------------------------------
def verify_create_status_delete_and_recreation():
    with tempfile.TemporaryDirectory(prefix="m68-e1-lifecycle-") as root:
        lab = Lab(Path(root), review_reads=True)
        with ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                assert "chat_project" in str(names), names
                tmsgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}

                if api.step == "create_empty_team":
                    if cont.get("tool") == "chat_project" and cont.get("state") == "done":
                        if cont.get("result", {}).get("action") == "create":
                            return "chat_staffing", dict(
                                mode="hire", harness="pi", count=2, leader="first"
                            )
                    if cont.get("tool") == "chat_staffing" and cont.get("state") == "done":
                        return "E1-CREATED-AND-STAFFED"
                    if cont.get("change"):
                        return "chat_project", dict(
                            action="create",
                            project="phoenix",
                            staffing={"mode": "hire", "harness": "pi", "count": 2, "leader": "first"},
                        )
                    return "chat_project", dict(action="create", project=api.target_proj)

                if api.step == "create_local_git":
                    wire = str(messages)
                    assert str(api.secret_repo) not in wire, "raw local path leaked to model"
                    if cont.get("state") == "done":
                        return "E1-LOCAL-GIT-CREATED"
                    return "chat_project", dict(
                        action="create",
                        project=api.target_proj,
                        source=1,
                        snapshot=bool(getattr(api, "use_snapshot", False)),
                    )

                if api.step in ("pause", "resume", "abort"):
                    if cont.get("state") == "done":
                        return f"E1-STATUS-{api.step.upper()}-DONE"
                    return "chat_project", dict(
                        action=api.step, project=api.target_proj, note=f"{api.step} via home"
                    )

                if api.step == "delete_need_force":
                    if not tmsgs:
                        return "chat_project", dict(action="delete", project="phoenix")
                    obs["delete_no_force"] = tmsgs[-1]
                    return "E1-DELETE-NEEDS-FORCE"

                if api.step == "delete_force":
                    if cont.get("state") == "done":
                        return "E1-DELETED-PHOENIX"
                    return "chat_project", dict(action="delete", project="phoenix", force=True)

                if api.step == "recheck_receipt":
                    if not tmsgs:
                        return "chat_follow", dict(action="status", request=api.check_req_id)
                    obs["receipt_status"] = tmsgs[-1]
                    return "E1-RECEIPT-RECHECKED"

                return proposed(api, messages, names)

            api = setup(lab, stack, script)

            # Prepare a real committed local Git repo for `create` with `[local source]`.
            local_repo = lab.home / "private-gitbox-src"
            local_repo.mkdir()
            (local_repo / "README.md").write_text("# Gitbox\n")
            git(lab, local_repo, "init", "-q", "-b", "main")
            git(lab, local_repo, "add", "README.md")
            git(
                lab,
                local_repo,
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "init gitbox",
            )
            local_repo_head = git(lab, local_repo, "rev-parse", "HEAD")
            (local_repo / "README.md").write_text("# Gitbox dirty uncommitted\n")
            api.secret_repo = local_repo

            with Terminal(lab).open("zh", 136, 45) as tty:
                # 1a. Refusal on empty create leaves zero projects & zero workspace directories.
                api.step, api.target_proj, api.number = "create_empty_team", "draft-zero", 1
                tty.paste("新建空白项目 draft-zero")
                tty.keys("Enter")
                req = pending(lab, tty)
                tty.wait("创建项目", also=("draft-zero", "受管空白工作区"))
                assert not [p for p in lab.cli("mpa_project", "--json", "list")["projects"] if p["name"] == "draft-zero"]
                tty.keys("n")
                tty.wait("已拒绝")
                assert not [p for p in lab.cli("mpa_project", "--json", "list")["projects"] if p["name"] == "draft-zero"]
                assert not (lab.root / "data" / "workspaces" / "draft-zero").exists()

                # 1b. Propose `ember`, revise via `2` (edit) to `phoenix` + 2-person team, approve both!
                api.step, api.target_proj, api.number = "create_empty_team", "ember", 3
                tty.paste("先新建空白项目 ember")
                tty.keys("Enter")
                req1 = pending(lab, tty)
                tty.wait("创建项目", also=("ember", "受管空白工作区"))
                tty.keys("2", "Enter")
                tty.paste("项目名改成 phoenix，建成后招两位成员，第一位带队。")
                tty.keys("Enter")
                tty.wait("旧版已失效", also=("phoenix", "v2", "已保留后续组队条件"), timeout=35)
                assert lab.api("secretary", action="personal.request", id=req1["id"])["state"] == "superseded"
                req2 = pending(lab, tty)
                assert req2["revision"] == 2 and req2["effect"]["project"] == "phoenix"
                tty.keys("1", "Enter")
                tty.wait("新建 2", also=("任命负责人", "phoenix"), timeout=35)
                create_rec = lab.api("secretary", action="personal.request", id=req2["id"])
                assert create_rec["state"] == "done"
                phoenix_uid_1 = lab.board("phoenix")["instance"]
                assert create_rec["receipt"]["result"]["instance"] == phoenix_uid_1
                req_staff = pending(lab, tty)
                assert req_staff["effect"]["target"]["project"] == "phoenix"
                tty.keys("1", "Enter")
                tty.wait("E1-CREATED-AND-STAFFED", absent=("正在回复",), timeout=40)
                b_phoenix = lab.board("phoenix")
                assert len(b_phoenix["seats"]) == 2 and b_phoenix["leader"] in b_phoenix["seats"]
                staffed_ids = sorted(b_phoenix["seats"].keys())

                # 1c. Create a Git-hub project `gitbox` from dirty user-supplied `[local source]` (`snapshot=False`)
                #     cloning ONLY committed HEAD without modifying dirty working tree; also verify `snapshot=True`
                #     on a dirty HEAD displays the source-mutation warning!
                api.step, api.target_proj, api.use_snapshot, api.number = (
                    "create_local_git",
                    "gitbox-snap-warn",
                    True,
                    1,
                )
                tty.paste(f"把 “{local_repo}” 开启快照创建为项目 gitbox-snap-warn")
                tty.keys("Enter")
                req_snap_warn = pending(lab, tty)
                assert req_snap_warn["effect"]["source_summary"]["writes_source"] is True
                tty.wait(
                    "风险提示：已启用 --snapshot，可能初始化并提交源目录文件",
                    also=("gitbox-snap-warn",),
                )
                tty.keys("n")
                tty.wait("已拒绝")
                assert git(lab, local_repo, "rev-parse", "HEAD") == local_repo_head

                api.step, api.target_proj, api.use_snapshot, api.number = (
                    "create_local_git",
                    "gitbox",
                    False,
                    2,
                )
                tty.paste(f"把 “{local_repo}” 接入创建为 Git 仓库项目 gitbox")
                tty.keys("Enter")
                req_gitbox = pending(lab, tty)
                assert req_gitbox["effect"]["source_summary"]["writes_source"] is False
                assert req_gitbox["effect"]["source_summary"]["dirty_count"] == 1
                tty.wait("创建项目", also=("gitbox", "仅克隆已提交 HEAD", str(local_repo)))
                tty.keys("1", "Enter")
                tty.wait("E1-LOCAL-GIT-CREATED", absent=("正在回复",), timeout=35)
                b_gitbox = lab.board("gitbox")
                assert b_gitbox["status"] == "active" and not b_gitbox["automatic"]
                assert git(lab, local_repo, "rev-parse", "HEAD") == local_repo_head
                assert (local_repo / "README.md").read_text() == "# Gitbox dirty uncommitted\n"

                # 1d. Pause / Resume / Abort on `gitbox` + concurrent status drift test + order impact on abort.
                lab.write("gitbox", action="enable")
                lab.spawn("7101")
                lab.write("gitbox", action="join", agent="7101", harness="pi")
                lab.write("gitbox", action="leader", agent="7101")
                lab.write(
                    "gitbox",
                    action="create",
                    outcome="Queued task before abort",
                    scope="README.md",
                    acceptance="Check abort cancels unstarted open order",
                )
                api.step, api.target_proj, api.number = "pause", "gitbox", 2
                tty.paste("暂停项目 gitbox")
                tty.keys("Enter")
                req_pause = pending(lab, tty)
                tty.wait("暂停项目", also=("gitbox", "active → paused", "未结工单 1"))
                rec_pause = approve_plan(lab, tty, req_pause, "E1-STATUS-PAUSE-DONE")
                assert rec_pause["result"]["status"] == "paused"
                assert lab.cli("mpa_project", "--json", "status", "--name", "gitbox")["project"]["status"] == "paused"

                # Resume `gitbox`, then propose `pause` again, mutate board version concurrently -> drift forces v2 review!
                api.step, api.target_proj, api.number = "resume", "gitbox", 2
                tty.paste("恢复项目 gitbox")
                tty.keys("Enter")
                req_resume = pending(lab, tty)
                tty.wait("恢复项目", also=("gitbox", "paused → active"))
                approve_plan(lab, tty, req_resume, "E1-STATUS-RESUME-DONE")
                assert lab.cli("mpa_project", "--json", "status", "--name", "gitbox")["project"]["status"] == "active"

                api.step, api.target_proj, api.number = "pause", "gitbox", 1
                tty.paste("再把 gitbox 暂停")
                tty.keys("Enter")
                req_pause_drift = pending(lab, tty)
                tty.wait("暂停项目", also=("gitbox", "v1"))
                # Concurrent order addition changes board version & open_orders_count before approval!
                lab.write(
                    "gitbox",
                    action="create",
                    outcome="Second queued task",
                    scope="README.md",
                    acceptance="Forces status plan re-review",
                )
                tty.keys("1", "Enter")
                tty.wait("旧版已失效", also=("gitbox", "v2", "未结工单 2"), timeout=25)
                req_pause_v2 = pending(lab, tty)
                assert req_pause_v2["revision"] == 2
                tty.keys("n")
                tty.wait("已拒绝")
                assert lab.cli("mpa_project", "--json", "status", "--name", "gitbox")["project"]["status"] == "active"

                # Irreversible `abort` cancels unstarted open orders while keeping project record auditable.
                api.step, api.target_proj, api.number = "abort", "gitbox", 2
                tty.paste("中止项目 gitbox")
                tty.keys("Enter")
                req_abort = pending(lab, tty)
                tty.wait("中止项目", also=("高风险不可逆中止", "预计取消工单数 2"))
                approve_plan(lab, tty, req_abort, "E1-STATUS-ABORT-DONE")
                b_aborted = lab.board("gitbox")
                assert b_aborted["status"] == "aborted"
                assert all(o["state"] == "CANCELLED" for o in b_aborted["orders"])

                # 1e. Delete `phoenix`: without force -> unavailable; with force=true -> deletes board & workspace,
                #     preserves agent identities, and invalidates stale UID references on same-name recreation!
                api.step, api.number = "delete_need_force", 2
                tty.paste("删除项目 phoenix")
                tty.keys("Enter")
                tty.wait("E1-DELETE-NEEDS-FORCE", absent=("正在回复",), timeout=30)
                assert obs["delete_no_force"]["state"] == "unavailable"
                assert obs["delete_no_force"]["reason"] == "project_has_work_board_requires_force"

                api.step, api.number = "delete_force", 2
                tty.paste("确认强制删除项目 phoenix")
                tty.keys("Enter")
                req_del = pending(lab, tty)
                tty.wait("删除项目", also=("phoenix", phoenix_uid_1, "强制删除", "保留人员身份档案"))
                del_rec = approve_plan(lab, tty, req_del, "E1-DELETED-PHOENIX")
                assert del_rec["result"]["status"] == "deleted"
                assert not [p for p in lab.cli("mpa_project", "--json", "list")["projects"] if p["name"] == "phoenix"]
                assert not (lab.root / "data" / "workspaces" / "phoenix").exists()
                # Agent identities created earlier remain intact in the organization directory!
                people_ids = [p["id"] for p in lab.api("people", action="list")["people"]]
                for aid in staffed_ids:
                    assert aid in people_ids, (aid, people_ids)

                # Receipt recheck right after deletion: current_state_changed == False, project_deleted == True.
                api.step, api.check_req_id, api.number = "recheck_receipt", req_del["id"], 2
                tty.paste("核对刚才删除 phoenix 的回执")
                tty.keys("Enter")
                tty.wait("E1-RECEIPT-RECHECKED", absent=("正在回复",), timeout=30)
                assert obs["receipt_status"]["current_state_changed"] is False
                assert obs["receipt_status"]["live_status"]["project_deleted"] is True

                # Leave a pending pause proposal on a fresh `phoenix`, delete & recreate `phoenix` externally
                # before approving -> old approval MUST fail closed with stale_project_instance!
                api.step, api.target_proj, api.number = "create_empty_team", "phoenix", 1
                # Temporarily disable continuation staffing for plain empty recreate:
                def plain_create_or_pause(api2, messages2, names2):
                    tmsgs2 = parse_tool_msgs(messages2)
                    cont2 = model_input(messages2).get("continuation") or {}
                    if cont2.get("state") == "done":
                        return f"E1-PLAIN-{api2.step}-DONE"
                    if api2.step == "recheck_del_after_recreate":
                        if not tmsgs2:
                            return "chat_follow", dict(action="status", request=req_del["id"])
                        obs["receipt_after_recreate"] = tmsgs2[-1]
                        return "E1-RECREATE-DRIFT-CHECKED"
                    return "chat_project", dict(action=api2.step, project="phoenix")

                api.script = plain_create_or_pause
                api.step, api.number = "create", 2
                tty.paste("重新新建空白项目 phoenix")
                tty.keys("Enter")
                req_recreate = pending(lab, tty)
                approve_plan(lab, tty, req_recreate, "E1-PLAIN-create-DONE")
                phoenix_uid_2 = lab.board("phoenix")["instance"]
                assert phoenix_uid_2 != phoenix_uid_1

                # Rechecking the earlier deletion receipt now detects `project_recreated_with_new_instance`!
                api.step, api.number = "recheck_del_after_recreate", 2
                tty.paste("再查一次刚才删除 phoenix 的回执状态")
                tty.keys("Enter")
                tty.wait("E1-RECREATE-DRIFT-CHECKED", absent=("正在回复",), timeout=30)
                assert obs["receipt_after_recreate"]["current_state_changed"] is True
                assert (
                    obs["receipt_after_recreate"]["live_status"]["recreated_instance"]
                    == phoenix_uid_2
                )

                # Create a pending `pause` card pinned to `phoenix_uid_2`, then delete & recreate `phoenix` (`uid_3`)
                # via CLI before clicking approve -> old approval MUST NOT pause `uid_3`!
                api.step, api.number = "pause", 1
                tty.paste("暂停新的 phoenix")
                tty.keys("Enter")
                req_stale_pause = pending(lab, tty)
                tty.wait("暂停项目", also=("phoenix", phoenix_uid_2))
                lab.cli("mpa_project", "--json", "delete", "--name", "phoenix", "--force")
                src_p3 = lab.home / "phoenix-v3-src"
                src_p3.mkdir()
                (src_p3 / "A.txt").write_text("v3\n")
                lab.cli("mpa_project", "--json", "new", "--name", "phoenix", "--location", str(src_p3), "--snapshot")
                phoenix_uid_3 = lab.board("phoenix")["instance"]
                assert phoenix_uid_3 not in (phoenix_uid_1, phoenix_uid_2)
                tty.keys("1", "Enter")
                tty.wait("暂停原因 stale_project_instance", timeout=25)
                assert lab.cli("mpa_project", "--json", "status", "--name", "phoenix")["project"]["status"] == "active"
                print(
                    "M68 E1 create/status/delete/recreate verified:",
                    phoenix_uid_1,
                    "->",
                    phoenix_uid_2,
                    "->",
                    phoenix_uid_3,
                )


# ---------------------------------------------------------------------------
# 2. O23: Project Git operations (read-only preview with 0 rows on refusal,
#    target branch drift invalidating digest, create_branch & merge execution,
#    git_revoke, git_reconcile, and git_operations lookup redacting raw paths)
# ---------------------------------------------------------------------------
def verify_project_git_operations():
    with tempfile.TemporaryDirectory(prefix="m68-e1-gitops-") as root:
        lab = Lab(Path(root), review_reads=True)
        with ExitStack() as stack:
            obs = {}

            def script(api, messages, names):
                wire = str(messages)
                assert str(api.repo_dir) not in wire, "raw repository path leaked to model"
                tmsgs = parse_tool_msgs(messages)
                cont = model_input(messages).get("continuation") or {}
                if cont.get("state") == "done":
                    return f"E1-GIT-{api.step}-DONE"
                if api.step == "lookup_git_ops":
                    if cont.get("state") == "verified":
                        obs["git_ops_page"] = cont
                        return "E1-GIT-OPS-VERIFIED"
                    if not tmsgs:
                        return "chat_lookup", dict(view="git_operations", project="repo-proj")
                    obs["git_ops_page"] = tmsgs[-1]
                    return "E1-GIT-OPS-VERIFIED"
                return "chat_project", dict(**api.git_args)

            api = setup(lab, stack, script)

            repo = lab.home / "secret-checkout-repo"
            repo.mkdir()
            (repo / "app.txt").write_text("base\n")
            git(lab, repo, "init", "-q", "-b", "main")
            git(lab, repo, "add", "app.txt")
            git(
                lab,
                repo,
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "base commit",
            )
            base_sha = git(lab, repo, "rev-parse", "HEAD")
            # Create `release` target branch (not checked out, since `main` is checked out).
            git(lab, repo, "branch", "release", base_sha)
            api.repo_dir = repo

            lab.cli("mpa_project", "--json", "new", "--name", "repo-proj", "--location", str(repo))
            hub_git = Path(lab.cli("mpa_project", "--json", "status", "--name", "repo-proj")["project"]["hub_git_path"])

            # Push a work commit onto `work/feature-1` in `hub.git` via a temporary clone.
            work_clone = lab.home / "work-clone"
            subprocess.run(
                ["git", "clone", "-q", "--local", str(hub_git), str(work_clone)],
                check=True,
                env=lab.env,
            )
            git(lab, work_clone, "checkout", "-q", "-b", "work/feature-1")
            (work_clone / "feature.txt").write_text("delivered-v1\n")
            git(lab, work_clone, "add", "feature.txt")
            git(
                lab,
                work_clone,
                "-c",
                "user.name=Worker",
                "-c",
                "user.email=worker@example.invalid",
                "commit",
                "-qm",
                "feature v1",
            )
            feat_sha_1 = git(lab, work_clone, "rev-parse", "HEAD")
            git(lab, work_clone, "push", "-q", "origin", "work/feature-1")

            with Terminal(lab).open("zh", 136, 45) as tty:
                # 2a. Preview `create_branch` -> refusal leaves ZERO rows in `git_operations` and untouched repo!
                api.step = "refuse_create_branch"
                api.git_args = dict(
                    action="git_apply",
                    project="repo-proj",
                    branch="work/feature-1",
                    target_ref="delivered/feat-1",
                    git_mode="create_branch",
                )
                api.number = 1
                tty.paste("把 repo-proj 的 work/feature-1 应用为新分支 delivered/feat-1")
                tty.keys("Enter")
                req_refuse = pending(lab, tty)
                tty.wait("执行项目 Git 分支操作", also=("create_branch", "work/feature-1", "refs/heads/delivered/feat-1"))
                assert req_refuse["effect"]["git"]["source_commit"] == feat_sha_1
                assert "repository" not in req_refuse["effect"]["git"]
                tty.keys("n")
                tty.wait("已拒绝")
                assert (
                    subprocess.run(
                        ["git", "-C", str(repo), "rev-parse", "--verify", "refs/heads/delivered/feat-1"],
                        env=lab.env,
                        capture_output=True,
                    ).returncode
                    != 0
                )

                # 2b. Approve `create_branch` -> creates `refs/heads/delivered/feat-1` at `feat_sha_1`!
                api.step, api.number = "apply_create_branch", 2
                tty.paste("确认把 work/feature-1 新建到分支 delivered/feat-1")
                tty.keys("Enter")
                req_cb = pending(lab, tty)
                rec_cb = approve_plan(lab, tty, req_cb, "E1-GIT-apply_create_branch-DONE")
                assert rec_cb["result"]["git_state"] == "applied"
                assert rec_cb["result"]["confirmed"] is True
                assert git(lab, repo, "rev-parse", "refs/heads/delivered/feat-1") == feat_sha_1

                # 2c. Preview `merge` into `release`, advance `work/feature-1` in hub BEFORE approval ->
                #     digest changes, forcing v2 re-review before any commit!
                api.step, api.number = "merge_with_drift", 1
                api.git_args = dict(
                    action="git_apply",
                    project="repo-proj",
                    branch="work/feature-1",
                    target_ref="release",
                    git_mode="merge",
                )
                tty.paste("把 work/feature-1 合并到 release 分支")
                tty.keys("Enter")
                req_merge_v1 = pending(lab, tty)
                old_digest = req_merge_v1["effect"]["git"]["digest"]
                tty.wait("执行项目 Git 分支操作", also=("merge", "refs/heads/release", old_digest[:12]))

                # Advance `work/feature-1` in hub before approving!
                (work_clone / "feature.txt").write_text("delivered-v2\n")
                git(lab, work_clone, "add", "feature.txt")
                git(
                    lab,
                    work_clone,
                    "-c",
                    "user.name=Worker",
                    "-c",
                    "user.email=worker@example.invalid",
                    "commit",
                    "-qm",
                    "feature v2",
                )
                feat_sha_2 = git(lab, work_clone, "rev-parse", "HEAD")
                git(lab, work_clone, "push", "-q", "origin", "work/feature-1")

                tty.keys("1", "Enter")
                tty.wait("旧版已失效", also=("v2", feat_sha_2[:12]), timeout=25)
                assert git(lab, repo, "rev-parse", "refs/heads/release") == base_sha
                req_merge_v2 = pending(lab, tty)
                assert req_merge_v2["revision"] == 2
                assert req_merge_v2["effect"]["git"]["digest"] != old_digest
                api.number = 1
                rec_merge = approve_plan(lab, tty, req_merge_v2, "E1-GIT-merge_with_drift-DONE")
                assert rec_merge["result"]["git_state"] == "applied"
                assert (
                    git(lab, repo, "merge-base", "--is-ancestor", feat_sha_2, "refs/heads/release")
                    == ""
                )

                # 2d. Prepare an unissued pending Git operation via API, revoke it via `chat_project(action="git_revoke")`,
                #     reconcile via `chat_project(action="git_reconcile")`, and verify `chat_lookup(view="git_operations")`.
                prep = lab.api(
                    "projects/repo-proj/git-operations",
                    action="prepare",
                    request_id="manual-prep-1",
                    branch="work/feature-1",
                    target_ref="refs/heads/unissued-branch",
                    operation="create_branch",
                )
                op_id = prep["operation_id"]
                api.step, api.number = "revoke_op", 2
                api.git_args = dict(
                    action="git_revoke",
                    project="repo-proj",
                    operation_id=op_id,
                )
                tty.paste(f"撤回未执行的 Git 操作授权 {op_id}")
                tty.keys("Enter")
                req_rev = pending(lab, tty)
                tty.wait("撤回项目 Git 操作授权", also=(op_id, "pending"))
                rec_rev = approve_plan(lab, tty, req_rev, "E1-GIT-revoke_op-DONE")
                assert rec_rev["result"]["git_state"] == "revoked"

                api.step, api.number = "reconcile_op", 2
                api.git_args = dict(
                    action="git_reconcile",
                    project="repo-proj",
                    operation_id=rec_cb["result"]["operation_id"],
                )
                tty.paste("核对刚才新建分支那笔 Git 操作的状态")
                tty.keys("Enter")
                req_reconcile = pending(lab, tty)
                tty.wait("核对项目 Git 操作状态", also=(rec_cb["result"]["operation_id"],))
                rec_reconcile = approve_plan(lab, tty, req_reconcile, "E1-GIT-reconcile_op-DONE")
                assert rec_reconcile["result"]["git_state"] == "applied"
                assert rec_reconcile["result"]["confirmed"] is True

                api.step, api.number = "lookup_git_ops", 2
                tty.paste("列出 repo-proj 的所有 Git 操作记录")
                tty.keys("Enter")
                tty.wait("项目 Git 分支操作与核对状态", also=("允许一次",), timeout=25)
                tty.keys("1", "Enter")
                tty.wait("E1-GIT-OPS-VERIFIED", absent=("正在回复",), timeout=35)
                assert obs["git_ops_page"]["total"] == 3
                assert str(repo) not in json.dumps(obs["git_ops_page"])
                print("M68 E1 O23 git_apply/git_revoke/git_reconcile/git_operations verified")


# ---------------------------------------------------------------------------
# 3. O47: Formal snapshot version list/detail (`chat_lookup(view="versions")`)
#    and `chat_project(action="version_restore")` (refusal, target revision
#    validation, approved restore appending verified head revision 3, receipt recheck)
# ---------------------------------------------------------------------------
def verify_snapshot_versions_and_restore():
    obs = {}

    def after_promoted(lab, api, tty):
        v1 = lab.work(SNAP_PROJECT, action="version.get", revision=1)
        v2 = lab.work(SNAP_PROJECT, action="version.get", revision=2)
        assert v2["approved_revision"] == 2 and v1["snapshot_id"] != v2["snapshot_id"]

        def script(api2, messages, names):
            tmsgs = parse_tool_msgs(messages)
            cont = model_input(messages).get("continuation") or {}
            if api2.step == "lookup_versions":
                if cont.get("state") == "verified":
                    obs["versions"] = cont
                    return "E1-VERSIONS-LISTED"
                if not tmsgs:
                    return "chat_lookup", dict(view="versions", project=SNAP_PROJECT)
                obs["versions"] = tmsgs[-1]
                return "E1-VERSIONS-LISTED"
            if api2.step == "restore_invalid_head":
                if not tmsgs:
                    return "chat_project", dict(
                        action="version_restore", project=SNAP_PROJECT, target_revision=2
                    )
                obs["invalid_head"] = tmsgs[-1]
                return "E1-HEAD-RESTORE-BLOCKED"
            if api2.step == "restore_v1":
                if cont.get("state") == "done":
                    return "E1-RESTORED-V1-AS-V3"
                return "chat_project", dict(
                    action="version_restore",
                    project=SNAP_PROJECT,
                    target_revision=1,
                    note="Rollback lockout to baseline v1",
                )
            if api2.step == "recheck_restore":
                if not tmsgs:
                    return "chat_follow", dict(action="status", request=api2.restore_req_id)
                obs["restore_receipt"] = tmsgs[-1]
                return "E1-RESTORE-RECEIPT-OK"
            return proposed(api2, messages, names)

        api.script = script

        # 3a. Read formal versions via `chat_lookup(view="versions")` with scoped read permission.
        api.step, api.number = "lookup_versions", 2
        tty.paste(f"查看 {SNAP_PROJECT} 的正式快照版本列表")
        tty.keys("Enter")
        tty.wait("正式快照版本与恢复历史", also=("允许一次",), timeout=25)
        tty.keys("1", "Enter")
        tty.wait("E1-VERSIONS-LISTED", absent=("正在回复",), timeout=35)
        assert obs["versions"]["head_revision"] == 2
        assert obs["versions"]["total"] == 2
        assert [i["revision"] for i in obs["versions"]["items"]] == [2, 1]

        # 3b. Restoring current head revision 2 is rejected cleanly with `invalid_restore_target`.
        api.step, api.number = "restore_invalid_head", 2
        tty.paste(f"把 {SNAP_PROJECT} 恢复到正式版本 2")
        tty.keys("Enter")
        tty.wait("E1-HEAD-RESTORE-BLOCKED", absent=("正在回复",), timeout=30)
        assert obs["invalid_head"]["state"] == "unavailable"
        assert obs["invalid_head"]["reason"] == "invalid_restore_target"

        # 3c. Preview `version_restore` to revision 1 -> refusal leaves formal head at revision 2.
        api.step, api.number = "restore_v1", 1
        tty.paste(f"把 {SNAP_PROJECT} 恢复到基线版本 1")
        tty.keys("Enter")
        req_refuse = pending(lab, tty)
        tty.wait("恢复项目正式快照版本", also=("v2 → v3", "恢复自 v1", "Rollback lockout to baseline v1"))
        tty.keys("n")
        tty.wait("已拒绝")
        assert lab.work(SNAP_PROJECT, action="version.list")["items"][0]["revision"] == 2

        # 3d. Approve `version_restore` to revision 1 -> appends formal head revision 3 with baseline snapshot & proof!
        api.step, api.number = "restore_v1", 2
        tty.paste(f"确认把 {SNAP_PROJECT} 恢复到正式版本 1")
        tty.keys("Enter")
        req_restore = pending(lab, tty)
        rec_restore = approve_plan(lab, tty, req_restore, "E1-RESTORED-V1-AS-V3")
        assert rec_restore["result"]["revision"] == 3
        assert rec_restore["result"]["target_revision"] == 1
        assert rec_restore["result"]["snapshot_id"] == v1["snapshot_id"]
        v3 = lab.work(SNAP_PROJECT, action="version.get", revision=3)
        assert v3["action"] == "version.restore" and v3["target_revision"] == 1
        assert v3["snapshot_id"] == v1["snapshot_id"] and v3["root"] == v1["root"]

        # 3e. Recheck restore receipt -> confirmed, current_state_changed == False, current_snapshot_revision == 3.
        api.step, api.restore_req_id, api.number = "recheck_restore", req_restore["id"], 2
        tty.paste("核对刚才恢复正式版本的回执")
        tty.keys("Enter")
        tty.wait("E1-RESTORE-RECEIPT-OK", absent=("正在回复",), timeout=30)
        assert obs["restore_receipt"]["confirmed"] is True
        assert obs["restore_receipt"]["current_state_changed"] is False
        assert obs["restore_receipt"]["live_status"]["current_snapshot_revision"] == 3

        # 3f. Target-drift check: propose restoring revision 2 (v3 -> v4), advance head to v4 via manual API
        #     before approving -> card invalidates to v2 (v4 -> v5) and declining leaves head at v4!
        def restore_v2_script(api3, messages3, names3):
            cont3 = model_input(messages3).get("continuation") or {}
            if cont3.get("state") == "done":
                return "E1-RESTORED-V2"
            return "chat_project", dict(
                action="version_restore",
                project=SNAP_PROJECT,
                target_revision=2,
                note="Restore lockout v2",
            )

        api.script = restore_v2_script
        api.number = 1
        tty.paste(f"把 {SNAP_PROJECT} 恢复到正式版本 2")
        tty.keys("Enter")
        req_drift = pending(lab, tty)
        tty.wait("恢复项目正式快照版本", also=("v3 → v4", "恢复自 v2"))
        # External client advances head from v3 to v4 before user clicks approve!
        lab.write(
            SNAP_PROJECT,
            action="version.restore",
            revision=3,
            target_revision=2,
            snapshot_id=v2["snapshot_id"],
            note="Manual external restore to v4",
        )
        assert lab.work(SNAP_PROJECT, action="version.list")["items"][0]["revision"] == 4
        tty.keys("1", "Enter")
        tty.wait("旧版已失效", also=("v4 → v5", "v2"), timeout=25)
        req_drift_v2 = pending(lab, tty)
        assert req_drift_v2["revision"] == 2
        tty.keys("n")
        tty.wait("已拒绝")
        assert lab.work(SNAP_PROJECT, action="version.list")["items"][0]["revision"] == 4
        print("M68 E1 O47 versions lookup, version_restore v2 -> v3, drift & receipt recheck verified")

    with tempfile.TemporaryDirectory(prefix="m68-e1-versions-") as root:
        integrated(Lab(Path(root), review_reads=True), after_accept=after_promoted)


if __name__ == "__main__":
    verify_create_status_delete_and_recreation()
    verify_project_git_operations()
    verify_snapshot_versions_and_restore()
    print("ALL M68 E1 PROJECT LIFECYCLE LIVE HOME-TUI E2E CHECKS PASSED!")
