"""Resume one snapshot order across two consecutive offline handovers.

Uses real Pi, local test endpoints and the public single-writer transition.
Only one root may be active at a time. All logins are synthetic and rebound.
"""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from roadmap_lab import Lab


def handover(lab, target):
    def doctor(*args):
        return lab.cli("mpa", "doctor", *args, timeout=60)

    bundle = lab.home / ("bundle-" + target)
    destination = lab.home / target
    backup = doctor("--backup", bundle)
    digest = backup["sha256"]
    assert doctor("--verify-backup", bundle, "--digest", digest) == backup
    report = doctor("--restore", bundle, "--into", destination, "--digest", digest)
    assert report["phase"] == "isolated"
    receipt = doctor("--retire", bundle, "--digest", digest, "--to", report["recipient"])
    active = doctor("--activate", destination, "--from", bundle, "--digest", digest,
                    "--proof", receipt["proof"])
    assert active["phase"] == "active"
    assert doctor("--storage")["maintenance"]["phase"] == "retired"
    lab.roots(destination / "copy")
    assert not (lab.root / "state/model-sources").exists()


def exercise(lab, stack):
    lead = lab.account(stack, "lead", "8531", "pi")
    dev = lab.account(stack, "dev", "8532", "pi")
    seats = {"lead": lead, "dev": dev}
    attempts = []
    previous = []

    def respond(api, req, _me):
        assert all(str(root) not in str(req) for root in previous)
        assert str(lab.root / "data") in str(req)
        if api is lead:
            orders = lab.board()["orders"]
            if len(orders) == 1:
                return dict(action="wait", note="Delegated", actions=[
                    dict(action="create", owner=dev.owner, outcome="Append steps", scope="steps",
                         acceptance="Check cumulative steps", write_paths=["steps.txt"])])
            child = orders[1]
            if child["state"] == "WAITING":
                return dict(action="wait", note="Continue", actions=[
                    dict(action="answer", id=child["id"], note="Proceed with next step")])
            assert child["state"] == "SUBMITTED"
            return dict(action="submit", evidence="All three steps recorded", actions=[
                dict(action="accept", id=child["id"], note="Verified steps")])
        tools = [m for m in req["messages"] if m.get("role") == "tool"]
        if len(tools) == 1:
            step = len(attempts) + 1
            assert step <= 3
            if step > 1:
                assert f"step {step-1} stored" in str(req)
            command = (f'test "$(wc -l < steps.txt)" -eq {step-1} && '
                       f'echo {step} >> steps.txt && paste -sd, steps.txt')
            return dict(tool="bash", args=dict(command=command))
        step = len(attempts) + 1
        assert ",".join(str(i) for i in range(1, step+1)) in str(tools[-1])
        attempts.append(lab.root)
        if step == 3:
            return dict(action="submit", evidence="1,2,3 checked from restored data")
        lab.write(action="automatic", on=False)
        return dict(action="wait", note=f"Proceed after step {step}?",
                    checkpoint=f"step {step} stored", remaining="next step")

    lead.workflow = dev.workflow = respond
    saved = None
    instance = None
    outputs = []
    for i, name in enumerate(["original", "first", "second"]):
        if i:
            previous.append(lab.root)
            handover(lab, name)
        with lab.serve() as daemon:
            if i == 0:
                lab.new_project("a", {"steps.txt": ""})
                for key, api in seats.items():
                    lab.profile(key)
                    lab.spawn(api.owner)
                    lab.write(action="join", agent=api.owner, harness="pi", profile_id=key, revision=1)
                lab.write(action="leader", agent=lead.owner)
                lab.write(action="create", scope="steps", outcome="Record three steps",
                          acceptance="Read 1,2,3", write_paths=["steps.txt"])
                instance = lab.board()["instance"]
            else:
                b = lab.board()
                assert b["instance"] == instance and not b["automatic"]
                assert b["runtime_errors"] == {a.owner: "model_source_unavailable" for a in seats.values()}
                assert [o["id"] for o in b["orders"]] == saved
                child = b["orders"][1]
                assert child["snapshot_id"] == outputs[-1] and child["owner"] == dev.owner
                assert child["questions"][-1]["question"] == f"Proceed after step {i}?"
                for key in seats:
                    old = lab.refs[key]
                    lab.refs[key] = lab.import_login(key)
                    assert old["source_id"] != lab.refs[key]["source_id"]
                    lab.profile(key, revision=i)
                lab.batch([dict(agent=a.owner, profile_id=k, revision=i+1)
                           for k, a in seats.items()])
            lab.write(action="automatic", on=True)
            b = lab.until(lab.board, lambda b: not b["active_runs"] and
                          (not b["automatic"] or b["orders"][0]["state"] == "SUBMITTED"
                           or any(o["state"] == "FAILED" for o in b["orders"])), timeout=60)
            assert len(attempts) == i+1, [(o["state"], o.get("note")) for o in b["orders"]]
            parent, child = b["orders"]
            assert child["state"] == ("ACCEPTED" if i == 2 else "WAITING"), child["state"]
            assert child["snapshot_id"] not in outputs
            outputs.append(child["snapshot_id"])
            saved = [parent["id"], child["id"]]
            if i < 2:
                pause = lab.cli("mpa", "doctor", "--pause")["maintenance"]
                assert daemon.wait(timeout=20) == 0 and pause["phase"] == "paused"
            else:
                assert child["result"] == "1,2,3 checked from restored data"
                assert len(child["questions"]) == 2 and all(q["answer"] for q in child["questions"])
                assert parent["state"] == "SUBMITTED" and len(set(attempts)) == 3
    print("One project and order, two successive handovers, two working checkpoints, one candidate.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-node-") as home, ExitStack() as stack:
        lab = Lab(Path(home))
        lab.roots(lab.home / "original")
        exercise(lab, stack)
