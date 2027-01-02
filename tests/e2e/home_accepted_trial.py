"""Local-only assignment through F6 acceptance and F7 retrieval after a new head.

Only the private assignment link is seeded offline, before execution. The real
service runs the engineering tool fixture, stores the snapshots and verification,
promotes the submitted version and serves both independent terminal copies.
"""
from contextlib import ExitStack, closing
import hashlib
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory

from home_trial import LEAD, PROJECT, create_goal, start_goal, submitted_goal
from model_meeting import MODULE
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def bind_assignment(lab, page, uid, order_id):
    """Attach a protocol-3 source to the single unstarted local goal in this lab."""
    mailbox = lab.home / "state/mailbox.sqlite3"
    node = mailbox.with_name(mailbox.name + ".installation").read_text()
    address = page["peer"]["address"]
    audience, session = address["identity"], page["session"] or nonce()
    turn, source, assignment, operation, attempt = (nonce() for _ in range(5))
    with closing(sqlite3.connect(mailbox.as_uri() + "?mode=rw", uri=True)) as db, db:
        db.execute("PRAGMA foreign_keys=ON")
        raw, at = db.execute("""
            SELECT b.body, d.created_ms FROM work_boards b JOIN project_instances i USING(project)
            JOIN order_dispatch d ON d.uid=i.uid
            WHERE i.project=? AND i.uid=? AND d.order_id=? AND d.source IS NULL
        """, (PROJECT, uid, order_id)).fetchone()
        board = json.loads(raw)
        goal, = board["orders"]
        assert goal["id"] == order_id and goal["state"] == "READY" and not goal.get("run")
        marker = goal["outcome"]
        digest = hashlib.sha256(marker.encode()).hexdigest()
        authority = json.dumps(dict(session=session, capability="manager_projects", project=dict(
            project=PROJECT, project_ref=uid, leader=LEAD, appointment=board["appointments"][LEAD])))
        # The source is an opaque nonce. There is no dialogue, model answer or chat call.
        body = json.dumps(dict(to=address, session=session, text=marker, model=page["model"],
                               source="local_human_composer", dispatch_protocol=2,
                               origin_node=node, assignment_capability="manager_projects"))
        if not page["session"]:
            db.execute("INSERT INTO chat_sessions(identity,session,fingerprint) VALUES(?,?,?)",
                       (audience, session, page["model"]["fingerprint"]))
        db.execute("""INSERT INTO personal_turns
            (identity,request_id,digest,status,body,created_ms,updated_ms,seen_ms)
            VALUES(?,?,?,'done',?,?,?,?)""", (audience, turn, digest, body, at, at, at))
        db.execute("""INSERT INTO dispatch_sources
            (id,issuer,device,request,audience,session,original,sealed,created_ms)
            VALUES(?,'0','local',?,?,?,?,1,?)""", (source, turn, audience, session, marker, at))
        db.execute("""INSERT INTO assignments
            (id,source_id,item,operation_id,issuer,device,audience,origin_turn,needs_appointment,
             authority,revision,bound_uid,created_ms) VALUES(?,?,1,?,'0','local',?,?,0,?,1,?,?)""",
                   (assignment, source, operation, audience, turn, authority, uid, at))
        constraints = dict(work_kind="change", delivery="local_only", require_independent=True,
                           write_scope=dict(mode="restricted", allow=["login.py"], exclude=[]))
        db.execute("""INSERT INTO assignment_revisions
            (assignment_id,revision,kind,turn,item,digest,origin_node,intent,project,project_uid,
             goal,constraints_json,sources,review_refs,authority,paused,created_ms)
            VALUES(?,1,'create',?,1,?,?,'execute',?,?,?,?,'[]','[]',?,0,?)""",
                   (assignment, turn, digest, node, PROJECT, uid, marker, json.dumps(constraints), authority, at))
        db.execute("""INSERT INTO dispatch_call_items
            (source_id,protocol,op_kind,item,operation_id,assignment_ref) VALUES(?,3,'root',1,?,?)""",
                   (source, operation, assignment))
        spec = dict(constraints, project_ref=uid, item=1, outcome=marker, review="policy",
                    dispatch="execute", route="appointed", meeting_when="none", reserve_decision=False,
                    after=[], scope=goal["scope"], acceptance=goal["acceptance"], no_reply=False)
        limits = json.dumps(dict(dispatch_protocol=3, assignment_ref=assignment, assignment_revision=1,
                                 project=PROJECT, project_ref=uid, inbound=["."], create=spec))
        db.execute("""INSERT INTO dispatch_items(source,slot,uid,evidence,constraints_json)
            VALUES(?,0,?,?,?)""", (source, uid, operation, limits))
        db.execute("""INSERT INTO dispatch_actions(uid,source,slot,action,operation,attempt)
            VALUES(?,?,0,'root',?,?)""", (uid, source, operation, attempt))
        issued = json.dumps(dict(goal=order_id, operation_id=operation, item=1, project_ref=uid, project=PROJECT))
        db.execute("""INSERT INTO dispatch_attempts(action,operation,attempt,state,receipt,created_ms,updated_ms)
            VALUES('root',?,?,'completed',?,?,?)""", (operation, attempt, issued, at, at))
        changed = db.execute("""UPDATE order_dispatch SET source=?,slot=0,constraints_json=?
            WHERE uid=? AND order_id=? AND source IS NULL""", (source, limits, uid, order_id))
        assert changed.rowcount == 1 and not db.execute("PRAGMA foreign_key_check").fetchall()
    return dict(action="personal.matter", assignment_ref=assignment, operation_id=operation, revision=1)


