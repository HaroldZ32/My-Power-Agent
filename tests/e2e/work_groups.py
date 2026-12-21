"""G1–G4. Two projects, duplicate group names, reviewed local edits and restart."""
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def member(record):
    return {k: record[k] for k in ("agent_id", "identity", "appointment")}


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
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
        assert "work.groups.v1" in lab.api("secretary", action="status")["capabilities"]
        roster = {r["agent_id"]: member(r) for r in base["roster"]}
        create = dict(kind="create", name="Review", members=[roster["6412"]], contact="6412")
        stale = review(create)
        one = apply(create)
        lab.request("secretary", stale, code=409)
        two = apply(create)
        assert one != two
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
            tty.keys("Enter")
            tty.wait("Build")
            tty.keys("e")
            tty.wait("Rename group")
            tty.keys("End")
            tty.type(" team")
            tty.keys("Enter")
            tty.wait("Review changes")
            tty.keys("y")
            tty.wait("Saved")
            assert any(g["name"] == "Build team" for g in groups()["groups"])
        with Terminal(lab).open("zh", 38, 13) as tty:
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
        apply(dict(kind="archive", group_id=one))
        assert lab.api("secretary", **detail)["group"]["archived"]
        assert before == [lab.board(p) for p in ("a", "b")]
        snapshot = groups()
    with lab.serve():
        assert groups() == snapshot
    print("Project groups · local-only review, audit history, navigation and restart OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-groups-") as tmp:
        exercise(Lab(Path(tmp)))
