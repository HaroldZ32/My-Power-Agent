"""Real host transports with local model fixtures for private continuation and read-only helpers."""
import argparse
from pathlib import Path
import tempfile

from run_tool_profiles import exercise, MODELS


def step(api, req, turns):
    n = len(turns)
    prior = str(turns[-1])
    ask = dict(action="reader", question="unique-helper-turn", request_id="reader-1",
               source=dict(action="file", path="README.md"))
    if n == 1:
        return "project_context", dict(action="continuation")
    if n == 2:
        assert "Inspect assigned source" in prior and "assistant_limit" not in prior
        return "project_context", dict(action="skills", query="test")
    if n == 3:
        assert "items" in prior
        return "project_context", dict(ask, source=dict(ask["source"], order_id="other-goal"))
    if n == 4:
        assert "candidate_not_in_run" in prior
        return "project_context", ask
    if n in (5, 6, 7):
        assert "isolated-helper-finding" in prior and "completed" in prior
        assert "source_ref" not in prior
        return "project_context", ask if n == 5 else dict(ask, request_id=f"reader-{n}")
    assert "isolated-helper-finding" in prior and "completed" in prior
    return dict(action="submit", evidence="checked private context and three read-only excerpts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    with tempfile.TemporaryDirectory(prefix="context-") as work:
        exercise(Path(work), parser.parse_args().kind, "project_context", step, expected_helpers=3)
