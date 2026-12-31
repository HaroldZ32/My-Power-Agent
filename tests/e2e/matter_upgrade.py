"""V25. Upgrade unchanged v0.7.1 or M71 data without replaying prior work."""
import argparse
from contextlib import ExitStack, closing
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile

from autonomy_legacy import LegacyLab, capture, verify_restore
from matter_recovery import transport_probe, wait
from model_handover import doctor
from personal_tools import model_input, turns
from roadmap_lab import BINS, nonce
from workbench_upgrade import readonly, writer


def saved(db):
    """Fields that the candidate must preserve even after replacing old grants."""
    return dict(
        decisions=db.execute("SELECT id,state,revision,body->>'review_id' FROM chat_requests "
                             "WHERE state IN ('cancelled','denied','pending') ORDER BY seq").fetchall(),
        legacy=db.execute("SELECT turns,started FROM chat_budgets ORDER BY seq").fetchall(),
        roots=db.execute("SELECT b.project,o.value->>'id',o.value->>'state' FROM work_boards b, "
                         "json_each(b.body,'$.orders') o ORDER BY b.project,o.key").fetchall(),
    )


def unchanged(db, expected):
    assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
    assert saved(db) == expected
    for table in ("work_runs", "direct_reply_scopes", "dispatch_attempts"):
        assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (0,), table
    assert db.execute("SELECT count(*) FROM order_events WHERE kind GLOB 'root_*'").fetchone() == (0,)


def migrate(lab, box, ctx):
    # Hold the real writer lock. The failed attempt must leave the original
    # mailbox readable by its writer and the same migration must be retryable.
    with closing(sqlite3.connect(box)) as locked:
        locked.execute("BEGIN IMMEDIATE")
        error = lab.invoke("agent-channel", "storage-migrate", fail=True, timeout=25)
        assert b"locked" in error.lower(), error[:180]
        locked.rollback()
    assert writer(box) == ctx["writer"]
    first = lab.cli("agent-channel", "storage-migrate")
    second = lab.cli("agent-channel", "storage-migrate")
    assert first["writable"] and first["counts"] == second["counts"]
    assert not lab.cli("agent-channel", "storage-check", bins=ctx["bins"])["writable"]
    for cmd in ("storage-migrate", "serve"):
        lab.invoke("agent-channel", cmd, bins=ctx["bins"], fail=True, timeout=12)


def capacity(lab, box, binary):
    """Apply fresh v2 dispatches only in a checkpointed disposable copy."""
    with tempfile.TemporaryDirectory(prefix="dispatch-legacy-") as tmp:
        dest = Path(tmp)
        sources = box.parent / "model-sources"
        if sources.is_dir():
            shutil.copytree(sources, dest / "model-sources", symlinks=True)
        with readonly(box) as db, closing(sqlite3.connect(dest / "copy.sqlite3")) as copy:
            db.backup(copy)
        case = "store::work::personal::tests::dispatch_v2::dispatch_v2_exhausted_legacy_appointment"
        result = subprocess.run([binary, "--exact", case, "--ignored"], cwd=dest,
                                env=dict(lab.env, MPA_V07_SNAPSHOT=tmp), stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True, timeout=60)
        if result.returncode or f"test {case} ... ok" not in result.stdout:
            raise AssertionError(result.stdout[-1900:])
        print("V07 legacy term preserved, 65 items, 25 calls, nine reversed reviews, zero work runs.")


