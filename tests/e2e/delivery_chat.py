"""E5. Real claims and verification precede each chat delivery.
The user types no order ID, revision, baseline or source path.
"""
from concurrent.futures import ThreadPoolExecutor
from functools import partial
from pathlib import Path
import json
import subprocess
import tarfile
import tempfile

from goal_chat import integrated, PROJECT
from model_meeting import DEV, MODULE, QA
from personal_tools import model_input, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab, nonce
from intake_chat import git


def orders(lab):
    return lab.work(PROJECT, action="delivery.list")["items"]


def read_result(lab, api, tty, prompt, tool, **params):
    """Require one non-approvable result and no write to the delivery ledger."""
    saved = orders(lab)
    observed = []
    mark = "CHECKED-" + nonce()[:10]

    def script(api, messages, names):
        replies = [m["content"] for m in messages if m["role"] == "tool"]
        if not replies:
            return tool, dict(project=PROJECT, **params)
        body = replies[-1]
        if isinstance(body, list):
            body = "".join(p["text"] for p in body)
        observed.append(json.loads(body) if isinstance(body, str) else body)
        return mark

    api.script = script
    send(api, tty, prompt)
    tty.wait(mark, absent=("正在回复",), timeout=30)
    api.script = proposed
    assert not turns(lab)["pending"] and orders(lab) == saved
    return observed[-1]


def reassign_and_revoke(lab, api, tty, original):
    did = original["id"]
    send(api, tty, "撤销这张交付单的授权。", project=PROJECT, action="revoke", delivery=did)
    req = pending(lab, tty)
    tty.wait("撤销未发出步骤的授权")
    tty.keys("n")
    tty.wait("已拒绝", absent=("正在回复",))
    assert orders(lab)[-1] == original
    send(api, tty, "改派交付执行人给 #" + DEV, project=PROJECT, action="reassign", person=DEV, delivery=did)
    stale = pending(lab, tty)
    assert stale["effect"]["person"]["id"] == DEV
    tty.wait("改派执行人并清除原授权")
    lab.write(PROJECT, action="delivery.reassign", id=did, operation_id=original["operation_id"],
              serial=original["serial"], executor=QA)
    tty.keys("1", "Enter")
    tty.wait("旧版已失效", also=(QA,), timeout=30)
    fresh = pending(lab, tty)
    assert fresh["id"] != stale["id"] and orders(lab)[-1]["executor"] == QA
    assert fresh["effect"]["order"]["executor"] == QA
    reassigned = approve(lab, api, tty, fresh)
    assert reassigned["result"]["executor"] == DEV and reassigned["result"]["status"] == "WAITING_APPROVAL"
    assert orders(lab)[-1]["authorization"] is None
    send(api, tty, "撤销该交付单授权。", project=PROJECT, action="revoke", delivery=did)
    req = pending(lab, tty)
    assert approve(lab, api, tty, req)["result"]["status"] == "REVOKED"
    revoked = orders(lab)[-1]
    assert revoked["operation_id"] == original["operation_id"] and revoked["attempt"] == 0
    lab.api("secretary", action="personal.decide", id=req["id"], revision=req["revision"], decision="approve")
    assert orders(lab)[-1] == revoked
    current = read_result(lab, api, tty, "上次改派的交付单现在如何？", "chat_follow",
                          action="status", request=fresh["id"])
    assert current["result"]["executor"] == DEV
    assert current["live_status"]["current_delivery_state"] == "REVOKED"
    assert current["live_status"]["current_delivery_serial"] == revoked["serial"]
    assert current["current_state_changed"]


