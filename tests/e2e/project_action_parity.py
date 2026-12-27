"""V12. Manual project operations vs actual default home with scripted Pi choices."""
import argparse
from contextlib import ExitStack, closing
from pathlib import Path
import sqlite3
import tempfile

from goal_chat import PROJECT, integrated
from intake_chat import git
from personal_tools import setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def reviewed(lab, stack, api, tty, snapshot, prompt, check, *, project, tool="chat_project", **args):
    """The same operation must be inert before approval, even across a restart."""
    before = snapshot()
    api.tool = tool

    def propose():
        send(api, tty, prompt, project=project, **args)
        row = pending(lab, tty)
        assert row["tool"] == tool and snapshot() == before
        effect = row["effect"]
        assert (effect.get("target") or effect)["project"] == project
        if "action" in args:
            assert effect["action"] == args["action"]
        if "target" in effect:
            board = lab.board(project)
            assert effect["target"]["instance"] == board["instance"]
            assert effect["target"]["version"] == board["version"]
        check(effect)
        return row

    def approval(row):
        return dict(action="personal.decide", id=row["id"], revision=row["revision"],
                    review_id=row["review_id"], decision="approve")

    def record(row):
        return lab.api("secretary", action="personal.request", id=row["id"])

    denied = propose()
    for stale, error in ((dict(review_id="obsolete"), "stale_review"),
                         (dict(revision=denied["revision"] + 1), "stale_chat_request")):
        result = lab.request("secretary", dict(approval(denied), **stale), code=409)
        assert result["error"] == error and snapshot() == before
    tty.keys("n")
    tty.wait("已拒绝", absent=("仅批准本版",))
    assert record(denied)["state"] == "denied"
    assert lab.request("secretary", approval(denied), code=409)["error"] == "request_id_conflict"
    assert snapshot() == before

    revoked = propose()
    tty.keys("Escape")
    tty.wait("已暂缓", absent=("仅批准本版",))
    # Repeat the exact review against the same persisted request while tools are disabled.
    api.process.terminate()
    api.process.wait(15)
    lab.env["MPA_CHAT_PLANS"] = "off"
    with lab.serve():
        assert lab.request("secretary", approval(revoked), code=400)["error"] == "chat_plans_disabled"
        assert record(revoked)["state"] == "deferred" and snapshot() == before
    del lab.env["MPA_CHAT_PLANS"]
    api.process = stack.enter_context(lab.serve())
    tty.keys("C-r")
    tty.wait("●", also=("秘书",), absent=("Ctrl+R 重连",))
    tty.say("/revoke")
    tty.wait("已撤权")
    assert record(revoked)["state"] == "revoked"
    assert lab.request("secretary", approval(revoked), code=409)["error"] == "inactive_chat_request"
    assert snapshot() == before

    row = propose()
    receipt = approve(lab, api, tty, row)
    result = receipt["result"]
    assert result["project"] == project and receipt["unified_state"] == "completed"
    if "action" in args:
        assert result["action"] == args["action"]
    if args.get("action") == "delete":
        assert result["instance"] == row["effect"]["target"]["instance"]
    else:
        board = lab.board(project)
        step, = receipt["completed"]
        assert step["instance"] == board["instance"]
        if "board_version" in result:
            assert result["board_version"] == board["version"]
    after = snapshot()
    replay = lab.api("secretary", **approval(row))
    assert replay["replay"] and replay["completed"] == receipt["completed"] and replay["result"] == result
    assert record(row)["receipt"] == receipt and snapshot() == after
    print(project, args.get("action", "import"), "review guards and replay OK", flush=True)
    return result


def history(lab, project):
    revisions = lab.work(project, action="version.list")["items"]
    return [lab.work(project, action="version.get", revision=v["revision"]) for v in revisions]


