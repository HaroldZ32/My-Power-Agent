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


if __name__ == "__main__":
    unittest.main()
