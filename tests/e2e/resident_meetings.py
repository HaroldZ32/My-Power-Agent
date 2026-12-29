"""V13. Two authenticated resident MCP clients and a disposable daemon, no model."""
from contextlib import ExitStack
import json
from pathlib import Path
import select
import subprocess
import tempfile

from harness_profiles import BINS
from roadmap_lab import Lab, nonce


class Seat:
    def __init__(self, lab, stack, agent, role):
        env = lab.env | dict(MPA_PROJECT_ROLE=role, AGENT_CHANNEL_CREDENTIALS_FILE=str(
            lab.root / "state/credentials" / f"agent-{agent}.json"))
        self.process = stack.enter_context(subprocess.Popen(
            [BINS / "agent-channel", "mcp"], env=env, cwd=lab.home, text=True,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE))
        stack.callback(self.process.terminate)
        hello = self.rpc("initialize", protocolVersion="2025-11-25", capabilities={},
                         clientInfo=dict(name="test", version="1"))
        assert hello["protocolVersion"] == "2025-11-25"
        self.version = hello["serverInfo"]["version"]

    def rpc(self, method, **params):
        key = nonce()
        request = dict(jsonrpc="2.0", id=key, method=method, params=params)
        print(json.dumps(request), file=self.process.stdin, flush=True)
        assert select.select([self.process.stdout], [], [], 5)[0], method
        response = json.loads(self.process.stdout.readline())
        assert response["id"] == key and "result" in response, method
        return response["result"]

    def tools(self):
        return {t["name"] for t in self.rpc("tools/list")["tools"]}

    def call(self, name, fail=False, **args):
        result = self.rpc("tools/call", name=name, arguments=args)
        data = result["structuredContent"]
        assert result["isError"] == fail, (name, data.get("error"))
        return data

    def work(self, **request):
        return self.call("project_plan", action="work", request=request)

    def notice(self, stage):
        seq, = self.work(action="list")["meeting_inbox"]
        brief = self.call("requirement_meeting_get", notice_id=seq)
        assert brief["stage"] == stage
        return brief

    def submit(self, brief, **reply):
        fields = {key: brief[key] for key in ("notice_id", "meeting_id", "round", "stage", "material")}
        request = dict(**fields, request_id=nonce(), reply=reply)
        first = self.call("requirement_meeting_submit", **request)
        assert self.call("requirement_meeting_submit", **request) == first
        return first


def run(lab):
    lab.env.update(MPA_HOST_MODE="off", GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                   GIT_AUTHOR_EMAIL="test@example.invalid", GIT_COMMITTER_EMAIL="test@example.invalid")
    with lab.serve(), ExitStack() as stack:
        repo = lab.home / "repo"
        repo.mkdir()
        (repo / "README.md").write_text("r1")
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(repo))
        clients = []
        for actor, role in [("8961", "leader"), ("8962", "member")]:
            lab.spawn(actor)
            seat = Seat(lab, stack, actor, role)
            assert not any(t.startswith("requirement_meeting_") for t in seat.tools())
            lab.api(f"orchestrator/agents/{actor}/hire", project_name="a",
                    harness="codex", is_leader=role == "leader")
            assert {"requirement_meeting_get", "requirement_meeting_submit"} <= seat.tools()
            clients.append(seat)
        lead, member = clients
        order = lab.write(action="create", outcome="r1", scope="s1", acceptance="a1",
                          meeting_when="before_work", work_kind="read_only")["id"]

        def change(action, **fields):
            board = lead.work(action="list")
            return lead.work(action=action, id=order, version=board["version"],
                             request_id=nonce(), expected_instance=board["instance"], **fields)

        attempt = change("start")["attempt"]
        change("meeting.open", attempt=attempt, topic="t1", question="q1", impact="i1", options=["a", "b"])
        for seat in clients:
            brief = seat.notice("ready")
            if seat is lead:
                member.call("requirement_meeting_get", notice_id=brief["notice_id"], fail=True)
            seat.submit(brief, action="ready")
        for seat in clients:
            seat.submit(seat.notice("opinion"), action="opinion", position="p1", basis="b1")
        review = lead.notice("review")
        done = lead.submit(review, action="conclude", conclusion="c1", basis="b1",
                           conditions="a1", sources=review["draft"]["sources"])
        assert done["phase"] == "CLOSED" and not lead.work(action="list")["meeting_inbox"]
        assert change("start")["attempt"] != attempt
        print(f"agent-channel {lead.version} MCP 2025-11-25 V13 passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="resident-") as directory:
        run(Lab(Path(directory)))
