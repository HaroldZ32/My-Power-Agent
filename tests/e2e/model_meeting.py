"""D1. Exercise three authority paths, two projects and isolated local models."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
import tempfile
import threading

from roadmap_lab import Lab, nonce

LEAD, DEV, QA, OPS, MGR = ("8611", "8612", "8613", "8614", "8615")
CASES = ("unappointed", "technical", "reserved")
CHECKS = "count by account across devices, concurrent attempts, fourth and fifth failures, exact unlock"
PRIVATE = "raw-opinion-only-86"


# Tiny fixture for the disposable snapshot. The harness actually writes
# this module, then a different seat runs the tests on the assembled input.
MODULE = """from threading import Lock

revision = '{revision}'
failures = {{}}
guard = Lock()


def attempt(account, device, now, success=False):
    with guard:
        count, until = failures.get(account, (0, None))
        if until is not None:
            if now < until:
                return 'locked'
            count = 0
        if success:
            failures.pop(account, None)
            return 'ok'
        count += 1
        failures[account] = (count, now + 600 if count == 5 else None)
        return 'locked' if count == 5 else 'retry'
"""
CHECK = """from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
from login import attempt, revision

for n in range(4):
    assert attempt('a', n % 2, 0) == 'retry'
assert attempt('a', 4, 0) == 'locked'
assert attempt('b', 4, 0, True) == 'ok'
assert attempt('a', 5, 599, True) == 'locked'
assert attempt('a', 5, 600, True) == 'ok'
assert attempt('a', 1, 601) == 'retry'
assert attempt('a', 1, 602, True) == 'ok'

barrier = Barrier(8, timeout=5)
def enter(device):
    barrier.wait()
    return attempt('a', device, 603)

with ThreadPoolExecutor(8) as pool:
    replies = list(pool.map(enter, range(8)))
