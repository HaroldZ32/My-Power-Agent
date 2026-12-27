"""V12 O42/O43. Same accepted snapshot, manual admin vs default home + scripted Pi."""
import argparse
from contextlib import ExitStack, contextmanager
import json
from pathlib import Path
import select
import subprocess
import tarfile
import tempfile
import time

from delivery_chat import RemoteSource, orders
from goal_chat import PROJECT, integrated
from intake_chat import git
from model_meeting import DEV, MODULE
from personal_tools import turns
from plan_lab import approve, pending, send
from roadmap_lab import Lab, nonce


def reference(order):
    return dict(id=order["id"], serial=order["serial"], operation_id=order["operation_id"])


def read(lab, order, action):
    return lab.work(PROJECT, action="delivery." + action, expected_instance=order["uid"], **reference(order))


def authorize(lab, order):
    review = read(lab, order, "preview")
    return lab.work(PROJECT, action="delivery.authorize", expected_instance=order["uid"],
                    version=review["version"], actions=review["actions"], digest=review["digest"],
                    expires_ms=int(time.time() * 1000) + 900_000, request_id=nonce(), **reference(order))


def decision(row):
    return dict(action="personal.decide", id=row["id"], revision=row["revision"],
                review_id=row["review_id"], decision="approve")


def reviewed(lab, stack, api, tty, state, prompt, action, expected, *, prior=None, **options):
    """Check intent and barriers on real pending requests, including session revocation."""
    before = state()
    api.tool = "chat_delivery"
    if prior:
        options["delivery"] = prior["id"]

    def record(row):
        return lab.api("secretary", action="personal.request", id=row["id"])

    def propose():
        send(api, tty, prompt, project=PROJECT, action=action, **options)
        row = pending(lab, tty)
        effect = row["effect"]
        board = lab.board(PROJECT)
        assert row["tool"] == "chat_delivery" and effect["target"]["instance"] == board["instance"]
        assert effect["target"]["project"] == PROJECT and effect["target"]["version"] == board["version"]
        assert effect["action"] == ("inspect" if action == "publish" and prior else action)
        order = effect["order"]
        for key, value in expected.items():
            assert order[key] == value, key
        if prior:
            focus = effect["input"] if action == "revise" else order
            assert all(focus[k] == v for k, v in reference(prior).items())
        if action == "reassign":
            assert effect["person"]["id"] == DEV
        if action == "retry":
            assert effect["review"]["actions"] == ["open_pr"]
        assert state() == before
        return row

    denied = propose()
    for change, code in ((dict(review_id="obsolete"), "stale_review"),
                         (dict(revision=denied["revision"] + 1), "stale_chat_request")):
        assert lab.request("secretary", dict(decision(denied), **change), code=409)["error"] == code
        assert state() == before
    tty.keys("n")
    tty.wait("已拒绝", absent=("仅批准本版",))
    lab.until(lambda: record(denied), lambda r: r["state"] == "denied", timeout=15)
    assert lab.request("secretary", decision(denied), code=409)["error"] == "request_id_conflict"
    assert state() == before
    revoked = propose()
    tty.keys("Escape")
    tty.wait("已暂缓", absent=("仅批准本版",))
    api.process.terminate()
    api.process.wait(15)
    lab.env["MPA_CHAT_PLANS"] = "off"
    with lab.serve():
        assert lab.request("secretary", decision(revoked), code=400)["error"] == "chat_plans_disabled"
        assert record(revoked)["state"] == "deferred" and state() == before
    del lab.env["MPA_CHAT_PLANS"]
    api.process = stack.enter_context(lab.serve())
    tty.keys("C-r")
    tty.wait("●", also=("秘书",), absent=("Ctrl+R 重连",))
    tty.say("/revoke")
    tty.wait("已撤权")
    lab.until(lambda: record(revoked), lambda r: r["state"] == "revoked", timeout=15)
    assert lab.request("secretary", decision(revoked), code=409)["error"] == "inactive_chat_request"
    assert state() == before

    plan = propose()
    if plan["effect"]["action"] == "inspect":
        tty.keys("1", "Enter")
        tty.wait("立即交付", also=("open_pr",), timeout=30)
        publication = pending(lab, tty)
        assert record(plan)["receipt"]["next_review"] == publication["id"]
        assert publication["effect"]["action"] == "publish"
        assert publication["effect"]["order"]["id"] == prior["id"]
        assert publication["effect"]["review"]["actions"] == ["create_branch", "push", "open_pr"]
        assert state() == before
        plan = publication
    receipt = approve(lab, api, tty, plan)
    result = receipt["result"]
    assert result["project"] == PROJECT and result["action"] == action and result["revision"] == 2
    item, = [o for o in orders(lab) if o["id"] == result["delivery"]]
    assert result["status"] == item["state"] and result["serial"] == item["serial"]
    assert result["executor"] == item["executor"] and result["attempt"] == item["attempt"]
    assert result["confirmed"] == (item["state"] not in ("FAILED", "UNCERTAIN"))
    if item["state"] == "UNCERTAIN":
        assert result["reconcile_required"]
    after = state()
    replay = lab.api("secretary", **decision(plan))
    assert replay["replay"] and replay["completed"] == receipt["completed"] and replay["result"] == result
    assert record(plan)["receipt"] == receipt and state() == after
    print(action, item["state"], "denial, disabled tools, stale review, revoke and replay OK", flush=True)
    return item