def exercise(lab, old, stack, expected_writer=None, candidate_writer=63, dispatch_binary=None):
    ctx = capture(lab, old, stack, expected_writer)
    original = lab.root
    box = original / "state/mailbox.sqlite3"
    desk, manager = lab.apis["desk"], lab.apis["director"]
    counts = desk.posts, manager.posts
    assert manager.checked == 1
    with readonly(box) as db:
        expected = saved(db)
        assert expected["legacy"][-1][0] == 0
        assert dict((k, state) for k, state, *_ in expected["decisions"]) == ctx["decisions"]
        pending, = [(k, review) for k, state, _, review in expected["decisions"] if state == "pending"]
        policy = json.loads(db.execute("SELECT policy FROM director_manager").fetchone()[0])
        assert policy["advice_calls"] == policy["advice_used"] == 1
    doctor(lab, "--resume", ctx["pause"])
    verify_restore(lab, ctx)
    lab.select(BINS)
    lab.roots(lab.home / "check-upgrade")
    dest = lab.home / "isolated"
    assert doctor(lab, "--verify-backup", ctx["bundle"], "--digest", ctx["digest"])["verified"]
    restore = ("--restore", ctx["bundle"], "--into", dest, "--digest", ctx["digest"])
    result = doctor(lab, *restore)
    assert result["phase"] == "isolated" and doctor(lab, *restore) == result
    restored = dest / "copy/state/mailbox.sqlite3"
    assert writer(restored) == candidate_writer
    with readonly(restored) as db:
        unchanged(db, expected)
    lab.roots(original)
    migrate(lab, box, ctx)
    assert writer(box) == writer(restored)
    for _ in range(2):
        with lab.serve():
            original_turn = lab.api("secretary", **ctx["first"])
            assert original_turn["replay"] and original_turn["status"] == "done"
            assert original_turn["business"]["result"]["goal"] == ctx["draft"]
            unknown = dict(ctx["first"], request_id=nonce())
            rejected = lab.request("secretary", unknown, code=409)
            assert "upgrade_required_dispatch_v2" in str(rejected)
            page = turns(lab)
            held, = page["pending"]
            assert (held["id"], held["review_id"]) == pending
            assert "budget" not in page
            assert not any(t.get("source") == "order_result" for t in page["items"])
            # A historical open card stays visible but must not restart a
            # retired model invocation. Decisions that already ended stay final.
            history = {t["request_id"]: t for t in page["items"]}
            with readonly(box) as db:
                for card, state in ctx["decisions"].items():
                    turn, = db.execute("SELECT turn FROM chat_requests WHERE id=?", (card,)).fetchone()
                    entry = history[turn]
                    if state == "pending":
                        assert entry["status"] == "waiting" and held["turn"] == turn
                        assert entry.get("reason") == "review_required_after_upgrade"
                    else:
                        assert entry["status"] == "interrupted" and entry["reason"] == state
            if ctx["waiting"]:
                old_wait = lab.api("secretary", action="personal.receipt", request_id=ctx["waiting"])
                assert old_wait["status"] == "interrupted" and old_wait["starts"] == 1
                assert old_wait["reason"] == "review_required_after_upgrade"
                assert not old_wait["progress"].get("wake") and not old_wait["progress"].get("wait")
            assert lab.board("paused")["status"] == "paused"
            assert (desk.posts, manager.posts) == counts and manager.checked == 1
            with readonly(box) as db:
                unchanged(db, expected)
                assert db.execute("SELECT count(*) FROM personal_turns WHERE status "
                                  "IN ('queued','generating')").fetchone() == (0,)

    if dispatch_binary:
        capacity(lab, box, dispatch_binary)
        with readonly(box) as db:
            unchanged(db, expected)

    def answer(_, messages, names):
        payload = model_input(messages)
        assert payload["dispatch_protocol"] == 2 and payload["user"] == question
        return reply_marker

    # The old exhausted setting is retained only as historical evidence.
    question, reply_marker = nonce(), nonce()
    desk.script = answer
    with lab.serve():
        fresh = transport_probe(lab, question)
        done = wait(lab, "done")
        assert done["request_id"] == fresh["request_id"] and done["answer"] == reply_marker
        assert (desk.posts, manager.posts) == (counts[0] + 1, counts[1])
        with readonly(box) as db:
            unchanged(db, expected)
    print("V25 upgraded writer", ctx["writer"], "to", writer(box),
          "with old writer rejection, interrupted migration and isolated rollback.",
          "Open review retained, no replay, no unsolicited reports, one framing probe.")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    parser.add_argument("--expected-writer", type=int, choices=(54, 55))
    parser.add_argument("--candidate-writer", type=int, choices=(60, 61, 62, 63), default=63)
    parser.add_argument("--dispatch-test", type=Path, help="candidate cargo test --lib executable for V07")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-order-upgrade-") as home, ExitStack() as stack:
        exercise(LegacyLab(Path(home)), args.legacy_bin_dir.resolve(), stack, args.expected_writer,
                 args.candidate_writer, args.dispatch_test.resolve(strict=True) if args.dispatch_test else None)
