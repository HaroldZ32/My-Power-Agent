"""W24 structured protocol tests. Disposable state and no model calls."""
from copy import deepcopy
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from attempt_usage import zstd
from daily_observation import sample
from schedule_replay import replay


def source(kind, number):
    return dict(kind=kind, source_id=f"{number:032x}", revision=2)


def pool(number, group, **period):
    return dict(source_ref=source("pi", number), provider="vendor", pool=group,
                from_ms=period.get("start", 1), until_ms=period.get("end", 50))


def pi_event(key, usage, **details):
    return dict(type="message", id=key,
                message=dict(role="assistant", provider="vendor", model="actual",
                             usage=usage, **details))


def codex_event(total, cached):
    usage = dict(input_tokens=total - 1, cached_input_tokens=cached, output_tokens=1,
                 total_tokens=total)
    info = dict(total_token_usage=usage, last_token_usage=dict(total_tokens=10000))
    return dict(type="event_msg", payload=dict(type="token_count", info=info))


class AttemptUsage(unittest.TestCase):
    def setUp(self):
        lab = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(lab.cleanup)
        self.root = Path(lab.name)
        self.mailbox = self.root / "state/mailbox.sqlite3"
        self.mailbox.parent.mkdir()
        self.db = sqlite3.connect(self.mailbox, isolation_level=None)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE project_instances(project,uid,memory_key);
            CREATE TABLE person_profiles(agent,identity);
            CREATE TABLE work_runs(id,project,owner,order_id,started_ms,ended_ms);
            CREATE TABLE order_attempts(run,uid,order_id,round,owner,identity,input_version,
                                       started_ms,ended_ms,state);
            CREATE TABLE run_environments(run,claim,host,session);
            INSERT INTO project_instances VALUES('project','instance','abc');
            INSERT INTO person_profiles VALUES('61','actor');
        """)

    def run_report(self, pools=None):
        before = self.mailbox.read_bytes()
        result = sample(self.root, attempt_usage=True, pools=[] if pools is None else pools)
        self.assertEqual(self.mailbox.read_bytes(), before)
        out = json.dumps(result)
        for excluded in ["private", "external-", "actor", "sk-", self.root.name, "session-meta"]:
            self.assertNotIn(excluded, out)
        return result

    def recorded_turn(self, n, ref=None):
        """Produce the Rust recorder's identifiers independently of the sampler."""
        run, order = f"{n:032x}", f"WO-{n:020x}"
        self.db.execute("UPDATE order_attempts SET order_id=? WHERE run=?", (order, run))
        self.db.execute("UPDATE work_runs SET order_id=? WHERE id=?", (order, run))
        source = None
        if ref:
            raw = json.dumps([ref["kind"], ref["source_id"], ref["revision"]], separators=(",", ":"))
            source = sha256(raw.encode()).hexdigest()
        head = dict(key=str(n), project="project", instance="instance", owner="61", order=order,
                    version=1, source=source, waits=0, preflight=False)
        attempt = sha256(f"order_attempt:{run}".encode()).hexdigest()[:32]
        return dict(at_ms=9, attempt=attempt, actual=head["key"], heads=[head], active=[])

    def attempt(self, harness, n, events=(), *, ref=None, ext=None, path_id=False):
        run = f"{n:032x}"
        ext = ext or f"external-{n}"
        # A restarted attempt deliberately has the same order, round and owner.
        self.db.execute("INSERT INTO order_attempts VALUES(?, 'instance','order',1,'61','actor',2,11,31,'completed')",
                        (run,))
        self.db.execute("INSERT INTO work_runs VALUES(?, 'project','61','order',10,30)", (run,))
        claim = dict(instance="instance", owner_identity="actor", order_version=2, harness=harness,
                     source_ref=ref, requested_model="requested", quota_pool=120, secret="private")
        transport = {"pi": "pi-stdio", "codex": "app-server"}.get(harness, "acp")
        host = dict(version="1.0", transport=transport)
        session = dict(model="vendor/actual", effort="high", effort_status="verified")
        self.db.execute("INSERT INTO run_environments VALUES(?,?,?,?)",
                        (run, json.dumps(claim), json.dumps(host), json.dumps(session)))
        base = self.root / "data/work-hosts/project/abc"
        if ref:
            base = base / "model-sources" / ref["source_id"] / str(ref["revision"])
        base = base / "runtime" / harness
        if harness != "codex":
            base /= "project"
        base /= "61/captain"
        directory = base / "agent" if harness == "pi" else base
        meta = directory / "session-meta" / (run + ".json")
        meta.parent.mkdir(parents=True, exist_ok=True)
        cwd = str(self.root / "workspace" / run)
        if harness == "pi":
            path = base / "sessions" / (run + ".jsonl")
            events = [dict(type="session", id=ext), *events]
        elif harness == "codex":
            path = base / "sessions/2026/11" / f"rollout-{run}.jsonl"
            events = [dict(type="session_meta", payload=dict(id=ext, model_provider="vendor")),
                      dict(type="turn_context", payload=dict(model="actual")), *events]
        elif harness == "dsh":
            encoded = "-" + cwd.replace("/", "-") + "--"
            path = base / "home/sessions" / encoded / ext / "session.v4.jsonl.zstd"
        else:
            return
        meta.write_text(json.dumps(dict(session_id=run, role="captain", working_dir=cwd,
                                        system_prompt="private", external_session_id=str(path) if path_id else ext)))
        path.parent.mkdir(parents=True, exist_ok=True)
        data = "".join(json.dumps(e) + "\n" for e in events).encode()
        path.write_bytes(zstd.compress(data) if harness == "dsh" and zstd else data)
        return path, meta

    @unittest.skipUnless(zstd, "requires compression.zstd")
    def test_dsh_message_deltas_missing_interruption_and_ambiguous_seq(self):
        def event(seq, n):
            usage = dict(inputTokens=n, outputTokens=2, cacheReadTokens=4, cacheWriteTokens=0,
                         totalTokens=n + 6) if n else None
            message = dict(source=dict(kind="model", provider="vendor", model="actual"), text="private")
            return dict(type="assistant/message", seq=seq, time=seq,
                        data=dict(message=message, turn=1, step=seq, usage=usage, interrupted=not n))

        path, _ = self.attempt("dsh", 1, [event(1, 9), event(2, 4), event(1, 9), event(3, None)],
                               ref=source("dsh", 26))
        self.attempt("dsh", 2, [event(1, 9), event(1, 8)])
        before = path.read_bytes()
        result = self.run_report()
        self.assertEqual(before, path.read_bytes())
        first, second = result["attempts"]
        self.assertEqual(first["status"], "partial")
        self.assertEqual(first["mode"], "delta")
        self.assertEqual(second["reason"], "inconsistent_event")
        [group] = result["by_provider"]
        self.assertEqual(group["events"], 3)
        self.assertEqual(group["observed"], dict(input=13, output=4, cacheRead=8,
                                                 cacheWrite=0, totalTokens=25))
        self.assertEqual(set(group["coverage"].values()), {2})
        [fact] = first["groups"]
        self.assertTrue(fact["matches_host"])
        self.assertFalse(fact["matches_request"])
        self.assertIsNone(fact["pool"])
        self.assertEqual(first["run_ms"], 20)
        self.assertEqual(result["coverage"]["attempts"], 2)
        self.assertEqual(result["coverage"]["with_counts"], 1)
        self.assertEqual(result["coverage"]["with_all_reported_totals"], 0)
        path.write_bytes(b"invalid")
        self.assertEqual(self.run_report()["attempts"][0]["status"], "unreadable")

    def test_pi_duplicate_and_credential_free_events_unknowns_and_explicit_zero(self):
        event = pi_event("same", dict(input=2, output=0, cacheRead=True, totalTokens=2, pool=91))
        self.attempt("pi", 1, [event, event], path_id=True)
        self.attempt("pi", 2, [event, pi_event("same", dict(input=2, output=False, totalTokens=2))])
        self.attempt("pi", 3, [pi_event("same", dict(input=0, totalTokens=0), stopReason="aborted")])
        unsafe = pi_event("other", None)
        unsafe["message"].update(provider="sk-private", model="https://private")
        self.attempt("pi", 4, [unsafe])
        result = self.run_report()
        self.assertEqual([r["status"] for r in result["attempts"]],
                         ["reported_totals", "conflict", "missing", "missing"])
        first, _, _, last = result["attempts"]
        [group] = first["groups"]
        self.assertEqual(group["events"], 1)
        self.assertIsNone(group["observed"]["cacheRead"])
        self.assertEqual(group["observed"]["output"], 0)
        self.assertIsNone(last["groups"][0]["provider"])
        self.assertIsNone(last["groups"][0]["model"])

    def test_conflicting_native_values_are_checked_before_count_normalization(self):
        for i, (before, after) in enumerate([
                ({"cacheRead": True}, {"cacheRead": False}),
                ({"cacheRead": True}, {"cacheRead": 1}),
                ({"cacheRead": 1.0}, {"cacheRead": 1}),
                ({"cacheRead": None}, {}),
                ({"cacheRead": -2}, {"cacheRead": -3})], 1):
            self.attempt("pi", i, [pi_event("same", dict(totalTokens=7, **value))
                                   for value in (before, after)])
        self.attempt("pi", 6, [pi_event("same", dict(totalTokens=0), stopReason=reason)
                               for reason in ("stop", "aborted")])
        result = self.run_report()
        self.assertEqual(result["coverage"]["by_status"], {"conflict": 6})
        self.assertEqual(result["by_provider"], [])
        for attempt in result["attempts"]:
            self.assertEqual(attempt["reason"], "inconsistent_event")

    def test_codex_latest_cumulative_only_and_cache_regression(self):
        start = codex_event(10, 3)
        self.attempt("codex", 1, [start, codex_event(12, 4), codex_event(12, 4)])
        self.attempt("codex", 2, [start, codex_event(15, 2)])
        self.attempt("codex", 3, [start, dict(type="turn_context", payload=dict(model="other")),
                                  codex_event(15, 4)])
        result = self.run_report()
        first, second, third = result["attempts"]
        self.assertEqual(first["mode"], "cumulative")
        self.assertEqual(second["reason"], "cumulative_regression")
        self.assertEqual(third["reason"], "cumulative_model_change")
        [group] = result["by_provider"]
        self.assertEqual(group["observed"], dict(input=11, output=1, cacheRead=4,
                                                 cacheWrite=None, totalTokens=12))
        self.assertEqual(group["coverage"]["cacheWrite"], 0)

    def test_codex_missing_final_values_are_not_filled_from_an_earlier_snapshot(self):
        start, later, gap = codex_event(10, 3), codex_event(15, 4), codex_event(0, 0)
        del later["payload"]["info"]["total_token_usage"]["total_tokens"]
        gap["payload"]["info"] = None
        self.attempt("codex", 1, [start, later])
        self.attempt("codex", 2, [start, gap])
        self.attempt("codex", 3, [start, gap, codex_event(11, 2)])
        broken = codex_event(100, 3)
        broken["payload"]["info"]["total_token_usage"]["total_tokens"] = 1
        self.attempt("codex", 4, [broken])
        self.attempt("codex", 5, [codex_event(7, 7)])
        result = self.run_report()
        first, second, third, fourth, fifth = result["attempts"]
        self.assertEqual(first["status"], "partial")
        self.assertEqual(second["status"], "missing")
        self.assertEqual(third["reason"], "cumulative_regression")
        self.assertEqual([fourth["reason"], fifth["reason"]], ["inconsistent_snapshot"] * 2)
        self.assertEqual(set(second["groups"][0]["observed"].values()), {None})
        [group] = result["by_provider"]
        self.assertEqual(group["observed"], dict(input=14, output=1, cacheRead=4,
                                                 cacheWrite=None, totalTokens=None))
        self.assertEqual((group["events"], group["coverage"]["totalTokens"]), (4, 2))
        self.assertEqual(result["coverage"]["with_counts"], 1)

    def test_codex_model_change_is_ambiguous_even_without_a_counter_on_both_sides(self):
        change = dict(type="turn_context", payload=dict(model="other"))
        count = codex_event(6, 2)
        gap = dict(type="event_msg", payload=dict(type="token_count", info=None))
        for n, events in enumerate([[change, count], [gap, change, count], [count, change],
                                    [count, change, gap]], 1):
            self.attempt("codex", n, events)
        result = self.run_report()
        self.assertEqual(result["by_provider"], [])
        self.assertEqual([a["reason"] for a in result["attempts"]], ["cumulative_model_change"] * 4)

    def test_pi_id_and_path_share_an_index_and_missing_id_is_distinct(self):
        event = pi_event("seq", dict(totalTokens=3))
        for n, path_id in enumerate([True, False, False, True], 1):
            self.attempt("pi", n, [event], path_id=path_id, ext="one" if n < 3 else "two")
        saved, _ = self.attempt("pi", 5, [event], path_id=True)
        saved.with_name("copy.jsonl").write_bytes(saved.read_bytes())
        for n, harness in enumerate(["pi", "codex"], 6):
            path, _ = self.attempt(harness, n)
            path.unlink()
        result = self.run_report()
        self.assertEqual(result["by_provider"], [])
        self.assertEqual([a["status"] for a in result["attempts"]], ["conflict"] * 5 + ["missing_file"] * 2)

    def test_a_second_binding_revokes_credit_even_if_its_session_directory_is_gone(self):
        first = pi_event("seq", dict(totalTokens=4))
        self.attempt("pi", 1, [first], ext="shared", path_id=True)
        path, _ = self.attempt("pi", 2, [first], ext="shared", ref=source("pi", 4))
        path.unlink()
        path.parent.rmdir()
        result = self.run_report()
        self.assertEqual([a["reason"] for a in result["attempts"]], ["shared_session"] * 2)
        self.assertEqual(result["by_provider"], [])

    def test_lab_mailbox_aliases_cannot_supply_a_snapshot(self):
        sidecar = self.mailbox.with_suffix(".sqlite3-wal")
        sidecar.symlink_to(self.mailbox)
        with self.assertRaisesRegex(ValueError, "sidecar"):
            sample(self.root, attempt_usage=True)
        sidecar.unlink()
        (self.root / "copy").hardlink_to(self.mailbox)
        with self.assertRaisesRegex(ValueError, "mailbox"):
            sample(self.root, attempt_usage=True)

    def test_reassigned_person_is_unknown_and_never_opens_live_sessions(self):
        self.attempt("pi", 1, [pi_event("seq", dict(totalTokens=4))])
        before = self.run_report()["attempts"][0]
        self.db.execute("UPDATE person_profiles SET identity='replacement'")
        with patch("attempt_usage.session_file", side_effect=AssertionError("unexpected host read")):
            [after] = self.run_report()["attempts"]
        self.assertEqual(before["attempt"], after["attempt"])
        self.assertEqual(after["status"], "unbound")
        self.assertEqual(after["groups"], [])
        for field in ("host_version", "harness", "requested_model", "host_model", "run_ms"):
            self.assertIsNone(after[field])

    def test_ambiguous_runs_and_invalid_run_ids_keep_distinct_denominator_rows(self):
        self.attempt("pi", 1, [pi_event("seq", dict(totalTokens=9))])
        self.db.execute("INSERT INTO order_attempts SELECT * FROM order_attempts")
        self.attempt("pi", 2)
        self.db.execute("INSERT INTO work_runs SELECT * FROM work_runs WHERE id=?", (f"{2:032x}",))
        for run in ["", "", None, None]:
            self.db.execute("INSERT INTO order_attempts VALUES(?, 'instance','order',1,'61','actor',2,11,31,'unknown')",
                            (run,))
        with patch("attempt_usage.session_file", side_effect=AssertionError("unexpected host read")):
            first = self.run_report()
            self.assertEqual(first, self.run_report())
        self.assertEqual(len({a["attempt"] for a in first["attempts"]}), 7)
        self.assertEqual(first["coverage"]["by_status"], {"conflict": 3, "unbound": 4})
        self.assertEqual(first["by_provider"], [])

    def test_redacted_native_labels_cannot_hide_conflicts_or_escape_in_host_fields(self):
        one, two = [pi_event("same", dict(totalTokens=4)) for _ in range(2)]
        one["message"].update(provider="AKIAredacted", model="vendor/AIzaRedacted")
        two["message"].update(provider="ASIAredacted", model="vendor/AIzaRedacted")
        self.attempt("pi", 1, [one, two])
        self.attempt("pi", 2, [one])
        self.db.execute("""UPDATE run_environments SET
             claim=json_set(claim,'$.requested_model','vendor/AKIAredacted'),
             host=json_set(host,'$.version','github_pat_redacted'),
             session=json_set(session,'$.model','ASIAredacted','$.effort','hf_redacted')""")
        self.db.execute("UPDATE order_attempts SET order_id='AKIAredacted'")
        self.db.execute("UPDATE work_runs SET order_id='AKIAredacted'")
        result = self.run_report()
        self.assertNotIn("redacted", json.dumps(result).lower())
        self.assertEqual(result["attempts"][0]["reason"], "inconsistent_event")
        [group] = result["by_provider"]
        self.assertIsNone(group["provider"])
        self.assertIsNone(group["model"])
        self.assertEqual(group["observed"]["totalTokens"], 4)

    def test_pool_requires_exact_source_version_provider_and_whole_run(self):
        event = pi_event("same", dict(totalTokens=4))
        for i in range(1, 8):
            self.attempt("pi", i, [event], ref=source("pi", i))
        self.assertIsNone(self.run_report()["by_provider"][0]["pool"])
        wrong = pool(4, 5)
        wrong["source_ref"]["revision"] += 1
        pools = [pool(1, 3), pool(2, 3), pool(3, 4), wrong, pool(5, 8, end=30),
                 dict(pool(6, 9), provider="other"), pool(7, 9), pool(7, 10, start=20)]
        result = self.run_report(pools)
        self.assertEqual([(g["pool"], g["observed"]["totalTokens"]) for g in result["by_provider"]],
                         [(3, 8), (4, 4), (None, 16)])
        self.assertEqual(result["attempts"][-1]["groups"][0]["pool_basis"], "conflict")
        self.assertIsNone(result["balance"])
        self.assertIsNone(result["price_unit"])
        self.assertIsNone(result["cost"])
        self.assertNotIn(source("pi", 1)["source_id"], json.dumps(result))
        with self.assertRaises(ValueError):
            self.run_report([dict(pool(1, 3), token="private")])

    def test_cli_repeated_sampling_uses_stable_distinct_attempts_and_explicit_bindings(self):
        for i in (1, 2):
            self.attempt("pi", i, [pi_event("seq", dict(totalTokens=4))], ref=source("pi", 9))
        first = self.run_report()
        keys = [row["attempt"] for row in first["attempts"]]
        self.assertEqual(len(set(keys)), 2)
        self.assertEqual(first, self.run_report())
        command = [sys.executable, "-B", str(Path(__file__).with_name("daily_observation.py")),
                   "--attempt-usage", "--verified-pools-stdin", str(self.root)]
        child = subprocess.run(command, input=json.dumps([pool(9, 11)]), text=True,
                               capture_output=True, check=True, timeout=5)
        result = json.loads(child.stdout)
        self.assertEqual([row["attempt"] for row in result["attempts"]], keys)
        [combined] = result["by_provider"]
        self.assertEqual(combined["pool"], 11)
        self.assertEqual(combined["observed"]["totalTokens"], 8)
        rejected = subprocess.run(command, input="null", text=True, capture_output=True, timeout=5)
        self.assertEqual(rejected.returncode, 2)
        self.assertEqual(rejected.stdout, "")
        with self.assertRaises(ValueError):
            sample(self.root, attempt_usage=True, pools=None)

    def test_claim_metering_is_retrospective_and_uses_only_the_actual_selection(self):
        ref = source("pi", 9)
        delta = pi_event("one", dict(output=2, totalTokens=7))
        alternate = deepcopy(delta)
        alternate["message"]["model"] = "alternate"
        self.attempt("pi", 1, [alternate, alternate], ref=ref)
        self.db.execute("UPDATE run_environments SET session=json_set(session,'$.model','vendor/alternate') WHERE run=?",
                        (f"{1:032x}",))
        self.attempt("codex", 2, [codex_event(11, 2), codex_event(9, 2)])
        self.attempt("codex", 3, [codex_event(7, 2), codex_event(10, 4)])
        self.attempt("pi", 4, [pi_event("one", None)])
        self.attempt("pi", 5, [delta])
        self.attempt("pi", 6, [delta])
        self.attempt("pi", 7, [pi_event("one", dict(output=0, totalTokens=0))])
        self.db.execute("UPDATE order_attempts SET state='interrupted' WHERE run=?", (f"{5:032x}",))
        self.db.execute("UPDATE run_environments SET session=json_set(session,'$.model','other') WHERE run=?",
                        (f"{6:032x}",))
        turns = [self.recorded_turn(i, ref if i == 1 else None) for i in range(1, 8)]
        selected = turns[0]["heads"][0]
        original = dict(selected, key="old", owner="62", order=f"WO-{99:020x}", source=None)
        turns[0].update(heads=[original], move_once=selected)
        turns[2]["heads"].insert(0, dict(original, key="other", project="other", instance="other", owner="61"))
        page = dict(format="order_turns.v1", omitted=2, turns=turns)
        pools = [pool(9, 7)]
        usage = self.run_report(pools)
        usage["attempts"][0]["groups"][0]["extraneous"] = "private"
        evidence = dict(page=page, pools=pools, usage=usage)
        before = deepcopy(evidence)
        result = replay(**evidence)
        self.assertEqual(before, evidence)
        command = [sys.executable, "-B", str(Path(__file__).with_name("schedule_replay.py"))]
        child = subprocess.run(command, input=json.dumps(evidence), text=True,
                               capture_output=True, check=True, timeout=5)
        self.assertEqual(json.loads(child.stdout), result)
        linked = result.pop("usage")
        self.assertEqual(result, replay(page, pools=pools))
        self.assertEqual(result["decisions"][0]["suggested"], "old")
        self.assertEqual(result["decisions"][2]["suggested"], "other")
        self.assertNotIn("private", json.dumps(linked))
        self.assertNotIn(ref["source_id"], json.dumps(linked))
        self.assertEqual(linked["coverage"], dict(
            turns=7, attempts=7, by_join={"matched": 7}, with_counts=5, with_all_reported_totals=5,
            with_verified_pool=1, with_corroborated_output=2))
        first, regressed, last, missing, stopped, other, zero = linked["claims"]
        [group] = first["groups"]
        self.assertEqual((group["observed"]["totalTokens"], group["events"], group["pool"]), (7, 1, 7))
        self.assertTrue(group["matches_host"])
        self.assertFalse(group["matches_request"])
        self.assertTrue(first["corroborated_output"])
        self.assertEqual((regressed["meter_status"], regressed["groups"]), ("conflict", []))
        self.assertEqual(last["groups"][0]["observed"]["totalTokens"], 10)
        self.assertIsNone(last["groups"][0]["pool"])
        self.assertTrue(last["corroborated_output"])
        self.assertEqual([c["groups"][0]["model"] for c in linked["claims"] if c["corroborated_output"]],
                         ["alternate", "actual"])
        self.assertIsNone(missing["groups"][0]["observed"]["output"])
        self.assertEqual(stopped["attempt_state"], "interrupted")
        self.assertFalse(other["groups"][0]["matches_host"])
        self.assertEqual(zero["groups"][0]["observed"]["output"], 0)
        self.assertFalse(any(c["corroborated_output"] for c in [missing, stopped, other, zero]))
        self.assertIsNone(replay(page, usage=usage)["usage"]["claims"][0]["groups"][0]["pool"])
        mismatch = replay(page, usage=usage, pools=[pool(9, 8)])["usage"]["claims"][0]["groups"][0]
        self.assertEqual((mismatch["pool"], mismatch["pool_basis"]), (None, "conflict"))

    def test_unverifiable_claims_keep_the_denominator_and_cannot_supply_usage(self):
        ref = source("pi", 2)
        self.attempt("pi", 1, [pi_event("event", dict(output=2))], ref=ref)
        turn = self.recorded_turn(1, ref)
        page = dict(format="order_turns.v1", omitted=0, turns=[turn])
        usage = self.run_report()
        [row] = usage["attempts"]

        def check(reason, sample, records):
            result = replay(sample, usage=dict(usage, attempts=records))["usage"]
            self.assertEqual(result["coverage"]["by_join"], {reason: 1})
            self.assertEqual(result["coverage"]["with_counts"], 0)
            self.assertNotIn("groups", result["claims"][0])

        for field, wrong in dict(instance="past", project="other", version=2, owner="62",
                                 order=f"WO-{2:020x}", source=None).items():
            changed = deepcopy(page)
            changed["turns"][0]["heads"][0][field] = wrong
            with self.subTest(field=field):
                check("mismatch", changed, [row])
        check("absent", page, [])
        check("ambiguous", page, [row, row])
        check("invalid_time", page, [dict(row, run_started_ms=8)])
        check("unbound", page, [dict(row, claim_key=None)])
        self.db.execute("UPDATE run_environments SET claim=json_remove(claim,'$.source_ref')")
        with patch("attempt_usage.session_file", side_effect=AssertionError("unexpected host read")):
            check("unbound", page, self.run_report()["attempts"])
        with self.assertRaises(ValueError):
            replay(page, usage=dict(usage, attempts=[dict(row, status="reported_totals")]))
        with self.assertRaises(ValueError):
            replay(page, usage=dict(usage, attempts=[dict(row, groups=row["groups"] * 2)]))

    def test_pi_absolute_path_can_use_the_explicit_lab_alias_only(self):
        path, meta = self.attempt("pi", 1, [pi_event("seq", dict(totalTokens=3))], path_id=True)
        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        external = str(alias / path.relative_to(self.root))
        meta.write_text(json.dumps(dict(json.loads(meta.read_text()), external_session_id=external)))
        self.assertEqual(sample(alias, attempt_usage=True)["coverage"]["with_counts"], 1)
        self.assertEqual(self.run_report()["coverage"]["with_counts"], 0)

    def test_data_alias_before_and_during_session_read_is_rejected(self):
        self.attempt("pi", 1, [pi_event("seq", dict(totalTokens=3))])
        data, moved, original = self.root / "data", self.root / "moved", os.open

        def swap(name, flags, *args, **kwargs):
            if name == "data" and not moved.exists():
                data.rename(moved)
                data.symlink_to(moved, target_is_directory=True)
            return original(name, flags, *args, **kwargs)

        with patch("lab_session.os.open", side_effect=swap):
            self.assertEqual(self.run_report()["coverage"]["by_status"], {"unreadable": 1})
        with self.assertRaisesRegex(ValueError, "aliases"):
            sample(self.root, attempt_usage=True)

    def test_file_swap_after_lookup_cannot_open_a_link_or_block_on_a_pipe(self):
        original = os.open
        paths = [self.attempt("pi", n, [pi_event("seq", dict(totalTokens=3))])[0] for n in (1, 2)]
        opens = {path.name: 0 for path in paths}

        def swap(name, flags, *args, **kwargs):
            if name in opens:
                opens[name] += 1
                if opens[name] == 2:
                    self.assertTrue(flags & os.O_NONBLOCK)
                    self.assertTrue(flags & os.O_NOFOLLOW)
                    path = next(p for p in paths if p.name == name)
                    moved = path.with_suffix(".moved")
                    path.rename(moved)
                    if path == paths[0]:
                        path.symlink_to(moved)
                    else:
                        os.mkfifo(path)
            return original(name, flags, *args, **kwargs)

        with patch("lab_session.os.open", side_effect=swap):
            result = self.run_report()
        self.assertEqual(list(opens.values()), [2, 2])
        self.assertEqual(result["coverage"]["by_status"], {"unreadable": 2})
        self.assertEqual(result["by_provider"], [])

    @unittest.skipUnless(zstd, "requires compression.zstd")
    def test_dsh_decompressed_lines_and_total_are_bounded_without_partial_credit(self):
        event = dict(type="assistant/message", seq=0, data=dict(usage=dict(totalTokens=3)))
        self.attempt("dsh", 1, [event, dict(type="other", padding="x" * 1024)])
        self.attempt("dsh", 2, [event] + [dict(type="other", padding="x" * 256)] * 20)
        with patch("lab_session.MAX_LINE", 512), patch("lab_session.MAX_SESSION", 4096):
            result = self.run_report()
        self.assertEqual(result["coverage"]["by_status"], {"unreadable": 2})
        self.assertEqual(result["by_provider"], [])

    def test_untrusted_session_identity_never_uses_a_nearby_run(self):
        event = pi_event("seq", dict(totalTokens=4))
        path, meta = self.attempt("pi", 1, [event], path_id=True)
        elsewhere = self.root / "private.jsonl"
        elsewhere.write_bytes(path.read_bytes())
        meta.write_text(json.dumps(dict(json.loads(meta.read_text()), external_session_id=str(elsewhere))))
        alias, _ = self.attempt("pi", 2, [event], path_id=True)
        (self.root / "private-hardlink").hardlink_to(alias)
        self.attempt("pi", 3, [event])
        self.db.execute("UPDATE run_environments SET claim=json_set(claim,'$.source_ref',json(?)) WHERE run=?",
                        (json.dumps(dict(source("pi", 3), kind=[])), f"{3:032x}"))
        self.attempt("pi", 4, [event])
        self.db.execute("UPDATE order_attempts SET uid='previous' WHERE run=?", (f"{4:032x}",))
        self.assertEqual(self.run_report()["coverage"]["by_status"], {"unreadable": 3, "unbound": 1})

    def test_aliases_stale_bindings_and_missing_hosts_stay_in_denominator(self):
        event = pi_event("seq", dict(totalTokens=3))
        path, _ = self.attempt("pi", 1, [event], path_id=True)
        self.attempt("pi", 2, [event], path_id=True, ext="external-1")
        _, meta = self.attempt("pi", 3, [event], path_id=True)
        meta.write_text(json.dumps(dict(json.loads(meta.read_text()), session_id="different")))
        alias, _ = self.attempt("pi", 4, [event], path_id=True)
        alias.unlink()
        alias.symlink_to(path)
        self.attempt("pi", 5, [event], path_id=True)
        self.db.execute("UPDATE order_attempts SET input_version=20 WHERE run=?", (f"{5:032x}",))
        self.attempt("pi", 6, [event], path_id=True)
        self.db.execute("UPDATE order_attempts SET identity='former' WHERE run=?", (f"{6:032x}",))
        self.attempt("dsh", 7)
        self.attempt("agy", 8)
        self.db.execute("INSERT INTO order_attempts VALUES('resident','instance','order',1,'61','actor',2,11,NULL,'claimed')")
        with patch("attempt_usage.zstd", None):
            result = self.run_report()
        self.assertEqual(result["coverage"]["attempts"], 9)
        self.assertEqual(result["coverage"]["with_counts"], 0)
        self.assertEqual(result["by_provider"], [])
        self.assertEqual(result["coverage"]["by_status"],
                         {"conflict": 2, "unreadable": 2, "unbound": 3, "zstd_unavailable": 1, "unsupported": 1})


if __name__ == "__main__":
    unittest.main()
