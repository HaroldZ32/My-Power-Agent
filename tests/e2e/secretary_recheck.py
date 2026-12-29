"""Recheck real draft decisions after another project changes a person's load."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from roadmap_lab import Lab, Local, nonce
from terminal_lab import Terminal


def lose_response(lab, request):
    # Discard the body after the server has committed. The next process has
    # only the request it submitted, with no saved review result or receipt.
    conn = Local(str(lab.root / "state" / "admin.sock"))
    try:
        conn.request("POST", "/api/v1/secretary", json.dumps(request),
                     {"Content-Type": "application/json"})
        with conn.getresponse() as reply:
            assert reply.status == 200, reply.status
    finally:
        conn.close()


def exercise(lab, stack):
    for login in ("alpha", "beta"):
        lab.account(stack, login, "unused", "pi")
    with lab.serve():
        lab.new_project("a")
        for login in ("alpha", "beta"):
            lab.profile(login)
        lab.spawn("8621")
        lab.write(action="join", agent="8621", harness="pi", profile_id="alpha", revision=1)
        lab.write(action="leader", agent="8621")
        before = lab.board()
        scope = dict(action="draft", project="a", expected_instance=before["instance"])

        def current():
            return lab.api("secretary", step="current", **scope)

        def edit(text, prior=None):
            version = {} if prior is None else dict(draft_id=prior["draft_id"], revision=prior["revision"])
            return lab.api("secretary", step="edit", request_id=nonce(), text=text, **version, **scope)

        def authorize(d):
            return dict(**scope, step="apply", draft_id=d["draft_id"], revision=d["revision"],
                        review_id=d["review_id"], request_id=nonce())

        def recover(request):
            receipt = lab.api("secretary", **scope, step="receipt", request_id=request["request_id"])
            assert receipt == lab.request("secretary", request) == current()
            return receipt

        new = edit("我想新建一个工程成员，叫 June，用 Pi，模型选 fixture/bench，来源 alpha")
        assert new["preview"]["kind"] == "person"
        assert new["runtime"]["source_ref"] == lab.refs["alpha"]
        person = new["preview"]["agent"]
        credential = lab.root / "state" / "credentials" / f"agent-{person}.json"
        assert not credential.exists()
        create = authorize(new)
        lose_response(lab, create)
        inode = credential.stat().st_ino
        assert lab.board()["seats"] == before["seats"]

    with lab.serve():
        created = recover(create)
        assert created["status"] == "created" and len(created["steps"]) == 1
        assert credential.stat().st_ino == inode
        old = edit("继续", created)
        assert old["preview"]["added"] == [person]
        changed = edit("来源 beta", old)
        assert changed["preview"]["added"] == [person]
        assert changed["runtime"]["source_ref"] == lab.refs["beta"]
        lab.request("secretary", authorize(old), code=409)
        lab.new_project("b")
        lab.write("b", action="join", agent=person, harness="pi", profile_id="alpha", revision=1)
        lab.write("b", action="leader", agent=person)
        lab.write("b", action="create", outcome="Confidential order in b",
                  acceptance="Private approval", scope="unrelated-scope")
        other = lab.board("b")
        assert len(other["orders"]) == 1
        lab.request("secretary", authorize(changed), code=409)
        assert lab.board()["seats"] == before["seats"]
        assert current() == changed

        # From All projects the first Enter chooses a destination. It must
        # not create any business operation or clear the pre-existing draft.
        with Terminal(lab).open("en", 104, 36) as tty:
            tty.desk()
            tty.wait("All projects")
            tty.paste("refresh")
            tty.keys("Enter")
            tty.wait("Choose action")
            tty.keys("Enter")
            # The chooser still shows the draft underneath it. Wait for the
            # project switch to finish before submitting in the new scope.
            tty.wait("refresh", also=(" a  · ",),
                     absent=("Choose action", "All projects", "Working…"))
            assert current() == changed
            tty.keys("Enter")
            fresh = lab.until(current, lambda d: d["revision"] > changed["revision"], timeout=15)
            assert fresh["status"] == "review", fresh.get("reason")
            assert dict(field="queued", agent=person, old=0, new=1) in fresh["changes"]
            assert "Confidential order" not in json.dumps(fresh)
            tty.wait("Ctrl+Y")
            tty.keys("C-y")
            view = tty.wait("Changed since last review")
            assert "Queued" in view and "0 → 1" in view and "Confidential order" not in view
            tty.keys("Escape")
        assert fresh["preview"]["added"] == [person]
        join = authorize(fresh)
        lose_response(lab, join)
    with lab.serve():
        receipt = recover(join)
        assert receipt["status"] == "done"
        assert [s["kind"] for s in receipt["steps"]] == ["person", "team"]
        assert credential.stat().st_ino == inode and credential.stat().st_mode & 0o777 == 0o600
        final = lab.board()
        assert final["leader"] == "8621" and final["seats"]["8621"] == before["seats"]["8621"]
        assert final["seats"][person]["source_ref"] == lab.refs["beta"]
        assert len(final["seats"]) == 2 and not final["orders"] and not final["automatic"]
        assert lab.board("b") == other and other["seats"][person]["source_ref"] == lab.refs["alpha"]
        assert all(api.calls == 0 for api in lab.apis.values())
        print("A2/A4 · two lost replies, scoped refresh, one identity, two logins, two restarts, no inference")


if __name__ == "__main__":
    with ExitStack() as stack:
        tmp = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-recheck-"))
        exercise(Lab(Path(tmp)), stack)
