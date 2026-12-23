"""V5. A real on-demand member pauses its order. Only the leader answers."""
import argparse
import contextlib
from pathlib import Path
import re
import tempfile

from scope_tool_profiles import seats, Lab, MODELS


def question(api, req, turns):
    orders = api.lab.board()["orders"]
    n = len(turns)
    prior = str(turns[-1]).replace("\\", "")
    if api.owner == "8162":
        if len(orders) == 1:
            act = dict(action="create", owner="8163", scope="format", outcome="check export", acceptance="report")
        elif orders[1]["state"] == "WAITING":
            child = orders[1]
            q = child["questions"][-1]
            assert child["question_id"] == q["id"] and q["options"]["choices"] == ["CSV", "JSON"]
            assert "CSV" in str(req)
            act = dict(action="answer", id=child["id"], question_id=q["id"], choices=[2])
        else:
            assert orders[1]["state"] == "SUBMITTED"
            return dict(action="submit", evidence="reviewed", actions=[
                dict(action="accept", id=orders[1]["id"], note="format checked")])
        return dict(action="wait", note="checking export", actions=[act])
    child = orders[1]
    if child.get("questions"):
        assert child["id"] == api.original
        assert child["questions"][-1]["answered_by"] == "8162"
        assert child["questions"][-1]["answer"] == "JSON"
        assert not child.get("write_paths")
        return dict(action="submit", evidence="read back JSON")
    api.original = child["id"]
    payload = dict(question="Which export format?", choices=["CSV", "JSON"], recommended=1)
    if n == 1:
        return "project_question", dict(action="preview", question="Malformed", choices=["A", "A"])
    if n == 2:
        assert "invalid_question_choices" in prior
        return "project_question", dict(action="preview", **payload)
    if n == 3:
        assert "preflight" in prior
        api.review_id = re.findall(r"""review_id["']\s*:\s*["']([a-f0-9]+)""", prior)[0]
        return "project_question", dict(action="confirm", request_id="altered", review_id=api.review_id,
                                        **dict(payload, choices=["XML", "JSON"]))
    if n == 4:
        assert "work_preview_changed" in prior
        return "project_question", dict(action="confirm", request_id="question", review_id=api.review_id,
                                        **payload)
    assert "accepted" in prior and "ticket" in prior
    api.sealed = True
    return dict(action="submit", evidence="must not bypass the waiting state")


def exercise(lab, kind):
    with contextlib.ExitStack() as stack:
        seats(lab, stack, kind, False)
        for api in lab.apis.values():
            api.script, api.required = question, "project_question"
        lab.write(action="create", scope="format", outcome="check export", acceptance="report")
        lab.write(action="automatic", on=True)
        result = lab.until(lab.board, lambda b: any(api.error for api in lab.apis.values()) or
                           any(o["state"] in ("ACCEPTED", "FAILED") for o in b["orders"]))
        for api in lab.apis.values():
            assert not api.error, api.error
        orders = result["orders"]
        assert len(orders) == 2 and orders[1]["state"] == "ACCEPTED", [(o["state"], o["note"]) for o in orders]
        assert lab.apis["dev"].sealed and len(orders[1]["questions"]) == 1
        assert not lab.api("director", project="a", action="inbox")["questions"]
        print(kind, "V5 whoami, malformed and changed questions rejected, one leader answer, same order",
              sum(api.posts for api in lab.apis.values()), "loopback calls")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    with tempfile.TemporaryDirectory(prefix="question-") as work:
        exercise(Lab(Path(work)), parser.parse_args().kind)
