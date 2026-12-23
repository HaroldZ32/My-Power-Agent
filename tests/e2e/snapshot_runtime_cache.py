"""A3. Run Python's normal importer under real Pi and compare immutable roots."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from roadmap_lab import Lab


def exercise(lab, stack):
    lead = lab.account(stack, "lead", "8231", "pi")
    worker = lab.account(stack, "worker", "8232", "pi")
    stack.enter_context(lab.serve())
    lab.new_project("a", {"module.py": "VALUE = 21\n",
                          "check.py": "import module\nassert 2 * module.VALUE == 42\nprint('verified')\n"})
    for agent, profile in (("8231", "lead"), ("8232", "worker")):
        lab.profile(profile)
        lab.spawn(agent)
        lab.write(action="join", agent=agent, harness="pi", profile_id=profile, revision=1)
    lab.write(action="leader", agent="8231")

    def workflow(server, req, _result):
        if server.owner == "8231":
            if len(lab.board()["orders"]) > 1:
                return dict(action="wait", note="ready for inspection")
            # Ordinary test runs need a scoped execution workspace. Allow only
            # optional report files, then verify that both source trees stayed clean.
            first = dict(action="create", owner="8232", outcome="test", acceptance="verified")
            return dict(action="wait", note="test", actions=[
                dict(first, scope="import", write_paths=["reports/normal.txt"]),
                dict(first, scope="no bytecode", write_paths=["reports/no-bytecode.txt"])])
        active, = [o for o in lab.board()["orders"] if o["owner"] == "8232" and o.get("run")]
        tool = [m for m in req["messages"] if m["role"] == "tool"]
        if len(tool) == 1:
            command = "python3 check.py" if active["scope"] == "import" else "python3 -B check.py"
            return dict(tool="bash", args=dict(command=command))
        assert "verified" in str(tool[-1])
        return dict(action="submit", evidence="verified")

    lead.workflow = worker.workflow = workflow
    lab.write(action="create", outcome="test", scope="module", acceptance="verified",
              write_paths=["reports/normal.txt", "reports/no-bytecode.txt"])
    lab.write(action="automatic", on=True)
    board = lab.until(lab.board, lambda b: len(b["orders"]) == 3 and
                      all(o["state"] == "SUBMITTED" for o in b["orders"][1:]) and not b["active_runs"])
    runs = [lab.work(action="snapshot.run", run=o["delivery_run"]) for o in board["orders"][1:]]
    assert all(not r["seal"]["paths"] and not r.get("artifact") for r in runs)
    assert runs[0]["seal"]["root"] == runs[1]["seal"]["root"]
    print("Pi, python3 check.py and python3 -B check.py both verified, same source", runs[0]["seal"]["root"])


if __name__ == "__main__":
    with ExitStack() as stack:
        exercise(Lab(Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="a3-")))), stack)
