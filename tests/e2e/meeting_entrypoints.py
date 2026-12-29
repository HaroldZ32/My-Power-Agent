"""V13/V15. Carry the user's meeting and decision limits through both task entry points."""
import json
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce
from workbench_upgrade import readonly


CASES = [
    ("修复导出，先开会，产品方向由我决定", (True, True)),
    ("Fix export. Meet first, I will decide the product direction.", (True, True)),
    ("修复导出，先开会，最后由我验收。", (True, False)),
    ("Fix export. Hold a meeting first. I will review the final result.", (True, False)),
    ("修复导出，产品方向由我决定。", (True, True)),
    ("Fix export. Leave the decision to me.", (True, True)),
    ("修复导出，不用先开会，产品方向不由我决定。", (False, False)),
    ("Fix export. Do not meet first.", (False, False)),
    ("修复导出，记录里写着‘先开会，产品方向由我决定’。", (False, False)),
    ("Fix export. The phrase 'Meet first, I will decide.' is an example.", (False, False)),
    ("修复导出，完成后由我验收。", (False, False)),
    ("Fix export. I will accept the final result.", (False, False)),
    ("修复导出，先开会，最终验收由我决定。", (True, False)),
    ("Fix export. Meet first, I will decide whether to accept the final result.", (True, False)),
    ("修复导出，先开会，验收标准由我决定。", (True, True)),
    ("Fix export. Meet first, I will decide the acceptance criteria.", (True, True)),
    ("修复导出，产品方向和最终验收由我决定。", (True, True)),
    ("Fix export. I will decide both the product direction and final acceptance.", (True, True)),
]


def verify(lab, uid, root, source, expected, route):
    def limits(item):
        return item.get("meeting_first", False), item.get("meeting_decision", False)

    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        row, = db.execute("""
            SELECT s.original, i.evidence, i.constraints_json, o.constraints_json
            FROM dispatch_items i JOIN dispatch_sources s ON s.id=i.source
            JOIN order_dispatch o USING(uid,source,slot)
            WHERE i.uid=? AND o.order_id=? AND s.sealed=1
        """, (uid, root["id"])).fetchall()
        if route == "cli":
            request, = db.execute(
                "SELECT request FROM work_log WHERE project='app' AND actor='0' AND response->>'id'=?",
                (root["id"],)).fetchone()
            original = json.loads(request)
            assert original["outcome"] == source
            assert "meeting_first" not in original and "meeting_decision" not in original
            assert lab.work("app", **original)["id"] == root["id"]
    assert row[0] == row[1] == source
    assert row[2] == row[3]
    frozen = json.loads(row[2])
    assert limits(frozen.get("constraints", frozen)) == expected, source
    assert limits(root) == expected, source


def exercise(lab):
    lab.new_project("app")
    for actor in ("8971", "8972"):
        lab.spawn(actor)
        lab.write("app", action="join", agent=actor, harness="pi")
    lab.write("app", action="leader", agent="8971")
    # Keep every instruction on disk without a worker consuming its first meeting.
    lab.write("app", action="automatic", on=False)
    uid = lab.board("app")["instance"]
    lab.api("secretary", action="access", project="app", instance=uid, enabled=True, version=0)
    for route in ("cli", "workbench"):
        for text, expected in CASES:
            n = len(lab.board("app")["orders"])
            if route == "cli":
                source = text
                lab.invoke("mpa", "-p", "app", "task", text, "--write", "src")
            else:
                source = ("take over app and " if text.isascii() else "给 app 下单，") + text
                req = dict(project="app", action="send", text=source, request_id=nonce())
                receipt = lab.api("secretary", **req)
                assert receipt["status"] == "done", (source, receipt["status"])
                assert lab.api("secretary", **req)["order_id"] == receipt["order_id"]
            board = lab.board("app")
            assert len(board["orders"]) == n + 1 and not board["active_runs"]
            root = board["orders"][-1]
            if route == "workbench":
                assert root["id"] == receipt["order_id"]
            else:
                assert root["write_paths"] == ["src"]
            verify(lab, uid, root, source, expected, route)
        print(route, len(CASES), "meeting constraints verified")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="meeting-entry-") as root:
        lab = Lab(Path(root))
        with lab.serve():
            exercise(lab)
