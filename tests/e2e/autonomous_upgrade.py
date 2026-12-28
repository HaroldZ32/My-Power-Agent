"""V25. Confirm historical isolation while the first new assignment actually runs.

Generate every old row with an unchanged daemon. A real, authenticated Pi
team then uses that same appointment after the old counters were exhausted.
No fixture changes application state with SQL.
"""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from autonomy_legacy import LegacyLab, capture, doctor, verify_restore
from matter_upgrade import migrate
from order_dispatch import dbrows
from personal_tools import model_input, turns
from roadmap_lab import BINS, nonce
from workbench_upgrade import writer

REQUEST = "请给 a 工程派一项新的只读任务，核对 README.md 中的工程名，提交核对结果。"
GOAL = "Inspect the project name in README.md"


def inventory(lab, original):
    report = lab.cli("agent-channel", "storage-check")
    rows = {item["project"]: item for item in report["dispatch_inventory"]}
    assert set(rows) == set(original["boards"])
    assert rows["paused"]["status"] == "paused" and len(rows["paused"]["held"]) == 1
    for name, row in rows.items():
        assert row["instance"] == original["boards"][name]["instance"]
        assert not row["continue"]
    a = rows["a"]
    ids = [r["id"] for r in original["boards"]["a"]["orders"]]
    assert {o["id"]: o["reason"] for o in a["held"]} == {
        ids[0]: "possible_duplicate", ids[1]: "possible_duplicate",
        ids[3]: "approval", ids[5]: "draft"}
    assert [(o["id"], o["reason"]) for o in a["reconcile"]] == [(ids[2], "finite_permission")]
    assert [(o["id"], o["reason"]) for o in a["closed"]] == [(ids[4], "CANCELLED")]
    assert a["retired"]["finite_goal_permissions"] == [ids[2]]
    return rows


def current(lab, ctx, order=None):
    assert lab.board("paused")["status"] == "paused"
    for name, old in ctx["boards"].items():
        board = lab.board(name)
        assert board["instance"] == old["instance"]
        for a, b in zip(old["orders"], board["orders"], strict=False):
            for key in ("id", "version", "hold", "approval", "outcome", "acceptance"):
                assert a[key] == b[key], (name, key)
            assert not b.get("run")
        expected = len(old["orders"]) + int(order is not None and name == "a")
        assert len(board["orders"]) == expected
    for key, state in ctx["decisions"].items():
        assert dbrows(lab, "SELECT state FROM chat_requests WHERE id=?", key) == [(state,)]
    runs = dbrows(lab, "SELECT order_id FROM work_runs")
    assert runs == ([(order,)] if order is not None else [])


def dispatch(lab, ctx):
    manager, desk, worker = (lab.apis[key] for key in ("director", "desk", "labor"))
    start = sum(api.posts for api in lab.apis.values())
    assert worker.posts == 0 and manager.checked == 1

    def work(api, request, identity):
        assert GOAL in str(request)
        return dict(action="submit", evidence="UPGRADED-README-CHECKED")

    def advise(api, request, identity):
        assert REQUEST in json.dumps(request["messages"], ensure_ascii=False)
        return dict(outcome=GOAL, recipient="8692", schedule="When available")

    def reply(api, messages, names):
        data = model_input(messages)
        if "order_report" in data:
            assert data["order_report"]["kind"] == "root_submitted"
            assert "UPGRADED-README-CHECKED" in data["order_report"]["evidence"]
            return "UPGRADED-DELIVERY"
        assert data["user"] == REQUEST and not data.get("continuation")
        return "chat_goal", dict(project="a", action="create", outcome=GOAL, work_kind="read_only",
                                 scope="README.md", acceptance="Report name", verification="Read file")

    manager.workflow, desk.script, worker.workflow = advise, reply, work
    with lab.serve():
        current(lab, ctx)
        page = turns(lab)
        assert "budget" not in page
        policy = lab.api("director", action="manager")["policy"]
        assert not {"advice_calls", "advice_used", "advice_per_matter"}.intersection(policy)
        key = nonce()
        lab.api("secretary", action="personal.send", text=REQUEST, request_id=key,
                to=page["peer"]["address"], fingerprint=page["model"]["fingerprint"])
        done = lab.until(lambda: lab.api("secretary", action="personal.receipt", request_id=key),
                         lambda t: t["status"] in ("done", "waiting", "interrupted"), 60)
        assert done["status"] == "done" and done["business"]["confirmed"], done.get("reason")
        order = done["business"]["result"]["goal"]
        assert dbrows(lab, """SELECT count(*) FROM chat_requests WHERE turn=?
                           AND (state='pending' OR decision->>'decision'='approve')""", key) == [(0,)]
        reports = lambda: [t for t in turns(lab)["items"] if t.get("source") == "order_result"]
        report, = lab.until(reports, lambda ts: len(ts) == 1 and ts[0]["status"] == "done", 90)
        assert "UPGRADED-DELIVERY" in report["answer"]
        current(lab, ctx, order)
        root = lab.board()["orders"][-1]
        assert root["id"] == order and root["state"] == "SUBMITTED"
        assert manager.checked == 2 and worker.checked == 1
        assert dbrows(lab, """SELECT kind,order_id FROM order_events WHERE visible_ref IS NOT NULL
                              AND kind GLOB 'root_*'""") == [("root_submitted", order)]
        (t0, t1), = dbrows(lab, "SELECT started_ms,ended_ms FROM work_runs WHERE order_id=?", order)
        end = sum(api.posts for api in lab.apis.values())
    with lab.serve():
        current(lab, ctx, order)
        assert len(reports()) == 1
        assert end == sum(api.posts for api in lab.apis.values())
        pause = doctor(lab, "--pause")["maintenance"]
        assert pause["phase"] == "paused"
    backup = lab.home / "candidate-backup"
    digest = doctor(lab, "--backup", backup)["sha256"]
    assert doctor(lab, "--verify-backup", backup, "--digest", digest)["verified"]
    return dict(user_actions=1, roots=1, runs=1, dispatches=manager.checked-1,
                approvals=0, model_requests=end-start, notifications=1, intervals=[[t0*1000000, t1*1000000]])


def run(lab, old, stack):
    lab.env.pop("MPA_HOST_MODE", None)
    lab.env.pop("MPA_WORK_CONCURRENCY", None)
    ctx = capture(lab, old, stack, prepare_work=True)
    box = lab.root / "state/mailbox.sqlite3"
    doctor(lab, "--resume", ctx["pause"])
    lab.select(BINS)
    expected = inventory(lab, ctx)
    assert writer(box) == ctx["writer"]
    migrate(lab, box, ctx)
    assert writer(box) == 58 and inventory(lab, ctx) == expected
    output = dispatch(lab, ctx)
    counts = [api.posts for api in lab.apis.values()]
    verify_restore(lab, ctx)
    assert [api.posts for api in lab.apis.values()] == counts
    print("V25", ctx["writer"], "→ 58. Seven old roots, no starts. Baseline", ctx["metrics"])
    print("AUTONOMY " + json.dumps(output))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=["V25"], required=True)
    parser.add_argument("--legacy-bin-dir", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="new-work-") as folder, ExitStack() as stack:
        run(LegacyLab(Path(folder)), args.legacy_bin_dir.resolve(), stack)