def local(lab, api, tty):
    api.tool = "chat_delivery"
    archive = lab.home / (PROJECT + "-v2.tar")
    target = lab.home / (PROJECT + "-v2")
    expected = MODULE.format(revision="first")
    before = lab.board(PROJECT)
    send(api, tty, "把刚验收的登录锁定打个归档包。", project=PROJECT, method="archive", action="publish")
    req = pending(lab, tty)
    tty.wait(archive.name, also=("立即交付", "仅写入不存在的路径", "不合并、不部署"))
    assert req["effect"]["order"]["source"]["revision"] == 2
    assert not orders(lab) and not archive.exists()
    tty.keys("n")
    tty.wait("已拒绝")
    assert not orders(lab) and lab.board(PROJECT) == before
    send(api, tty, "把登录这版放到新目录。", project=PROJECT, action="publish", method="directory")
    req = pending(lab, tty)
    assert req["effect"]["order"]["destination"] == str(target) and not target.exists()
    target.mkdir()
    keep = target / "existing.txt"
    keep.write_text("do not overwrite")
    stale = approve(lab, api, tty, req)
    assert stale["result"]["status"] == "NOT_ISSUED" and not orders(lab)
    assert keep.read_text() == "do not overwrite" and not (target / "login.py").exists()

    send(api, tty, "把 my-app 验收版打成 tar。", project=PROJECT, action="publish", method="archive")
    req = pending(lab, tty)
    assert not archive.exists()
    receipt = approve(lab, api, tty, req)
    result = receipt["result"]
    assert result["status"] == "SUCCEEDED" and result["method"] == "archive", result
    assert result["archive_file"] == archive.name and result["full_path_in_local_receipt"] is True
    assert str(lab.home) not in str(result)
    order, = orders(lab)
    assert order["id"] == result["delivery"] and order["source"]["revision"] == 2
    assert order["state"] == "SUCCEEDED" and order["attempt"] == 1
    with tarfile.open(archive, "r:") as f:
        assert f.extractfile("login.py").read().decode() == expected
    inode = archive.stat().st_ino
    lab.api("secretary", action="personal.decide", id=req["id"], revision=req["revision"], decision="approve")
    assert archive.stat().st_ino == inode and orders(lab) == [order]

    def lookup(api, messages, names):
        wire = str(messages)
        assert str(archive) not in wire and expected not in wire
        cont = model_input(messages).get("continuation") or {}
        if cont.get("state") == "verified" and order["id"] in str(cont) and "SUCCEEDED" in str(cont):
            assert order["operation_id"] not in wire and order["source"]["root"] not in wire
            return "VERIFIED-ARCHIVE"
        return "chat_lookup", dict(view="deliveries", project=PROJECT)
    api.script = lookup
    send(api, tty, "刚才的包成功了吗？")
    tty.wait("交付编号、版本与状态", also=("允许一次",), timeout=20)
    tty.keys("1", "Enter")
    tty.wait("VERIFIED-ARCHIVE", absent=("正在回复",), timeout=30)

    api.script = proposed
    # A destination can contain the next revision number while the
    # terminal is still showing the previous review.
    hidden = lab.home / "release-withheld-v3"
    original = lab.home / "first-output"
    send(api, tty, "把 my-app 的验收版交到 " + str(original), project=PROJECT, action="publish", method="directory")
    req = pending(lab, tty)
    tty.wait(original.name, also=("立即交付",))
    for revision, action, text in (
        (2, "publish", "换个位置，放在 " + str(hidden)),
        (3, "prepare", "先只登记，别写入。"),
    ):
        api.params = dict(project=PROJECT, method="directory", action=action)
        tty.keys("2", "Enter")
        tty.paste(text)
        tty.keys("Enter")
        effect = "立即交付" if action == "publish" else "仅登记交付单"
        tty.wait("旧版已失效", also=(f"· v{revision} ", "批准本版", effect, hidden.name), timeout=30)
        assert lab.api("secretary", action="personal.request", id=req["id"])["state"] == "superseded"
        req = pending(lab, tty)
        assert req["revision"] == revision
        assert req["effect"]["order"]["destination"] == str(hidden), "delivery reverted after revision " + str(revision)
        assert not original.exists() and not hidden.exists() and orders(lab) == [order]
    tty.wait(hidden.name, also=("仅登记交付单",))
    pending_order = approve(lab, api, tty, req)["result"]
    assert pending_order["status"] == "WAITING_APPROVAL" and not original.exists() and not hidden.exists()
    stored = orders(lab)[1]
    assert stored["id"] == pending_order["delivery"] and stored["destination"] == str(hidden)
    reassign_and_revoke(lab, api, tty, stored)
    assert not hidden.exists()
    revised = lab.home / "replacement"
    send(api, tty, "把这单换到 " + str(revised), action="revise", method="directory", delivery=pending_order["delivery"])
    req = pending(lab, tty)
    tty.wait("修订交付单", also=(revised.name,))
    replacement = approve(lab, api, tty, req)["result"]
    assert replacement["status"] == "WAITING_APPROVAL" and replacement["delivery"] != pending_order["delivery"]
    assert orders(lab)[1]["state"] == "CANCELLED" and not revised.exists()
    send(api, tty, "取消这一单。", action="cancel")
    req = pending(lab, tty)
    tty.wait("取消尚未发出的步骤")
    assert approve(lab, api, tty, req)["result"]["status"] == "CANCELLED"
    assert not hidden.exists()
    output = lab.home / "reviewed-files"
    send(api, tty, "把登录交到 " + str(output), project=PROJECT, method="directory", action="publish")
    req = pending(lab, tty)
    tty.wait(output.name)
    assert approve(lab, api, tty, req)["result"]["status"] == "SUCCEEDED"
    assert (output / "login.py").read_text() == expected and archive.stat().st_ino == inode
    assert not turns(lab)["pending"]
    assert not any(str(p) in str(api.prompts) for p in (archive, target, original, hidden, revised, output))
    print("V9 accepted v2 · decline, target occupied, tar, replay, lookup, prepare, cancel, directory", api.posts, "Pi posts including goal")