def projection(lab):
    rows = []
    v2 = lab.work(PROJECT, action="version.get", revision=2)
    board = lab.board(PROJECT)
    for o in orders(lab):
        assert o["source"]["revision"] == 2 and o["source"]["snapshot_id"] == v2["snapshot_id"]
        assert o["source"]["root"] == v2["root"] and o["uid"] == board["instance"]
        destination = o["destination"]
        if isinstance(destination, str):
            destination = Path(destination).relative_to(lab.home).as_posix()
        rows.append((o["method"], destination, o["source"]["root"], o["state"], o.get("step"),
                     o["leader"], o["executor"], o["acceptance"], o["actions"], o["serial"],
                     o["attempt"], bool(o.get("authorization")), o.get("revoked"), bool(o.get("pushed"))))
    assert not board["automatic"] and not board["active_runs"]
    return board["version"], v2["root"], rows


def spec(lab):
    accepted = lab.work(PROJECT, action="version.get", revision=2)
    goal = lab.board(PROJECT)["orders"][0]
    return dict(revision=2, snapshot_id=accepted["snapshot_id"], acceptance=goal["acceptance"])


def local(lab, stack, api, tty, home):
    first, second, archive = [lab.home / p for p in ("first-output", "revised", PROJECT + "-v2.tar")]
    source = spec(lab)
    observations = []

    def state():
        return (orders(lab), lab.board(PROJECT), first.exists(), second.exists(),
                (archive.stat().st_ino, archive.read_bytes()) if archive.exists() else None)

    def capture():
        assert not first.exists() and not second.exists()
        observations.append(projection(lab))

    def process(action, prompt, order, target=None, **options):
        if home:
            expected = dict(method="directory", destination=str(target or first))
            return reviewed(lab, stack, api, tty, state, prompt, action, expected, prior=order, **options)
        req = {} if not order else reference(order)
        if action in ("prepare", "revise"):
            req.update(source, method="directory", destination=str(target))
        if action == "reassign":
            req["executor"] = DEV
        return lab.write(PROJECT, action="delivery." + ("create" if action == "prepare" else action), **req)

    assert not orders(lab)
    capture()
    original = process("prepare", f"仅登记 my-app 验收版交到 {first}，先不要发布", None, first, method="directory")
    assert original["state"] == "WAITING_APPROVAL" and not original.get("authorization")
    capture()
    original = authorize(lab, original)
    assert original["state"] == "QUEUED" and original["authorization"]
    capture()
    reassigned = process("reassign", "把这张交付单改派给 #" + DEV, original, person=DEV)
    assert reassigned["executor"] == DEV and reassigned["state"] == "WAITING_APPROVAL"
    assert not reassigned["authorization"] and reassigned["id"] == original["id"]
    capture()
    reassigned = authorize(lab, reassigned)
    assert reassigned["state"] == "QUEUED" and reassigned["authorization"]
    capture()
    revoked = process("revoke", "撤掉这张交付单的授权", reassigned)
    assert revoked["state"] == "REVOKED" and revoked["operation_id"] == original["operation_id"]
    assert revoked["revoked"] == "delivery.revoke" and revoked["attempt"] == 0
    assert read(lab, revoked, "execute")["state"] == "REVOKED"
    capture()
    revised = process("revise", f"把原来的那张交付单改到 {second}", revoked, second, method="directory")
    assert revised["state"] == "WAITING_APPROVAL" and revised["id"] != original["id"]
    old, new = orders(lab)
    assert old["state"] == "CANCELLED" and new["destination"] == str(second)
    capture()
    cancelled = process("cancel", "取消这张新的交付单", revised, second)
    assert cancelled["state"] == "CANCELLED" and cancelled["attempt"] == 0
    capture()
    if home:
        published = reviewed(lab, stack, api, tty, state, "把 my-app 验收版打个本地 tar 包", "publish",
                             dict(method="archive", destination=str(archive)), method="archive")
    else:
        prepared = lab.write(PROJECT, action="delivery.create", method="archive", destination=str(archive), **source)
        published = read(lab, authorize(lab, prepared), "execute")
    assert published["state"] == "SUCCEEDED" and published["attempt"] == 1
    with tarfile.open(archive, "r:") as contents:
        assert contents.extractfile("login.py").read().decode() == MODULE.format(revision="first")
    capture()
    assert not any(str(p) in str(api.prompts) for p in (archive, first, second))
    return observations