def restore(home):
    """The shared fixture builds and promotes revision two with a separate verifier."""
    observations = []

    def after_accept(lab, api, tty):
        def snapshot():
            return lab.board(PROJECT), history(lab, PROJECT)

        def capture():
            board, versions = snapshot()
            observations.append((board["version"], [(v["revision"], v["root"], v.get("approved_revision"))
                                                    for v in versions]))
            return versions

        v2, v1 = capture()
        assert v2["revision"] == 2 and v2["root"] != v1["root"]
        note = "Restore checked baseline"

        def check(effect):
            effect = effect["restore"]
            assert effect["current_revision"] == 2 and effect["new_revision"] == 3
            assert effect["to_snapshot_id"] == v1["snapshot_id"] and effect["from_root"] == v2["root"]
            assert effect["to_root"] == v1["root"] and effect["note"] == note

        if home:
            with ExitStack() as stack:
                result = reviewed(lab, stack, api, tty, snapshot, "把 my-app 恢复到正式版本 1", check,
                                  project=PROJECT, action="version_restore", target_revision=1, note=note)
                assert result["target_revision"] == 1 and result["snapshot_id"] == v1["snapshot_id"]
                assert result["revision"] == 3
                restored = capture()
        else:
            lab.write(PROJECT, action="version.restore", revision=2, target_revision=1,
                      snapshot_id=v1["snapshot_id"], note=note)
            restored = capture()
        assert restored[0]["revision"] == 3 and restored[0]["root"] == v1["root"]
        assert restored[0]["snapshot_id"] == v1["snapshot_id"] and restored[1:] == [v2, v1]

    with tempfile.TemporaryDirectory(prefix="mpa-restore-") as root:
        integrated(Lab(Path(root)), after_accept=after_accept)
    return observations


def redacted(api, messages, names):
    assert str(api.lab.home) not in str(messages), "local workspace path leaked to model"
    return proposed(api, messages, names)


