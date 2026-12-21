"""Bind price, staffing and meeting reviews to the exact relevant revisions."""
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce


def exercise(lab):
    lab.env["MPA_HOST_MODE"] = "off"
    with lab.serve():
        lab.new_project("a")
        for agent in ("8121", "8122"):
            lab.spawn(agent)
        query = dict(action="staffing", project="a", expected_instance=lab.board()["instance"])

        def choice(name, effort, revision=None):
            fields = dict(revision=revision) if revision else {}
            return lab.api("models", action="edit" if revision else "create", profile_id=name,
                           name=name, model="fixture/bench", harness="pi", effort=effort,
                           version=lab.api("models", action="list")["version"], request_id=nonce(), **fields)

        def budget(revision):
            return dict(currency="CNY", max_per_call_micros=100, quotes=[
                dict(profile_id="focused", revision=revision, micros_per_call=85)])

        def recommend(rev):
            return lab.api("secretary", step="recommend",
                           plan=dict(kind="recommend", members=1, harness="pi", budget=budget(rev)), **query)

        def review(rev):
            plan = recommend(rev)["suggestion"]
            assert all(p["revision"] == rev for p in plan["add"])
            before = lab.api("secretary", **query, step="preview", plan=plan)
            return dict(query, step="apply", plan=plan, request_id=nonce(), review_id=before["review_id"])

        choice("focused", "low")
        low = review(1)
        choice("focused", "high", 1)
        assert recommend(1)["status"] == "waiting"
        rejected = lab.request("secretary", low, code=409)
        assert rejected["error"] == "stale_staffing_review"
        assert not lab.board()["seats"]
        high = review(2)
        choice("unrelated", "medium")
        posted = lab.api("secretary", **high)
        assert lab.api("secretary", **high) == posted
        assert all(s["effort"] == "high" for s in lab.board()["seats"].values())
        assert not lab.board()["orders"] and not lab.board()["automatic"]
        goal = lab.write(action="create", scope="focus", outcome="Assess", acceptance="Discuss", hold=True)
        spec = dict(goal=goal["id"], topic="Priority", question="Level?", impact="Cost",
                    options=["low", "high"])
        draft = lab.work(action="meeting.preview", expected_instance=query["expected_instance"], **spec)
        choice("focused", "low", 2)
        rejected = lab.request("projects/a/work", dict(action="meeting.open", request_id=nonce(),
                               expected_instance=query["expected_instance"], version=lab.board()["version"],
                               preview=draft["preview"], **spec), code=409)
        assert rejected["error"] == "stale_meeting_preview"
        fresh = lab.work(action="meeting.preview", expected_instance=query["expected_instance"], **spec)
        assert all(p["runtime"]["effort"] == "high" and p["catalog_revision"] == 3 for p in fresh["participants"])
        assert all(s["revision"] == 2 for s in lab.board()["seats"].values())
    print("Scoped staffing, quote and meeting reviews expire. Existing bindings and replay remain stable.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="effort-review-") as home:
        exercise(Lab(Path(home)))
