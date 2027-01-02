"""Opaque protocol fixtures. No agent turns or measurements of real users."""
import copy
import unittest

from schedule_replay import _source_key, replay


def head(key, waits=0, source=None, preflight=False):
    return dict(key=key, project=key, instance=key, order=key, version=1, owner=key,
                source=source, waits=waits, preflight=preflight)


def turn(at, *heads, active=()):
    return dict(at_ms=at, attempt=str(at), actual=heads[0]["key"], heads=list(heads),
                active=None if active is None else list(active))


def page(*turns):
    return dict(format="order_turns.v1", omitted=0, turns=list(turns))


def fact(key, start=0, end=100, **kwargs):
    return dict(key=key, from_ms=start, until_ms=end, **kwargs)


class Replay(unittest.TestCase):
    def test_move_once_preserves_original_head_and_counts_the_actual_yield(self):
        baseline = head("first")
        sample = page(turn(1, baseline), turn(2, head("other"), baseline))
        first = sample["turns"][0]
        first.update(actual="next", move_once=dict(head("next"), project="first", instance="first"))
        a, b = replay(sample)["decisions"]
        self.assertEqual((a["actual"], a["suggested"]), ("next", "first"))
        self.assertEqual(a["not_adopted"], "manager_move_once")
        self.assertEqual(b["candidates"][1]["skips_before"], 1)
        first["move_once"]["instance"] = "other"
        with self.assertRaises(ValueError):
            replay(sample)

    def test_move_once_uses_the_selected_identity_and_excludes_busy_replacements(self):
        selected = dict(head("next"), instance="first", project="first")
        shifted = dict(turn(1, head("first")), actual="next", move_once=selected)
        replay(page(shifted, turn(2, selected)))
        with self.assertRaises(ValueError):
            replay(page(shifted, turn(2, dict(selected, owner="other"))))
        with self.assertRaises(ValueError):
            replay(page(shifted, turn(2, selected, active=["1"])))
        with self.assertRaises(ValueError):
            replay(page(turn(1, selected), dict(shifted, at_ms=2, attempt="2", active=["1"])))

    def test_actual_losses_trigger_third_alert_then_next_safe_slot(self):
        sample = page(*(turn(i, head(str(i), 10), head("n")) for i in range(1, 6)))
        facts = [fact(str(i), last_safe_ms=1) for i in range(1, 5)]
        before = copy.deepcopy(sample)
        result = replay(sample, observations=facts)
        self.assertEqual(sample, before)
        self.assertEqual(result, replay(sample, observations=facts))
        turns = result["decisions"]
        self.assertEqual([t["suggested"] for t in turns], ["1", "2", "3", "4", "n"])
        self.assertEqual(turns[2]["third_yield"], ["n"])
        self.assertEqual(turns[2]["deadline_conflict"], ["n"])
        self.assertEqual(turns[3]["candidates"][1]["reason"], "hard_deadline")
        self.assertEqual(turns[4]["candidates"][0]["reason"], "three_yields")
        self.assertEqual(turns[4]["candidates"][1]["observed_wait_ms"], 4)
        self.assertEqual(turns[4]["actual"], "5")
        self.assertEqual(turns[4]["would_delay"], "5")
        self.assertEqual(turns[4]["not_adopted"], "historical_rotation")

    def test_own_deadline_preserves_yields_even_against_earlier_deadlines(self):
        sample = page(*(turn(i, head(str(i), 10), head("n")) for i in range(1, 6)))
        facts = [fact(str(i), last_safe_ms=0) for i in range(1, 5)]
        facts.append(fact("n", end=5, last_safe_ms=1))
        turns = replay(sample, observations=facts)["decisions"]
        self.assertEqual([t["candidates"][1]["skips_before"] for t in turns], [0, 1, 2, 3, 4])
        self.assertEqual(turns[2]["third_yield"], ["n"])
        self.assertEqual(turns[2]["deadline_conflict"], ["n"])
        self.assertEqual(turns[3]["suggested"], "4")
        self.assertEqual(turns[3]["candidates"][1]["reason"], "hard_deadline")
        self.assertEqual(turns[4]["suggested"], "n")
        self.assertEqual(turns[4]["candidates"][0]["reason"], "three_yields")

    def test_own_equal_or_ineligible_deadline_cannot_sustain_conflict(self):
        sample = page(*(turn(i, head(str(i)), head("n")) for i in range(1, 4)))
        for middle in ([], [fact("2", last_safe_ms=1)], [fact("2", last_safe_ms=0, available=False)]):
            facts = [fact("n", last_safe_ms=1), fact("1", last_safe_ms=0),
                     *middle, fact("3", last_safe_ms=0)]
            last = replay(sample, observations=facts)["decisions"][-1]
            self.assertEqual(last["third_yield"], ["n"])
            self.assertEqual(last["deadline_conflict"], [])

    def test_longest_debt_first_when_two_heads_have_yielded_three_times(self):
        sample = page(turn(1, head("a"), head("old")),
                      *(turn(i, head(str(i)), head("new", 9), head("old")) for i in range(2, 6)))
        turns = replay(sample)["decisions"]
        self.assertEqual(turns[2]["deadline_conflict"], [])
        self.assertEqual(turns[4]["suggested"], "old")

    def test_missing_ineligible_or_changed_term_breaks_the_streak(self):
        for middle, facts in [([], []), ([head("old-term")], []),
                              ([head("n")], [fact("n", 3, 4, available=False)])]:
            sample = page(turn(1, head("a", 1), head("n")), turn(2, head("b", 1), head("n")),
                          turn(3, head("c", 1), *middle), turn(4, head("d", 1), head("n")))
            last = replay(sample, observations=facts)["decisions"][-1]
            self.assertEqual(last["suggested"], "d")
            self.assertEqual(last["candidates"][1]["skips_before"], 0)

    def test_unknown_performance_is_not_zero_and_expiry_is_exclusive(self):
        sample = page(turn(5, head("a"), head("b")))
        def decision(*facts):
            return replay(sample, observations=facts)["decisions"][0]
        proven = fact("b", accepted=3, reviewed=4)
        self.assertEqual(decision(proven)["suggested"], "a")
        self.assertEqual(decision(proven, fact("a", end=5, last_safe_ms=1,
                                               accepted=0, reviewed=1))["suggested"], "a")
        self.assertEqual(decision(proven, fact("a", accepted=0, reviewed=1))["suggested"], "b")
        rare = fact("b", alternatives=0, accepted=0, reviewed=1)
        many = fact("a", alternatives=2, accepted=1, reviewed=1)
        self.assertEqual(decision(rare, many)["suggested"], "b")
        sample["turns"][0]["heads"][0]["waits"] = 1
        self.assertEqual(decision(rare, many)["suggested"], "a")

    def test_verified_pool_occupancy_unknown_capacity_and_backoff(self):
        pools, heads, facts = [], [], []
        for key, group in (("a", 7), ("b", 7), ("c", 9)):
            ref = dict(kind="pi", source_id=key * 32, revision=1)
            pools.append(dict(source_ref=ref, provider="provider", pool=group, from_ms=0, until_ms=10))
            heads.append(head(key, source=_source_key(("pi", key * 32, 1))))
            facts.append(fact(key, provider="provider"))
        a, b, c = heads
        sample = page(turn(1, a), turn(2, b, c, head("unknown"), active=["1"]),
                      turn(3, c, head("unknown")), turn(4, c), turn(5, c, active=None))
        limits = [dict(pool=9, from_ms=3, until_ms=4)]
        result = replay(sample, observations=facts, pools=pools, limits=limits)
        self.assertIsNone(result["balance"])
        turns = result["decisions"]
        self.assertEqual([t["suggested"] for t in turns], ["a", "c", None, "c", None])
        self.assertEqual([r["reason"] for r in turns[1]["candidates"]],
                         ["shared_pool_busy", None, "unresolved_load"])
        self.assertEqual(turns[2]["candidates"][0]["reason"], "rate_limited")
        self.assertEqual(turns[2]["candidates"][0]["backoff_until_ms"], 4)
        self.assertEqual(turns[4]["not_adopted"], "no_eligible_head")
        unknown = [dict(pool=None, from_ms=2, until_ms=3)]
        decisions = replay(sample, observations=facts, pools=pools, limits=unknown)["decisions"]
        self.assertEqual([t["suggested"] for t in decisions[1:3]], [None, "c"])
        expired = [fact("a", end=2, provider="provider"), *facts[1:]]
        self.assertIsNone(replay(sample, observations=expired, pools=pools)["decisions"][1]["suggested"])
        pools.append(dict(pools[2], pool=10))
        result = replay(sample, observations=facts, pools=pools)
        self.assertEqual(result["decisions"][1]["candidates"][1]["reason"], "conflicting_pool")

    def test_observations_cannot_add_candidates_change_owner_or_skip_preflight(self):
        sample = page(turn(1, head("a", preflight=True)))
        self.assertIsNone(replay(sample, observations=[fact("a", available=True)])
                          ["decisions"][0]["suggested"])
        for facts in ([fact("b")], [fact("a", owner="b")], [fact("a"), fact("a")]):
            with self.assertRaises(ValueError):
                replay(sample, observations=facts)
        with self.assertRaises(ValueError):
            replay(page(turn(1, head("x")), turn(1, head("y"))))

    def test_reject_contradictory_seat_identity_active_owner_and_invalid_limit(self):
        old = head("n")
        for field in ("instance", "project", "order", "version", "owner", "source"):
            changed = dict(old, **{field: 2 if field == "version" else "other"})
            with self.subTest(field=field), self.assertRaises(ValueError):
                replay(page(turn(1, head("a"), old), turn(2, changed)))
        with self.assertRaises(ValueError):
            replay(page(turn(1, old), turn(2, head("a"), dict(head("b"), owner="n"), active=["1"])))
        with self.assertRaises(ValueError):
            replay(page(turn(1, old)), limits=[dict(pool=0, from_ms=0, until_ms=2)])

    def test_cross_project_contention_uses_actual_claims_and_fresh_seat_evidence(self):
        pools, heads, facts = [], {}, []

        def seat(project, owner, number, group, *keys, waits=0):
            ref = dict(kind="pi", source_id=f"{number:032x}", revision=1)
            pools.append(dict(source_ref=ref, provider="vendor", pool=group, from_ms=0, until_ms=20))
            for key in keys:
                heads[key] = dict(head(key, waits, _source_key(("pi", ref["source_id"], 1))),
                                  project=project, instance=project, owner=owner)
                facts.append(fact(key, provider="vendor"))

        seat("software", "expert", 1, 7, "s1", "s2", "s3", waits=3)
        seat("procurement", "buyer", 2, 7, "p")
        seat("repair", "fixer", 3, 9, "r1", "r2", "r3", "r4", "r5", "r6")
        for f in facts:
            if f["key"] in ("r1", "r2", "r3"):
                f["last_safe_ms"] = 1
            if f["key"] == "p":
                f["last_safe_ms"] = 7
        p, s1, s2, unknown = heads["p"], heads["s1"], heads["s2"], head("u")
        # A new appointment has no provider or deadline evidence of its own.
        successor = dict(p, key="next", owner="replacement")
        sample = page(*(turn(i, heads[f"r{i}"], p) for i in range(1, 4)),
                      turn(4, s1, p, unknown),
                      turn(5, heads["r4"], p, unknown, active=["4"]),
                      turn(6, heads["r5"], s2, p, unknown),
                      turn(7, s2, p, unknown),
                      turn(8, unknown, successor, dict(heads["r6"], waits=1)),
                      turn(9, heads["s3"], successor, active=["8"]))
        evidence = dict(page=sample, observations=facts, pools=pools,
                        limits=[dict(pool=7, from_ms=6, until_ms=7)])
        before = copy.deepcopy(evidence)
        result = replay(**evidence)
        self.assertEqual(evidence, before)
        self.assertEqual(result, replay(**evidence))
        self.assertEqual(result["mode"], "offline")
        self.assertIsNone(result["balance"])
        turns = result["decisions"]
        self.assertEqual([t["suggested"] for t in turns],
                         ["r1", "r2", "r3", "p", "r4", "r5", "p", "r6", None])
        self.assertEqual(turns[2]["deadline_conflict"], ["p"])
        self.assertEqual(turns[3]["would_delay"], "s1")
        self.assertEqual(turns[3]["candidates"][0]["reason"], "three_yields")
        self.assertEqual([r["reason"] for r in turns[4]["candidates"]],
                         [None, "shared_pool_busy", "unresolved_load"])
        self.assertEqual([r["reason"] for r in turns[5]["candidates"]],
                         [None, "rate_limited", "rate_limited", "rate_limited"])
        self.assertEqual(turns[6]["candidates"][1]["skips_before"], 0)
        new = turns[7]["candidates"][1]
        self.assertEqual((new["skips_before"], new["observed_wait_ms"]), (0, 0))
        self.assertIsNone(new["risk_ms"])
        self.assertIsNone(new["pool"])
        # The actual unknown pool, not hypothetical pool 9, blocks pool 7.
        self.assertEqual(turns[7]["actual"], "u")
        self.assertEqual([r["reason"] for r in turns[8]["candidates"]], ["unresolved_load"] * 2)


if __name__ == "__main__":
    unittest.main()
