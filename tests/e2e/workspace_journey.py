"""H3. Follow a blocker across teams, same-name people and two workspaces."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal
from work_groups import member


def navigate(lab, one, two, waiting):
    draft = "Keep this draft?"
    team = "Testing · " + one[:8] + " · a"
    alex = "Overview · Alex #8911 · "

    with Terminal(lab).open("en", 118, 34) as tty:
        def back(*labels):
            for label in labels:
                tty.keys("Escape")
                tty.wait(label)

        tty.paste(draft)
        tty.wait(draft)
        tty.keys("Tab")
        tty.wait("Projects  1/2")
        tty.keys("b")
        tty.wait("Issues  1/1")
        tty.keys("Enter")
        tty.wait("Test release")
        tty.keys("/")
        tty.paste("Test release")
        tty.wait("/ Test release")
        tty.keys("Enter")
        tty.wait("Test release  1/1")
        tty.keys("Enter")
        assert waiting in tty.wait("Task details")
        tty.keys("g")
        tty.wait(team)
        tty.keys("Down", "Enter")
        assert "Separate work in b" not in tty.wait(alex + "a")
        tty.keys("3")
        tty.wait("Runs · Alex #8911 · a")
        tty.keys("Enter")
        assert "Baseline review" in tty.wait("scoped local call verified")
        tty.keys("g")
        tty.wait("Ungrouped")
        back("Task details", "Runs · Alex #8911 · a", alex + "a", team)
        tty.keys("Down", "Enter")
        tty.wait("Wait for upstream")
        tty.keys("Down", "Enter")
        tty.wait("Approve policy")
        tty.keys("g")
        tty.wait("Policy · " + two[:8] + " · a")
        back("Task details", "Test release", team)
        print("Issues → primary group → Alex → Run → evidence → ungrouped → upstream group")

        tty.keys("d")
        tty.wait("Project groups · a")
        tty.keys("d")
        tty.wait("Directory")
        tty.keys("/")
        tty.wait("Search")
        tty.paste("#8911")
        tty.keys("Enter")
        tty.wait("Alex #8911")
        tty.keys("Enter")
        tty.wait(alex + "All")
        tty.keys("4")
        tty.wait("Appointments · Alex #8911")
        tty.keys("Down", "Enter")
        view = tty.wait(alex + "b")
        assert "Separate work in b" in view and "Test release" not in view
        tty.keys("Enter")
        assert "Separate work in b" in tty.wait("Task details")
        back(alex + "b", "Appointments · Alex #8911", alex + "All", "Directory",
             "Project groups · a", team, "Task details", "Test release  1/1",
             "Issues  1/1", "Projects  ", draft)
        print("Directory → same Alex → second appointment → unrelated task → draft")


def exercise(lab, api):
    lab.env.update(TERM="xterm-256color")
    with lab.serve():
        lab.profile("local")
        for agent in ("8911", "8912"):
            lab.spawn(agent)
            edit = lab.api("people", action="preview_rename", id=agent, display_name="Alex")
            lab.api("people", request_id=nonce(), **edit["apply"])
        for project in ("a", "b"):
            lab.new_project(project)
            lab.write(project, action="join", harness="pi", agent="8911", profile_id="local", revision=1)
            lab.write(project, action="leader", agent="8911")
        lab.write(action="join", harness="pi", agent="8912")

        # Generate a real, identity-bound Run through Pi and the local fixture.
        def goal(title, project="a", **fields):
            return lab.write(project, action="create", outcome=title, scope="docs",
                             acceptance="Reviewer verified", **fields)["id"]

        proof = goal("Baseline review")
        lab.write(action="automatic", on=True)
        lab.until(lab.board, lambda b: any(o["id"] == proof and o["state"] == "SUBMITTED" for o in b["orders"]))
        lab.write(action="automatic", on=False)
        lab.write(action="accept", id=proof, note="Reviewed")
        assert api.checked == 1 and not api.error
        calls = api.calls
        pending = goal("Approve policy", approval=True)
        waiting = goal("Test release", depends_on=[pending])
        unrelated = goal("Separate work in b", project="b")
        a, b = lab.board("a"), lab.board("b")
        scope = dict(project="a", instance=a["instance"])
        other = dict(project="b", instance=b["instance"])

        def groups():
            return lab.api("secretary", action="groups.list", **scope)

        def apply(plan):
            req = dict(**scope, version=groups()["version"], plan=plan)
            review = lab.api("secretary", action="groups.preview", **req)
            return lab.api("secretary", action="groups.apply", request_id=nonce(),
                           review_id=review["review_id"], **req)["group_id"]

        roster = {row["agent_id"]: member(row) for row in groups()["roster"]}
        one = apply(dict(kind="create", name="Testing", members=[roster["8911"]], contact="8911"))
        two = apply(dict(kind="create", name="Policy", members=[roster["8912"]], contact="8912"))
        apply(dict(kind="assign", group_id=one, order_id=waiting, collaborators=[two]))
        apply(dict(kind="assign", group_id=two, order_id=pending, collaborators=[]))
        person = dict(action="people.workspace", agent_id="8911", identity=roster["8911"]["identity"])
        detail = dict(action="groups.detail", group_id=one, **scope)
        order = dict(action="work.overview", view="order", order_id=waiting, **scope)
        waiting_card = lab.request("secretary", order)["order"]
        approval = lab.request("secretary", dict(order, order_id=pending))["order"]
        assert waiting_card["dependencies"] == [pending] and waiting_card["actor"] == "8911"
        assert waiting_card["next"] == "dependency" and not waiting_card["decision"]
        assert approval["next"] == "approval" and approval["actor"] == "user" and approval["decision"]
        assert [v["id"] for v in lab.api("secretary", action="work.overview",
                                         view="decisions", **scope)["items"]] == [pending]
        assert groups()["ungrouped"]["orders"] == 1
        ungrouped, = lab.request("secretary", dict(detail, group_id="ungrouped"))["orders"]
        assert ungrouped["order_id"] == proof and ungrouped["closed"]
        owned, = lab.request("secretary", detail)["orders"]
        assert owned["order_id"] == waiting and owned["collaborators"] == [two]
        policy = lab.request("secretary", dict(detail, group_id=two))
        assert policy["collaborating"] == [owned] and policy["orders"][0]["order_id"] == pending
        assert policy["group"]["decisions"] == 1 and policy["group"]["orders"] == 1

        alex = lab.api("secretary", action="people.list", q="Alex")["items"]
        assert [(p["id"], p["identity"]) for p in alex] == [(k, roster[k]["identity"]) for k in sorted(roster)]
        run, = lab.api("secretary", **person, section="runs", **scope)["items"]
        assert run["order_id"] == proof and run["evidence"] and run["host_observed"]
        assert lab.request("secretary", dict(order, order_id=proof))["order"]["evidence"] == "scoped local call verified"
        assert not lab.api("secretary", **person, section="runs", **other)["items"]
        jobs = lab.api("secretary", **person, section="orders", **other)
        assert [j["order_id"] for j in jobs["items"]] == [unrelated] and a["instance"] not in json.dumps(jobs)
        print("Pi → authenticated Run → evidence · distinct blocker and user decision")

        device = lab.pair("reader")
        remote = (lab.root / "state" / "admin.token").read_text().strip()
        scoped = dict(person, **scope)
        for req in (detail, scoped, order):
            lab.request("secretary", req, token=device, code=401)
            lab.request("secretary", req, token=remote, code=400)
            lab.request("secretary", dict(req, instance=b["instance"]), code=409)
            assert b["instance"] not in json.dumps(lab.request("secretary", req))
        lab.request("secretary", dict(scoped, identity=roster["8912"]["identity"]), code=409)
        namesake = dict(person, agent_id="8912", identity=roster["8912"]["identity"])
        lab.request("secretary", dict(namesake, **other), code=404)
        assert not lab.api("secretary", **namesake, section="runs", **scope)["items"]
        lab.request("secretary", dict(order, **other), code=404)
        lab.request("secretary", dict(detail, **other), code=404)

        def messages():
            return [lab.api("conversation", action="messages", project=p)["messages"] for p in ("a", "b")]

        snapshot = groups(), messages()
        navigate(lab, one, two, waiting)
        assert (groups(), messages()) == snapshot
        apply({"kind": "move", "from": one, "group_id": two, "member": roster["8911"]})
        moved = lab.request("secretary", detail)
        assert moved["members"] == [] and not moved["group"]["contact"]
        assert member(moved["membership_history"][0]) == roster["8911"]
        assert moved["orders"] == [owned]
        assert {m["agent_id"] for m in lab.request("secretary", dict(detail, group_id=two))["members"]} == set(roster)
        assert (a, b) == (lab.board(), lab.board("b")) and api.calls == calls
        print("Member moved · primary and collaborating orders retained · local-only access")

        # Reusing the fixture project name must invalidate all original links.
        lab.invoke("mpa_project", "delete", "--name", "a", "--force")
        (lab.home / "input-a").rename(lab.home / "original-a")
        lab.new_project("a")
        replacement = lab.board()["instance"]
        assert replacement != a["instance"]
        for req in (detail, scoped, order):
            lab.request("secretary", req, code=409)
            lab.request("secretary", dict(req, instance=replacement), code=404)
        assert b == lab.board("b")
        print("Recreated project · stale links denied · second workspace unchanged")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-h3-") as home, ExitStack() as stack:
        fixture = Lab(Path(home))
        exercise(fixture, fixture.account(stack, "local", "8911", "pi"))
