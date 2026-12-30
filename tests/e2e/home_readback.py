"""Explicit V23 Codex trial. No resampling, retry, prompt template or reply simulation.

An independent agent generates one short harmless question for a concise reply,
recording its intended facts separately. The operator reviews the facts and
authorizes the exact line before running home_exit_language.py --case V23
--live --reviewed --product-home DIR --model ID with that line on stdin.
Inspect the private frames and receipt after the run to judge answer quality.
The assertions verify transport, background completion and readback only.
"""
from contextlib import contextmanager
import json
import shutil
import signal
import subprocess
import sys
import time

from harness_profiles import REPO
from personal_tools import turns
from project_protocol import records


@contextmanager
def stop_after(seconds):
    """Bound the whole local check, including tmux readiness and daemon startup."""
    def expired(*_):
        raise TimeoutError("V23 stop point")

    previous = signal.signal(signal.SIGALRM, expired)
    signal.alarm(seconds)
    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)


def check_empty(lab):
    assert records(lab, """SELECT (SELECT count(*) FROM personal_turns),
        (SELECT count(*) FROM chat_sessions), (SELECT count(*) FROM chat_calls),
        (SELECT count(*) FROM chat_requests), (SELECT count(*) FROM work_runs)""") == [(0, 0, 0, 0, 0)]


def utterance(raw):
    line = raw.removesuffix("\n")
    if not (0 < len(line) <= 160 and line.isprintable() and line == line.strip() and not line.startswith("/")):
        raise ValueError("one short printable line required")
    return line


def live(trial, lab, args):
    binary = shutil.which("codex")
    if not binary:
        raise SystemExit("Codex executable unavailable")
    try:
        with stop_after(85):
            text = utterance(sys.stdin.buffer.read(1025).decode("utf-8"))
            version = subprocess.check_output([binary, "--version"], cwd=lab.home, env=lab.env,
                                              text=True, stderr=subprocess.DEVNULL, timeout=5).strip()
            # Only the product resolves its source login. The test neither
            # reads credentials nor points HOME or CODEX_HOME at that source.
            lab.env.update(MPA_CODEX_BIN=binary, MPA_CODEX_SOURCE_HOME=str(args.product_home.resolve()),
                           MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
            with lab.serve():
                return readback(trial, lab, text, args.model, version)
    except Exception as error:
        # Terminal.wait diagnostics can contain the private question or reply.
        tb = error.__traceback__
        while tb.tb_next:
            tb = tb.tb_next
        where = f"{tb.tb_frame.f_code.co_name} line {tb.tb_lineno}"
        raise SystemExit(f"V23 stopped at {where} ({type(error).__name__}, {trial.count} frames)") from None


def only_turn(page, question, model, key=None):
    """Require an exact public turn. Never use reply text to infer completion."""
    item, = page["items"]
    assert not page["pending"] and not page.get("other_pending")
    assert item["session"] == page["session"] and item["to"] == page["peer"]["address"]
    assert item["model"]["harness"] == "codex" and item["model"]["model"] == model
    assert item["text"] == question and item["dispatch_protocol"] == 2
    assert not item.get("cancelling") and item.get("starts", 0) <= 1
    assert key is None or item["request_id"] == key
    return item


def delivered(screen, question, answer):
    # Wrapping inserts whitespace. Require the whole visible answer *after*
    # the question, not a short matching token from the prompt or header.
    def compact(s):
        return "".join(s.split())

    _, found, tail = compact(screen).partition(compact(question))
    return bool(found and compact(answer) and compact(answer) in tail)


def ledger(lab, item):
    key, session = item["request_id"], item["session"]
    assert records(lab, """SELECT request_id,status,body->>'session',body->>'starts'
        FROM personal_turns""") == [(key, "done", session, 1)]
    assert records(lab, "SELECT session FROM chat_sessions") == [(session,)]
    calls = records(lab, "SELECT turn,session,tool FROM chat_calls ORDER BY seq")
    assert all(c == (key, session, "chat_lookup") for c in calls)
    assert records(lab, """SELECT (SELECT count(*) FROM chat_requests),
        (SELECT count(*) FROM work_runs), (SELECT count(*) FROM dispatch_call_items)""") == [(0, 0, 0)]
    return len(calls)


def readback(trial, lab, text, model, version):
    # A clean control terminal must be able to quit without a turn or grant.
    check_empty(lab)
    with trial.open(lab, "zh", "zh") as tty:
        tty.say("/exit")
    check_empty(lab)
    lab.api("secretary", action="profile", role="secretary",
            version=lab.api("secretary", action="status")["version"],
            profile=dict(harness="codex", model=model))
    selected = turns(lab)["model"]
    assert selected["harness"] == "codex" and selected["model"] == model

    def wait_for(status, key=None):
        while True:
            page = turns(lab)
            if page["items"] or key:
                item = only_turn(page, text, model, key)
                assert item["status"] in ("queued", "generating", status), item["status"]
                if item["status"] == status and (key or item["progress"]["dispatch"]["phase"] == "sent"):
                    assert item["starts"] == 1 and item["seen_ms"] is None
                    return item
            time.sleep(.04 if not key else .25)

    start = time.monotonic()
    with trial.open(lab, "en", "en", 180, 48) as tty:
        check_empty(lab)
        tty.say(text)
        first = wait_for("generating")
        key = first["request_id"]
        trial.frame(tty, "first and only dispatched turn", "Read · Responding")
        tty.say("/exit")
        trial.frame(tty, "console exited while request was active", "RESTORED=0")
        exited_ms = time.time_ns() // 1_000_000
        live_turn = only_turn(turns(lab), text, model, key)
        assert live_turn["status"] == "generating" and live_turn["starts"] == 1

    done = wait_for("done", key)
    answer = done["answer"]
    sent_ms = first["progress"]["dispatch"]["sent_ms"]
    assert answer.strip() and sent_ms <= exited_ms <= done["updated_ms"]
    assert done["session"] == first["session"]
    calls = ledger(lab, done)
    with trial.open(lab, "en", "en", 180, 48) as tty:
        while True:
            screen = tty.run("capture-pane", "-p")
            if delivered(screen, text, answer) and only_turn(turns(lab), text, model, key)["seen_ms"]:
                trial.capture(screen, "saved reply read after reopening")
                break
            time.sleep(.05)
        tty.keys("C-c")
    seen = only_turn(turns(lab), text, model, key)
    assert seen["seen_ms"] is not None and seen["seen_ms"] >= done["updated_ms"]
    assert seen["answer"] == answer and ledger(lab, done) == calls
    metrics = dict(user_actions=1, host_starts=1, sessions=1, exit_requests=0,
                   background_cancellations=0, replies=1, read_only_lookups=calls)
    receipt = dict(metrics, request_id=key, harness=version, model=model, sent_ms=sent_ms,
                   exited_ms=exited_ms, completed_ms=done["updated_ms"], seen_ms=seen["seen_ms"],
                   elapsed_seconds=round(time.monotonic() - start, 3))
    with (trial.report / "receipt.json").open("x", encoding="utf-8") as out:
        json.dump(receipt, out)
    return metrics