class BareSource(Lab):
    baseline = "release-base"

    def new_project(self, name, files=None):
        work = self.home / ("input-" + name)
        work.mkdir()
        for path, body in files.items():
            (work / path).write_text(body)
        git(self, work, "init", "--quiet", "-b", self.baseline)
        git(self, work, "add", ".")
        git(self, work, "-c", "user.name=Fixture", "-c", "user.email=local@example.invalid",
            "commit", "--quiet", "-m", "import")
        self.repo = self.home / "imported.git"
        git(self, self.home, "clone", "--bare", "--quiet", str(work), str(self.repo))
        self.commit = git(self, self.repo, "rev-parse", "HEAD")
        # Registration uses only local config. No external adapter is authorized.
        git(self, self.repo, "config", "remote.origin.url", "https://github.com/fixture/example.git")
        cfg = dict(project=name, location=str(self.repo), commit=self.commit)
        digest = self.api("snapshots", action="preview_import", **cfg)["digest"]
        self.api("snapshots", action="import", digest=digest, request_id=nonce(), **cfg)


def register(lab, api, tty, branch=None):
    send(api, tty, "把 my-app 登录版交到导入的裸仓库，保留原分支。", action="publish",
         project=PROJECT, method="git", **(dict(branch=branch) if branch else {}))
    req = pending(lab, tty)
    e = req["effect"]
    tty.wait("登记并核实", also=("release-base", lab.commit))
    assert e["action"] == "inspect" and e["input"]["baseline"]["commit"] == lab.commit
    before = len(orders(lab))
    tty.keys("1", "Enter")
    tty.wait("立即交付", also=("create_branch", "release-base"), timeout=25)
    publish = pending(lab, tty)
    assert publish["id"] != req["id"] and publish["effect"]["review"]["digest"]
    assert lab.api("secretary", action="personal.request", id=req["id"])["receipt"]["next_review"] == publish["id"]
    assert len(orders(lab)) == before + 1
    return publish


def branch(lab, api, tty):
    api.tool = "chat_delivery"
    send(api, tty, "给 my-app 登录版拟一份 GitHub PR 交付单，先不要发布。", project=PROJECT,
         method="github", pull_request=True, action="prepare")
    plan = pending(lab, tty)
    dest = plan["effect"]["order"]["destination"]
    assert dest["base_ref"] == "refs/heads/release-base" and dest["repository"] == "fixture/example"
    assert dest["pull_request"]["title"].startswith("v2 · Implement lockout")
    tty.wait("仅登记交付单", also=("fixture/example", "Implement lockout", "不合并、不部署"))
    tty.keys("n")
    tty.wait("已拒绝")
    assert not orders(lab)

    req = register(lab, api, tty)
    refs = req["effect"]["order"]["destination"]
    new = refs["target_ref"]
    assert new.startswith("refs/heads/mpa/v2-")
    assert new not in git(lab, lab.repo, "show-ref")
    receipt = approve(lab, api, tty, req)
    assert receipt["result"]["status"] == "SUCCEEDED", receipt["result"]
    first, = orders(lab)
    assert first["receipt"]["commit"] == git(lab, lab.repo, "rev-parse", new)
    assert git(lab, lab.repo, "show", new + ":login.py") == MODULE.format(revision="first").strip()
    assert git(lab, lab.repo, "rev-parse", "HEAD") == lab.commit

    req = register(lab, api, tty, "explicit-target")
    git(lab, lab.repo, "update-ref", refs["base_ref"], first["receipt"]["commit"], lab.commit)
    result = approve(lab, api, tty, req)["result"]
    assert result["status"] == "NOT_ISSUED" and result["reason"] == "git_baseline_changed", result
    assert "explicit-target" not in git(lab, lab.repo, "show-ref")
    assert orders(lab)[-1]["state"] == "WAITING_APPROVAL"
    assert not any(str(s) in str(api.prompts) for s in [lab.commit, lab.repo, "fixture/example"])
    print("V9 mapped GitHub PR preview declined locally · bare branch verified · moved baseline stopped", api.posts, "Pi posts")