def workspace(stack, home):
    lab = Lab(Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-project-"))))
    lab.env.update(GIT_AUTHOR_DATE="2025-01-01T12:00:00Z", GIT_COMMITTER_DATE="2025-01-01T12:00:00Z",
                   GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                   GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_EMAIL="test@example.invalid")
    api = setup(lab, stack, redacted)
    api.lab = lab
    tty = stack.enter_context(Terminal(lab).open("zh", 136, 45)) if home else None
    return lab, api, tty


def repository(lab):
    repo = lab.home / "private-source"
    repo.mkdir()
    (repo / "README.md").write_text("committed\n")
    git(lab, repo, "init", "-q", "-b", "main")
    git(lab, repo, "add", "README.md")
    git(lab, repo, "commit", "-qm", "base")
    return repo


def cli(lab, action, *args):
    return lab.cli("mpa_project", "--no-auto-launch", "--json", action, "--name", "pico", *args)


def projects(lab):
    return sorted(p["name"] for p in lab.cli("mpa_project", "--no-auto-launch", "--json", "list")["projects"])


def intake(home):
    with ExitStack() as stack:
        lab, api, tty = workspace(stack, home)
        source = lab.home / "project files"
        source.mkdir()
        (source / "tracked.txt").write_text("check import\n")
        (source / ".gitignore").write_text("ignored-only\n")
        (source / "ignored-only").write_text("private marker\n")

        def snapshot():
            names = projects(lab)
            files = {p.name: p.read_bytes() for p in source.iterdir()}
            return (names, files, history(lab, "quartz") if "quartz" in names else [])

        def check(effect):
            assert effect["location"] == str(source)
            assert not effect["source"]["creates_commit"]

        before = snapshot()
        if home:
            result = reviewed(lab, stack, api, tty, snapshot, f"把 “{source}” 接进来叫 quartz", check,
                              project="quartz", tool="chat_import")
            assert result["kind"] == "imported" and not result["automatic"] and not result["source_writes"]
        else:
            params = dict(project="quartz", location=str(source))
            preview = lab.api("snapshots", action="preview_import", **params)
            lab.api("snapshots", action="import", request_id=nonce(), digest=preview["digest"], **params)
        names, files, versions = snapshot()
        version, = versions
        assert names == ["quartz"] and files == before[1] and version["revision"] == 1
        board = lab.board("quartz")
        assert not board["seats"] and not board["orders"] and not board["automatic"]
        return names, files, board["status"], board["version"], version["root"]


def lifecycle(home):
    with ExitStack() as stack:
        lab, api, tty = workspace(stack, home)
        repo = repository(lab)
        (repo / "README.md").write_text("uncommitted local draft\n")
        source = git(lab, repo, "rev-parse", "HEAD")
        lab.spawn("8701")
        lab.new_project("pico-other")
        neighbour = lab.board("pico-other")
        path = lab.home / "data/workspaces/pico"
        results = []

        def snapshot():
            names = projects(lab)
            return (names, lab.board("pico") if "pico" in names else None,
                    lab.board("pico-other"), path.exists(), git(lab, repo, "rev-parse", "HEAD"),
                    (repo / "README.md").read_bytes(), sorted(p["id"] for p in lab.api("people", action="list")["people"]))

        def capture(expected):
            names, board, other, managed, head, readme, people = snapshot()
            assert other == neighbour and "8701" in people
            assert head == source and readme == b"uncommitted local draft\n"
            if expected == "deleted":
                assert names == ["pico-other"] and not managed
                results.append((names, managed))
                return
            assert names == ["pico", "pico-other"] and managed and board["status"] == expected
            assert not board["active_runs"] and not board["automatic"]
            hub = Path(cli(lab, "status")["project"]["hub_git_path"])
            assert git(lab, hub, "rev-parse", "HEAD") == source
            orders = [(o["outcome"], o["owner"], o["state"], o["version"]) for o in board["orders"]]
            results.append((names, managed, head, board["status"], board["version"], board["leader"], orders))
            return board

        def check_create(effect):
            assert effect["location"] == str(repo) and not effect["auto_run"]
            assert not effect["source_summary"]["writes_source"] and effect["source_summary"]["dirty_count"] == 1

        if home:
            result = reviewed(lab, stack, api, tty, snapshot, f"从 “{repo}” 建立 Git 项目 pico", check_create,
                              project="pico", action="create", source=1)
            assert result["status"] == "active" and result["workspace_mode"] == "local_git_hub"
        else:
            # The CLI omits head_only. The public admin endpoint exposes the
            # same committed-HEAD choice as the home review for a dirty source.
            created = lab.request("projects", dict(name="pico", location=str(repo), head_only=True), code=201)
            assert created["project"]["status"] == "active"
        uid = capture("active")["instance"]
        if home:
            assert result["instance"] == uid
        lab.write("pico", action="enable")
        lab.write("pico", action="join", agent="8701", harness="pi")
        lab.write("pico", action="leader", agent="8701")
        target = lab.write("pico", action="create", outcome="Keep until abort", scope="demo", acceptance="ok")["id"]
        capture("active")
        for action, prompt, expected in (("pause", "把 pico 暂停", "paused"),
                                         ("resume", "恢复 pico", "active"),
                                         ("abort", "中止 pico", "aborted")):
            prior = lab.board("pico")["status"]

            def check_status(effect):
                assert effect["before_status"] == prior and effect["after_status"] == expected
                assert effect["impact"]["cancels_unstarted_orders_count"] == int(action == "abort")
                assert effect["impact"]["irreversible"] == (action == "abort")

            if home:
                result = reviewed(lab, stack, api, tty, snapshot, prompt, check_status, project="pico", action=action)
                assert result["instance"] == uid and result["status"] == expected and result["before_status"] == prior
            else:
                assert cli(lab, action)["project"]["status"] == expected
            board = capture(expected)
            order, = board["orders"]
            assert board["instance"] == uid and order["id"] == target
            assert order["state"] == {"pause": "LOCKED", "resume": "READY", "abort": "CANCELLED"}[action]
            assert order["blockers"] == (["project_paused"] if action == "pause" else [])

        def check_delete(effect):
            assert effect["force"] and effect["impact"]["removes_managed_workspace"]
            assert effect["impact"]["preserves_agent_identities"] and effect["impact"]["total_orders_count"] == 1

        if home:
            result = reviewed(lab, stack, api, tty, snapshot, "强制删除 pico", check_delete,
                              project="pico", action="delete", force=True)
            assert result["instance"] == uid and result["deleted"] and result["status"] == "deleted"
        else:
            assert cli(lab, "delete", "--force")["deleted"]
        capture("deleted")
        return results


def git_actions(home):
    """Both sides operate only on this lab's local repo and private bare hub."""
    with ExitStack() as stack:
        lab, api, tty = workspace(stack, home)
        repo = repository(lab)
        base = git(lab, repo, "rev-parse", "HEAD")
        git(lab, repo, "branch", "release", base)
        hub = Path(cli(lab, "new", "--location", str(repo))["project"]["hub_git_path"])
        uid = lab.board("pico")["instance"]
        work = lab.home / "scratch"
        git(lab, lab.home, "clone", "-q", "--local", str(hub), str(work))
        git(lab, work, "checkout", "-q", "-b", "work/demo")
        (work / "feature.txt").write_text("accepted\n")
        git(lab, work, "add", "feature.txt")
        git(lab, work, "commit", "-qm", "feature")
        commit = git(lab, work, "rev-parse", "HEAD")
        git(lab, work, "push", "-q", str(hub), "work/demo")
        db = stack.enter_context(closing(sqlite3.connect((lab.root / "state/mailbox.sqlite3").as_uri()
                                                        + "?mode=ro", uri=True)))
        outcomes = []

        def operation(action, **params):
            return lab.api("projects/pico/git-operations", action=action, **params)

        def prepare(mode, target):
            return operation("prepare", request_id=nonce(), branch="work/demo",
                             target_ref="refs/heads/" + target, operation=mode)

        def snapshot():
            # A denied plan must leave no hidden pending operation either.
            ledger = db.execute("SELECT id, state, digest, candidate FROM git_operations "
                                "WHERE uid=? ORDER BY id", (uid,)).fetchall()
            return (lab.board("pico"), git(lab, repo, "show-ref"), git(lab, hub, "show-ref"), ledger)

        def capture(operation_id, state, target):
            op = operation("status", operation_id=operation_id)
            assert op["state"] == state and op["project_uid"] == uid
            assert op["binding"]["target_ref"] == "refs/heads/" + target
            assert op["binding"]["source_commit"] == commit and op["actor"] == "0"
            assert not op["needs_reconciliation"]
            assert git(lab, repo, "rev-parse", "HEAD") == base
            assert git(lab, repo, "status", "--porcelain") == ""
            if state == "applied":
                head = git(lab, repo, "rev-parse", "refs/heads/" + target)
                assert head == op["candidate"] == op["receipt"]["commit"]
                git(lab, repo, "merge-base", "--is-ancestor", commit, head)
                assert git(lab, repo, "show", head + ":feature.txt") == "accepted"
            else:
                assert "refs/heads/" + target not in git(lab, repo, "show-ref")
            # A merge commit may have a generated timestamp. Compare trees.
            refs = git(lab, repo, "for-each-ref", "--format=%(refname)", "refs/heads").splitlines()
            trees = [(ref, git(lab, repo, "rev-parse", ref + "^{tree}")) for ref in refs]
            outcomes.append((op["binding"]["operation"], state, target, trees))

        applied = None
        for mode, branch in (("create_branch", "reviewed"), ("merge", "release")):
            def check(effect):
                review = effect["git"]
                assert review["source_commit"] == commit and review["git_mode"] == mode
                assert review["target_ref"] == "refs/heads/" + branch
                assert review["expected_old"] == (base if mode == "merge" else None)
                assert "repository" not in review

            if home:
                prompt = ("将 pico 的 work/demo 合并到 release 分支" if mode == "merge" else
                          "把 pico 的 work/demo 应用到新分支 reviewed")
                result = reviewed(lab, stack, api, tty, snapshot, prompt, check,
                                  project="pico", action="git_apply", git_mode=mode,
                                  branch="work/demo", target_ref=branch)
                assert result["confirmed"] and result["git_state"] == "applied"
                oid = result["operation_id"]
                assert result["digest"] == operation("status", operation_id=oid)["digest"]
            else:
                draft = prepare(mode, branch)
                oid = draft["operation_id"]
                operation("approve", operation_id=oid, digest=draft["digest"])
                assert operation("execute", operation_id=oid)["state"] == "applied"
            if mode == "create_branch":
                applied = oid
            capture(oid, "applied", branch)

        unissued = prepare("create_branch", "blocked")["operation_id"]
        for action, oid, expected, target in (("git_revoke", unissued, "revoked", "blocked"),
                                              ("git_reconcile", applied, "applied", "reviewed")):
            def check_existing(effect):
                assert effect["git"]["operation_id"] == oid
                assert effect["git"]["target_ref"] == "refs/heads/" + target

            if home:
                prompt = "撤掉 pico 那笔待批的 Git 操作授权" if action == "git_revoke" else "核对 pico 新建分支的状态"
                result = reviewed(lab, stack, api, tty, snapshot, prompt, check_existing,
                                  project="pico", action=action, operation_id=oid)
                assert result["operation_id"] == oid and result["git_state"] == expected
            else:
                result = operation("revoke" if action == "git_revoke" else "status", operation_id=oid)
                assert result["state"] == expected
            capture(oid, expected, target)
        assert len(snapshot()[-1]) == 3
        return outcomes


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions to run project parity checks")
    cases = {case.__name__: case for case in (intake, lifecycle, git_actions, restore)}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenario", nargs="?", choices=cases)
    selected = parser.parse_args().scenario
    for scenario in ([cases[selected]] if selected else cases.values()):
        manual_result = scenario(home=False)
        home_result = scenario(home=True)
        assert manual_result == home_result, scenario.__name__
        print(scenario.__name__, "manual/home parity OK", flush=True)
