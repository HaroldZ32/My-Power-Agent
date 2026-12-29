"""V26 matrix over real default-home scenarios and temporary SQLite copies.

Run from the repository root. Build release binaries first. No live provider,
login, or non-fixture database path is accepted by this runner.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import closing, contextmanager, suppress
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

from autonomy_matrix import BASELINE, revision
from roadmap_lab import Lab, REPO
from terminal_lab import Terminal


CASES = ("publish_goal_parity", "order_scheduling_chat", "order_cancel_chat", "queue_clear_chat", "goal_chat",
         "models_staffing_chat", "project_lifecycle_chat", "people_residents_chat",
         "group_plans_chat", "messages_meetings_chat", "briefing_rules_chat",
         "governance_chat", "hiring_chat", "assignment_chat", "intake_chat",
         "inquiry_chat", "meeting_chat", "coordination_chat",
         "delivery_chat", "empty_catalog_hiring")
EXTRA_CASES = ("communication_parity", "staffing_delegation_parity")
TEST = "store::work::personal::tests::action_matrix::snapshot_review"


def build():
    artifacts = subprocess.check_output(
        ["cargo", "test", "--locked", "--release", "--lib", "--no-run", "--message-format=json"],
        cwd=REPO, text=True, timeout=1200)
    binary, = [a["executable"] for line in artifacts.splitlines() if (a := json.loads(line)).get("executable")]
    return binary


def inspect_snapshot(lab, state, seen, binary):
    path = lab.root / "state/mailbox.sqlite3"
    if not path.is_file():
        return []
    with closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)) as src:
        ids = [i for (i,) in src.execute("SELECT id FROM chat_requests WHERE kind='plan' AND state=?", (state,))
               if (i, state) not in seen]
        if not ids:
            return []
        with tempfile.TemporaryDirectory(prefix="review-") as tmp:
            folder = Path(tmp)
            # Source availability is relative to the database. Only the loopback
            # lab has access to this fresh, disposable model source directory.
            sources = path.parent / "model-sources"
            if sources.is_dir():
                shutil.copytree(sources, folder / "model-sources", symlinks=True)
            with closing(sqlite3.connect(folder / "copy.sqlite3")) as copy:
                src.backup(copy)
            (folder / "ids.json").write_text(json.dumps(ids))
            subprocess.run([binary, "--exact", TEST, "--ignored"], env=dict(lab.env, MPA_V12_SNAPSHOT=tmp),
                           check=True, timeout=20, cwd=tmp)
            rows = json.loads((folder / "result.json").read_text())
        seen.update((i, state) for i in ids)
        return rows


def scenario(case, binary, report):
    seen, rows = set(), set()
    send, serve = Terminal.keys, Lab.serve

    def capture(lab, state):
        for row in inspect_snapshot(lab, state, seen, binary):
            rows.add(tuple(row))

    def review(tty, *keys):
        if "Enter" in keys or "n" in keys:
            capture(tty.lab, "pending")
        send(tty, *keys)

    @contextmanager
    def service(lab, *args, **kwargs):
        with serve(lab, *args, **kwargs) as child:
            yield child
            capture(lab, "done")
            capture(lab, "denied")

    path = Path(__file__).with_name(case + ".py")
    with patch.object(Terminal, "keys", review), patch.object(Lab, "serve", service), patch.object(sys, "argv", [str(path)]):
        runpy.run_path(str(path), run_name="__main__")
    report.write_text(json.dumps(distinct_checks(rows)))


def distinct_checks(rows):
    # Do not combine an unconfirmed review and a different completed operation.
    pairs = {(code, tool, selector, "both") for code, tool, selector, check, key in rows
             if check == "replay" and (code, tool, selector, "review", key) in rows
             and (code, tool, selector, "deny_replay", key) in rows}
    return sorted({row[:-1] for row in rows} | pairs, key=str)


def tmux(root, *args):
    # Terminal.open uses a detached server. Never fall back to the user's
    # default tmux server, even if a fixture has already removed its socket.
    output = []
    for path in root.rglob("terminal.sock"):
        with suppress(OSError, subprocess.TimeoutExpired):
            if path.is_symlink() or not path.is_socket():
                continue
            result = subprocess.run(["tmux", "-S", str(path), *args], capture_output=True, timeout=2)
            output.extend(result.stdout.split())
    return output


def signal_sessions(sessions, sig):
    # Hosts launched with process_group(0) still belong to the case session.
    # Check membership at delivery time instead of matching command names.
    try:
        pids = subprocess.check_output(["ps", "-A", "-o", "pid="], timeout=3).split()
    except (OSError, subprocess.SubprocessError):
        for sid in sessions:
            with suppress(ProcessLookupError):
                os.killpg(sid, sig)
        return
    for raw in pids:
        with suppress(ProcessLookupError, PermissionError, ValueError):
            pid = int(raw)
            if pid > 0 and os.getsid(pid) in sessions:
                os.kill(pid, sig)


def stop_case(child, root, grace):
    # The server and each pane start separate sessions. Remember their leaders
    # before a Python finally block can unlink the sockets.
    sessions = {child.pid}
    for raw in tmux(root, "list-panes", "-a", "-F", "#{pid} #{pane_pid}"):
        with suppress(ProcessLookupError, ValueError):
            pid = int(raw)
            if pid > 0 and os.getsid(pid) == pid:
                sessions.add(pid)
    child.send_signal(signal.SIGINT)  # unwind Terminal.open and Lab.serve first
    with suppress(subprocess.TimeoutExpired):
        child.wait(timeout=grace)
    tmux(root, "kill-server")
    signal_sessions(sessions, signal.SIGTERM)
    time.sleep(.5)
    signal_sessions(sessions, signal.SIGKILL)
    child.wait(timeout=5)


def run(case, binary, folder, *, timeout=1200, grace=35):
    with (folder / (case + ".log")).open("w") as log:
        try:
            # Short paths leave room for the fixtures' nested Unix sockets.
            with tempfile.TemporaryDirectory(prefix="v12-", dir="/tmp") as tmp:
                env = dict(os.environ, TMPDIR=tmp, MPA_E2E_TMPDIR=tmp)
                child = subprocess.Popen([sys.executable, "-B", __file__, "--child", case,
                                          binary, str(folder / case)], cwd=REPO, env=env,
                                         start_new_session=True, stdout=log, stderr=subprocess.STDOUT)
                try:
                    return child.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    print(f"FAIL {case}: timed out after {timeout}s", file=log, flush=True)
                    stop_case(child, Path(tmp), grace)
                    return 124
        except (OSError, subprocess.SubprocessError) as exc:
            print(f"FAIL {case}: {exc}", file=log)
            return 1


def main():
    if not __debug__:
        raise SystemExit("enable assertions")
    if sys.argv[1:2] == ["--child"]:
        _, _, case, binary, report = sys.argv
        if case not in CASES + EXTRA_CASES:
            raise SystemExit("not a loopback scenario")
        signal.signal(signal.SIGINT, signal.default_int_handler)
        scenario(case, binary, Path(report))
        return
    p = argparse.ArgumentParser()
    p.add_argument("--report", required=True, type=Path)
    p.add_argument("--jobs", default=4, type=int, choices=range(1, 9))
    selection = p.add_mutually_exclusive_group()
    selection.add_argument("--cases", choices=CASES + EXTRA_CASES, nargs="+", default=CASES)
    selection.add_argument("--full", action="store_true", help="also check communication and staffing parity")
    selection.add_argument("--case", choices=("V26",), help="run the full M71 compatibility matrix")
    args = p.parse_args()
    if args.case == "V26":
        args.full = True
    if args.full:
        args.cases = CASES + EXTRA_CASES
    for case in args.cases:
        if not Path(__file__).with_name(case + ".py").is_file():
            p.error(f"missing scenario: {case}.py")
    collect(args)


def retired_selectors(binary):
    name = TEST.rsplit("::", 1)[0] + "::v26_retired_selectors_have_no_schema_or_write_path"
    output = subprocess.check_output([binary, "--exact", name, "--nocapture"], text=True, timeout=30)
    rows, = (line.split("retired-selectors ", 1)[1] for line in output.splitlines() if "retired-selectors " in line)
    return set(json.loads(rows))


def compare_operations(complete, retired):
    """Every original selector needs evidence of its own, never a count of similar cards."""
    mapping = json.loads(Path(__file__).with_name("m71_operations.json").read_text())
    if len(mapping) != 108:
        raise ValueError("Expected all 108 operations captured on M71")
    for op, spec in mapping.items():
        observed = {}
        for case, rows in complete.items():
            checks = sorted({check for _, tool, selector, check in rows
                             if op == (f"{tool}.{selector}" if selector else tool)})
            if checks:
                observed[case] = checks
        proof = {check for checks in observed.values() for check in checks}
        expected = spec["expected"]
        spec["observed"] = observed
        if expected == "retired":
            spec["passed"] = op in retired and not proof
        else:
            spec["passed"] = op not in retired and {"direct": "direct", "review": "both",
                                                      "denied": "denied"}[expected] in proof
            if spec.get("also_reviewed"):
                spec["passed"] = spec["passed"] and "both" in proof
    return mapping


def collect(args):
    args.report.mkdir(mode=0o700, parents=True)
    candidate = revision()
    binary = build()
    retired = retired_selectors(binary)
    complete, failures = {}, []
    with ThreadPoolExecutor(args.jobs) as pool:
        tasks = {pool.submit(run, c, binary, args.report.resolve()): c for c in dict.fromkeys(args.cases)}
        for task in as_completed(tasks):
            case = tasks[task]
            if task.result() or not (args.report / case).is_file():
                failures.append(case)
                print("FAIL", case, flush=True)
                continue
            rows = complete[case] = json.loads((args.report / case).read_text())
            if not rows:
                failures.append(case)
                print("NO RECEIPTS", case, flush=True)
            else:
                print("PASS", case, len(rows), "distinct checks", flush=True)
    # Catalog O31 names the same runtime selector twice. Count its transport once.
    paired = {f"{tool}.{selector}" if selector else tool for rows in complete.values()
              for _, tool, selector, check in rows if check == "both"}
    print(len(paired), "distinct tool operations with review and replay on the same request")
    mapping = compare_operations(complete, retired)
    missing = [name for name, spec in mapping.items() if not spec["passed"]]
    if args.full and missing:
        print("MISSING", ", ".join(missing))
        failures.append("M71 mapping")
    print(f"{len(mapping) - len(missing)}/{len(mapping)} original operations verified")
    if revision() != candidate:
        failures.append("working tree changed during matrix")
    summary = dict(case="V26", baseline=BASELINE, **candidate, full=args.full,
                   cases=complete, failures=failures, paired=sorted(paired), operations=mapping,
                   retired=sorted(retired), missing=missing)
    (args.report / "summary.json").write_text(json.dumps(summary, indent=2))
    if failures or not complete:
        raise SystemExit("incomplete action matrix")


if __name__ == "__main__":
    main()