class RemoteSource(BareSource):
    baseline = "develop"


def github(lab, api, tty, *, pause=None):
    remote = lab.home / "web.git"
    git(lab, lab.home, "clone", "--bare", "--quiet", str(lab.repo), str(remote))
    with subprocess.Popen(["python3", "tests/fixtures/github.py", str(remote)], env=lab.env,
                          stdout=subprocess.PIPE, text=True) as service:
        try:
            profile = lab.root / "state" / "credentials.github.json"
            with profile.open("x") as config:
                profile.chmod(0o600)
                json.dump([dict(repository="fixture/example", id=481, test_port=int(service.stdout.readline()),
                                token="mpa-loopback-fixture")], config)
            exercise_github(lab, api, tty, pause)
        finally:
            service.terminate()


def stop_publication(lab, api, publication, scenario, actions, pause):
    # Approve in one client, then stop from another while the loopback
    # endpoint holds a response. A completed push must never be replayed.
    request = dict(action="personal.decide", id=publication["id"], revision=publication["revision"])
    barrier = "push" if pause == "pause-push" else "list"
    before = actions().count(barrier)
    posts = api.posts
    scenario.write_text(pause)
    with ThreadPoolExecutor(max_workers=1) as worker:
        approval = worker.submit(lab.api, "secretary", decision="approve",
                                 review_id=publication["review_id"], **request)
        try:
            lab.until(lambda: dict(hit=actions().count(barrier) > before), lambda r: r["hit"], timeout=12)
            active, = orders(lab)
            assert (active["step"], active["state"]) == (
                ("push", "ISSUED") if pause == "pause-push" else ("open_pr", "PREPARING"))
            stopped = lab.api("secretary", decision="cancel", **request)
            fenced, = orders(lab)
        finally:
            scenario.write_text("")
        approval.result(timeout=20)
    final, = orders(lab)
    assert actions().count("push") == 1 and "open_pr" not in actions(), (pause, actions(), final["state"])
    assert final["state"] == "CANCELLED" and final["step"] == "open_pr"
    assert final["pushed"]["commit"] == git(lab, lab.home / "web.git", "rev-parse", "refs/heads/delivery/login")
    assert final["operation_id"] == active["operation_id"]
    steps = lab.work(PROJECT, action="delivery.steps", id=final["id"])["items"]
    assert {s["action"]: s["state"] for s in steps} == {"push": "SUCCEEDED", "open_pr": "CANCELLED"}
    if pause == "pause-push":
        assert fenced["state"] == "ISSUED" and fenced["cancel_requested"]
    else:
        assert fenced["state"] == "CANCELLED" and fenced["pushed"] == active["pushed"]
        item, = [v for v in stopped["completed"] if v["kind"] == "delivery"]
        assert item["commit"] == final["pushed"]["commit"]
    assert stopped["state"] == "cancelled" and stopped["result"]["status"] == fenced["state"]
    assert lab.api("secretary", decision="cancel", **request) == stopped
    assert api.posts == posts and not turns(lab)["pending"]
    print("V9 stop during", active["state"], "one confirmed push, no PR, no follow-up", api.posts, "Pi posts")


