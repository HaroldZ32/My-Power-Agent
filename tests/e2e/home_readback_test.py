"""V23 argument and evidence checks. No host, model or login access."""
from contextlib import redirect_stderr
import io
import secrets
import tempfile
import unittest

from home_exit_language import options
from home_readback import delivered, only_turn, utterance


class LiveReadback(unittest.TestCase):
    def test_needs_explicit_live_and_operator_review(self):
        with tempfile.TemporaryDirectory() as scratch, redirect_stderr(io.StringIO()):
            args = ["--case", "V23", "--product-home", scratch, "--model", "test"]
            self.assertTrue(options(args + ["--live", "--reviewed"]).live)
            self.assertFalse(options(["--case", "V23", "--offline"]).live)
            for flags in ([], ["--live"], ["--reviewed"], ["--li", "--reviewed"],
                          ["--live", "--rev"], ["--offline", "--live", "--reviewed"],
                          ["--live", "--reviewed", "--case", "V24"]):
                with self.subTest(flags=flags), self.assertRaises(SystemExit):
                    options(args + flags)

    def test_stdin_is_one_exact_nonempty_line(self):
        value = secrets.token_hex(24)
        self.assertEqual(utterance(value + "\n"), value)
        for invalid in ("", "\n", value + "\n\n", value + "\n" + value, value * 4,
                        "/" + value, " " + value, value + "\t", value + "\x1b"):
            with self.assertRaises(ValueError):
                utterance(invalid)

    def test_frame_needs_visible_reply_after_question_including_wraps(self):
        a, b = secrets.token_hex(16), secrets.token_hex(16)
        self.assertFalse(delivered(a, a, a))
        self.assertFalse(delivered(b + "\n" + a, a, b))
        self.assertFalse(delivered(a + "\n" + b[:-1], a, b))
        self.assertTrue(delivered(a + "\n" + b[:8] + "\n" + b[8:], a, b))

    def test_turn_rejects_extra_launch_cancellation_and_changed_scope(self):
        value = secrets.token_hex(16)
        row = dict(session="s", to={"id": "1"}, model=dict(harness="codex", model="m"),
                   text=value, dispatch_protocol=2, starts=1, request_id="k")
        page = dict(items=[row], peer=dict(address=row["to"]), session="s", pending=[])
        self.assertIs(only_turn(page, value, "m", "k"), row)
        for change in (dict(starts=2), dict(cancelling=True), dict(session="t"),
                       dict(request_id="extra"), dict(to={"id": "2"}), dict(text=value + "x")):
            with self.assertRaises(AssertionError):
                only_turn(dict(page, items=[row | change]), value, "m", "k")
        with self.assertRaises(ValueError):
            only_turn(dict(page, items=[row, row]), value, "m", "k")


if __name__ == "__main__":
    unittest.main()
