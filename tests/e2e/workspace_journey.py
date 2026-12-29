"""H3. Follow a blocker across teams, same-name people and two workspaces."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal
from work_groups import member


def back(tty, *labels):
    for label in labels:
        tty.keys("Escape")
        tty.wait(label)


def run_evidence(tty):
    tty.keys("3")
    tty.wait("Runs · Alex #8911 · a")
    tty.keys("Enter")
    view = tty.wait("Task details")
    assert "Baseline review" in view, view
    if "PgUp/PgDn" in view and "scoped local call verified" not in view:
        # A 32×12 details pane shows two lines. Open the full text and
        # page through to the evidence, which wraps across two lines.
        tty.keys("Enter")
        tty.wait("Notice")
        tty.keys("PageDown", "PageDown", "PageDown")
        evidence = tty.wait("call verified")
        assert "Evidence" in evidence and "scoped local" in evidence, evidence
        back(tty, "Task details")
    else:
        assert "scoped local call verified" in view, view
    tty.keys("g")
    tty.wait("Ungrouped")
    back(tty, "Task details", "Runs · Alex #8911 · a", "Overview · Alex #8911 · a")


def other_appointment(tty, unrelated):
    alex = "Overview · Alex #8911 · "
    tty.wait("Directory")
    tty.keys("/")
    tty.wait("╭ Search")
    tty.paste("#8911")
    tty.keys("Enter")
    view = tty.wait("Directory · All · #8911")
    assert "Alex #8911" in view and "Alex #8912" not in view, view
    tty.keys("Enter")
    tty.wait(alex + "All")
    tty.keys("4")
    assert "a · Leader" in tty.wait("Appointments · Alex #8911")
    tty.keys("Down")
    tty.wait("▸ b · Leader")
    tty.keys("Enter")
    view = tty.wait(alex + "b")
    assert "Separate work in b" in view and "Test release" not in view
    tty.keys("Enter")
    view = tty.wait("Task details")
    assert unrelated in view and "Separate work in b" in view
    back(tty, alex + "b", "Appointments · Alex #8911", alex + "All", "Directory")


def navigate(lab, one, two, waiting, unrelated):
    draft = "Keep this draft?"
    team = "Testing · " + one[:8] + " · a"
    alex = "Overview · Alex #8911 · "

    with Terminal(lab).open("en", 118, 34) as tty:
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
        run_evidence(tty)
        back(tty, team)
        tty.keys("Down", "Enter")
        tty.wait("Wait for upstream")
        tty.keys("Down", "Enter")
        tty.wait("Approve policy")
        tty.keys("g")
        tty.wait("Policy · " + two[:8] + " · a")
        back(tty, "Task details", "Test release", team)
        print("Issues → primary group → Alex → Run → evidence → ungrouped → upstream group")

        tty.keys("d")
        tty.wait("Project groups · a")
        tty.keys("d")
        other_appointment(tty, unrelated)
        back(tty, "Project groups · a", team, "Task details", "Test release  1/1",
             "Issues  1/1", "Projects  ", draft)
        print("Directory → same Alex → second appointment → unrelated task → draft")


def member_blocker(tty, team, waiting, pending, colors):
    alex = "Overview · Alex #8911 · a"
    tty.keys("Tab", "b")
    assert "◆ 1  a" in tty.wait("Projects · Issues  1/1")
    tty.keys("Enter")
    tty.wait("Tasks · Issues  1/2")
    tty.keys("g")
    tty.wait("Project groups · a")
    tty.keys("/")
    tty.wait("Search groups")
    tty.paste("Testing")
    tty.keys("Enter")
    tty.wait("Project groups · a · Testing")
    tty.keys("Enter")
    tty.wait(team)
    tty.keys("Down", "Enter")
    assert "Separate work in b" not in tty.wait(alex)
    run_evidence(tty)
    tty.keys("2")
    tty.wait("Orders · Alex #8911 · a")
    tty.keys("/")
    tty.wait("╭ Search")
    tty.paste("Test release")
    tty.keys("Enter")
    view = tty.wait("╭ Orders  1/1")
    assert "▸ Test release" in view and "#8911 · a" in view, view
    tty.keys("Enter")
    view = tty.wait("Task details")
    assert waiting in view and "Test release" in view, view
    ansi = tty.run("capture-pane", "-e", "-p")
    page, focus = colors
    assert f"48;2;{page}m" in ansi, page
    assert any("▸ Test release" in line and f"48;2;{focus}m" in line for line in ansi.splitlines()), focus
    if "Wait for upstream" not in view:
        tty.keys("PageDown", "PageDown")
    tty.wait("Wait for upstream")
    tty.keys("Down", "Enter")
    assert pending in tty.wait("Approve policy")
    back(tty, "Wait for upstream", "╭ Orders  1/1", alex, team, "Project groups · a",
         "Tasks · Issues", "Projects · Issues", "Projects  1/2")


def themed_navigation(lab, one, waiting, pending, unrelated):
    # Use the real picker and verify the saved palette on the blocked task.
    # Both sizes share the same projects, Run, credentials and model fixture.
    palettes = {"dark": ("14;21;32", "85;218;201"), "light": ("248;250;253", "0;91;88")}
    pref = lab.home / ".config/mpa/theme"
    team = "Testing · " + one[:8] + " · a"
    for width, height in ((32, 12), (118, 34)):
        for theme, colors in palettes.items():
            draft = f"Draft {theme} {width}×{height}?"
            with Terminal(lab).open("en", width, height) as tty:
                tty.type("/theme")
                tty.keys("Enter")
                preview = tty.wait("Theme preview")
                tty.keys("Up" if "[x] Light" in preview else "Down")
                tty.wait("› [ ] " + theme.title())
                tty.keys("Y")
                tty.paste(draft)
                tty.wait(draft)
                assert pref.read_text().strip() == theme
                member_blocker(tty, team, waiting, pending, colors)
                back(tty, draft)

                # Re-enter People from the top-level tabs after restoring the
                # original editor. The tab remembers its last group filter.
                tty.keys("Tab")
                tty.wait("Projects  ", absent=("Working…",))
                tty.keys("Tab")
                tty.wait("Project groups · a · Testing")
                tty.keys("d")
                other_appointment(tty, unrelated)
                back(tty, "Project groups · a · Testing", draft)
                tty.type("!")
                tty.wait(draft + "!")
                print(f"{theme} {width}×{height} · Issues → Testing → Alex #8911 → evidence → blocker → "
                      "upstream → draft → People → appointment b → task → editable draft")


def choose_link(tty, key):
    tty.keys("C-o")
    tty.wait("Choose action")
    tty.paste(key)
    tty.wait("/ " + key)
    tty.keys("Enter")


def named_questions(lab, scope, other, waiting, pending):
    def ask(target, name):
        return lab.api("secretary", action="draft", project=target["project"],
                       expected_instance=target["instance"], request_id=nonce(),
                       step="edit", text=name + " 卡在哪？")

    ambiguous = ask(scope, "Alex")
    assert ambiguous["reason"] == "choose_member" and not ambiguous["cards"]
    owner = ask(scope, "Alex @8911")
    assert [p["id"] for p in owner["people"]] == ["8911"]
    assert {card["id"] for card in owner["cards"]} == {waiting, pending}
    # Only Alex #8911 holds an appointment in b. An explicit reference to
    # the other Alex, or a longer number, must never fall back to #8911.
    for label in ("Alex @8912", "Alex #8912", "@89110"):
        missing = ask(other, label)
        assert missing["reason"] == "unknown_member" and not missing["people"] and not missing["cards"]

    with Terminal(lab).open("en", 126, 36) as tty:
        tty.type("/project")
        tty.keys("Enter")
        tty.wait("Choose action")
        tty.paste("a  ·")
        tty.wait("/ a  ·")
        tty.keys("Enter")
        tty.wait("Try")
        tty.paste("Alex 卡在哪？")
        tty.keys("Enter")
        prompt = "Repeat the question using #number."
        view = tty.wait(prompt)
        assert "Alex #8911" in view and "Alex #8912" in view
        choose_link(tty, "#8911")
        assert "Separate work in b" not in tty.wait("Overview · Alex #8911 · a")
        back(tty, prompt)
        tty.paste("Alex #8912 卡在哪？")
        tty.keys("Enter")
        tty.wait("No tasks currently need attention.")
        choose_link(tty, "View person")
        assert "Test release" not in tty.wait("Overview · Alex #8912 · a")
        back(tty, "No tasks currently need attention.")
        print("Same-name blocker question → explicit number → correct member without outstanding work")


def follow_up(lab, waiting, pending):
    draft, nested = "Keep the original draft?", "Pick up here?"
    with Terminal(lab).open("en", 126, 36) as tty:
        tty.desk()
        tty.paste("Which projects are blocked?")
        tty.keys("Enter")
        tty.wait("a · Issues 2")
        tty.paste(draft)
        tty.wait(draft)
        choose_link(tty, "View project")
        tty.wait("Overview  ")
        tty.keys("a")
        tty.wait("Local question · a")
        tty.paste("What is blocking this?")
        tty.wait("What is blocking this?")
        tty.keys("Enter")
        assert "Separate work in b" not in tty.wait("Try progress or blockers")
        choose_link(tty, waiting)
        tty.wait("Wait for upstream")
        tty.keys("a")
        tty.wait("Local question · " + waiting)
        tty.paste(nested)
        tty.wait(nested)
        choose_link(tty, "View person")
        tty.wait("Overview · Alex #8911 · a")
        back(tty, nested)
        choose_link(tty, "Upstream")
        assert pending in tty.wait("Approve policy")
        back(tty, nested, "Task details", "Local question · a", "Overview  ", draft)
    print("Secretary → blocked project → local follow-up → worker and upstream decision → both drafts")


def verify_access(lab, requests, other):
    device = lab.pair("reader")
    remote = (lab.root / "state" / "admin.token").read_text().strip()
    for req in requests:
        for token, code in ((device, 401), (remote, 400)):
            denied = lab.request("secretary", req, token=token, code=code)
            assert all(name not in json.dumps(denied) for name in ("Alex", "Testing", "Test release"))
        lab.request("secretary", dict(req, instance=other["instance"]), code=409)
        assert other["instance"] not in json.dumps(lab.request("secretary", req))


def reappoint(lab, scope, group, stale):
    # Even a matching name, number, identity and current list version do not
    # make an old appointment a valid reference for a new group membership.
    lab.write(action="leave", agent=stale["agent_id"])
    lab.write(action="join", harness="pi", agent=stale["agent_id"])
    current = lab.api("secretary", action="groups.list", **scope)
    fresh, = [row for row in current["roster"] if row["agent_id"] == stale["agent_id"]]
    assert fresh["identity"] == stale["identity"] and fresh["appointment"] != stale["appointment"]
    assert not fresh["groups"]
    plan = dict(kind="members", group_id=group, members=[stale])
    request = dict(action="groups.preview", version=current["version"], plan=plan, **scope)
    assert lab.request("secretary", request, code=409)["error"] == "stale_group_appointment"
    detail = lab.api("secretary", action="groups.detail", group_id=group, **scope)
    assert not detail["group"]["contact"] and member(detail["membership_history"][0]) == stale


def exercise(lab, api):
    lab.env.update(TERM="xterm-256color")
    with lab.serve():
        lab.profile("local")
        lab.service("secretary", "local")
        # The global directory matches substrings. A generated secretary
        # name may contain "Alex" even though they hold no project seat.
        secretary = lab.api("secretary", action="status")["agent_id"]
        edit = lab.api("people", action="preview_rename", id=secretary, display_name="Alexis Reed")
        lab.api("people", request_id=nonce(), **edit["apply"])
        secretary_identity = edit["current"]["identity"]
        for agent in ("8911", "8912"):
            lab.spawn(agent)
            edit = lab.api("people", action="preview_rename", id=agent, display_name="Alex")
            lab.api("people", request_id=nonce(), **edit["apply"])
        for project in ("a", "b"):
            lab.new_project(project)
            lab.write(project, action="join", harness="pi", agent="8911", profile_id="local", revision=1)
            lab.write(project, action="leader", agent="8911")
        lab.write(action="join", harness="pi", agent="8912")

        # Dispatch this order without toggling the project. An explicit
        # project stop would take precedence over the dependency below.
        protocol = lab.board()["dispatch_protocol"]
        assert protocol == "order.dispatch.v1"

        def goal(title, project="a", **fields):
            return lab.write(project, action="create", dispatch_protocol=protocol, outcome=title, scope="docs",
                             acceptance="Reviewer verified", **fields)["id"]

        proof = goal("Baseline review")
        lab.until(lab.board, lambda b: not b["active_runs"] and any(
            o["id"] == proof and o["state"] == "SUBMITTED" for o in b["orders"]))
        lab.write(action="accept", id=proof, note="Reviewed")
        assert api.checked == 1 and not api.error
        calls = api.posts
        pending = goal("Approve policy", approval=True)
        waiting = goal("Test release", depends_on=[pending])
        unrelated = goal("Separate work in b", project="b", dispatch_intent="queued")
        a, b = lab.board("a"), lab.board("b")
        assert all(not board["automatic"] and not board["stopped"] for board in (a, b))
        assert all(o["dispatch_intent"] == "execute" for o in a["orders"])
        assert b["orders"][0]["dispatch_blocker"] == "queued"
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
        two = apply(dict(kind="create", name="Policy", members=list(roster.values()), contact="8912"))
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
        grouped = groups()
        shared, = [m for m in grouped["roster"] if m["agent_id"] == "8911"]
        assert set(shared["groups"]) == {one, two} and len(grouped["roster"]) == 2
        assert grouped["ungrouped"]["orders"] == 1
        primary = sum(g["orders"] for g in grouped["groups"])
        assert primary + grouped["ungrouped"]["orders"] == len(a["orders"])
        ungrouped, = lab.request("secretary", dict(detail, group_id="ungrouped"))["orders"]
        assert ungrouped["order_id"] == proof and ungrouped["closed"]
        owned, = lab.request("secretary", detail)["orders"]
        assert owned["order_id"] == waiting and owned["collaborators"] == [two]
        policy = lab.request("secretary", dict(detail, group_id=two))
        assert policy["collaborating"] == [owned] and policy["orders"][0]["order_id"] == pending
        assert policy["group"]["decisions"] == 1 and policy["group"]["orders"] == 1

        def namesakes(**target):
            rows = lab.api("secretary", action="people.list", q="Alex", **target)["items"]
            return [(p["id"], p["identity"]) for p in rows]

        members = [(k, roster[k]["identity"]) for k in sorted(roster)]
        assert namesakes() == sorted([*members, (secretary, secretary_identity)], key=lambda item: int(item[0]))
        assert namesakes(**scope) == members
        assert namesakes(**other) == [("8911", roster["8911"]["identity"])]
        run, = lab.api("secretary", **person, section="runs", **scope)["items"]
        assert run["order_id"] == proof and run["evidence"] and run["host_observed"]
        assert run["requested"] == run["actual"] == "fixture/bench"
        trace, = lab.work(action="run.history", run=run["run"], expected_instance=a["instance"])["items"]
        assert trace["claim"]["owner_identity"] == person["identity"] and trace["mcp_protocol"]
        proof_card = lab.request("secretary", dict(order, order_id=proof))["order"]
        assert proof_card["evidence"] == "scoped local call verified"
        assert not lab.api("secretary", **person, section="runs", **other)["items"]
        jobs = lab.api("secretary", **person, section="orders", **other)
        assert [j["order_id"] for j in jobs["items"]] == [unrelated] and a["instance"] not in json.dumps(jobs)
        print("Pi · MCP", trace["mcp_protocol"], "→ authenticated Run → evidence · separate blocker and decision")

        scoped = dict(person, **scope)
        ask = dict(action="work.answer", topic="attention", **scope)
        question = dict(ask, order_id=waiting)
        requests = (detail, scoped, order, question)
        verify_access(lab, requests, other)
        lab.request("secretary", dict(scoped, identity=roster["8912"]["identity"]), code=409)
        namesake = dict(person, agent_id="8912", identity=roster["8912"]["identity"])
        lab.request("secretary", dict(namesake, **other), code=404)
        assert not lab.api("secretary", **namesake, section="runs", **scope)["items"]
        lab.request("secretary", dict(order, **other), code=404)
        lab.request("secretary", dict(detail, **other), code=404)

        def related(**target):
            answer = lab.request("secretary", dict(ask, **target))
            assert b["instance"] not in json.dumps(answer) and unrelated not in json.dumps(answer)
            for link in answer["links"]:
                assert link["project"] == "a" and link["instance"] == a["instance"] and "action" not in link
            return answer["links"]

        links = related(order_id=waiting)
        worker, = [v for v in links if v["view"] == "person"]
        assert worker["agent_id"] == "8911" and worker["identity"] == roster["8911"]["identity"]
        assert any(v.get("relation") == "dependency" and v["order_id"] == pending for v in links)
        assert any(v["view"] == "groups" and v["order_id"] == waiting for v in links)
        assigned = related(agent_id=worker["agent_id"], identity=worker["identity"])
        assert {v["order_id"] for v in assigned if v["view"] == "order"} == {waiting, pending}
        for group_id, expected in ((one, waiting), (two, pending)):
            assert [v["order_id"] for v in related(group_id=group_id) if v["view"] == "order"] == [expected]
        lab.request("secretary", dict(ask, agent_id="8911", identity=namesake["identity"]), code=409)
        lab.request("secretary", dict(ask, order_id=unrelated), code=404)
        lab.request("secretary", dict(question, links=[dict(view="approve")]), code=400)
        # The queued order in b counts as blocked in its group but does
        # not require the operator's attention.
        aside = lab.api("secretary", action="work.answer", topic="attention", group_id="ungrouped", **other)
        assert aside["lines"][0]["blocked"] == 1
        assert not any(v["view"] == "order" for v in aside["links"])

        def messages():
            return [lab.api("conversation", action="messages", project=p)["messages"] for p in ("a", "b")]

        snapshot = groups(), messages()
        navigate(lab, one, two, waiting, unrelated)
        themed_navigation(lab, one, waiting, pending, unrelated)
        named_questions(lab, scope, other, waiting, pending)
        follow_up(lab, waiting, pending)
        assert (groups(), messages()) == snapshot
        # End the concurrent assignment before moving the primary member.
        apply(dict(kind="members", group_id=two, members=[roster["8912"]], contact="8912"))
        apply({"kind": "move", "from": one, "group_id": two, "member": roster["8911"]})
        moved = lab.request("secretary", detail)
        assert moved["members"] == [] and not moved["group"]["contact"]
        assert member(moved["membership_history"][0]) == roster["8911"]
        assert moved["orders"] == [owned]
        destination = lab.request("secretary", dict(detail, group_id=two))
        assert {m["agent_id"] for m in destination["members"]} == set(roster)
        assert destination["group"]["contact"] == "8912" and destination["collaborating"] == [owned]
        assert (a, b) == (lab.board(), lab.board("b"))
        assert api.posts == calls and not api.error
        print("Member moved · primary and collaborating orders retained · local-only access")

        reappoint(lab, scope, two, roster["8912"])
        assert not any(v.get("agent_id") == "8912" for v in related(group_id=two))
        # Reusing the fixture project name must invalidate all original links.
        lab.invoke("mpa_project", "delete", "--name", "a", "--force")
        (lab.home / "input-a").rename(lab.home / "original-a")
        lab.new_project("a")
        replacement = lab.board()["instance"]
        assert replacement != a["instance"]
        for req in requests:
            lab.request("secretary", req, code=409)
            lab.request("secretary", dict(req, instance=replacement), code=404)
        assert b == lab.board("b") and api.posts == calls > 0 and not api.error
        print("Reappointed contact and recreated project · stale links denied · second workspace unchanged")
        print("Loopback model POSTs · Pi submission", calls, "· subsequent requests", api.posts - calls)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-h3-") as home, ExitStack() as stack:
        fixture = Lab(Path(home))
        exercise(fixture, fixture.account(stack, "local", "8911", "pi"))