assert replies.count('retry') == replies.count('locked') == 4
assert attempt('a', 1, 1202, True) == 'locked'
assert attempt('a', 1, 1203, True) == 'ok'
print('login contract passed', revision)
"""


def implement(api, request, current, m, board, checked):
    goal = m["goal"]
    revision = m["targets"][goal]["revision"]
    signature = f"Verified {revision} · {CHECKS} at 600 seconds"
    prompt = contents(request)
    assert revision in prompt and CHECKS in prompt
    if api.owner == LEAD:
        assert current["id"] == goal and current["decisions"][0]["requirement_revision"] == revision
        assert "Atomic per-account lock for 10 minutes" in prompt
        children = [o for o in board["orders"] if o.get("parent") == goal]
        if not children:
            task = dict(action="create", owner=QA, scope="login module", write_paths=["login.py"],
                        outcome="Apply 10 minute policy " + revision, acceptance=CHECKS)
            return dict(action="wait", note="Implement confirmed policy", actions=[task])
        approvals = [dict(action="accept", id=o["id"], note="Confirmed " + revision)
                     for o in children if o["state"] == "SUBMITTED"]
        if not current.get("integration"):
            assert len(approvals) == 1 and revision in children[0]["result"]
            return dict(action="wait", note="Test assembled source", actions=approvals,
                        integrate=dict(orders=[children[0]["id"]], verifier=OPS, checks=signature))
        group = current["integration"]
        assert group["state"] == "ready"
        check = order(board, group["check_id"])
        assert check["integration_check"]["passed"] and check["result"] == signature
        assert checked == [("implemented", revision), ("tested", revision)]
        checked.append(("reviewed", revision))
        return dict(action="submit", actions=approvals, integration_id=group["id"], evidence=signature)
    tools = [m["content"] for m in request["messages"] if m.get("role") == "tool"]
    if api.owner == QA:
        assert current["write_paths"] == ["login.py"]
        if len(tools) == 1:
            return dict(tool="write", args=dict(path="login.py", content=MODULE.format(revision=revision)))
        assert "login.py" in str(tools[-1])
        checked.append(("implemented", revision))
        return dict(action="submit", evidence="Implemented 10 minute policy " + revision)
    assert api.owner == OPS and current["integration_check"]
    if len(tools) == 1:
        return dict(tool="bash", args=dict(command="python3 -B verify_login.py"))
    assert "login contract passed " + revision in str(tools[-1]), "verification did not run"
    checked.append(("tested", revision))
    return dict(action="submit", passed=True, evidence=signature)


class Probes(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        key = self.path.split("/")[1]
        self.server.calls.append((self.path, None, self.headers.get("Authorization")))
        self.answer(404 if key == "rerank" else 200, {"data": [{"id": "test-" + key}]})

    def do_POST(self):
        key = self.path.split("/")[1]
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, data, self.headers.get("Authorization")))
        self.answer(200, {"llm": {"choices": [{"message": {"content": "OK"}}]},
                          "embedding": {"data": [{"embedding": [.5, .25]}]},
                          "rerank": {"results": [{"index": i, "relevance_score": 1 - i}
                                                 for i in range(2)]}}[key])

    def answer(self, status, data):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(data).encode())


def check_probes(lab):
    with ThreadingHTTPServer(("127.0.0.1", 0), Probes) as server:
        server.calls = []
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            for target in ("llm", "embedding", "rerank"):
                key = "fixture-only-" + target
                cfg = dict(model="", enabled=False, api_key=key,
                           base_url=f"http://127.0.0.1:{server.server_port}/{target}")
                if target == "rerank":
                    # Keep the gateway prefix distinct from the operation suffix.
                    cfg["base_url"] += "/v1/rerank"
                data = dict(target=target, draft={target: cfg})
                listing = lab.request("config/models", data)
                assert listing["ok"] == (target != "rerank") and key not in str(listing)
                if target == "rerank":
                    assert not listing["models"]
                    cfg["model"] = "test-rerank"
                else:
                    cfg["model"] = listing["models"][0]["id"]
                test = lab.request("config/test", data)
                assert test["ok"] and test["results"][0]["ok"] and key not in str(test)
        finally:
            server.shutdown()
            worker.join()
        calls = server.calls
        assert [x[0] for x in calls] == ["/llm/models", "/llm/chat/completions",
                                         "/embedding/models", "/embedding/embeddings",
                                         "/rerank/v1/models", "/rerank/v1/rerank"]
        for path, data, auth in calls:
            name = path.split("/")[1]
            assert auth == "Bearer fixture-only-" + name
            if data:
                assert data["model"] == "test-" + name
                assert all(v not in str(data) for v in (PRIVATE, LEAD, "login", "fixture-only"))
        assert calls[1][1]["messages"][-1]["content"] == "Ping"
        assert calls[3][1]["input"] == ["MemOS connectivity test"]
        assert calls[5][1]["query"] == "fruit" and calls[5][1]["documents"] == ["apple", "train"]
        print("M27 · 3 lists (rerank 404), 3 single probes, 3 credentials and fixed samples OK", flush=True)


def change(agent, profile_id):
    return dict(agent=agent, profile_id=profile_id, revision=1)


def setup(lab, case):
    for name in ("a", "b"):
        lab.new_project(name, {"verify_login.py": CHECK} if name == "a" else None)
    for agent in (LEAD, DEV, QA, OPS, MGR):
        lab.spawn(agent)
    for key in lab.apis:
        lab.profile(key)
    for agent in (LEAD, DEV, QA, OPS):
        lab.write(action="join", agent=agent, harness="pi")
    lab.write(action="leader", agent=LEAD)
    lab.write("b", action="join", harness="pi", **change(DEV, "other"))
    lab.write("b", action="leader", agent=DEV)
    before = lab.board("b")
    plan, _, _ = lab.batch([change(LEAD, "review"), change(DEV, "daily"),
                             change(QA, "testing"), change(OPS, "support")])
    assert all(p["old"]["harness"] == "pi" and not p["after_run"] for p in plan["effects"])
    assert lab.board("b") == before
    lab.apis["minutes"].owner = lab.api("secretary", action="status")["agent_id"]
    lab.service("secretary", "minutes")
    lab.service("manager", "manager")
    if case != "unappointed":
        lab.api("director", action="appoint", agent=MGR, projects=["a"], level=1, epoch=0,
                expires_ms=4102444800000)
    check_probes(lab)
    technical = case == "technical"
    # Keep the user hold distinct from the meeting hold. The unrelated
    # manual order must still be locked when this meeting closes.
    goal = lab.write(action="create", scope="login", hold=True, dispatch_intent="hold", write_paths=["login.py"],
                     outcome="Limit attempts after five failures",
                     acceptance=CHECKS + (" at 10 minutes" if technical else " at chosen duration"),
                     input_baseline="policy-v1")
    manual = lab.write(action="create", scope="manual", hold=True, dispatch_intent="hold",
                       outcome="Keep this paused", acceptance="No implicit release")
    instance = lab.board()["instance"]
    spec = dict(goal=goal["id"], topic="Login after five failures", impact="Unlock time test",
                kind="technical" if technical else "reserved", include_manager=case != "unappointed",
                question="How to count atomically?" if technical else "How long is the lock?",
                options=["Atomic counter", "Row lock"] if technical else ["10 minutes", "30 minutes"])
    preview = lab.work(action="meeting.preview", expected_instance=instance, **spec)
    assert preview["reserved"] != technical
    assert all(not x["unavailable"] for x in preview["participants"])
    card = lab.write(action="meeting.open", preview=preview["preview"], **spec)
    assert bool(card["manager"]) == (case != "unappointed")
    assert bool(card["question"]["invitation"]) == (not technical)
    return card, manual["id"]


def contents(request):
    return json.dumps(request, ensure_ascii=False)


def question_args(m):
    q = m["question"]
    return dict(project="a", meeting_id=m["meeting_id"], expected_instance=m["instance"],
                question_id=q["question_id"], revision=q["revision"], request_id=nonce())


def opinions(owner):
    return dict(action="opinion", position="per device" if owner == OPS else "per account",
                fact="People switch devices", basis=PRIVATE, assumption="One account",
                question="What happens on the sixth request from a new device?", impact="Unlock time")


def review(card):
    sources = list(card["draft"]["sources"])
    decision = card["question"]["decision"]
    chosen = "10 minutes"
    if decision:
        chosen = decision["selection"]
        sources.append(decision["source"])
    return dict(action="conclude", kind="technical", conclusion="Atomic per-account lock for " + chosen,
                basis="Shared account", conditions=CHECKS, dissent="Per-device rejected",
                sources=sources, decision_source=decision and decision["source"])


def automatic_reply(card, stage, owner):
    if stage == "ready":
        return dict(action="ready")
    if stage == "opinion":
        return opinions(owner)
    if stage == "summary":
        sources = [c["opinion"] for c in card["cells"]]
        return dict(action="summary", sources=sources, summary="Account scope avoids bypass",
                    followup="Does the lock follow an account?", impact="Changes test input", agent=QA)
    assert stage == "review" and owner == LEAD
    return review(card)


def accounts(lab, stack):
    for key, actor, kind in [("review", LEAD, "codex"), ("daily", DEV, "pi"), ("cheap", DEV, "dsh"),
                             ("testing", QA, "pi"), ("support", OPS, "pi"), ("other", DEV, "pi"),
                             ("manager", MGR, "pi"), ("minutes", "", "pi")]:
        lab.account(stack, key, actor, kind)


def order(board, order_id):
    return next(o for o in board["orders"] if o["id"] == order_id)


def events(lab, m):
    rows = []
    after = 0
    while True:
        item = lab.work(action="meeting.events", meeting_id=m["meeting_id"],
                        expected_instance=m["instance"], after=after)
        rows.extend(item["items"])
        if len(item["items"]) < 32:
            return rows
        assert item["after"] > after
        after = item["after"]


def memories(lab, project):
    stores = lab.root / "memory" / "work" / project
    rows = []
    for path in sorted(stores.glob("*/*/memory.sqlite3")):
        with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
            rows.extend(db.execute("SELECT title,content FROM memories ORDER BY rowid"))
    return rows


def run_case(lab, case):
    technical = case == "technical"
    started, release = threading.Event(), threading.Event()
    checked = []
    with lab.serve():
        meeting, manual_id = setup(lab, case)
        count = meeting["participants"]
        goal = meeting["goal"]
        scope = dict(meeting_id=meeting["meeting_id"], expected_instance=meeting["instance"])

        def detail():
            return lab.work(action="meeting.get", **scope)

        def respond(api, request, identity):
            prompt = contents(request)
            if api is lab.apis["other"]:
                assert "Project B only" in prompt and PRIVATE not in prompt and goal not in prompt
                return dict(action="submit", evidence="B context only")
            assert "Project B only" not in prompt
            m = detail()
            if "meeting" not in str(identity):
                assert PRIVATE not in prompt
                board = lab.board()
                active = next(o for o in board["orders"] if o.get("run"))
                if active["scope"] == "help":
                    assert m["phase"] != "CLOSED"
                    return dict(action="submit", evidence="Help page independently checked")
                assert m["phase"] == "CLOSED"
                return implement(api, request, active, m, board, checked)
            assert len(m["active"]) == 1 and m["active"][0]["owner"] == api.owner
            stage = m["active"][0]["stage"]
            if api is lab.apis["daily"]:
                assert stage == "ready"
                started.set()
                assert release.wait(35), "missing release"
            if stage == "opinion":
                assert m["ready"] == count
                if case == "unappointed":
                    assert "count per account across devices" in prompt
            if stage in ("review", "summary"):
                assert m["opinions"] == count and PRIVATE in prompt
            return automatic_reply(m, stage, api.owner)

        for api in lab.apis.values():
            api.workflow = respond
        b_goal = lab.write("b", action="create", outcome="Project B only", scope="unrelated",
                           dispatch_intent="execute", acceptance="No A context")
        lab.until(lambda: lab.board("b"), lambda b: order(b, b_goal["id"])["state"] == "SUBMITTED")

        def other():
            b = lab.board("b")
            history = lab.work("b", action="run.history", expected_instance=b["instance"])["items"]
            chat = lab.api("conversation", action="messages", project="b", after=0)
            return b["seats"], b["preferences"], b["orders"], history, chat["messages"], memories(lab, "b")

        baseline = other()
        assert len(baseline[3]) == 1 and lab.apis["other"].checked == 1
        assert len(baseline[5]) == 1 and "B context only" in baseline[5][0][1]
        if case == "unappointed":
            lab.api("conversation", action="meeting.speak", kind="comment",
                    text="count per account across devices", **question_args(meeting))
        try:
            help_id = lab.write(action="create", scope="help", outcome="Review help page",
                                acceptance="No changes to login", work_kind="read_only",
                                dispatch_intent="execute")["id"]
            lab.until(lab.board, lambda b: order(b, help_id)["state"] == "SUBMITTED")
            assert detail()["ready"] == 0 and not detail()["active"]
            lab.write(action="release", id=goal)
            m = lab.until(detail, lambda _: started.is_set())
            run = m["active"][0]["run"]
            # Stop new claims while the active authenticated turn is held at the endpoint.
            lab.request("projects/a/pause", {})
            assert lab.board()["status"] == "paused"
            plan, batch, receipt = lab.batch([change(DEV, "cheap")])
            assert plan["effects"][0]["old"]["profile_id"] == "daily"
            assert plan["effects"][0]["after_run"] == run
            state = lab.board()
            assert state["pending_after"][DEV] == run
            assert state["seats"][DEV]["profile_id"] == "daily"
            assert other() == baseline
        finally:
            release.set()
        part = lab.until(detail, lambda c: not c["active"])
        assert 0 < part["ready"] < count and not part["opinions"]
        print(case, "A 4-seat batch, Pi → DSH pending", run[:8],
              "ready", part["ready"], "/", count, "B unchanged", flush=True)
    with lab.serve():
        assert lab.work(**batch) == receipt
        board = lab.board()
        assert board["seats"][DEV]["profile_id"] == "cheap" and "pending_after" not in board
        assert board["preferences"][DEV]["pi"]["profile_id"] == "daily"
        assert detail()["ready"] == part["ready"]
        assert board["status"] == "paused"
        lab.request("projects/a/resume", {})
        m = lab.until(detail, lambda c: c["phase"] in ("CLOSED", "WAITING_USER"))
        assert m["ready"] == m["opinions"] == count and not m["draft"]["needs_verification"]
        assert m["draft"]["followup"]["agent"] == QA
        help_task = order(lab.board(), help_id)
        assert help_task["state"] == "SUBMITTED", {k: help_task.get(k) for k in ("state", "blockers", "note", "result")}
        assert (m["phase"] == "CLOSED") == technical
        if not technical:
            assert m["question"]["invitation"]
            tokens = [lab.pair(label, "meeting_decide") for label in ("phone", "laptop")]
            req = dict(action="meeting.decide", choice="A", **question_args(m))

            def decide(token):
                return lab.request("conversation", dict(req, request_id=nonce()), token=token)

            with ThreadPoolExecutor(max_workers=2) as pool:
                replies = list(pool.map(decide, tokens))
            assert replies[0] == replies[1]
            response = lab.request("conversation", dict(req, choice="B"), token=tokens[1], code=409)
            assert "meeting_decision_conflict" in str(response)
            m = lab.until(detail, lambda c: c["phase"] == "CLOSED")
            for token in tokens:
                chat = lab.request("conversation", dict(action="messages", project="a",
                                   after=m["question"]["invitation"]), token=token)
                rows = [r for r in chat["messages"] if r["body"].get("event") == "decision"]
                assert len(rows) == 1 and rows[0]["message_id"] == replies[0]["message_id"]
        minutes = lab.work(action="meeting.minutes", **scope)
        assert minutes["revision"] == 2 and minutes["excerpt"]["conditions"] == CHECKS
        assert len(minutes["opinions"]) == count
        assert minutes["excerpt"]["decided_by"] == (LEAD if technical else "0")
        if not technical:
            assert minutes["question"]["decision"]["selection"] == "10 minutes"
        log = events(lab, m)
        kinds = [row["kind"] for row in log]
        assert kinds.count("invitation") == kinds.count("decision") == (0 if technical else 1)
        assert kinds.count("archived") == 1
        if case == "unappointed":
            assert "count per account across devices" in str(log)
        else:
            assert any(r["kind"] == "opinion" and r["actor"] == MGR for r in log)
        runs = []
        while True:
            rows = lab.work(action="run.history", expected_instance=m["instance"],
                            after=runs[-1]["seq"] if runs else 0)["items"]
            runs.extend(rows)
            if len(rows) < 8:
                break
        attendance = [r for r in runs if r["claim"].get("meeting")]
        assert [r["claim"]["meeting"]["stage"] for r in attendance] == (
            ["ready"] * count + ["opinion"] * count + ["summary", "review"] + ([] if technical else ["review"]))
        assert all(r["ended_ms"] and r["mcp_protocol"] for r in attendance)
        assert [r["claim"]["source_ref"] for r in attendance if r["owner"] == DEV] == [
            lab.refs["daily"], lab.refs["cheap"]]
        state = order(lab.board(), goal)
        assert not state.get("meeting_waits") and PRIVATE not in str(state)
        board = lab.until(lab.board, lambda b: order(b, goal)["state"] == "SUBMITTED")
        manual = order(board, manual_id)
        assert "manual" in manual["blockers"] and not manual.get("run")
        revision = minutes["targets"][goal]["revision"]
        assert checked == [(stage, revision) for stage in ("implemented", "tested", "reviewed")]
        result = order(board, goal)["result"]
        assert revision in result and CHECKS in result
        assert not (lab.home / "input-a" / "login.py").exists()
        assert other() == baseline and lab.apis["other"].checked == 1
        assert all(PRIVATE not in str(row) for row in baseline)
        visible = str(memories(lab, "a"))
        assert PRIVATE not in visible and "B context only" not in visible and revision in visible
        print(case, m["meeting_id"][:11], "ready/opinions", count, "reviewed", len(attendance),
              "scoped calls, invitation", kinds.count("invitation"), "receipt",
              (m["question"]["decision"] or {}).get("message_id"), "minutes", minutes["revision"],
              "resume/manual lock/release, implementation + tests OK, revision", revision[:8], flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=CASES)
    args = parser.parse_args()
    for scenario in ([args.case] if args.case else CASES):
        with contextlib.ExitStack() as resources:
            root = Path(resources.enter_context(tempfile.TemporaryDirectory(prefix="d1-")))
            fixture = Lab(root)
            accounts(fixture, resources)
            run_case(fixture, scenario)