@contextmanager
def loopback(lab):
    """Fixture Git HTTP, repository metadata and PRs are all served on localhost."""
    remote = lab.home / "web.git"
    git(lab, lab.home, "clone", "--bare", "--quiet", str(lab.repo), str(remote))
    handler = Path(__file__).resolve().parents[1] / "fixtures/github.py"
    with subprocess.Popen(["python3", str(handler), str(remote)], cwd=lab.home,
                          stdout=subprocess.PIPE, text=True, env=lab.env) as process:
        try:
            if not select.select([process.stdout], [], [], 12)[0]:
                raise TimeoutError("Git fixture did not report a loopback port")
            port = int(process.stdout.readline())
            assert 0 < port <= 65535
            profile = lab.root / "state/credentials.github.json"
            with profile.open("x") as config:
                profile.chmod(0o600)
                json.dump([dict(repository="fixture/example", id=481, test_port=port,
                                token="mpa-loopback-fixture")], config)
            yield remote
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
                raise


def remote(lab, stack, api, tty, home):
    repo = stack.enter_context(loopback(lab))
    config, calls, prs = lab.home / "scenario", lab.home / "calls", lab.home / "pr.json"
    baseline = lab.work(PROJECT, action="version.get", revision=1)
    title = "Review login"
    destination = dict(repository="fixture/example", target_ref="refs/heads/delivery/login",
                       base_ref="refs/heads/develop", pull_request=dict(title=title))
    expected = dict(method="github", destination=destination)
    observations = []

    def writes():
        events = calls.read_text().splitlines() if calls.exists() else []
        assert "unexpected" not in events
        return events.count("push"), events.count("open_pr")

    def state():
        return (lab.board(PROJECT), orders(lab), writes(), git(lab, repo, "show-ref"),
                prs.read_bytes() if prs.exists() else None)

    def capture():
        order, = orders(lab)
        steps = read(lab, order, "steps")["items"]
        outcomes = [(s["action"], s["state"], s["attempt"]) for s in steps]
        observations.append((projection(lab), writes(), outcomes))
        return steps

    assert not orders(lab) and writes() == (0, 0)
    observations.append(projection(lab))
    if home:
        ready = reviewed(lab, stack, api, tty, state, "给 my-app 验收版登记交付到 delivery/login 开 PR，先不发",
                         "prepare", expected, method="github", branch="delivery/login", pull_request=True, title=title)
    else:
        ref = dict(revision=1, snapshot_id=baseline["snapshot_id"], commit=lab.commit)
        ready = lab.write(PROJECT, action="delivery.create", method="github",
                          destination=destination, baseline=ref, **spec(lab))
    assert ready["state"] == "WAITING_APPROVAL" and writes() == (0, 0) and not prs.exists()
    capture()

    config.write_text("denied")
    if home:
        failed = reviewed(lab, stack, api, tty, state, "把 my-app 登记好的交付单发出去并开 PR",
                          "publish", expected, prior=ready)
    else:
        failed = read(lab, authorize(lab, ready), "execute")
    assert failed["state"] == "FAILED" and failed["step"] == "open_pr" and writes() == (1, 1)
    assert not prs.exists() and failed["pushed"]
    push, rejected = capture()
    assert push["state"] == "SUCCEEDED" and rejected["state"] == "FAILED"

    config.write_text("lose-pr")
    if home:
        lost = reviewed(lab, stack, api, tty, state, "只重试失败的开 PR 这步，不再推分支",
                        "retry", expected, prior=failed)
    else:
        queued = lab.write(PROJECT, action="delivery.retry", **reference(failed))
        lost = read(lab, queued, "execute")
    assert lost["state"] == "UNCERTAIN" and writes() == (1, 2)
    assert lost["authorization"] == failed["authorization"] and lost["attempt"] == failed["attempt"] + 1
    pushed, uncertain = capture()
    assert pushed == push and uncertain["operation_id"] == rejected["operation_id"]
    assert uncertain["state"] == "UNCERTAIN" and uncertain["attempt"] == 2
    pr, = json.loads(prs.read_text())
    assert pr["number"] == 9 and pr["title"] == title

    config.write_text("closed")
    if home:
        done = reviewed(lab, stack, api, tty, state, "只核对交付单到底有没有开成 PR",
                        "reconcile", expected, prior=lost)
    else:
        done = read(lab, lost, "reconcile")
    assert done["state"] == "SUCCEEDED" and done["receipt"]["reconciled"] and writes() == (1, 2)
    assert done["receipt"]["pull_request"]["number"] == 9
    assert done["receipt"]["pull_request"]["operation_id"] == uncertain["operation_id"]
    for key in ("id", "operation_id", "pr_operation_id", "pushed"):
        assert done[key] == failed[key]
    assert git(lab, repo, "rev-parse", "HEAD") == lab.commit
    assert git(lab, repo, "rev-parse", destination["target_ref"]) == done["receipt"]["commit"]
    assert git(lab, repo, "diff", "--name-only", lab.commit, destination["target_ref"]) == "login.py"
    assert not any(str(s) in str(api.prompts) for s in (lab.repo, lab.commit, "fixture/example", "mpa-loopback-fixture"))
    pushed, checked = capture()
    assert pushed == push and checked["state"] == "SUCCEEDED"
    return observations


def exercise(scenario, home):
    with tempfile.TemporaryDirectory(prefix="mpa-handover-") as root, ExitStack() as stack:
        observations = []
        lab = (Lab if scenario == local else RemoteSource)(Path(root))

        def after_accept(lab, api, tty):
            observations.extend(scenario(lab, stack, api, tty, home))

        integrated(lab, after_accept)
        return observations


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions to run delivery checks")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenario", choices=("local", "remote"), nargs="?")
    selected = parser.parse_args().scenario
    for scenario in (local, remote):
        if selected and scenario.__name__ != selected:
            continue
        manual = exercise(scenario, home=False)
        console = exercise(scenario, home=True)
        assert manual == console, scenario.__name__
        print(scenario.__name__, "manual/home delivery parity OK", flush=True)
