"""Retired interpretation requests cannot wake a host or acquire consent."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce


def check(lab, stack):
    host = lab.account(stack, "local", "unused", "pi")
    with lab.serve():
        lab.new_project("a")
        lab.profile("local")
        lab.service("secretary", "local")
        status = lab.api("secretary", action="status")
        host.owner = status["agent_id"]
        assert "secretary.interpret.v1" not in status["capabilities"]
        before = lab.board()
        scope = dict(action="draft", project="a", expected_instance=before["instance"])
        old = dict(**scope, text=nonce(), permit="utterance_only", step="interpret",
                   expected_policy_version=status["version"], request_id=nonce())
        lab.request("secretary", old, token=lab.pair("viewer"), code=401)
        error = lab.request("secretary", old, code=400)
        assert "use_project_assistant_v2" in str(error)
        recover = dict(scope, step="recover_interpretation", request_id=old["request_id"])
        missing = lab.api("secretary", **recover)
        assert missing["status"] == "unreserved" and missing["instance"] == before["instance"]
        interrupt = dict(scope, step="interrupt", request_id=nonce())
        cancelled = lab.api("secretary", **interrupt)
        assert cancelled["status"] == "interrupted"
        assert host.calls == 0

    with lab.serve():
        assert lab.api("secretary", **recover) == missing
        assert lab.api("secretary", **interrupt) == cancelled
        lab.request("secretary", old, code=400)
        assert lab.board()["seats"] == before["seats"] and lab.board()["orders"] == before["orders"]
        assert host.calls == 0
    print("Retired interpretation, no model calls, cancellation and recovery verified")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Requires Python assertions")
    with ExitStack() as active:
        tmp = active.enter_context(tempfile.TemporaryDirectory(prefix="interpretation-"))
        check(Lab(Path(tmp)), active)
