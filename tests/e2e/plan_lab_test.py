"""Distinguish waiting on the dispatcher from waiting on the user."""
import unittest

from plan_lab import dispatch_settled


class DispatchSnapshot(unittest.TestCase):
    def setUp(self):
        self.turn = dict(request_id="turn", status="waiting", waiting="request")
        self.request = dict(id="request", turn="turn", state="executing", kind="plan",
                            decision=dict(decision="dispatch"))

    def test_only_matching_authorized_execution_keeps_waiting(self):
        for decision in ("dispatch", "manager_execute"):
            request = dict(self.request, decision=dict(decision=decision))
            self.assertFalse(dispatch_settled(self.turn, [request]))
        self.assertTrue(dispatch_settled(dict(self.turn, status="done"), []))
        self.assertTrue(dispatch_settled(dict(self.turn, status="interrupted"), []))

    def test_manager_consultation_waits_only_for_the_same_authorized_advice(self):
        request = dict(self.request, effect=dict(action="consult_manager"), decision=dict(decision="manager_advice"))
        self.assertFalse(dispatch_settled(self.turn, [request]))
        for change in (dict(effect=dict(action="move")), dict(state="pending"), dict(id="other"),
                       dict(decision=dict(decision="approve"))):
            self.assertTrue(dispatch_settled(self.turn, [dict(request, **change)]))

    def test_pending_approval_or_unrelated_execution_reaches_the_assertions(self):
        for change in (dict(state="pending"), dict(state="deferred"), dict(decision=None),
                       dict(decision=dict(decision="approve")), dict(kind="permission"),
                       dict(id="other"), dict(turn="other")):
            with self.subTest(change=change):
                self.assertTrue(dispatch_settled(self.turn, [dict(self.request, **change)]))
        self.assertTrue(dispatch_settled(self.turn, []))
        self.assertTrue(dispatch_settled(self.turn, [self.request, dict(state="pending")]))
