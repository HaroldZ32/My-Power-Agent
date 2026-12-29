"""Model-free public actions for isolated M72–M78 protocol checks."""
from contextlib import closing, contextmanager
import json
from pathlib import Path
import socket
import sqlite3
import tempfile

from roadmap_lab import Lab, nonce

MANAGER, LEADER, MEMBER = "8531", "8532", "8533"


@contextmanager
def isolated():
    if not __debug__:
        raise SystemExit("Protocol checks require Python assertions")
    with tempfile.TemporaryDirectory(prefix="mpa-protocol-") as home:
        lab = Lab(Path(home))
        lab.env["MPA_HOST_MODE"] = "off"
        yield lab


def records(lab, sql, *args):
    path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(path, uri=True)) as db:
        return db.execute(sql, args).fetchall()


def project(lab, *, manager=None, resident=False):
    if resident:
        source = lab.home / "source"
        source.mkdir()
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(source))
    else:
        lab.new_project("a")
    for actor in (LEADER, MEMBER):
        lab.spawn(actor)
        if resident:
            lab.api(f"orchestrator/agents/{actor}/hire", project_name="a",
                    harness="codex", is_leader=actor == LEADER)
        else:
            lab.write(action="join", agent=actor, harness="pi")
    if not resident:
        lab.write(action="leader", agent=LEADER)
    lab.write(action="automatic", on=False)
    access = lab.api("secretary", action="access", project="a", enabled=True,
                     instance=lab.board()["instance"], version=lab.api("secretary", action="status")["version"])
    if manager is not None:
        lab.spawn(MANAGER)
        if manager:
            lab.api("secretary", action="profile", role="manager", version=access["version"],
                    profile=dict(harness="pi", model="fixture/manager"))
        lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"], level=2)


def pair(lab, *permissions):
    return lab.api("conversation", action="pair", project="a", label=nonce(),
                   permissions=["read", *permissions])


def request(lab, operation, action="work.submit"):
    caps = lab.api("conversation", project="a", action="capabilities")
    assert "conversation.actions.v2" in caps["capabilities"]
    return dict(project="a", action=action, requires="conversation.actions.v2",
                expected_instance=caps["instance"], expected_policy_version=caps["policy_version"],
                request_id=nonce(), operation=operation)


def create(lab, **fields):
    operation = dict(kind="create", work_kind="read_only", outcome=nonce())
    operation.update(fields)
    return request(lab, operation)


def review(lab, token, req, approve=True):
    pending = lab.request("conversation", dict(req, action="work.preview"), token=token)
    assert pending["status"] == "review" and pending["requires_confirm"]
    return dict(req, action="work.submit", operation_id=pending["operation_id"],
                revision=pending["revision"], review_id=pending["review_id"], approve=approve)


def receipt(lab, token, req, code=200):
    return lab.request("conversation", dict(action="receipt", project=req["project"],
                       request_id=req["request_id"]), token=token, code=code)


def channel(lab, actor, op, fail=False, **args):
    path = lab.root / "state/credentials" / f"agent-{actor}.json"
    request_body = dict(json.loads(path.read_text()), op=op, **args)
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(8)
        client.connect(str(lab.root / "state/channel.sock"))
        client.sendall((json.dumps(request_body) + "\n").encode())
        with client.makefile() as reply:
            answer = json.loads(reply.readline())
            assert answer["ok"] == (not fail), (op, answer.get("error"))
            return answer


def work(lab, actor, action, fail=False, **fields):
    body = dict(action=action, request_id=nonce(), version=lab.board()["version"], **fields)
    return channel(lab, actor, "project_plan", action="work", request=body, fail=fail)
