"""V27. Real CLI clients, ephemeral loopback providers and named Rust regressions.

Run from the candidate root. Pass --cli-only for an explicit partial check, or
--rust-log PATH --rust-revision SHA for the successful release test run of that
same revision. This never uses operator logins or an external publication target.
"""
import argparse
from contextlib import ExitStack, redirect_stdout, redirect_stderr
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import traceback

# Also support staging this file outside tests/e2e before integration.
if not Path(__file__).with_name("autonomy_matrix.py").exists():
    sys.path.insert(0, str(Path.cwd() / "tests/e2e"))

from autonomy_matrix import BASELINE, COUNTS, OWNERS, metrics, revision
import direct_tool_profiles
import git_verification_runtime
from harness_profiles import BINS, MODELS, REPO, endpoint, login
from matter_recovery import send
from personal_hosts import PERSONAL_TOOLS, PersonalTools, recovery, respond
from personal_tools import turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal
from workbench_upgrade import readonly


HOSTS = ("pi", "codex", "dsh", "agy")
PROOFS = {
    "harness_auth": (
        "pi_host_forged_nonce_fails_closed",
        "codex_host_forged_and_missing_nonce_fail_closed",
        "dsh_host_forged_and_missing_nonce_fail_closed",
        "agy_host_forged_and_missing_nonce_fail_closed",
    ),
    "identity_and_revocation": (
        "service_observations_survive_renaming_but_not_a_change_of_secretary_identity",
        "replacement_resident_cannot_read_or_finish_predecessors_running_order",
        "revoke_expiry_read_or_interruption_preserves_unanswered_mail_and_prevents_relaunch",
        "cross_project_reference_is_resolved_again_for_each_reader",
        "project_device_cannot_confirm_cross_project_proposal",
    ),
    "private_and_shared_memory": (
        "per_agent_physical_isolation_shared_kb_dedup_mmr_and_recovery",
        "mcp_memory_skills_tasks_and_tui_check",
    ),
    "publish_denied": (
        "a_leader_can_propose_delivery_but_cannot_supply_an_approval",
        "a_member_cannot_invent_an_export_from_the_import_baseline",
        "destination_identity_and_permission_changes_fence_old_approvals",
        "delivery_plan_rejects_a_forged_proposal_and_retry_is_atomic",
    ),
    "independent_review": (
        "independent_snapshot_check_refuses_authors_and_records_the_verified_identity",
        "git_verification_cannot_be_independent_of_its_transitive_author",
    ),
}


class PrivateLab(Lab):
    def __init__(self, home, **kwargs):
        super().__init__(home, **kwargs)
        self.env.update(MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
                        MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"),
                        GIT_TERMINAL_PROMPT="0", GIT_ALLOW_PROTOCOL="file")

    def write(self, project="a", **request):
        if request["action"] == "create":
            # The two read fixtures must never execute while permissions change.
            request["dispatch_intent"] = "hold"
        return super().write(project, **request)


def version(cli, home):
    proc = subprocess.run([cli, "--version"], cwd=home,
                          env={"PATH": os.environ["PATH"], "HOME": str(home), "LANG": "C.UTF-8"},
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          timeout=20, check=True, text=True)
    match = re.search(r"\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?", proc.stdout)
    if not match:
        raise ValueError("CLI version unavailable")
    return match[0]


def business_counts(lab):
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        roots, = db.execute("SELECT count(*) FROM work_boards b, json_each(b.body,'$.orders') o "
                            "WHERE o.value->>'parent' IS NULL").fetchone()
        runs = db.execute("SELECT order_id,started_ms,ended_ms FROM work_runs ORDER BY started_ms").fetchall()
        notices, = db.execute("SELECT count(*) FROM order_events WHERE visible_ref IS NOT NULL "
                              "AND kind GLOB 'root_*'").fetchone()
    assert all(end and end > start for _, start, end in runs)
    return dict(roots=roots, runs=len(runs), dispatches=len({o for o, *_ in runs}),
                notifications=notices,
                intervals=[[start * 1_000_000, end * 1_000_000] for _, start, end in runs])


