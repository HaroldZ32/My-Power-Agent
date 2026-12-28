"""V07. A real member Pi host completes 25 distinct calls and nine decisions.
The retired settings endpoint never changes access. All providers are loopback.
"""
import argparse
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile

from personal_tools import setup, turns
from roadmap_lab import Lab, nonce

MEMBER = "8791"
PROJECT = "alpha"


def model(api, messages, _names):
    # Request a specific project read, then use only that same approved view.
    # Every subsequent query has a different verifiable answer.
    if api.calls_made:
        previous = api.calls_made[-1]
        if previous.startswith("DAY-"):
            result = next((m["content"] for m in reversed(messages) if m["role"]=="tool"), messages[-1]["content"])
            assert previous in str(result) and "verified" in str(result), previous
    if len(api.calls_made) < 17:
        title = f"DAY-{len(api.calls_made) + 1:02}"
        api.calls_made.append(title)
        return "chat_lookup", dict(view="progress", project=PROJECT, order_id=api.orders[title])
    if len(api.calls_made) < 25:
        question = f"Which shift on day {len(api.calls_made) - 16}?"
        api.calls_made.append(question)
        return "chat_question", dict(question=question, choices=["Morning", "Evening"])
    return "SCHEDULE-VERIFIED"


def exercise(lab):
    with ExitStack() as stack:
        api = setup(lab, stack, model)
        api.calls_made = []
        lab.spawn(MEMBER)
        lab.new_project(PROJECT)
        lab.write(PROJECT, action="join", agent=MEMBER, harness="pi")
        lab.write(PROJECT, action="leader", agent=MEMBER)
        api.orders = {}
        for day in range(1, 18):
            api.orders[f"DAY-{day:02}"] = lab.write(PROJECT, action="create", outcome=f"DAY-{day:02}", draft=True,
                      scope="Duty rota", acceptance="Shift confirmed")["id"]
        board = lab.board(PROJECT)
        lab.api("secretary", action="personal.bind", scope="default",
                binding=dict(profile_id="desk", revision=1), version=0, request_id=nonce())
        to = lab.api("contacts", id=MEMBER)["contacts"][0]["address"]

        def page():
            return lab.api("secretary", action="personal.list", to=to)

        key = nonce()
        request = dict(action="personal.send", request_id=key, to=to,
                       fingerprint=page()["model"]["fingerprint"],
                       text="Check all 17 duty days and ask me about each of the first eight shifts.")
        lab.api("secretary", **request)
        assert lab.api("secretary", **request)["replay"]
        ids = set()
        for revision in range(1, 10):
            status = lab.until(page, lambda v: v["pending"] or v["items"][-1]["status"] in
                               ("done", "interrupted"), timeout=60)
            if not status["pending"]:
                errors = [code for code in ("chat_tool_limit", "chat_decision_limit")
                          if any(code in p for p in api.prompts)]
                raise AssertionError((revision, status["items"][-1].get("reason"), errors, api.posts))
            pending, = status["pending"]
            assert pending["requester"]["id"] == MEMBER and pending["revision"] == revision
            assert pending["id"] not in ids
            ids.add(pending["id"])
            if revision == 1:
                assert pending["kind"] == "permission" and pending["resource"]["project"] == PROJECT, (pending["kind"], pending.get("resource"), len(api.calls_made))
                assert pending["resource"]["view"] == "progress"
                choice = dict(decision="session")
            else:
                assert pending["kind"] == "question"
                choice = dict(decision="answer", choices=[1])
            decision = dict(action="personal.decide", id=pending["id"], revision=revision, **choice)
            lab.api("secretary", **decision)
            assert lab.api("secretary", **decision)["replay"]
        status = lab.until(page, lambda v: v["items"][-1]["status"] in ("done", "interrupted"), timeout=60)
        turn, = status["items"]
        assert turn.get("answer") == "SCHEDULE-VERIFIED", turn.get("reason")
        assert turn["starts"] == 10 and len(set(api.calls_made)) == 25
        assert not status["pending"] and not turns(lab)["items"] and board == lab.board(PROJECT)
        path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(path, uri=True)) as db:
            calls = db.execute("SELECT tool,count(DISTINCT args) FROM chat_calls WHERE turn=? GROUP BY tool",
                               [key]).fetchall()
            assert dict(calls) == dict(chat_lookup=17, chat_question=8), calls
            assert db.execute("SELECT count(*) FROM chat_requests WHERE turn=?", [key]).fetchone() == (9,)
        assert "budget" not in status
        old = dict(action="personal.budget", request_id=nonce(), to=to, expected={}, turns=0)
        retired = lab.request("secretary", old, code=400)
        assert "upgrade_client_chat_budget_retired" in str(retired)
        assert "personal.budget.v1" not in lab.api("secretary", action="status")["capabilities"]
        assert lab.api("secretary", **request)["replay"]
        assert page()["items"][-1]["starts"] == 10
        print("V07 member: 17 distinct verified reads, 8 questions, 9 decisions, 10 starts, no duplicate")
        print("AUTONOMY " + json.dumps(dict(user_actions=10, model_requests=api.posts,
                                            approvals=0, roots=0, runs=0, dispatches=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V07"], default="V07")
    parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-chat-calls-") as home:
        exercise(Lab(Path(home), review_reads=True))