def accept(lab, ref, submitted):
    matter = lab.api("secretary", **ref)
    assert matter["state"] == "submitted" and matter["target"]["order_id"] == submitted["id"]
    assert submitted["dispatch_scope"]["local_only"]
    with Terminal(lab).open("zh", 180, 48) as tty:
        tty.wait("待你验收 1", also=("F6",))
        tty.keys("F6")
        tty.wait("成果仅限项目内使用", also=("生成本机试用副本", "仅验收", "退回"),
                 absent=("待批目录交付单", "D  验收"))
        # A hidden shortcut must also be inert. Esc leaves this exact goal submitted.
        tty.keys("d", "Escape")
        tty.wait("待你验收 1", absent=("仅验收", "立即交付"))
        assert lab.board(PROJECT)["orders"][0]["state"] == "SUBMITTED"
        tty.keys("F6")
        tty.wait("成果仅限项目内使用", also=("仅验收",), absent=("待批目录交付单",))
        tty.keys("y")
        tty.wait("验收通过", also=("仅关联个人交办时可从 F7 → 已结束 → 原交办 → V → T",), absent=("立即交付",))
    receipt = lab.work(PROJECT, action="version.get", revision=2)
    integration = submitted["integration"]
    assert receipt["action"] == "version.promote" and receipt["actor"] == "0"
    assert receipt["local_only"] and receipt["approved_revision"] == 2
    assert receipt["order_id"] == submitted["id"] and receipt["order_version"] == submitted["version"]
    assert receipt["snapshot_id"] == integration["snapshot_id"]
    assert receipt["root"] == integration["verification"]["root"]
    assert receipt["verification"] == integration["verification"]
    assert not lab.work(PROJECT, action="delivery.list")["items"]
    return receipt


def retrieve(lab, ref, receipt):
    matter = lab.api("secretary", **ref)
    assert matter["state"] == "accepted" and matter["lane"] == "closed"
    order = receipt["order_id"]
    assert matter["target"] == dict(project=PROJECT, instance=receipt["uid"], order_id=order,
                                     order_version=receipt["order_version"] + 1)
    views = lab.home / "data/snapshots/views" / receipt["uid"]
    assert not list(views.glob("*"))
    expected = MODULE.format(revision="first").encode()
    peer = Terminal(lab)
    peer.args[2] = str(lab.home / "reopen.sock")
    with peer.open("zh", 220, 48) as tty:
        tty.wait("F7", also=("交办",))
        tty.keys("F7")
        tty.wait("我的交办", also=("已结束 1", receipt["outcome"]))
        tty.keys("Enter")
        for index in range(2):
            tty.wait("交办详情", also=("查看交付结果", order), absent=("本机试用副本目录",))
            tty.keys("v")
            tty.wait("已验收的交付结果", also=("取回本机试用副本", order), absent=("本机试用副本目录",))
            before = set(views.glob("*"))
            tty.keys("t")
            screen = tty.wait("本机试用副本目录", also=("修改此副本不会改变已验收版本", order))
            folder, = set(views.iterdir()) - before
            assert folder.resolve() == folder and str(folder) in screen
            assert all(not (d.stat().st_mode & 0o077) for d in (views, views.parent))
            file = folder / "login.py"
            assert not file.is_symlink() and file.read_bytes() == expected
            if index == 0:
                first, edit = file, nonce()
                first.write_text(edit)
                tty.keys("Escape")
            else:
                assert first.read_text() == edit and not first.samefile(file)


def exercise(lab):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        desk = lab.account(stack, "desk", "0", "pi")
        with lab.serve() as process:
            lab.profile("desk")
            lab.service("secretary", "desk")
            order = create_goal(lab)
            uid = lab.board(PROJECT)["instance"]
            lab.api("secretary", action="access", project=PROJECT, instance=uid, enabled=True,
                    version=lab.api("secretary", action="status")["version"])
            page = lab.api("secretary", action="personal.list")
        assert process.poll() is not None and not engine.posts and not desk.posts
        ref = bind_assignment(lab, page, uid, order)
        with lab.serve():
            target = lab.api("secretary", **ref)["target"]
            assert target["instance"] == uid and target["order_id"] == order
            start_goal(lab, engine, order)
            approved = accept(lab, ref, submitted_goal(lab))
            assert approved["uid"] == uid and approved["order_id"] == order
            # Advance the real project to different bytes before the first retrieval.
            baseline = lab.work(PROJECT, action="version.get", revision=1)
            lab.write(PROJECT, action="version.restore", revision=2, target_revision=1,
                      snapshot_id=baseline["snapshot_id"], note=nonce())
            head = lab.board(PROJECT)["project_version"]
            assert head["revision"] == 3 and head["root"] == baseline["root"] != approved["root"]
            retrieve(lab, ref, approved)
            assert lab.board(PROJECT)["project_version"] == head
            assert lab.work(PROJECT, action="version.get", revision=2) == approved
            assert not lab.work(PROJECT, action="delivery.list")["items"]
            assert not (lab.home / (PROJECT + "-v2")).exists()
            assert (lab.home / ("input-" + PROJECT) / "login.py").read_text() == "# stub"
            assert engine.checked == 7 and not desk.posts
            print("Local-only F6, original v2 copies via F7 after v3, private edits isolated, zero deliveries")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="mpa-accepted-") as tmp:
        exercise(Lab(Path(tmp)))
