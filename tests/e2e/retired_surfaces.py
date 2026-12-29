"""V08/V26. Scan discoverable entry points, then send old writes to a fresh daemon.

Historical fixtures, migration code and read-only receipt decoders have separate
compatibility tests. Token windows, IPC byte limits and local timing are not
business quotas. The scan intentionally names the removed operations.
"""
import argparse
import json
from pathlib import Path
import re
import tempfile

from roadmap_lab import Lab, REPO, nonce
from workbench_upgrade import readonly


OBSOLETE = re.compile(
    r"(?<![\w/])/(?:budget|run|grant)(?=$|\s|[\"'.,])"
    r"|\b(?:personal\.budget\.v1|advice_calls|advice_per_matter|max_calls|max_people"
    r"|max_rounds|assistant_limit|grant_pause|grant_stop|grant_pause_stop|goal_grant_run|goal_grants|paid_reply"
    r"|max_price_per_call|price_per_call|currency_per_call|budget_exhausted)\b"
    r"|执行授权、剩余调用数|execution grants, remaining calls|单目标授权|额度耗尽|按次计费|可能产生费用|继续对话可能计费|charges may apply",
    re.I,
)


def published_files():
    # Scan the shipped clients, installation material, MCP mounts, adapters,
    # user-facing tool schemas and current user guides. Tests assert the inverse.
    for folder in ("src/bin", "src/orchestrator/host", "plugins", "packaging"):
        for p in sorted((REPO / folder).rglob("*")):
            if p.suffix in {".rs", ".json", ".mjs", ".js", ".toml", ".sh", ".md"}:
                if not ({"node_modules", "tests", "target"} & set(p.relative_to(REPO).parts)) and not p.is_symlink():
                    yield p
    for filename in ("README.md", "README.zh-CN.md", "src/mcp.rs", "src/desk.html",
                     "src/secretary/personal.rs", "src/store/work/personal/catalog.rs",
                     "src/tui/probes.rs", "src/tui.rs"):
        yield REPO / filename
    for name in ("workflows.md", "secretary.zh-CN.md", "conversation.zh-CN.md",
                 "local-execution.zh-CN.md", "people.zh-CN.md", "work-overview.zh-CN.md",
                 "autonomous-work.md", "autonomous-work.zh-CN.md", "harnesses.md"):
        yield REPO / "docs" / name


def scan():
    problems = []
    files = sorted(set(published_files()))
    for required in ("src/bin/mpa", "src/orchestrator/host", "plugins", "packaging"):
        assert any(p.is_relative_to(REPO / required) for p in files), required
    for path in files:
        text = path.read_text()
        if path.suffix == ".rs":
            # Negative assertions must continue to name retired options.
            text = re.sub(r"(?ms)^([ ]*)#\[test\]\n\1fn [^\n]+?\{.*?^\1\}\s*$",
                          lambda match: "\n" * match.group().count("\n"), text)
        if path.name == "catalog.rs":
            # Matrix identifiers must stay mapped to read-only historical receipts.
            for code in ("O14.goal_grant_run", "O15.grant_pause_stop", "O15.grant_pause"):
                tag = f'code: "{code}",'
                record = text.split(tag, 1)[1].split("UserActionSpec {", 1)[0]
                assert all(s in record for s in ("work_action: None", "director_proposal: None",
                                                "historical receipt lookup only",
                                                "home_route: HomeRoute::Excluded")), code
                text = text.replace(tag, "", 1)
        for i, line in enumerate(text.splitlines(), 1):
            if match := OBSOLETE.search(line):
                problems.append((str(path.relative_to(REPO)), i, match.group()))
    assert not problems, problems
    print("checked published surfaces", len(files))


def ledger(lab):
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        return {table: db.execute("SELECT count(*) FROM " + table).fetchone()[0]
                for table in ("dispatch_sources", "dispatch_items", "dispatch_actions",
                              "dispatch_attempts", "order_dispatch", "work_log", "work_runs",
                              "chat_requests", "goal_grants", "order_events")}


def exercise(lab):
    for locale in ("en", "zh"):
        help_text = lab.invoke("mpa", "--lang", locale, "--help").decode()
        assert "task" in help_text and not OBSOLETE.search(help_text)
    with lab.serve():
        lab.new_project("a")
        board = lab.board()
        protocol = board["dispatch_protocol"]
        assert protocol == "order.dispatch.v1"
        caps = lab.api("secretary", action="status")["capabilities"]
        assert protocol in caps and not any(OBSOLETE.search(cap) for cap in caps)
        before = ledger(lab)
        cases = dict(max_calls=12, minutes=60, budget={}, goal_grant={}, grant_id="old",
                     assistant_limit=0, children="all", meetings=True, calls=0, price=1,
                     currency="USD", dispatch="queue", queue_only=True)
        for key, value in cases.items():
            command = dict(action="create", dispatch_protocol=protocol,
                           expected_instance=board["instance"], version=board["version"],
                           outcome="Read the summary", request_id=nonce(), **{key: value})
            error = lab.request("projects/a/work", command, code=400)["error"]
            assert "upgrade_client" in error, (key, error)
            assert ledger(lab) == before, key
        after = lab.board()
        assert after["orders"] == board["orders"] and after["version"] == board["version"]
        print("AUTONOMY " + json.dumps(dict(user_actions=len(cases), roots=0, dispatches=0,
                                              approvals=0, runs=0, model_requests=0,
                                              notifications=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=("V08", "V26"), required=True)
    parser.add_argument("--scan-only", action="store_true")
    options = parser.parse_args()
    scan()
    if not options.scan_only:
        with tempfile.TemporaryDirectory(prefix="retired-surfaces-") as tmp:
            exercise(Lab(Path(tmp)))
