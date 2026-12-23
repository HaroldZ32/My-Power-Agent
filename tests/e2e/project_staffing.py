"""Real local management, an isolated Pi manager, and explicit user approval."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

MANAGER, LEAD, WORKER, ALT = "7830", "7831", "7832", "7833"


def exercise(lab):
    with ExitStack() as stack:
        host = lab.account(stack, "adviser", MANAGER, "pi")
        host.reply = json.dumps(dict(leader=LEAD, members=[WORKER], alternatives=[ALT],
                                     reason="Has capacity", impact="No queued work"))
        with lab.serve():
            lab.new_project("a")
            lab.new_project("other")
            for agent in [MANAGER, LEAD, WORKER, ALT]:
                lab.spawn(agent)
            lab.profile("adviser")
            lab.service("manager", "adviser")
            instance = lab.board()["instance"]

            def call(step, **params):
                return lab.api("secretary", action="staffing", step=step, project="a",
                               expected_instance=instance, **params)

            def approve(plan):
                preview = call("preview", plan=plan)
                req = dict(plan=plan, request_id=nonce(), review_id=preview["review_id"])
                done = call("apply", **req)
                assert call("apply", **req) == call("receipt", request_id=req["request_id"]) == done
                return done

            identity = dict(kind="person", agent="7834", name="Audrey")
            reviewed = call("preview", plan=identity)
            path = lab.root / "state" / "credentials" / "agent-7834.json"
            assert not path.exists()
            issue = dict(plan=identity, request_id=nonce(), review_id=reviewed["review_id"])
            created = call("apply", **issue)
            assert created["status"] == "done" and created["identity"]
            assert not any(k in json.dumps(created) for k in ("credentials", "token", "private-adviser"))
            assert path.stat().st_mode & 0o777 == 0o600
            inode = path.stat().st_ino
            assert not lab.board()["seats"]
        # Simulate a crash after the receipt commits and before publication.
        path.rename(path.with_name(".agent-7834.json.issuing"))
        with lab.serve():
            assert created == call("apply", **issue) == call("receipt", request_id=issue["request_id"])
            assert path.stat().st_ino == inode and not lab.board()["seats"]
            assert not call("list")["manager"]["available"]
            lab.api("director", action="appoint", agent=MANAGER, epoch=0, level=1,
                    projects=["other"], expires_ms=4102444800000)
            assert call("list")["manager"]["extend"] and not call("list")["manager"]["available"]
            scope = approve(dict(kind="manager_scope"))
            assert scope["epoch"] == 2 and scope["policy"]["projects"]["a"] == instance
            assert not host.calls
            suggestion = approve(dict(kind="advice", count=1, harness="pi", goal="Add login tests"))
            assert suggestion["status"] == "done" and suggestion["remaining"] == 0, suggestion["status"]
            assert "other" not in json.dumps(suggestion["context"])
            assert suggestion["alternatives"] == [ALT]
            assert host.checked == 1 and not host.error and not lab.board()["leader"]
            receipt = approve(dict(kind="team", advice_id=suggestion["request_id"]))
            assert receipt["leader"] == LEAD and receipt["ready"]
            assert set(lab.board()["seats"]) == {LEAD, WORKER}
            draft = approve(dict(kind="goal", outcome="Login tests", acceptance="Regression suite",
                                 draft=True, write_paths=["tests"]))
            assert draft["state"] == "DRAFT" and not lab.board()["automatic"]
            assert host.checked == 1 and not lab.board("other")["leader"]
        with lab.serve():
            assert call("receipt", request_id=draft["request_id"])["id"] == draft["id"]
            assert len(lab.board()["orders"]) == 1
        print("Pi manager · scoped review, whoami, no implicit seat, explicit team, draft and restart OK")


def terminal(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
        lab.new_project("a")
        lab.spawn(LEAD)
        lab.spawn(WORKER)
        for agent, name in [(LEAD, "Ethan Brooks"), (WORKER, "Ethan Bell")]:
            rename = lab.api("people", action="preview_rename", id=agent, display_name=name)["apply"]
            lab.api("people", request_id=nonce(), **rename)
        with Terminal(lab).open("en", 94, 28) as tty:
            tty.project_view()
            tty.paste("让 Ethan 带队")
            tty.keys("Enter")
            matches = tty.wait("Choose by ID")
            assert "Ethan Brooks" in matches and "Ethan Bell" in matches
            assert not lab.board()["seats"] and not lab.board()["orders"]
            tty.keys("l")
            tty.wait("Choose a model")
            tty.keys("Enter")
            tty.wait("Leader @")
            tty.keys("Down", "m")
            tty.wait("Choose a model")
            tty.keys("Enter")
            tty.wait("Member @")
            tty.keys("Enter")
            tty.wait("Y Apply")
            assert not lab.board()["seats"]
            tty.keys("Y")
            tty.wait("Receipt")
            assert set(lab.board()["seats"]) == {LEAD, WORKER}
            tty.keys("Enter")
            tty.wait("Ready for a goal")
            tty.keys("g")
            tty.wait("Goal text")
            tty.paste("Login tests")
            tty.keys("Enter", "a")
            tty.wait("How to verify")
            tty.paste("Run local tests")
            tty.keys("Enter", "d")
            tty.wait("Y Apply")
            assert not lab.board()["orders"]
            tty.keys("Y")
            assert "DRAFT" in tty.wait("Receipt")
            b = lab.board()
            assert len(b["orders"]) == 1 and not b["automatic"]
        with Terminal(lab).open("zh", 32, 12) as tty:
            tty.project_view()
            tty.type("/staff")
            tty.keys("Enter")
            tty.wait("项目组队")
            tty.keys("i")
            tty.wait("步骤回执")
            tty.keys("Enter")
            tty.wait("DRAFT")
            tty.keys("Escape")
            tty.wait("项目组队")
            tty.keys("Escape")
            tty.wait("对话")
    print("Manual team · review, no early seats, draft only and Chinese narrow receipt OK")


def intake_flow(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    source = lab.home / "intake"
    source.mkdir()

    def draft(step, **kw):
        return lab.api("secretary", action="intake", step=step, **kw)

    with lab.serve():
        lab.spawn(LEAD)
        v = draft("start", request_id=nonce(), text="Add tests", project="a", goal="Login coverage",
                  acceptance="Unit and workflow", write_paths=["tests"], location=str(source))
        d = draft("approve", draft_id=v["draft_id"], revision=v["revision"],
                  review_id=v["review_id"], request_id=nonce())

        def read():
            return draft("get", draft_id=d["draft_id"])

        def req(revision, **plan):
            return dict(action="staffing", step="preview", project="a", expected_instance=d["instance"],
                        draft_id=d["draft_id"], revision=revision, plan=plan)

        new = req(d["revision"], kind="person", agent=WORKER, name="Robin")
        new.update(step="apply", request_id=nonce(), review_id=lab.api("secretary", **new)["review_id"])
        receipt = lab.api("secretary", **new)
        assert read()["revision"] == d["revision"] + 1 == receipt["draft_revision"]
    with lab.serve():
        assert lab.api("secretary", **new) == receipt
        saved = read()
        assert saved["steps"][1]["identity"] == receipt["identity"]
        plan = dict(kind="team", leader=LEAD, add=[dict(agent=a, harness="pi") for a in [LEAD, WORKER]])
        lab.request("secretary", req(d["revision"], **plan), code=409)
        team = req(saved["revision"], **plan)
        team.update(step="apply", request_id=nonce(), review_id=lab.api("secretary", **team)["review_id"])
        assert lab.api("secretary", **team)["ready"]
        approved = read()
        assert approved["next"] == "goal" and len(approved["members"]) == 2
        goal = req(approved["revision"], kind="goal", draft=True, outcome="Login coverage",
                   acceptance="Unit and workflow", write_paths=["."])
        lab.request("secretary", goal, code=409)
        assert not lab.board()["orders"]
        with Terminal(lab).open("en", 90, 29) as tty:
            tty.project_view()
            tty.type("/drafts")
            tty.keys("Enter")
            tty.wait("Local drafts")
            tty.keys("Enter")
            tty.wait("t Team")
            tty.keys("t")
            assert "Login coverage" in tty.wait("Project team")
            tty.keys("d")
            assert "tests" in tty.wait("Y Apply")
            tty.keys("Y")
            assert "DRAFT" in tty.wait("Receipt")
            tty.keys("Enter")
            tty.wait("Order saved")
        completed = read()
        assert completed["next"] == "done"
        assert completed["order"] == lab.board()["orders"][0]["id"]
        assert [s["action"] for s in completed["steps"]] == ["import", "person", "team", "goal"]
        assert lab.board()["orders"][0]["write_paths"] == ["tests"]
        goal.update(revision=completed["revision"])
        goal["plan"]["write_paths"] = []
        lab.request("secretary", goal, code=409)
        assert len(lab.board()["orders"]) == 1 and not lab.board()["automatic"]
    print("Intake · step receipts, restart, scoped team, no path expansion or duplicate goal OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-staff-") as root:
        exercise(Lab(Path(root)))
    with tempfile.TemporaryDirectory(prefix="mpa-team-") as root:
        terminal(Lab(Path(root)))
    with tempfile.TemporaryDirectory(prefix="mpa-rejoin-") as root:
        intake_flow(Lab(Path(root)))
