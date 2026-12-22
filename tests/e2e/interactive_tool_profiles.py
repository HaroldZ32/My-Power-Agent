"""Run the interactive protocol on each host, including corrected and duplicate calls."""
import argparse
from pathlib import Path
import re
import tempfile

from run_tool_profiles import exercise, MODELS


def step(api, req, turns):
    n = len(turns)
    prior = str(turns[-1]).replace("\\", "")
    result = dict(action="submit", evidence="interactive-only")
    if n == 1:
        # Inspect the actual model request. A mandatory JSON final answer
        # contradicts the instruction to stop after receiving a ticket.
        prompt = str(req)
        assert "Return ONE JSON object" not in prompt
        assert "give only the ticket and stop" in prompt
        assert "legacy alternative" in prompt
        return "project_work", dict(action="read")
    if n == 2:
        assert "assigned_order" in prior
        return "project_work", dict(action="receipt", ticket="foreign")
    if n == 3:
        assert "work_receipt_not_found" in prior
        return "project_work", dict(action="progress", request_id="step", text="checked input")
    if n == 4:
        assert "recorded" in prior
        return "project_work", dict(action="preview", result=dict(action="submit"))
    if n == 5:
        assert "error" in prior
        return "project_work", dict(action="preview", result=result)
    if n == 6:
        assert "preflight" in prior
        api.review_id = re.findall(r"""review_id["']\s*:\s*["']([a-f0-9]+)""", prior)[0]
        return "project_work", dict(action="confirm", request_id="finish", result=result,
                                    review_id=api.review_id)
    if n == 7:
        assert "accepted" in prior and "ticket" in prior
        return "project_work", dict(action="progress", request_id="late", text="locked")
    assert "run_submission_locked" in prior
    api.sealed = True
    return dict(action="wait", note="the legacy result must never be applied")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    with tempfile.TemporaryDirectory(prefix="interactive-") as work:
        exercise(Path(work), parser.parse_args().kind, "project_work", step)
