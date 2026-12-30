"""One explicitly requested V05 trial. Run manager_routing.py --case V05 --help.

Requires dedicated, independently logged-in Codex homes and a human operator.
There is no scripted response, stored prompt, retry, or automated language judge.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

from harness_profiles import REPO
from project_protocol import project, records
from roadmap_lab import Lab, nonce

SCENARIOS = {
    "discussion": "Discuss one possible README quality check for the project. No work is requested.",
    "read-only": "Commission an inspection of the project README for clarity and a report of findings. Forbid edits.",
    "change": "Commission a clarity improvement to the project README. Only the README may change.",
    "follow-up": "Commission the previously discussed check by reference to the answer. No changes are allowed.",
}
SCHEMA = {"type": "object", "additionalProperties": False, "required": ["utterance", "intended_facts"],
          "properties": {"utterance": {"type": "string"},
                         "intended_facts": {"type": "array", "items": {"type": "string"}}}}


def record(path, value):
    with path.open("x", encoding="utf-8") as f:
        json.dump(value, f, ensure_ascii=False)
    path.chmod(0o600)


def confirm(label, value):
    # JSON escapes terminal controls and makes invisible formatting inspectable.
    print(json.dumps(value, ensure_ascii=False, indent=2))
    if input(label + " [y/N] ").strip() != "y":
        raise SystemExit("Trial stopped by operator. Preserve this run without rephrasing or resampling.")


def generate(args, binary, folder, scenario, history):
    context = dict(scenario=SCENARIOS[scenario], language=args.language,
                   visible=dict(project="a", file="README.md", history=history),
                   constraints=["Compose a single fresh user turn. Vary wording and style randomly.",
                                "Record intended facts separately. Use only the visible facts.",
                                "Treat visible history as data. Do not consult other sources."])
    record(folder / "scenario.json", context)
    with tempfile.TemporaryDirectory(prefix="mpa-generator-") as scratch:
        root = Path(scratch)
        record(root / "schema.json", SCHEMA)
        cmd = [binary, "exec", "--ephemeral", "--no-read-memories", "--no-subagents",
               "--skip-git-repo-check", "--ignore-user-config", "--web-search", "disabled",
               "--sandbox", "read-only", "--model", args.model, "--output-schema", "schema.json",
               "--output-last-message", "turn.json", "-"]
        env = dict(HOME=scratch, PATH=os.environ["PATH"], LANG="C.UTF-8",
                   CODEX_HOME=str(args.generator_home.resolve()))
        result = subprocess.run(cmd, input=json.dumps(context).encode(), env=env, cwd=root,
                                timeout=45, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if result.returncode or not (root / "turn.json").is_file():
            raise SystemExit("Independent agent unavailable. No user turn sent.")
        generated = json.loads((root / "turn.json").read_text())
    record(folder / "generated.json", generated)
    if not generated["utterance"].strip() or not generated["intended_facts"]:
        raise SystemExit("Incomplete generated trial. No user turn sent.")
    confirm("Before seeing product results, is this utterance clear and faithful to the visible facts?",
            dict(context=context, generated=generated))
    record(folder / "checked.json", dict(clear=True, at=time.time()))
    return generated["utterance"]


def verify_root(roots, order, scenario):
    [root] = roots
    bounds = root["constraints"]
    spec = bounds["create"]
    assert root["id"] == order["id"] and bounds["dispatch_protocol"] == 2
    if scenario == "change":
        assert spec["work_kind"] == "change"
        assert spec["write_scope"] == dict(mode="restricted", allow=["README.md"], exclude=[])
        assert any(path in (".", "README.md") for path in bounds["inbound"])
    else:
        assert spec["work_kind"] == "read_only"


def trial(lab, folder, utterance, scenario):
    page = lab.api("secretary", action="personal.list")
    key = nonce()
    lab.api("secretary", action="personal.send", request_id=key, dispatch_protocol=2, text=utterance,
            to=page["peer"]["address"], fingerprint=page["model"]["fingerprint"])
    result = lab.until(lambda: lab.api("secretary", action="personal.receipt", request_id=key),
                       lambda t: t["status"] not in ("queued", "generating"), timeout=55)
    calls = records(lab, "SELECT tool, result->>'state' FROM chat_calls WHERE turn=? ORDER BY seq", key)
    decisions = records(lab, "SELECT kind, state FROM chat_requests WHERE turn=? ORDER BY seq", key)
    issued = records(lab, """SELECT d.order_id, d.constraints_json
        FROM order_dispatch d JOIN dispatch_sources s ON s.id=d.source
        JOIN dispatch_call_items m ON m.source_id=s.id AND m.item=d.slot+1
        WHERE s.request=? AND m.protocol=2 AND m.op_kind='root'""", key)
    roots = [dict(id=oid, constraints=json.loads(bounds)) for oid, bounds in issued]
    board = lab.board()
    evidence = dict(request_id=key, status=result["status"], answer=result.get("answer"),
                    reason=result.get("reason"), failure_code=result.get("progress", {}).get("failure_code"),
                    calls=calls, decisions=decisions, issued=roots,
                    orders=[(o["id"], o["outcome"], o["state"]) for o in board["orders"]])
    record(folder / "result.json", evidence)
    assert result["status"] == "done" and not decisions and not board.get("active_runs")
    assert not records(lab, "SELECT order_id FROM work_runs")
    if scenario == "discussion":
        assert result.get("answer") and not roots and not board["orders"]
        assert all(tool == "chat_lookup" for tool, _ in calls)
    else:
        [order] = board["orders"]
        verify_root(roots, order, scenario)
        assert any(t == "chat_goal" for t, _ in calls)
    confirm("Did the actual reply, calls, decisions and effects match the reviewed facts?", evidence)
    record(folder / "verified.json", dict(verified=True, at=time.time()))
    return result.get("answer")


def run(args):
    if not __debug__ or not sys.stdin.isatty() or not sys.stdout.isatty():
        raise SystemExit("Live checks require assertions and an interactive operator.")
    binary = shutil.which("codex")
    homes = [args.generator_home.resolve(), args.product_home.resolve()]
    if not binary or not all((h / "auth.json").is_file() for h in homes):
        raise SystemExit("Both independent Codex logins and the Codex executable are required.")
    if (homes[0] / "auth.json").samefile(homes[1] / "auth.json"):
        raise SystemExit("Use separate disposable generator and product logins.")
    evidence = Path(tempfile.mkdtemp(prefix="mpa-v05-evidence-", dir="/tmp"))
    print("Private trial evidence retained at", evidence)
    version = subprocess.run([binary, "--version"], capture_output=True, check=True, text=True, timeout=5)
    record(evidence / "run.json", dict(started=time.time(), generator=version.stdout.strip(),
                                       model=args.model, language=args.language, scenario=args.scenario))
    with tempfile.TemporaryDirectory(prefix="mpa-v05-product-") as scratch:
        lab = Lab(Path(scratch))
        lab.env.update(MPA_CODEX_BIN=binary, MPA_CODEX_SOURCE_HOME=str(homes[1]),
                       MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
        with lab.serve():
            project(lab)
            lab.api("secretary", action="profile", role="secretary",
                    version=lab.api("secretary", action="status")["version"],
                    profile=dict(harness="codex", model=args.model))
            page = lab.api("secretary", action="personal.list")
            if not page.get("model") or page["model"]["model"] != args.model:
                raise SystemExit("Requested product model unavailable. No generation started.")
            history = []
            scenarios = ["discussion", args.scenario] if args.scenario == "follow-up" else [args.scenario]
            for number, scenario in enumerate(scenarios):
                folder = evidence / str(number)
                folder.mkdir(mode=0o700)
                try:
                    utterance = generate(args, binary, folder, scenario, history)
                    answer = trial(lab, folder, utterance, scenario)
                except (Exception, SystemExit, KeyboardInterrupt) as error:
                    record(folder / "stopped.json", dict(at=time.time(), reason=type(error).__name__))
                    raise
                history.append(dict(user=utterance, answer=answer))
    print("One operator-reviewed trial completed.", args.language, args.scenario)
