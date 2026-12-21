"""G1–G4. Two projects, duplicate group names, reviewed local edits and restart."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
import argparse
import json
import sqlite3
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def member(record):
    return {k: record[k] for k in ("agent_id", "identity", "appointment")}


def navigation(lab, scope, groups, one):
    # Follow the server-owned IDs from project → group → member, return
    # to the original row, then follow an order back to its primary group.
    projects = lab.api("secretary", action="work.overview", view="projects")["items"]
    p_index = next(i for i, p in enumerate(projects) if p["instance"] == scope["instance"])
    g_index = next(i for i, g in enumerate(groups()["groups"]) if g["group_id"] == one)
    heading = "Review · " + one[:8] + " · a"
    with Terminal(lab).open("en", 112, 32) as tty:
        tty.paste("preserved draft")
        tty.wait("preserved draft")
        tty.keys("Tab")
        tty.wait("Projects  1/2")
        tty.keys("Home", *(["Down"] * p_index), "Enter")
        tty.wait("Overview  ")
        tty.keys("g")
        tty.wait("Project groups · a")
        tty.keys("Home", *(["Down"] * g_index), "Enter")
        tty.wait(heading)
        tty.keys("Down", "Enter")
        tty.wait("#6411 · a")
        tty.keys("Escape")
        tty.wait(heading)
        tty.keys("Down", "Enter")
        tty.wait("Task details")
        tty.keys("g")
        tty.wait(heading)
        for label in ("Task details", heading, "Project groups · a", "Overview  ",
                      "Projects  ", "preserved draft"):
            tty.keys("Escape")
            tty.wait(label)
    with Terminal(lab).open("en", 112, 32) as tty:
        tty.paste("preserved draft")
        tty.keys("Tab", "Tab")
        tty.wait("Directory")
        tty.keys("p")
        tty.wait("Project scope")
        tty.keys("Down", "Enter")
        tty.wait("Directory · a")
        tty.keys("g")
        tty.wait("Project groups")
        tty.keys("n")
        tty.wait("New group")
        tty.paste("Build")
        tty.keys("Enter")
        tty.wait("Select members")
        tty.keys("Space", "c", "Enter")
        tty.wait("Review changes")
        assert len(groups()["groups"]) == 2
        tty.keys("y")
        tty.wait("Saved")
        assert len(groups()["groups"]) == 3
        built = next(g for g in groups()["groups"] if g["name"] == "Build")
        tty.keys("Enter")
        tty.wait("Build · " + built["group_id"][:8] + " · a")
        tty.keys("e")
        tty.wait("Rename group")
        tty.keys("End")
        tty.type(" team")
        tty.keys("Enter")
        tty.wait("Review changes")
        tty.keys("y")
        tty.wait("Saved")
        built = next(g for g in groups()["groups"] if g["name"] == "Build team")
        assert built["contact"] == "6411"
        tty.keys("m")
        tty.wait("Select members")
        tty.keys("Down", "c", "Enter")
        tty.wait("Review changes")
        assert built["members"] == 1
        tty.keys("y")
        tty.wait("Saved")
        built = next(g for g in groups()["groups"] if g["name"] == "Build team")
        assert built["members"] == 2 and built["contact"] == "6412"
        tty.keys("Down", "t")
        tty.wait("Move member")
        tty.keys("Enter")
        tty.wait("Review changes")
        tty.keys("Escape")
        tty.wait("Build team · " + built["group_id"][:8] + " · a")
        tty.keys("x")
        tty.wait("Review changes")
        tty.keys("Escape")
        tty.wait("Build team · " + built["group_id"][:8] + " · a")
        still = next(g for g in groups()["groups"] if g["name"] == "Build team")
        assert still == built

        # The two Review groups share a name. Search by stable group ID,
        # move primary ownership and keep both Review groups as collaborators.
        tty.keys("d")
        tty.wait("Project groups · a")
        tty.keys("/")
        tty.wait("Search groups")
        tty.paste(one)
        tty.keys("Enter")
        filtered = tty.wait("Project groups · a · " + one[:8])
        assert one in filtered and "Build team" not in filtered, filtered
        tty.keys("Enter")
        tty.wait(heading)
        tty.keys("Down", "Down", "g")
        tty.wait("Primary group")
        ids = [g["group_id"] for g in groups()["groups"]]
        tty.keys("Home", *(["Down"] * ids.index(one)), "Space")
        tty.keys("Home", *(["Down"] * ids.index(built["group_id"])), "Enter")
        review = tty.wait("Review changes")
        assert "Build team" in review and "Previous primary" in review, review
        assert next(g for g in groups()["groups"] if g["group_id"] == one)["orders"] == 1
        tty.keys("y")
        tty.wait("Saved")
        old = lab.api("secretary", action="groups.detail", group_id=one, **scope)
        new = lab.api("secretary", action="groups.detail", group_id=built["group_id"], **scope)
        primary, = new["orders"]
        assert set(primary["collaborators"]) == set(ids) - {built["group_id"]}
        assert not old["orders"] and old["collaborating"] == [primary]
        assert old["order_history"][0]["group_id"] == one
        assert old["order_history"][0]["order_id"] == primary["order_id"]
        assert sum(g["orders"] for g in groups()["groups"]) == 1
    with Terminal(lab).open("zh", 38, 13, args=("0",)) as tty:
        tty.keys("Tab", "Tab")
        tty.wait("人员目录")
        tty.keys("p")
        tty.wait("工程范围")
        tty.keys("Down", "Enter")
        tty.wait("人员目录 · a")
        tty.keys("g")
        tty.wait("工程小组")
        tty.keys("n")
        tty.wait("新建小组")
        tty.paste("未提交")
        tty.keys("Escape")
        tty.wait("工程小组")
        assert len(groups()["groups"]) == 3
    print("Project groups · bilingual navigation and reviewed edits OK")


def backup_and_restore(lab, pause):
    # Compare all four persisted relations after a supported offline restore.
    bundle = lab.home / "backup"
    target = lab.home / "restored"

    def doctor(*args):
        return lab.cli("mpa", "doctor", *args, timeout=90)

    def read(root):
        path = (root / "state" / "mailbox.sqlite3").as_uri()
        with closing(sqlite3.connect(path + "?mode=ro", uri=True)) as db:
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
            return [db.execute(f"SELECT * FROM {table} ORDER BY 1,2").fetchall()
                    for table in ("work_groups", "work_group_members", "work_group_orders", "work_group_receipts")]

    backup = doctor("--backup", bundle)
    digest = backup["sha256"]
    assert doctor("--verify-backup", bundle, "--digest", digest) == backup
    receipt = doctor("--restore", bundle, "--into", target, "--digest", digest)
    assert receipt["phase"] == "isolated"
    source = read(lab.root)
    assert all(source) and read(target / "copy") == source
    assert doctor("--resume", pause["id"])["writable"]
    print("Project groups · verified backup, isolated restore and source resume OK")


def exercise(lab, with_tui):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve() as service:
        for project in ("a", "b"):
            lab.new_project(project)
        for agent in ("6411", "6412"):
            lab.spawn(agent)
            for project in ("a", "b"):
                lab.write(project, action="join", agent=agent, harness="pi")
        for project in ("a", "b"):
            lab.write(project, action="leader", agent="6411")
        root = lab.write("a", action="create", outcome="Shared work", scope="api", acceptance="Tests")
        before = [lab.board(p) for p in ("a", "b")]
        scope = dict(project="a", instance=before[0]["instance"])

        def groups():
            return lab.api("secretary", action="groups.list", **scope)

        def review(plan):
            req = dict(**scope, version=groups()["version"], plan=plan)
            preview = lab.api("secretary", action="groups.preview", **req)
            assert preview["review_id"] and "unfinished" in preview
            return dict(action="groups.apply", request_id=nonce(), review_id=preview["review_id"], **req)

        def apply(plan):
            req = review(plan)
            receipt = lab.api("secretary", **req)
            assert lab.api("secretary", **req) == receipt
            assert lab.api("secretary", action="groups.receipt", request_id=req["request_id"], **scope) == receipt
            return receipt["group_id"]

        base = groups()
        assert base["ungrouped"]["orders"] == 1
        cli = lab.cli("mpa_project", "secretary", json.dumps(dict(action="groups.list", **scope)))
        assert cli["roster"] == base["roster"] and cli["version"] == base["version"]
        assert "work.groups.v1" in lab.api("secretary", action="status")["capabilities"]
        roster = {r["agent_id"]: member(r) for r in base["roster"]}
        create = dict(kind="create", name="Review", members=[roster["6412"]], contact="6412")
        # Distinct confirmations at one group version must produce one winner.
        candidates = [review(create), review(create)]

        def submit(payload):
            try:
                return lab.api("secretary", **payload)
            except AssertionError as error:
                fields, = error.args
                assert fields[2:4] == (409, "stale_group_version"), fields
                return None

        with ThreadPoolExecutor(max_workers=2) as workers:
            outcomes = list(workers.map(submit, candidates))
            assert outcomes.count(None) == 1
            stale = candidates[outcomes.index(None)]
            one = next(r["group_id"] for r in outcomes if r)
            lab.request("secretary", stale, code=409)
            # Duplicate delivery of a single approved request is idempotent.
            same = review(create)
            replay = list(workers.map(submit, [same, same]))
            assert replay[0] == replay[1] and replay[0]
            two = replay[0]["group_id"]
        assert one != two and len(groups()["groups"]) == 2
        apply(dict(kind="assign", group_id=one, order_id=root["id"], collaborators=[two]))
        apply(dict(kind="members", group_id=one, members=[roster["6411"]], contact="6411"))
        detail = dict(action="groups.detail", group_id=one, **scope)
        data = lab.api("secretary", **detail)
        assert data["orders"][0]["order_id"] == root["id"]
        assert data["membership_history"][0]["agent_id"] == "6412"
        assert groups()["ungrouped"]["orders"] == 0
        lab.request("secretary", dict(detail, instance=before[1]["instance"]), code=409)
        lab.request("secretary", dict(detail, project="b", instance=before[1]["instance"]), code=404)
        lab.request("secretary", detail, token=lab.pair("groups"), code=401)
        lab.request("secretary", stale, token=(lab.root / "state" / "admin.token").read_text().strip(), code=400)
        assert lab.api("secretary", action="groups.list", project="b", instance=before[1]["instance"])["groups"] == []

        if with_tui:
            navigation(lab, scope, groups, one)
        apply(dict(kind="archive", group_id=one))
        assert lab.api("secretary", **detail)["group"]["archived"]
        assert before == [lab.board(p) for p in ("a", "b")]
        snapshot = groups()
        pause = lab.cli("mpa", "doctor", "--pause")["maintenance"]
        assert pause["phase"] == "paused" and service.wait(timeout=25) == 0
    backup_and_restore(lab, pause)
    with lab.serve():
        assert groups() == snapshot
        # Recreate only the disposable fixture project. The previous scope,
        # group, request ID and identity must not make a valid local link.
        lab.invoke("mpa_project", "delete", "--name", "a", "--force")
        lab.request("secretary", detail, code=404)
        (lab.home / "input-a").rename(lab.home / "first-input-a")
        lab.new_project("a")
        replacement = lab.board("a")["instance"]
        assert replacement != scope["instance"]
        lab.request("secretary", detail, code=409)
        lab.request("secretary", same, code=409)
        person = dict(action="people.workspace", agent_id="6412", identity=roster["6412"]["identity"], **scope)
        lab.request("secretary", person, code=409)
        lab.request("secretary", dict(person, instance=replacement), code=404)
        lab.request("secretary", dict(detail, instance=replacement), code=404)
        lab.request("secretary", dict(action="groups.receipt", request_id=same["request_id"],
                                      project="a", instance=replacement), code=404)
        assert not lab.api("secretary", action="groups.list", project="a", instance=replacement)["groups"]
        assert lab.board("b") == before[1]
    print("Project groups · access, concurrency, history, restart and project reuse OK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--api-only", action="store_true", help="Skip interaction with tmux")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-groups-") as tmp:
        exercise(Lab(Path(tmp)), not options.api_only)