def private_session(home, kind, cli):
    lab = PrivateLab(home, review_reads=True)
    lab.env[f"MPA_{kind.upper()}_BIN"] = cli
    with ExitStack() as stack:
        api = lab.apis["local"] = stack.enter_context(endpoint(kind, 0))
        api.RequestHandlerClass = PersonalTools
        api.script, api.required, api.phase = respond, "whoami", "discovery"
        source = home / "source"
        login(source, api)
        mode = "agy-gemini" if kind == "agy" else kind
        lab.refs["local"] = lab.cli("mpa", "models", "source", "import", mode, "local", str(source))["source_ref"]
        with lab.serve():
            lab.profile("local")
            lab.service("secretary", "local")
            api.owner = lab.api("secretary", action="status")["agent_id"]
            with Terminal(lab).open("en", 102, 30) as tty:
                tty.type("HELLO-USER")
                tty.keys("Enter")
                tty.wait("IDENTITY-VERIFIED", timeout=115)
            assert api.checked == 1 and api.discovered == set(PERSONAL_TOOLS)
            # The existing fixture checks whoami on every launch. It rejects
            # the red canary on every wire and the blue one outside its grant.
            recovery(lab, api)
            session = turns(lab)["session"]
            assert lab.api("secretary", action="personal.revoke", session=session)["revoked"]
            before = api.posts
        with lab.serve():
            assert len(turns(lab)["items"]) == 4 and api.posts == before
            api.phase, api.required = "blue", "chat_lookup"
            fresh = send(lab, "请再次核对 blue 的进度。")
            page = lab.until(lambda: turns(lab), lambda p: p["pending"], timeout=100)
            req, = page["pending"]
            assert page["session"] != session and req["tool"] == "chat_lookup"
            assert req["resource"]["instance"] == api.instance and req["turn"] == fresh["request_id"]
            assert req["call_id"] != api.allowed_call
            lab.api("secretary", action="personal.decide", id=req["id"], revision=req["revision"], decision="deny")
            assert lab.api("secretary", action="personal.request", id=req["id"])["state"] == "denied"
            assert api.checked == 7 and not api.error
            prior = lab.api("contacts", role="leader", project="blue")["contacts"][0]["address"]
            lab.spawn("8783")
            lab.write("blue", action="join", agent="8783", harness=kind)
            lab.write("blue", action="leader", agent="8783")
            current = lab.api("contacts", role="leader", project="blue")["contacts"][0]["address"]
            assert prior["identity"] != current["identity"] and current["id"] == "8783"
            blocked = lab.request("direct", dict(action="send", request_id=nonce(), to=[prior],
                                                 text="old appointment"), code=409)
            assert "contact_changed" in str(blocked) and not lab.api("direct", action="list")["items"]
            posts = api.posts
        with lab.serve():
            assert len(turns(lab)["items"]) == 5 and api.posts == posts and api.checked == 7
            counts = business_counts(lab)
            assert counts["roots"] == 2 and counts["runs"] == counts["notifications"] == 0
            with readonly(lab.root / "state/mailbox.sqlite3") as db:
                actions, = db.execute("SELECT count(*) FROM personal_turns "
                                      "WHERE body->>'source'='local_human_composer'").fetchone()
                decisions = dict(db.execute("SELECT state,count(*) FROM chat_requests GROUP BY state"))
            assert actions == 5 and decisions == {"answered": 1, "denied": 2, "allowed_once": 1}
        # Count the five messages and their four decisions, plus revoke,
        # replacement and the rejected stale-address request. Setup is separate.
        counts.update(user_actions=actions + sum(decisions.values()) + 3,
                      approvals=decisions["allowed_once"], model_requests=posts)
        return dict(metrics=metrics(counts), tools=sorted(api.discovered), verified_whoami=api.checked,
                    decisions=decisions, session_revoked=True, restarts=2, previous_leader_rejected=True,
                    evidence="tests/e2e/personal_hosts.py")


def private_mail(home, kind):
    output = io.StringIO()
    with redirect_stdout(output):
        direct_tool_profiles.exercise(home, kind, queued=True)
    line, = [s for s in output.getvalue().splitlines() if s.startswith("AUTONOMY ")]
    counters = json.loads(line.removeprefix("AUTONOMY "))
    with readonly(home / "state/mailbox.sqlite3") as db:
        counters["notifications"], = db.execute("SELECT count(*) FROM order_events WHERE visible_ref IS NOT NULL "
                                                "AND kind GLOB 'root_*'").fetchone()
        replies, = db.execute("SELECT count(*) FROM direct_envelopes WHERE body->>'reply_to' IS NOT NULL").fetchone()
    assert replies == 12 and counters["notifications"] == counters["runs"] == 0
    return dict(metrics=metrics(dict(counters, intervals=[])), authenticated_replies=replies,
                private_history_withheld=True, revoked=True, evidence="tests/e2e/direct_tool_profiles.py")


