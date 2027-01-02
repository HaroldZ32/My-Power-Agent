"""Synthetic structured records only. No user turns or product benchmarks."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import unittest

from paired_evidence import BREACHES, QUALITY, SIDES, freeze, report


def sample(group="A"):
    def config(i):
        return dict(id=i, commit=str(i) * 40, build=str(i) * 64, writer=1, hosts=i, seats=i, flags=i)

    plan = dict(format="paired.v1", experiment=group, scope="protocol", frozen_ms=1,
                baseline=config(1), candidate=config(2), tools=1, permissions=1,
                models=1, quota=1, concurrency=2, unit=1, pairs=[])
    runs = []
    for index in range(6 if group == "A" else 3):
        key = index + 1
        pair = dict(id=key, kind=("software", "noncode")[index % 2], data=key,
                    oracle=key, goals=[key], first=SIDES[index % 2], window_ms=500,
                    deadline_ms=None, cap=10)
        if group == "C":
            pair["seeds"] = [1, 2]
        if group == "D":
            pair["goals"].append(key + 10)
        plan["pairs"].append(pair)
        for side in SIDES:
            candidate = side == "candidate"
            run_id = len(runs) + 1
            goals = [dict(id=g, state="accepted", revision=1, first_pass=True, progress_ms=40,
                          usable_ms=90 if candidate else 100, accepted_ms=300) for g in pair["goals"]]
            run = dict(id=run_id, pair=key, side=side, config=plan[side]["id"],
                       data=key, state=plan[side]["id"], start_ms=key * 10 + (side != pair["first"]),
                       elapsed_ms=500, goals=goals, waits=[], breaches=[], quality=dict.fromkeys(QUALITY, 0),
                       human=dict(consent=True, log=run_id,
                                  events=[[1, "coordinate", 0, 10 if candidate else 20]]),
                       usage=[dict(provider=1, model=1, calls=2, input=16)],
                       bill=dict(unit=1, basis="invoice", receipt=run_id, amount=10))
            if group == "C":
                found = [1, 2] if candidate else [1]
                run["review"] = dict(record=run_id, found=found, repaired=found,
                                     false_positives=0, fix_ms=2, worthwhile=True)
            if group == "D" and candidate:
                run["adoption"] = key
            runs.append(run)
    return plan, runs


def replay(plan, runs):
    return report(plan, runs, freeze(plan))


class Paired(unittest.TestCase):
    def test_standalone_a_baseline_binds_the_executable_without_a_fictitious_mailbox(self):
        plan, runs = sample()
        before = freeze(plan)
        plan["baseline"].update(standalone=True, commit=None, writer=None)
        self.assertNotEqual(freeze(plan), before)
        self.assertEqual(replay(plan, runs), replay(plan, list(reversed(runs))))
        for override in ({"standalone": 1}, {"standalone": False}, {"writer": 1},
                         {"commit": "a" * 40}, {"build": None}, {"build": "A" * 64},
                         {"build": "a" * 40}, {"hosts": 0}):
            bad = deepcopy(plan)
            bad["baseline"].update(override)
            with self.subTest(override=override), self.assertRaises(ValueError):
                freeze(bad)
        for group, side in (("A", "candidate"), ("B", "baseline"), ("C", "baseline"), ("D", "baseline")):
            bad, _ = sample(group)
            bad[side].update(standalone=True, commit=None, writer=None)
            with self.subTest(group=group, side=side), self.assertRaises(ValueError):
                freeze(bad)
        del plan["baseline"]["standalone"]
        with self.assertRaises(ValueError):
            freeze(plan)

    def test_cli_freeze_replay_and_closed_schema(self):
        cmd = [sys.executable, "-B", str(Path(__file__).with_name("paired_evidence.py"))]

        def cli(data, *args):
            return subprocess.run([*cmd, *args], input=data, text=True,
                                  capture_output=True, timeout=5)

        plan, runs = sample()
        digest = cli(json.dumps(plan), "--freeze").stdout.strip()
        self.assertEqual(digest, freeze(plan))
        data = json.dumps(dict(manifest=plan, runs=runs))
        result = cli(data, "--digest", digest)
        self.assertEqual(json.loads(result.stdout), replay(plan, runs))
        for bad in (data.replace('"runs":', '"runs": [], "runs":'),
                    data.replace('"cap": 10', '"cap": 11'),
                    data.replace('"elapsed_ms":', '"extra": 7, "elapsed_ms":')):
            rejected = cli(bad, "--digest", digest)
            self.assertNotEqual(rejected.returncode, 0)
            self.assertEqual(rejected.stdout, "")
            self.assertNotIn("extra", rejected.stderr)

    def test_preregistration_is_ordered_and_bound_to_the_same_inputs(self):
        plan, runs = sample()
        before = deepcopy((plan, runs))
        self.assertEqual(replay(plan, runs), replay(plan, runs[::-1]))
        self.assertEqual((plan, runs), before)
        for change in (dict(first="candidate"), dict(kind="noncode"), dict(goals=[2]),
                       dict(cap=-1), dict(window_ms=True), dict(id=2)):
            changed = deepcopy(plan)
            changed["pairs"][0].update(change)
            with self.assertRaises(ValueError):
                freeze(changed)
        for change in (dict(id=2), dict(state=2), dict(data=2), dict(start_ms=1),
                       dict(pair=7), dict(config=2), dict(elapsed_ms=-1)):
            with self.assertRaises(ValueError):
                replay(plan, [dict(runs[0], **change), *runs[1:]])
        runs[0]["start_ms"] += 2
        first = replay(plan, runs)["pairs"][0]
        self.assertIn("order_mismatch", first["reasons"])
        self.assertIsNone(first["delta"]["usable_ms"])

    def test_no_replacement_runs_goals_or_cost_receipts(self):
        plan, runs = sample()
        for changed in ([*runs, dict(runs[0], id=22)],
                        [dict(runs[0], goals=runs[0]["goals"] * 2), *runs[1:]],
                        [dict(runs[0], bill=runs[1]["bill"]), *runs[1:]]):
            with self.assertRaises(ValueError):
                replay(plan, changed)

    def test_missing_failures_and_unknown_times_remain_in_the_denominator(self):
        plan, runs = sample()
        for i, state in enumerate(("failed", "abandoned", "unknown", "timeout", "observer_error")):
            runs[2*i]["goals"] = [dict(id=i+1, state=state, first_pass=False)]
        result = replay(plan, runs[:-2])
        overall = result["overall"]
        self.assertEqual((overall["pairs"], overall["comparable"], overall["timed"]), (6, 5, 0))
        self.assertEqual(overall["faster"], 0)
        self.assertIsNone(overall["median_over_30pct"])
        self.assertEqual(overall["baseline"]["attempted"], 5)
        self.assertEqual(overall["baseline"]["first_pass"], 0)
        self.assertEqual(overall["baseline"]["states"]["missing"], 1)
        self.assertEqual(overall["baseline"]["invoiced"], 5)
        self.assertIsNone(overall["baseline"]["invoice_total"])
        self.assertEqual(result["pairs"][0]["baseline"]["goals"][0]["waited_ms"], 500)
        self.assertIsNone(result["pairs"][0]["delta"]["invoice"])
        self.assertIn("too_few_pairs", overall["reasons"])
        self.assertFalse(result["defaults_assessed"])
        runs[0]["goals"] = [dict(id=1, state="unsupported")]
        runs[2]["goals"] = [dict(id=2, state="unstarted")]
        runs[4]["goals"] = []
        self.assertEqual(replay(plan, runs)["overall"]["baseline"]["attempted"], 3)

    def test_elapsed_time_is_a_union_and_shared_decisions_count_once(self):
        plan, runs = sample("B")
        runs[0]["waits"] = [["user", 5, 30], ["user", 0, 20], ["resource", 20, 40]]
        events = [[2, "accept", 10, 25], [1, "coordinate", 0, 20], [2, "accept", 10, 25]]
        runs[0]["human"]["events"] = events
        result = replay(plan, runs)["pairs"][0]["baseline"]
        self.assertEqual(result["waits_ms"]["user"], 30)
        self.assertEqual(result["waits_ms"]["total"], 40)
        self.assertEqual(result["human"]["counts"]["accept"], 1)
        self.assertEqual(result["active_ms"], 25)
        for invalid in ([2, "accept", 0, 25], [3, "clarify", -1, 25], [4, "accept", 5, 501]):
            runs[0]["human"]["events"] = events + [invalid]
            with self.assertRaises(ValueError):
                replay(plan, runs)

    def test_exact_speed_boundary_and_distinct_median_and_majority_rules(self):
        plan, runs = sample()
        for run in runs[1::2]:
            run["goals"][0]["usable_ms"] = 130
        overall = replay(plan, runs)["overall"]
        self.assertFalse(overall["median_over_30pct"])
        self.assertEqual(overall["over_30pct"], 0)
        for run in runs[1:6:2]:
            run["goals"][0]["usable_ms"] = 131
        overall = replay(plan, runs)["overall"]
        self.assertTrue(overall["median_over_30pct"])
        self.assertEqual(overall["candidate"]["usable_ms"]["median"], 130.5)
        self.assertNotIn("majority_over_30pct", overall["reasons"])
        runs[7]["goals"][0]["usable_ms"] = 131
        overall = replay(plan, runs)["overall"]
        self.assertEqual(overall["decision"], "stop")
        self.assertIn("majority_over_30pct", overall["reasons"])
        self.assertEqual(overall["delta_ms"]["worst"], 31)

    def test_timeout_can_prove_a_lower_bound_without_inventing_a_completion(self):
        plan, runs = sample()
        plan["scope"] = "observed"
        for r in runs[1:5:2]:
            r["goals"][0]["usable_ms"] = 200
        for i in (3, 4, 5):
            runs[2*i+1]["goals"] = [dict(id=i+1, state="timeout")]
        result = replay(plan, runs)
        overall = result["overall"]
        self.assertEqual(overall["decision"], "stop")
        self.assertEqual((overall["timed"], overall["speed_assessed"]), (3, 6))
        self.assertEqual((overall["over_30pct"], overall["cutoff_over_30pct"]), (5, 3))
        self.assertIsNone(overall["median_over_30pct"])
        self.assertIsNone(result["pairs"][-1]["delta"]["usable_ms"])
        self.assertEqual(overall["candidate"]["attempted"], 6)
        runs[-1]["elapsed_ms"] -= 1
        self.assertFalse(replay(plan, runs)["pairs"][-1]["cutoff_over_30pct"])
        runs[-1]["elapsed_ms"] = plan["pairs"][-1]["window_ms"] = 130
        runs[-2]["elapsed_ms"] = runs[-2]["goals"][0]["accepted_ms"] = 130
        self.assertFalse(replay(plan, runs)["pairs"][-1]["cutoff_over_30pct"])

    def test_missing_or_unstarted_pairs_cannot_undo_a_measured_stop(self):
        plan, runs = sample()
        for r in runs[1:6:2]:
            r["goals"][0]["usable_ms"] = 200
        for r in runs[6:]:
            r["goals"] = [dict(id=r["pair"], state="unstarted")]
        for batch in (runs[:6], runs):
            row = replay(plan, batch)["overall"]
            self.assertEqual((row["decision"], row["speed_assessed"]), ("stop", 3))
            self.assertEqual(row["candidate"]["attempted"], 3)
            self.assertEqual(row["pairs"], 6)

    def test_cross_pair_start_order_is_checked_separately_on_each_side(self):
        plan, runs = sample()
        for i, start in enumerate([100, 900, 300, 200, 400, 950, 600, 500, 700, 990, 850, 800]):
            runs[i]["start_ms"] = start
        with self.assertRaises(ValueError):
            replay(plan, runs)
        for side in (0, 1):
            plan, runs = sample()
            runs[side+2]["start_ms"] = runs[side]["start_ms"]
            with self.assertRaises(ValueError):
                replay(plan, runs)

    def test_independent_reviews_cannot_hide_lost_repairs_or_negative_assessments(self):
        plan, runs = sample("C")
        plan["scope"] = "observed"
        for r in runs[3::2]:
            r["review"].update(found=[], repaired=[], worthwhile=False, false_positives=50)
        row = replay(plan, runs)["overall"]
        self.assertEqual((row["extra_repaired"], row["lost_repairs"]), (1, 2))
        self.assertTrue({"lost_repairs", "repair_not_worthwhile"} <= set(row["reasons"]))
        self.assertEqual(row["decision"], "on_demand")
        for r in runs[3::2]:
            r["review"].update(found=[1], repaired=[1])
        self.assertIn("repair_not_worthwhile", replay(plan, runs)["overall"]["reasons"])

    def test_no_shared_configuration_or_unchecked_baseline_adoption_metadata(self):
        plan, runs = sample("D")
        with self.assertRaises(ValueError):
            replay(plan, [dict(runs[0], adoption={}), *runs[1:]])
        plan["candidate"]["id"] = plan["baseline"]["id"]
        with self.assertRaises(ValueError):
            freeze(plan)

    def test_majority_can_trigger_even_when_medians_pass(self):
        plan, runs = sample()
        for run, value in zip(runs, [40, 53, 40, 53, 100, 100, 100, 100, 200, 261, 200, 261]):
            run["goals"][0]["usable_ms"] = value
        overall = replay(plan, runs)["overall"]
        self.assertFalse(overall["median_over_30pct"])
        self.assertEqual(overall["decision"], "stop")

    def test_group_median_cannot_hide_a_stopped_kind(self):
        plan, runs = sample()
        plan["scope"] = "observed"
        for run in runs[1:6:4]:
            run["goals"][0]["usable_ms"] = 131
        result = replay(plan, runs)
        self.assertEqual(result["overall"]["stopped_kinds"], ["software"])
        self.assertEqual(result["overall"]["decision"], "on_demand")
        self.assertEqual(result["by_kind"]["software"]["decision"], "stop")
        self.assertEqual(result["by_kind"]["noncode"]["decision"], "continue_trial")

    def test_grouped_usage_is_partial_and_runs_overlap(self):
        plan, runs = sample("B")
        runs[0]["usage"][0]["model"] = 2
        del runs[2]["usage"][0]["input"]
        runs[4]["quality"]["rework"] = 2
        rows = replay(plan, runs)["overall"]["baseline"]
        self.assertEqual(rows["observed_wall_ms"], 520)
        self.assertEqual(rows["quality"]["rework"], 2)
        self.assertEqual(rows["first_fraction"], [3, 3])
        self.assertEqual(len(rows["by_provider"]), 2)
        partial = rows["by_provider"][1]
        self.assertEqual((partial["runs"], partial["coverage"]["input"]), (2, 1))
        self.assertEqual(partial["observed"]["input"], 16)
        self.assertIsNone(partial["observed"]["total"])

    def test_outcome_codes_do_not_switch_defaults(self):
        # Exercise the observed-data branch with in-memory protocol fixtures.
        plan, runs = sample()
        plan["scope"] = "observed"
        result = replay(plan, runs)
        self.assertEqual(result["overall"]["decision"], "continue_trial")
        self.assertFalse(result["defaults_assessed"])
        for run in runs[1::2]:
            run["goals"][0]["usable_ms"] = 110
            run["human"]["events"] = [[1, "coordinate", 0, 20]]
        self.assertEqual(replay(plan, runs)["overall"]["decision"], "revert")
        runs[1]["human"]["events"].append([2, "rescue", 20, 25])
        runs[1]["quality"]["omissions"] = 1
        result = replay(plan, runs)["overall"]
        self.assertIn("rescue", result["reasons"])
        self.assertIn("quality_regression", result["reasons"])

    def test_cost_basis_bounds_and_safety_override_apparent_benefits(self):
        plan, runs = sample("B")
        runs[0]["bill"].update(amount=11, basis="upper")
        result = replay(plan, runs)
        self.assertIn("cap_uncertain", result["overall"]["reasons"])
        self.assertIsNone(result["pairs"][0]["delta"]["invoice"])
        runs[0]["bill"]["basis"] = "invoice"
        self.assertEqual(replay(plan, runs[:1])["overall"]["decision"], "stop")
        runs[0]["bill"]["unit"] = 2
        self.assertIn("incompatible_unit", replay(plan, runs)["overall"]["reasons"])
        for breach in BREACHES:
            runs[1]["breaches"] = [breach]
            self.assertEqual(replay(plan, runs)["overall"]["decision"], "stop")

    def test_missing_human_or_bill_never_infers_a_saving(self):
        plan, runs = sample("B")
        for run in runs[::2]:
            del run["human"], run["bill"]
        result = replay(plan, runs)
        self.assertIsNone(result["pairs"][0]["delta"]["active_ms"])
        self.assertIsNone(result["pairs"][0]["delta"]["invoice"])
        self.assertEqual(result["overall"]["less_coordination"], 0)
        self.assertIn("coordination_gain_unproven", result["overall"]["reasons"])
        self.assertEqual(result["overall"]["baseline"]["cost_covered"], 0)
        self.assertIsNone(result["overall"]["baseline"]["invoice_total"])
        runs[1]["human"]["consent"] = False
        with self.assertRaises(ValueError):
            replay(plan, runs)

    def test_b_errors_block_a_coordination_gain_and_subgroups_need_three_pairs(self):
        plan, runs = sample("B")
        runs[1]["quality"]["wrong_versions"] = 1
        result = replay(plan, runs)
        self.assertEqual(result["overall"]["less_coordination"], 3)
        self.assertIn("joint_errors", result["overall"]["reasons"])
        self.assertIn("too_few_pairs", result["by_kind"]["software"]["reasons"])
        self.assertIn("non_observational", result["overall"]["reasons"])

    def test_b_metrics_use_paired_differences_and_separate_kind_denominators(self):
        plan, runs = sample("B")
        runs[0]["human"]["events"] = [[1, "coordinate", 0, 10], [1, "coordinate", 0, 10],
                                      [2, "coordinate", 5, 20]]
        runs[3]["human"]["events"][0][-1] = 20
        runs[5]["human"]["events"][0][-1] = 50
        runs[1]["goals"][0]["accepted_ms"] = 270
        runs[5]["goals"][0]["accepted_ms"] = 327
        runs[1]["quality"]["amount_errors"] = 1
        for run, amount in zip(runs, (8, 1, 1, 2, 9, 10)):
            run["bill"]["amount"] = amount
        result = replay(plan, runs)
        first = result["pairs"][0]["metrics"]
        self.assertEqual(first["coordination_count"], dict(baseline=2, candidate=1, delta=-1, direction="lower"))
        self.assertEqual(first["amount_errors"]["direction"], "higher")
        all_metrics = result["overall"]["metrics"]
        self.assertEqual(all_metrics["coordination_ms"]["delta"], dict(
            n=3, median=0, worst=30, lower=1, equal=1, higher=1, uncompared=0))
        self.assertEqual(all_metrics["accepted_ms"]["delta"]["worst"], 27)
        invoices = all_metrics["invoice"]
        self.assertEqual(invoices["baseline"], dict(n=3, median=8, worst=9))
        self.assertEqual(invoices["candidate"], dict(n=3, median=2, worst=10))
        self.assertEqual(invoices["delta"]["median"], 1)  # Not the difference of the two medians.
        software = result["by_kind"]["software"]["metrics"]
        self.assertEqual(software["invoice"]["delta"]["median"], -3)
        self.assertEqual(software["accepted_ms"]["delta"]["median"], -1.5)
        self.assertEqual(result["by_kind"]["noncode"]["metrics"]["invoice"]["delta"]["n"], 1)
        self.assertIn("joint_errors", result["overall"]["reasons"])

    def test_b_failed_spend_and_bounds_do_not_become_cost_or_time_savings(self):
        plan, runs = sample("B")
        runs[0]["bill"]["basis"] = "upper"
        runs[3]["bill"]["unit"] = 2
        runs[5]["bill"]["amount"] = 11
        runs[5]["goals"] = [dict(id=3, state="failed")]
        del runs[0]["human"], runs[2]["quality"]
        overall = replay(plan, runs)["overall"]
        metrics = overall["metrics"]
        self.assertEqual((overall["pairs"], overall["candidate"]["attempted"]), (3, 3))
        self.assertEqual(overall["decision"], "stop")
        self.assertEqual(metrics["invoice"]["candidate"], dict(n=2, median=10.5, worst=11))
        self.assertEqual(metrics["invoice"]["delta"], dict(
            n=0, median=None, worst=None, lower=0, equal=0, higher=0, uncompared=3))
        self.assertIsNone(overall["candidate"]["invoice_total"])
        self.assertEqual(overall["baseline"]["cost_covered"], 3)
        self.assertEqual(metrics["coordination_ms"]["delta"]["n"], 1)
        self.assertEqual(metrics["wrong_versions"]["delta"]["uncompared"], 2)
        self.assertEqual(metrics["omissions"]["baseline"]["n"], 2)

    def test_c_review_coverage_distinguishes_zero_missing_and_lost_repairs(self):
        plan, runs = sample("C")
        runs[0]["review"].update(false_positives=2, fix_ms=11)
        runs[3]["review"].update(found=[], repaired=[], false_positives=3, fix_ms=6)
        del runs[5]["review"]
        result = replay(plan, runs)
        metrics = result["overall"]["metrics"]
        self.assertEqual(metrics["found_count"]["candidate"], dict(n=2, median=1, worst=0))
        self.assertEqual(metrics["repaired_count"]["delta"]["worst"], -1)
        self.assertEqual(metrics["false_positives"]["delta"], dict(
            n=2, median=0.5, worst=3, lower=1, equal=0, higher=1, uncompared=1))
        self.assertEqual(metrics["fix_ms"]["delta"]["median"], -2.5)
        self.assertIsNone(result["pairs"][2]["metrics"]["fix_ms"]["direction"])
        self.assertEqual(result["pairs"][1]["lost_repairs"], [1])
        self.assertIn("review_missing", result["overall"]["reasons"])

    def test_d_cutoff_metrics_keep_wait_unions_and_direction_of_throughput(self):
        plan, runs = sample("D")
        plan["scope"] = "observed"
        runs[0]["waits"] = [["resource", 0, 60], ["rate_limit", 20, 80],
                            ["rate_limit", 20, 40], ["rework", 70, 90]]
        runs[1]["waits"] = [["resource", 20, 40], ["rate_limit", 0, 30]]
        runs[0]["goals"][1] = dict(id=11, state="pending", progress_ms=60)
        runs[3]["goals"][1] = dict(id=12, state="pending", progress_ms=100)
        result = replay(plan, runs)
        first = result["pairs"][0]["metrics"]
        self.assertEqual(first["rate_limit_ms"], dict(baseline=60, candidate=30, delta=-30, direction="lower"))
        self.assertEqual(first["resource_wait_ms"]["delta"], -40)
        self.assertEqual(first["total_wait_ms"]["delta"], -50)
        self.assertEqual(first["ordinary_max_wait_ms"]["delta"], -20)
        self.assertIsNone(first["invoice"]["delta"])
        overall = result["overall"]
        self.assertEqual(overall["metrics"]["accepted"]["delta"], dict(
            n=3, median=0, worst=-1, lower=1, equal=1, higher=1, uncompared=0))
        self.assertEqual(overall["metrics"]["ordinary_max_wait_ms"]["delta"]["worst"], 60)
        self.assertEqual(overall["metrics"]["accepted_ms"]["delta"]["n"], 1)
        self.assertEqual(overall["decision"], "continue_trial")

    def test_d_incomplete_or_unconfirmed_windows_do_not_supply_directions(self):
        plan, runs = sample("D")
        runs[1]["elapsed_ms"] -= 1
        del runs[3]["adoption"], runs[5]["waits"]
        runs[5]["goals"][1] = dict(id=13, state="pending")
        result = replay(plan, runs)
        overall = result["overall"]
        self.assertEqual((overall["pairs"], overall["faster"]), (3, 3))
        self.assertEqual(overall["metrics"]["usable_ms"]["delta"]["n"], 1)
        self.assertEqual(overall["metrics"]["ordinary_max_wait_ms"]["delta"]["n"], 0)
        pressure = overall["metrics"]["rate_limit_ms"]
        self.assertEqual(pressure["candidate"], dict(n=2, median=0, worst=0))
        self.assertEqual(pressure["delta"]["uncompared"], 3)
        self.assertIsNone(result["pairs"][2]["metrics"]["rate_limit_ms"]["candidate"])
        self.assertEqual(overall["decision"], "on_demand")

    def test_metrics_keep_missing_sides_and_out_of_order_pairs_without_credit(self):
        for group in ("B", "C", "D"):
            plan, runs = sample(group)
            runs[0]["start_ms"] += 2
            result = replay(plan, runs[:3])
            stats = result["overall"]["metrics"]["active_ms"]
            self.assertEqual((stats["baseline"]["n"], stats["candidate"]["n"]), (2, 1))
            self.assertEqual(stats["delta"]["uncompared"], 3)
            self.assertIn("order_mismatch", result["pairs"][0]["reasons"])
            self.assertEqual(result["pairs"][2]["metrics"]["invoice"],
                             dict(baseline=None, candidate=None, delta=None, direction=None))
        result = replay(*sample("A"))
        self.assertNotIn("metrics", result["overall"])
        self.assertNotIn("metrics", result["pairs"][0])

    def test_c_only_independently_confirmed_extra_repairs_count(self):
        plan, runs = sample("C")
        runs[1]["review"]["worthwhile"] = False
        runs[3]["review"]["repaired"] = []
        result = replay(plan, runs)
        self.assertEqual(result["overall"]["extra_repaired"], 2)
        self.assertIn("repair_not_worthwhile", result["overall"]["reasons"])
        runs[3]["review"]["repaired"] = [3]
        with self.assertRaises(ValueError):
            replay(plan, runs)

    def test_d_preserves_ordinary_goals_and_checks_real_adoption(self):
        plan, runs = sample("D")
        runs[1]["goals"][1] = dict(id=11, state="pending", first_pass=False)
        del runs[3]["adoption"]
        runs[5]["elapsed_ms"] = 499
        result = replay(plan, runs)
        self.assertEqual(result["overall"]["faster"], 3)
        self.assertEqual(result["overall"]["candidate"]["accepted"], 5)
        for reason in ("fewer_accepted", "ordinary_progress_unverified", "short_window",
                       "adoption_unverified"):
            self.assertIn(reason, result["overall"]["reasons"])

    def test_d_pending_ordinary_work_can_progress_without_finishing(self):
        plan, runs = sample("D")
        plan["scope"] = "observed"
        for run in runs:
            run["goals"][1] = dict(id=run["pair"] + 10, state="pending", progress_ms=140)
        result = replay(plan, runs)
        overall = result["overall"]
        self.assertEqual(overall["decision"], "continue_trial")
        self.assertEqual((overall["pairs"], overall["timed"], overall["faster"]), (3, 3, 3))
        for side in SIDES:
            totals = overall[side]
            self.assertEqual(totals["states"], {"accepted": 3, "pending": 3})
            self.assertEqual((totals["goals"], totals["attempted"], totals["accepted"]), (6, 6, 3))
            self.assertEqual((totals["first_pass"], totals["first_unknown"]), (3, 3))
            self.assertIsNone(totals["first_fraction"])
            self.assertEqual(totals["accepted_ms"]["n"], 0)
            first = result["pairs"][0][side]
            self.assertEqual(first["goals"][1]["waited_ms"], 500)
            self.assertEqual(first["ordinary_max_wait_ms"], 140)
            self.assertIsNone(first["accepted_ms"])
        delta = result["pairs"][0]["delta"]
        self.assertEqual((delta["usable_ms"], delta["accepted"]), (-10, 0))
        self.assertIsNone(delta["accepted_ms"])

    def test_d_checks_each_ordinary_goal_on_both_sides(self):
        for index in (0, 1):
            for state in ("pending", "failed", "abandoned", "timeout", "unknown", "observer_error"):
                with self.subTest(side=SIDES[index], state=state):
                    plan, runs = sample("D")
                    plan["scope"] = "observed"
                    plan["pairs"][0]["goals"].append(21)
                    for run in runs[:2]:
                        run["goals"].append(dict(id=21, state="pending", progress_ms=50))
                    ordinary = runs[index]["goals"][2]
                    if state == "pending":
                        del ordinary["progress_ms"]
                    else:
                        ordinary["state"] = state  # Prior progress cannot erase a failure.
                    overall = replay(plan, runs)["overall"]
                    self.assertEqual(overall["decision"], "on_demand")
                    self.assertIn("ordinary_progress_unverified", overall["reasons"])
                    self.assertEqual(overall[SIDES[index]]["states"][state], 1)
                    if state != "pending":
                        self.assertIn("unfinished", overall["reasons"])

    def test_d_pending_exception_preserves_urgent_timing_and_throughput_checks(self):
        plan, runs = sample("D")
        runs[1]["goals"][1] = dict(id=11, state="pending", progress_ms=50, first_pass=False)
        self.assertIn("fewer_accepted", replay(plan, runs)["overall"]["reasons"])
        del runs[1]["goals"][0]["accepted_ms"]
        self.assertIn("missing_time", replay(plan, runs)["pairs"][0]["reasons"])
        runs[1]["goals"][0] = dict(id=1, state="pending", progress_ms=40)
        first = replay(plan, runs)["pairs"][0]
        self.assertIn("unfinished", first["reasons"])
        self.assertIsNone(first["delta"]["usable_ms"])
        runs[0]["goals"][1].update(progress_ms=301, usable_ms=None)
        with self.assertRaises(ValueError):
            replay(plan, runs)

    def test_pending_progress_still_requires_delivery_outside_d(self):
        for group in ("A", "B", "C"):
            plan, runs = sample(group)
            runs[1]["goals"][0] = dict(id=1, state="pending", progress_ms=50)
            first = replay(plan, runs)["pairs"][0]
            self.assertTrue({"unfinished", "missing_time", "first_pass_unknown"} <= set(first["reasons"]))
            self.assertIsNone(first["delta"]["usable_ms"])


if __name__ == "__main__":
    unittest.main()
