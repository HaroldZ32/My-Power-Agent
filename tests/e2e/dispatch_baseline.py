"""V04/V09/V10. Set MPA_E2E_BIN_DIR to a standalone M71 binary directory.

Use the same host and inputs as order_dispatch.py. The original writer
rejects a planning request, ignores a per-goal dispatch when auto was off,
then also starts an explicitly held order on a blanket project start.
"""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import time

from harness_profiles import BINS
from order_dispatch import AUTHOR, LEAD, PEER, dbrows, issue, sandbox, setup
from roadmap_lab import nonce


def previous():
    assert Path(os.environ["MPA_E2E_BIN_DIR"]).resolve() == BINS
    with ExitStack() as stack:
        lab = sandbox(stack)

        def reply(*_):
            return dict(action="submit", evidence="unexpectedly claimed")

        setup(lab, stack, dict(lead=LEAD, author=AUTHOR, peer=PEER), reply)
        lab.new_project("a", {"answer.py": "value = 0\n"})
        for agent, profile in [(LEAD, "lead"), (AUTHOR, "author"), (PEER, "peer")]:
            lab.write(action="join", agent=agent, harness="pi", profile_id=profile, revision=1)
        lab.write(action="leader", agent=LEAD)
        initial = lab.board()
        assert not initial["automatic"] and "stopped" not in initial
        planning = lab.request("projects/a/work", dict(action="create", outcome="Return 42",
                               dispatch_intent="execute", work_kind="change", planning=True,
                               expected_instance=initial["instance"], version=initial["version"],
                               request_id=nonce(), require_independent=True), code=400)
        assert planning["error"] == "invalid_scope", planning["error"]
        eligible = issue(lab, "a", "long work")
        held = issue(lab, "a", "later", dispatch_intent="hold")
        time.sleep(3)
        board = lab.board()
        assert [o["id"] for o in board["orders"]] == [eligible, held]
        assert all(o["state"] == "READY" and not o["hold"] for o in board["orders"])
        assert not dbrows(lab, "SELECT 1 FROM work_runs")
        assert not sum(api.posts for api in lab.apis.values())
        lab.write(action="automatic", on=True)
        lab.until(lab.board, lambda b: not b["active_runs"] and
                  all(o["state"] == "SUBMITTED" for o in b["orders"]), 90)
        assert dbrows(lab, "SELECT count(*) FROM work_runs WHERE ended_ms IS NOT NULL") == [(2,)]
        print(json.dumps(dict(planning=planning["error"], ready_without_start=2, claims_without_start=0,
                              claims_after_start=2, held_claims=1,
                              model_requests=sum(api.posts for api in lab.apis.values()))))


if __name__ == "__main__":
    previous()
