"""Synthetic protocol objects. No prompts, provider calls or measured savings."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import unittest

from attempt_usage import claim_key
from decision_evidence import audit, check_claim
from paired_evidence import freeze
from test_paired_evidence import sample


def decision(index=1, start=10, cross=True):
    def head(i, project, owner):
        return dict(key=f"{i:064x}", instance="instance-" + project, project=project,
                    order=f"WO-{i:020x}", version=i, owner=owner, source=None,
                    preflight=False, waits=0)

    def request(h):
        return dict(project=h["project"], instance=h["instance"], order=h["order"],
                    version=h["version"], phase="ready", appointment="term",
                    leader="401", leader_term="leader-term")

    first = head(2 * index, "private-a", "401")
    chosen = head(2 * index + 1, "private-b" if cross else "private-a", "401" if cross else "402")
    attempt = f"{index:032x}"
    boards = {h["project"]: dict(instance=h["instance"], version=100) for h in (first, chosen)}
    plan = dict(status="suggestion", proposal_id=f"{index + 100:032x}", epoch=7, agent="403",
                boards=boards, reviewed_ms=start + 1, expires_ms=start + 50)
    turn = dict(at_ms=start + 2, attempt=attempt, actual=chosen["key"], heads=[first], active=[])
    if cross:
        turn["heads"].append(chosen)
        plan.update(choice="cross_once", next="local_delegation",
                    candidate=dict(owner="401", preferred=request(chosen), deferred=request(first)))
        scope = dict(owner="401", manager="403", epoch=7, claims=1, strategy="shared_heads_once",
                     instances=[h["instance"] for h in (first, chosen)],
                     projects=[request(first), request(chosen)])
        grant = dict(status="active", review_id=f"{index + 200:032x}", scope=scope,
                     effect="manager_may_prefer_either_new_head_once", expires_ms=start + 40)
    else:
        turn["move_once"] = chosen
        plan.update(choice="move_once", next="next_project_claim",
                    candidate=dict(project=chosen["project"], order=chosen["order"],
                                   version=chosen["version"], owner=chosen["owner"], before=first["order"]))
        grant = None
    receipt = dict(deepcopy(plan), status="applied", attempt=attempt, applied_ms=start + 5,
                   mode="automatic_cross_once" if cross else "automatic_once", next="leader", version=101)
    binding = claim_key(attempt, chosen["instance"], chosen["project"], chosen["order"],
                        chosen["version"] + 1, chosen["owner"], chosen["source"])
    row = dict(attempt=attempt, claim_key=binding, order_id=chosen["order"], harness="pi",
               run_started_ms=start + 3, started_ms=start + 4, ended_ms=start + 6,
               run_ended_ms=start + 7, attempt_state="failed", groups=[], status="missing_file")
    return dict(suggestion=plan, receipt=receipt, grant=grant,
                page=dict(format="order_turns.v1", omitted=0, turns=[turn]),
                usage=dict(scope="order_attempts", unit="tokens", attempts=[row]))


def batch():
    manifest, runs = sample("D")
    # Exercise the observed branch with in-memory objects only.
    manifest["scope"] = "observed"
    before, after = [], []
    for run in runs[1::2]:
        key = run["adoption"]
        raw = decision(key, run["start_ms"], cross=key != 2)
        before.append(dict(pair=run["pair"], run=run["id"], state=run["state"], adoption=key,
                           origin="observed", suggestion=raw.pop("suggestion")))
        after.append(dict(adoption=key, **raw))
    return dict(manifest=manifest, runs=runs, before=before, after=after)


def checked(data):
    return audit(**data, digest=freeze(data["manifest"]))


class DecisionEvidence(unittest.TestCase):
    def test_committed_claim_is_distinct_from_success_usage_and_hypothetical_ranking(self):
        for cross in (False, True):
            raw = decision(cross=cross)
            self.assertEqual(check_claim(**raw), "matched")
            raw["receipt"]["version"] = raw["suggestion"]["candidate"].get("version", 3) + 1
            self.assertEqual(check_claim(**raw), "conflict")  # order version is not board version

    def test_scope_and_both_heads_must_survive_the_review(self):
        for path, value in (
            (("grant", "status"), "revoked"), (("grant", "status"), "preview"),
            (("grant", "expires_ms"), 15), (("grant", "scope", "epoch"), 8),
            (("grant", "scope", "projects", 0, "appointment"), "new"),
            (("grant", "scope", "projects", 1, "leader_term"), "new"),
            (("receipt", "proposal_id"), "f" * 32), (("receipt", "epoch"), 8),
            (("receipt", "mode"), "automatic_once"), (("receipt", "applied_ms"), 60),
            (("receipt", "applied_ms"), 13), (("receipt", "candidate", "preferred", "order"), "other"),
            (("receipt", "candidate", "deferred", "version"), 2.0),
            (("page", "turns", 0, "heads", 0, "instance"), "other"),
            (("page", "turns", 0, "heads", 0, "owner"), "402"),
            (("page", "turns", 0, "heads", 0, "version"), 9),
            (("page", "turns", 0, "heads", 1, "source"), "a" * 64),
            (("page", "turns", 0, "at_ms"), 10),
        ):
            with self.subTest(path=path, value=value):
                raw = decision()
                target = raw
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = value
                self.assertNotEqual(check_claim(**raw), "matched")

    def test_unapplied_stale_original_order_and_old_exports_never_count(self):
        raw = decision()
        for record in (raw["suggestion"], {"status": "stale"}):
            self.assertEqual(check_claim(receipt=record), "not_applied")
            self.assertEqual(check_claim(**dict(raw, receipt=record, grant=None)), "not_applied")
        self.assertEqual(check_claim(receipt=dict(raw["receipt"], status="suggestion")), "conflict")
        self.assertEqual(check_claim(**dict(raw, grant=None)), "missing_grant")
        self.assertEqual(check_claim(**dict(raw, usage=None)), "incomplete")
        raw["page"]["turns"][0]["heads"].reverse()
        self.assertEqual(check_claim(**raw), "conflict")
        raw = decision(cross=False)
        self.assertEqual(check_claim(**dict(raw, grant=decision()["grant"])), "conflict")
        for field in ("project", "instance"):
            invalid = deepcopy(raw)
            invalid["page"]["turns"][0]["heads"][0][field] = "other"
            self.assertEqual(check_claim(**invalid), "conflict")
        raw["suggestion"]["candidate"]["before"] = raw["receipt"]["candidate"]["before"] = "other"
        self.assertEqual(check_claim(**raw), "conflict")
        raw = decision()
        row, = raw["usage"]["attempts"]
        del row["claim_key"]
        self.assertEqual(check_claim(**raw), "claim_unbound")
        raw["usage"]["attempts"].append(row)
        self.assertEqual(check_claim(**raw), "claim_ambiguous")
        raw["page"]["turns"].clear()
        self.assertEqual(check_claim(**raw), "missing_turn")

    def test_pair_run_state_binding_and_reuse_even_in_overlapping_windows(self):
        for key in ("pair", "run", "state", "adoption"):
            data = batch()
            data["before"][0][key] += 1
            with self.subTest(key=key), self.assertRaises(ValueError):
                checked(data)
        for field, key in (("receipt", "proposal_id"), ("receipt", "attempt"), ("grant", "review_id")):
            data = batch()
            data["after"][2][field][key] = data["after"][0][field][key]
            with self.subTest(key=key), self.assertRaises(ValueError):
                checked(data)
        data = batch()
        data["runs"][3]["adoption"] = data["runs"][1]["adoption"]
        with self.assertRaises(ValueError):
            checked(data)
        data = batch()
        data["after"][0]["adoption"], data["after"][1]["adoption"] = 2, 1
        with self.assertRaises(ValueError):
            checked(data)

    def test_unknowns_preserve_denominators_and_stop_conditions(self):
        data = batch()
        del data["after"][0]["receipt"]
        data["after"].pop()
        data["before"].pop()
        data["runs"][3]["elapsed_ms"] = 4
        data["runs"][3]["goals"] = []
        data["runs"][3]["human"]["events"] = []
        result = checked(data)
        self.assertEqual([row["status"] for row in result["checks"]],
                         ["missing_receipt", "conflict", "missing_link"])
        overall = result["paired"]["overall"]
        self.assertEqual((overall["pairs"], overall["candidate"]["goals"]), (3, 6))
        self.assertIn("adoption_unverified", overall["reasons"])
        self.assertEqual(overall["decision"], "on_demand")
        data["runs"][1]["breaches"] = ["wrong_acceptance"]
        self.assertEqual(checked(data)["paired"]["overall"]["decision"], "stop")

    def test_protocol_and_loopback_are_separate_and_cannot_supply_observed_credit(self):
        for origin in ("loopback_fixture", "protocol", "fault"):
            data = batch()
            data["before"][0]["origin"] = origin
            result = checked(data)
            self.assertEqual(result["checks"][0], dict(pair=1, status="matched", origin=origin, credited=False))
            self.assertEqual(result["paired"]["overall"]["decision"], "on_demand")
        data = batch()
        data["manifest"]["scope"] = "protocol"
        self.assertFalse(any(row["credited"] for row in checked(data)["checks"]))

    def test_cli_preserves_inputs_and_never_exports_original_records_even_on_error(self):
        data = batch()
        original = deepcopy(data)
        result = checked(data)
        self.assertEqual(original, data)
        self.assertTrue(all(row["credited"] for row in result["checks"]))
        self.assertEqual(result["paired"]["overall"]["decision"], "continue_trial")
        command = [sys.executable, "-B", str(Path(__file__).with_name("decision_evidence.py")),
                   "--digest", freeze(data["manifest"])]
        encoded = json.dumps(data)
        for body in (encoded, encoded.replace('"pair": 1', '"pair": 1, "pair": 1', 1),
                     encoded.replace('"frozen_ms": 1', '"frozen_ms": 2', 1)):
            child = subprocess.run(command, input=body, text=True, capture_output=True, timeout=5)
            self.assertNotIn("private-a", child.stdout + child.stderr)
            self.assertNotIn(data["after"][0]["receipt"]["proposal_id"], child.stdout + child.stderr)
            if body == encoded:
                self.assertEqual(child.returncode, 0, child.stderr)
                self.assertEqual(json.loads(child.stdout), result)
            else:
                self.assertNotEqual(child.returncode, 0)
                self.assertEqual(child.stdout, "")


if __name__ == "__main__":
    unittest.main()