def independent(home):
    lab = Lab(home)
    # Only the fixture's local Git repository and its generated local hub.
    lab.env.update(GIT_ALLOW_PROTOCOL="file", GIT_TERMINAL_PROMPT="0")
    with ExitStack() as stack:
        git_verification_runtime.exercise(lab, stack)

        def notices():
            with readonly(lab.root / "state/mailbox.sqlite3") as db:
                return db.execute("SELECT kind,state FROM order_events WHERE kind GLOB 'root_*' "
                                  "ORDER BY seq").fetchall()

        # Simulate a restart just after submission, including pending delivery.
        with lab.serve():
            events = lab.until(notices, lambda rows: ("root_submitted", "acked") in rows, timeout=25)
            counts = business_counts(lab)
        counts.update(user_actions=2, approvals=0, model_requests=sum(api.posts for api in lab.apis.values()))
        assert counts["roots"] == 1 and counts["runs"] >= 3
        # Neither the implementation wait nor verification wait is a user
        # decision. Even a superseded false event is a regression.
        if events != [("root_submitted", "acked")] or counts["notifications"] != 1:
            return dict(status="failed", reason="unexpected_result_events", result_events=events,
                        metrics=metrics(counts))
        return dict(metrics=metrics(counts), participants=["leader", "author", "verifier"], result_events=events,
                    independent_commit_verified=True, evidence="tests/e2e/git_verification_runtime.py")


def rust_evidence(path, sha, current):
    if sha != current:
        return dict(status="failed", reason="revision_mismatch")
    passed = set()
    summaries = started = 0
    errors = release = docs = False
    digest = hashlib.sha256()
    with path.open("rb") as log:
        for raw in log:
            digest.update(raw)
            line = raw.decode(errors="replace")
            match = re.fullmatch(r"test ([a-zA-Z0-9_:]+) \.\.\. ok", line.strip())
            if match:
                passed.add(match[1].split("::")[-1])
            header = line.strip()
            release |= header.startswith("Finished `release` profile")
            if header.startswith(("Running ", "Doc-tests ")):
                # All named cases can pass before Cargo is interrupted in a
                # later suite. Require the matching end of the release log.
                errors |= started != summaries or docs
                docs = header == "Doc-tests agent_channel"
                started += 1
            summaries += line.startswith("test result: ok.")
            errors |= line.startswith(("test result: FAILED", "error:"))
    complete = release and docs and started == summaries
    missing = sorted({name for group in PROOFS.values() for name in group} - passed)
    return dict(status="failed" if errors or missing or not complete else "passed",
                revision=sha, required=PROOFS, missing=missing, failed_suite=errors, suites=summaries,
                complete_release=complete,
                log_sha256=digest.hexdigest())


def safe_call(test, *args):
    start = time.monotonic()
    try:
        # A CLI diagnostic may contain transport data. Report only source
        # positions and typed observations, never raw logs or fixture prompts.
        with tempfile.TemporaryDirectory(prefix="v27-") as home, open(os.devnull, "w") as sink:
            # Some clients print diagnostics directly from a subprocess.
            saved = os.dup(2)
            try:
                os.dup2(sink.fileno(), 2)
                with redirect_stdout(sink), redirect_stderr(sink):
                    result = test(Path(home), *args)
            finally:
                os.dup2(saved, 2)
                os.close(saved)
        return {"status": "passed", "seconds": round(time.monotonic() - start, 3), **result}
    except Exception as error:
        positions = [f"{Path(frame.filename).name}#{frame.lineno}"
                     for frame in traceback.extract_tb(error.__traceback__)[-4:]]
        return dict(status="failed", seconds=round(time.monotonic() - start, 3),
                    reason=type(error).__name__, source=positions)


