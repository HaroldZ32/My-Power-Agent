"""Offline checks for M72–M78 evidence collection. No installed host required."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import http.client
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import threading
import time
import unittest

from action_matrix import compare_operations, distinct_checks
from autonomy_lab import Gate, HostTrace, abort_write
from autonomy_matrix import COUNTS, main, metrics
from harness_profiles import endpoint
from live_home import observe, observed_orders


class AutonomyFixtures(unittest.TestCase):
    def test_ready_order_can_be_held_without_a_project_pause(self):
        with closing(sqlite3.connect(":memory:")) as db:
            db.row_factory = sqlite3.Row
            db.execute("CREATE TABLE work_boards(project TEXT, body TEXT)")
            orders = [
                dict(id="first", state="READY", hold=True, note="private fixture data"),
                dict(id="other", state="READY", planning=True),
            ]
            db.execute("INSERT INTO work_boards VALUES('example', ?)", (json.dumps(dict(orders=orders)),))
            facts = {r["id"]: r for r in observed_orders(db)}
            self.assertEqual((facts["first"]["hold"], facts["first"]["planning"]), (1, 0))
            self.assertEqual((facts["other"]["hold"], facts["other"]["planning"]), (0, 1))
            self.assertNotIn("private fixture data", json.dumps(facts))

    def test_post_discovery_authenticated_callback_and_lost_reply(self):
        with endpoint("pi", 0) as api:
            api.workflow = lambda *_: {"answer": "private fixture data"}
            api.barrier = threading.Barrier(1)
            callback, handler = api.workflow, api.RequestHandlerClass

            def post(messages):
                with closing(http.client.HTTPConnection("127.0.0.1", api.server_port, timeout=5)) as client:
                    tools = [dict(name="whoami")]
                    client.request("POST", "/", json.dumps(dict(messages=messages, tools=tools)),
                                   {"Authorization": "Bearer " + api.secret})
                    response = client.getresponse()
                    response.read()
                    return response.status

            with HostTrace(api, drop_reply=1) as trace:
                self.assertEqual(post([]), 200)
                self.assertEqual((trace.posts, trace.accepted), (1, 0))
                identified = [dict(role="tool", content=json.dumps(dict(agent_id=api.owner)))]
                with self.assertRaises(http.client.RemoteDisconnected):
                    post(identified)
                self.assertEqual((trace.posts, trace.accepted), (2, 1))
                self.assertEqual(post(identified), 200)
                self.assertEqual((trace.posts, trace.accepted), (3, 2))
                events = trace.events()
                self.assertEqual([row[0] for row in events],
                                 ["post", "post", "accepted", "dropped", "post", "accepted"])
                self.assertNotIn(api.secret, str(events))
                self.assertNotIn("private fixture data", str(events))
            self.assertIs(api.workflow, callback)
            self.assertIs(api.RequestHandlerClass, handler)
            self.assertFalse(api.error)

    def test_commit_failure_leaves_no_orphan_and_can_be_retried(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "test.db"
            with closing(sqlite3.connect(path)) as control, closing(sqlite3.connect(path)) as db:
                control.executescript("CREATE TABLE orders(id INTEGER); CREATE TABLE receipts(id INTEGER);")

                def commit():
                    with db:
                        db.execute("INSERT INTO orders VALUES(1)")
                        db.execute("INSERT INTO receipts VALUES(1)")

                with abort_write(control, "receipts"):
                    with self.assertRaisesRegex(sqlite3.IntegrityError, "fixture interrupted write"):
                        commit()
                self.assertEqual(db.execute("SELECT COUNT(*) FROM orders").fetchone(), (0,))
                commit()
                for table in ("orders", "receipts"):
                    self.assertEqual(db.execute(f"SELECT id FROM {table}").fetchall(), [(1,)])

    def test_parallel_worker_finishes_before_release(self):
        gate = Gate(timeout=5)
        with ThreadPoolExecutor(2) as pool:
            first = pool.submit(gate.hold)
            try:
                self.assertTrue(gate.entered.wait(5))
                second = pool.submit(lambda: (time.monotonic_ns(), time.monotonic_ns()))
                start, end = second.result(timeout=5)
                self.assertFalse(first.done())
            finally:
                gate.release.set()
            first.result(timeout=5)
        begin, finish = gate.interval()
        self.assertLess(begin, start)
        self.assertLess(end, finish)

    def test_partial_or_baseline_results_never_certify_acceptance(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "first"
            args = ["--case", "V28", "--report", str(dest), "--kind", "baseline",
                    "--", sys.executable, "-c", """print('AUTONOMY {"roots":0}'); # private-arg"""]
            self.assertEqual(main(args), 0)
            report = (dest / "V28.json").read_text()
            self.assertNotIn("private-arg", report)
            data = json.loads(report)
            self.assertEqual(data["acceptance"], "pending")
            self.assertEqual(data["metrics"]["roots"], 0)
            self.assertIsNone(data["metrics"]["approvals"])
            with self.assertRaises(FileExistsError):
                main(args)
            self.assertEqual((dest / "V28.json").read_text(), report)

    def test_appointments_and_denials_do_not_count_as_new_approvals(self):
        counted = metrics(dict(approvals=4, reviewed_joins=1, declined_needs=2, mandates=1))
        self.assertEqual(counted["approvals"], 4)
        self.assertIsNone(counted["denials"])
        refused = metrics(dict(approvals=0, denials=4))
        self.assertEqual(refused["denials"], 4)
        self.assertEqual(refused["approvals"], 0)
        with self.assertRaises(ValueError):
            metrics(dict(reviewed_joins="member"))

    def test_host_observations_exclude_unmeasured_personnel_details(self):
        sample = metrics(dict(user_actions=2, model_requests=4, dispatches=1,
                              approvals=0, roots=1, runs=1, notifications=1))
        totals = {key: 0 for key in COUNTS}
        for key in COUNTS:
            totals[key] += sample[key]
        self.assertEqual(totals["model_requests"], 4)
        self.assertIsNone(metrics(totals)["reviewed_joins"])

    def test_usage_survives_service_cleanup_and_deduplicates_updates(self):
        with tempfile.TemporaryDirectory() as tmp, observe(Path(tmp).resolve()) as usage:
            home = Path(tmp).resolve()
            session = "runtime/codex/8333/captain/sessions/2026/01/02/rollout-test.jsonl"
            file = home / "state/service-hosts/personal/call" / session
            file.parent.mkdir(parents=True)
            record = json.dumps(dict(payload=dict(type="token_count", info=dict(
                total_token_usage=dict(total_tokens=42)))))
            file.write_text(record[:5])
            self.assertEqual(usage.capture()["usage_increases"], 0)
            with file.open("a") as out:
                out.write(record[5:] + "\n" + record + "\n")
            file.unlink()
            persistent = home / "data" / session
            persistent.parent.mkdir(parents=True)
            persistent.write_text(record + "\n")
            persistent.with_name("rollout-link.jsonl").symlink_to(persistent)
            for _ in range(2):
                self.assertEqual(usage.capture(), dict(sessions=2, usage_increases=2, incomplete_records=0))

    def test_compatibility_requires_the_same_operation_and_receipt(self):
        key = ("O25.manager_appointment", "chat_assignment", "appoint")
        rows = {(*key, "review", "a"), (*key, "deny_replay", "b"), (*key, "replay", "a")}
        retired = {"chat_goal.run", "chat_order.grant_stop", "chat_order.grant_pause"}
        def check():
            return compare_operations({"assignment_chat": distinct_checks(rows)}, retired)
        mapping = check()
        self.assertEqual(len(mapping), 108)
        self.assertFalse(mapping["chat_assignment.appoint"]["passed"])
        rows.add((*key, "deny_replay", "a"))
        rows.add(("O01.create_goal", "chat_goal", "create", "direct", "d"))
        mapping = check()
        self.assertTrue(mapping["chat_assignment.appoint"]["passed"])
        self.assertTrue(mapping["chat_goal.create"]["passed"])
        self.assertFalse(mapping["chat_order.create"]["passed"])
        self.assertTrue(mapping["chat_goal.run"]["passed"])
        rows.add(("old", "chat_goal", "run", "direct", "e"))
        self.assertFalse(check()["chat_goal.run"]["passed"])

    def test_direct_coordination_still_requires_the_user_requested_review_path(self):
        key = ("O39.cross_project_worker_conflict", "chat_coordination", "move")
        rows = {(*key, "direct", "a")}

        def passed():
            proof = {"coordination_chat": distinct_checks(rows)}
            return compare_operations(proof, set())["chat_coordination.move"]["passed"]

        self.assertFalse(passed())
        rows.update((*key, op, "b") for op in ("review", "deny_replay", "replay"))
        self.assertTrue(passed())
        rows.remove((*key, "direct", "a"))
        self.assertFalse(passed())

    def test_failed_runs_and_untrusted_metrics(self):
        for malformed in ({"roots": -1}, {"runs": False}, {"token": "leak"}, {"intervals": [[2, 1]]}):
            with self.assertRaises(ValueError):
                metrics(malformed)
        with tempfile.TemporaryDirectory() as tmp:
            for case, code in (("V01", """print('AUTONOMY {"bad":"private"}')"""),
                               ("V11", "raise SystemExit(3)")):
                dest = Path(tmp) / case
                status = main(["--case", case, "--report", str(dest), "--kind", "loopback",
                               "--", sys.executable, "-c", code])
                self.assertNotEqual(status, 0)
                report = (dest / (case + ".json")).read_text()
                self.assertNotIn("private", report)
                self.assertEqual(json.loads(report)["acceptance"], "failed")
