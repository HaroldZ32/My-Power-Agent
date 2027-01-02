"""One live Pi run, local protocol replies, no external model or user conversation."""
from contextlib import ExitStack
from pathlib import Path
import subprocess
import tempfile
import time

from roadmap_lab import Lab, nonce
from run_tool_profiles import RunTools
from work_checkpoint import receipt
from work_native_test import data


def exercise(case):
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="leader-result-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        api = lab.account(stack, "lead", str(1000 + int(nonce()[:10], 16)), "pi")
        api.required, api.post_limit = "project_work", 8
        api.RequestHandlerClass = RunTools
        invalid = dict(action="wait", note=nonce(),
                       plan=dict(scope=nonce(), acceptance=nonce(), verification=nonce(), write_paths=[]),
                       integrate=dict(orders=[nonce()], verifier=nonce(), checks=nonce()))
        rejection = "unexpected_technical_plan"
        if case == "integration":
            # Child review validates the order list before the rest of the
            # integration request. Supply a scalar where it requires an array.
            invalid = dict(action="wait", note=nonce(), integrate=dict(orders=nonce()))
            rejection = "invalid_integration_selection"
        if case in ("misplaced", "misplaced_repeated", "misplaced_confirmed"):
            invalid = dict(action="wait", note=nonce(), review_refs={},
                           integration=dict(orders=[nonce()], resolver=nonce(), verifier=nonce(), checks=nonce()))
            rejection = "misplaced_integration_field"
        confirmed = case in ("confirmed", "misplaced_confirmed")
        repeated = case in ("repeated", "misplaced_repeated")
        result = dict(action="submit", evidence=nonce())
        scope = nonce()

        def steps(api, req, turns):
            answer = receipt(turns[-1])
            if len(turns) == 1:
                assert answer["agent_id"] == api.owner
                if case == "question":
                    return dict(action="wait", note=invalid["note"], options=[])
                if confirmed:
                    return "project_work", dict(action="preview", result=result)
                if api.posts == 2:
                    return invalid
                assert api.posts == 3
                last = req["messages"][-1]
                assert last["role"] == "user"
                feedback = receipt(last["content"])
                assert feedback["event"] == "project_work"
                assert feedback["status"] == "rejected" and feedback["error"] == rejection
                if repeated:
                    return invalid
                return "project_work", dict(action="read")
            if len(turns) == 2 and not confirmed:
                root, = answer["orders"]
                assert answer["assigned_order"] == root["id"]
                assert root["state"] == "RUNNING" and root["scope"] == scope
                return "project_work", dict(action="preview", result=result)
            if answer["status"] == "preflight":
                return "project_work", dict(action="confirm", request_id=nonce(), result=result,
                                            review_id=answer["review_id"])
            assert answer["status"] == "accepted"
            return invalid  # Cannot override a confirmed receipt.

        api.script = steps
        stack.enter_context(lab.serve())
        lab.new_project("a", {nonce(): nonce()})
        lab.spawn(api.owner)
        lab.profile("lead")
        lab.write(action="join", agent=api.owner, harness="pi", profile_id="lead", revision=1)
        lab.write(action="leader", agent=api.owner)
        lab.write(action="create", scope=scope, outcome=nonce(), acceptance=nonce(),
                  dispatch_intent="execute", work_kind="read_only")
        board = lab.until(lab.board, lambda b: api.error or (not b["active_runs"] and
                          b["orders"][0]["state"] in ("SUBMITTED", "WAITING", "FAILED", "CANCELLED")),
                          timeout=30)
        assert not api.error, api.error
        order, = board["orders"]
        assert order["scope"] == scope
        row, = data(lab, """SELECT run,state,ended_ms,
            (SELECT count(*) FROM work_runs) AS runs,
            (SELECT count(*) FROM work_interactions WHERE kind='confirm') AS confirms,
            (SELECT count(*) FROM order_events WHERE kind='root_question') AS questions,
            (SELECT count(*) FROM work_retry_attempts WHERE predecessor IS NOT NULL) AS retries
            FROM order_attempts""")
        assert row["ended_ms"] and row["runs"] == 1 and row["retries"] == 0
        assert row["questions"] == int(case == "question")
        if case == "question":
            assert api.posts == 2 and row["confirms"] == 0
            assert order["state"] == "WAITING" and order["question_id"] and order["note"] == invalid["note"]
        elif repeated:
            assert api.posts == 3 and row["confirms"] == 0
            assert order["state"] == "FAILED" and order["note"] == rejection
        else:
            assert order["state"] == "SUBMITTED", (case, api.posts, order["note"])
            assert order["result"] == result["evidence"]
            assert row["confirms"] == 1 and row["state"] == "completed"
            assert api.posts == (4 if confirmed else 6)
        version = subprocess.check_output([lab.env["MPA_PI_BIN"], "--version"], env=lab.env,
                                          cwd=folder, text=True, timeout=15).strip()
        print(case, version, order["state"], api.posts, round(time.monotonic() - start, 3), flush=True)


if __name__ == "__main__":
    for scenario in ("plan", "repeated", "confirmed", "integration", "misplaced",
                     "misplaced_repeated", "misplaced_confirmed", "question"):
        exercise(scenario)
