"""Real local management, an isolated Pi manager, and explicit user approval."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from roadmap_lab import Lab, nonce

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


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-staff-") as root:
        exercise(Lab(Path(root)))