def exercise_github(lab, api, tty, pause):
    api.tool = "chat_delivery"
    scenario, calls = lab.home / "scenario", lab.home / "calls"

    def actions():
        return calls.read_text().splitlines() if calls.exists() else []

    def inspect():
        req = pending(lab, tty)
        tty.wait("登记并核实", also=("fixture/example", "develop", "delivery/login"))
        assert req["effect"]["action"] == "inspect"
        tty.keys("1", "Enter")
        tty.wait("立即交付", also=("open_pr",), timeout=30)
        return pending(lab, tty)

    send(api, tty, "把登录成果发到 delivery/login 并开 PR。", action="publish", method="github",
         project=PROJECT, pull_request=True, branch="delivery/login")
    assert pending(lab, tty)["effect"]["action"] == "inspect"
    assert not actions() and not orders(lab)
    publication = inspect()
    assert publication["effect"]["review"]["actions"] == ["create_branch", "push", "open_pr"]
    assert not actions().count("push") and not actions().count("open_pr")
    if pause:
        return stop_publication(lab, api, publication, scenario, actions, pause)
    scenario.write_text("denied")
    result = approve(lab, api, tty, publication)["result"]
    assert result["status"] == "FAILED" and result["step"] == "open_pr" and result["pushed"], result
    assert actions().count("push") == actions().count("open_pr") == 1
    order, = orders(lab)
    send(api, tty, "只重试开 PR，别重复推送。", project=PROJECT, action="publish")
    publication = inspect()
    tty.wait("分支已推送")
    assert publication["effect"]["review"]["actions"] == ["open_pr"]
    assert approve(lab, api, tty, publication)["result"]["status"] == "FAILED"
    failed, = orders(lab)
    assert actions().count("push") == 1 and actions().count("open_pr") == 2
    send(api, tty, "重试这张明确失败的交付单。", project=PROJECT, action="retry")
    pending(lab, tty)
    tty.wait("立即重试已确认失败的步骤", also=("分支已推送", "open_pr"))
    tty.keys("n")
    tty.wait("已拒绝", absent=("正在回复",))
    assert orders(lab) == [failed] and actions().count("open_pr") == 2
    scenario.write_text("lose-pr")
    send(api, tty, "重试交付单的失败步骤。", project=PROJECT, action="retry", delivery=failed["id"])
    publication = pending(lab, tty)
    assert publication["effect"]["review"]["actions"] == ["open_pr"]
    result = approve(lab, api, tty, publication)["result"]
    assert result["status"] == "UNCERTAIN" and result["pushed"], result
    lost, = orders(lab)
    assert lost["authorization"] == failed["authorization"] and lost["attempt"] == failed["attempt"] + 1
    lab.api("secretary", action="personal.decide", id=publication["id"],
            revision=publication["revision"], decision="approve")
    for action, extra in (("retry", {}), ("publish", {}), ("reassign", {"person": DEV})):
        blocked = read_result(lab, api, tty, "办理这张交付单的" + action, "chat_delivery",
                              action=action, delivery=lost["id"], **extra)
        assert blocked["reason"] == "reconcile_before_retry", blocked
    assert actions().count("push") == 1 and actions().count("open_pr") == 3
    scenario.write_text("closed")
    send(api, tty, "只核实一下刚才是不是开成功了。", project=PROJECT, action="reconcile")
    req = pending(lab, tty)
    tty.wait("只核验一次未知结果")
    result = approve(lab, api, tty, req)["result"]
    assert result["status"] == "SUCCEEDED" and result["pr_opened"]
    verified, = orders(lab)
    assert verified["receipt"]["pull_request"]["number"] == 9 and verified["receipt"]["reconciled"]
    for key in ("id", "operation_id", "pr_operation_id", "pushed"):
        assert verified[key] == order[key]
    current = read_result(lab, api, tty, "刚才重试的交付结果如何？", "chat_follow",
                          action="status", request=publication["id"])
    assert current["result"]["status"] == "UNCERTAIN" and current["live_status"]["current_delivery_state"] == "SUCCEEDED"
    assert read_result(lab, api, tty, "再重试一次交付。", "chat_delivery",
                       action="retry", delivery=verified["id"])["reason"] == "closed_delivery"
    assert actions().count("push") == 1 and actions().count("open_pr") == 3 and "unexpected" not in actions()
    assert not any(str(s) in str(api.prompts) for s in [lab.commit, lab.repo, "fixture/example", "mpa-loopback-fixture"])
    print("V9 loopback GitHub · forbidden, PR-only retry, unknown, reconcile · one push, one PR", api.posts, "Pi posts")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-delivery-") as folder:
        integrated(Lab(Path(folder), review_reads=True), local)
    with tempfile.TemporaryDirectory(prefix="mpa-branch-") as folder:
        integrated(BareSource(Path(folder)), branch)
    with tempfile.TemporaryDirectory(prefix="mpa-remote-") as folder:
        integrated(RemoteSource(Path(folder)), github)
    for stage in ("pause-push", "pause"):
        with tempfile.TemporaryDirectory(prefix="mpa-stop-") as folder:
            integrated(RemoteSource(Path(folder)), partial(github, pause=stage))