def host(kind):
    cli = shutil.which(kind)
    if not cli:
        return dict(status="failed", reason=f"{kind} CLI unavailable on PATH")
    try:
        with tempfile.TemporaryDirectory(prefix="v27-version-") as root:
            client = version(cli, Path(root))
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        return dict(status="failed", reason=f"{kind} CLI version check failed ({type(error).__name__})")
    checks = dict(secretary=safe_call(private_session, kind, cli), mail=safe_call(private_mail, kind))
    if kind == "pi":
        checks["verification"] = safe_call(independent)
    success = all(result["status"] == "passed" for result in checks.values())
    return dict(status="passed" if success else "failed", cli=kind, version=client,
                transport="real CLI", model="scripted loopback", model_id=MODELS[kind], checks=checks)


def run(args):
    folder = args.report
    folder.mkdir(mode=0o700, parents=True)
    start = time.monotonic()
    pending = ["independent live-model exercise"]
    if args.cli_only:
        pending.append("Rust memory, identity, publication and independent verification regressions")
    if set(args.hosts) != set(HOSTS):
        pending.append("remaining CLI clients")
    record = dict(case="V27", owner=OWNERS[-1][1], baseline=BASELINE, **revision(),
                  kind="loopback", acceptance="pending",
                  input="Discover tools, authenticate, deny and revoke access, restart and replace a leader",
                  preconditions="Disposable credentials, private sockets and local provider streams",
                  expected="Only authorized reads, no stale delivery or unreviewed publication, separate verifier",
                  evidence="Per-client checks in this report and named release tests",
                  actual="started", uncovered=pending, metrics=metrics({}), clients={})
    def save(name, data):
        with (folder / name).open("x", encoding="utf-8") as out:
            json.dump(data, out, ensure_ascii=False, indent=2)
            out.write("\n")

    save("started.json", record)
    problems = []
    if not args.cli_only:
        try:
            proof = rust_evidence(args.rust_log, args.rust_revision, record["candidate"])
        except OSError as error:
            proof = dict(status="failed", reason=type(error).__name__)
        record["rust"] = proof
        if proof["status"] != "passed":
            problems.append("release regression evidence")
    counts = {key: 0 for key in COUNTS}
    counts["intervals"] = []
    for name in args.hosts:
        print("V27 starting", name, flush=True)
        result = host(name)
        save(name + ".json", result)
        record["clients"][name] = result
        if result["status"] != "passed":
            problems.append(name)
            print("V27", name, result.get("reason", "failed"), flush=True)
        for check, data in result.get("checks", {}).items():
            if data["status"] != "passed":
                print("V27", name, check, data["reason"], *data.get("source", []), flush=True)
                continue
            print("V27", name, result["version"], check, "passed",
                  data["metrics"]["model_requests"], "requests", flush=True)
            for key in COUNTS:
                counts[key] += data["metrics"][key]
            counts["intervals"].extend(data["metrics"]["intervals"])
    if revision() != dict(candidate=record["candidate"], dirty=record["dirty"]):
        problems.append("candidate changed during the exercise")
    record.update(actual="script_failed" if problems else "script_passed",
                  seconds=round(time.monotonic() - start, 3), exit_code=int(bool(problems)))
    if problems:
        record.update(acceptance="failed", failures=problems)
    else:
        record["metrics"] = metrics(counts)
    save("V27.json", record)
    print("AUTONOMY " + json.dumps(record["metrics"]), flush=True)
    return record["exit_code"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=("V27",))
    parser.add_argument("--report", required=True, type=Path, help="fresh evidence directory")
    parser.add_argument("--hosts", choices=HOSTS, nargs="+", default=HOSTS)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--cli-only", action="store_true")
    mode.add_argument("--rust-log", type=Path)
    parser.add_argument("--rust-revision", help="full commit ID matching the release test log")
    args = parser.parse_args()
    if not __debug__:
        parser.error("assertions must be enabled")
    if len(set(args.hosts)) != len(args.hosts):
        parser.error("each host may be selected once")
    if bool(args.rust_log) != bool(args.rust_revision):
        parser.error("supply both --rust-log and --rust-revision")
    if not shutil.which("tmux") or not all((BINS / exe).is_file() for exe in ("mpa", "agent-channel", "mpa_project", "mpa_agent")):
        parser.error("tmux and the four release binaries are required")
    if args.report.exists():
        parser.error("choose a fresh evidence directory")
    raise SystemExit(run(args))
