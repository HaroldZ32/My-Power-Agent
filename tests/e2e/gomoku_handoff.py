"""Combined-branch staged regression. No real providers or API writes to the project."""
import argparse
from contextlib import ExitStack
import hashlib
from io import BytesIO
from zipfile import ZipFile
from pathlib import Path
import json
import tempfile

from personal_tools import model_input, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal
from gomoku_journey import REQUEST, snapshot


ACCEPT = "验收 gomoku 这版，核对独立测试的同一版，把离线包交到本机。"


def script(api, messages, names):
    data = model_input(messages)
    if data["user"] == ACCEPT:
        cont = data.get("continuation") or {}
        if not cont:
            return "chat_goal", dict(action="accept", project="gomoku", note="Verified package")
        assert cont["confirmed"]
        if cont["tool"] == "chat_goal":
            return "chat_delivery", dict(action="publish", project="gomoku", method="directory")
        assert cont["tool"] == "chat_delivery" and cont["result"]["status"] == "SUCCEEDED"
        return "LOCAL-DELIVERED"
    assert data["user"] == REQUEST
    if any(m["role"] == "tool" for m in messages):
        raise AssertionError("Unexpected tool response in the scripted appointment")
    cont = data.get("continuation") or {}
    if not cont:
        return "chat_project", dict(action="create", project="gomoku", **({"versioned": True} if api.files else {}))
    assert cont.get("confirmed"), cont
    tool = cont["tool"]
    if tool == "chat_project":
        return "chat_staffing", dict(standalone=True, mode="hire", count=1,
                                    profile="crew", harness="pi", position="总经理候选人")
    if tool == "chat_staffing" and cont["result"]["joined"] == 0:
        candidate, = cont["result"]["people"]
        api.director.owner = candidate["id"]
        return "chat_assignment", dict(action="appoint", person=candidate["id"], projects=["gomoku"], days=1, level=1)
    if tool == "chat_assignment":
        return "chat_model_config", dict(action="service_set", service_role="manager", profile="director")
    if tool == "chat_model_config":
        return "chat_staffing", dict(mode="hire", count=3, harness="pi", project="gomoku",
                                    profile="crew", position="INVENTED")
    if tool == "chat_staffing" and cont["result"]["joined"] == 3:
        return "chat_goal", dict(action="create", project="gomoku", outcome="INVENTED",
                                 scope="INVENTED", acceptance="INVENTED", verification="INVENTED",
                                 write_paths=list(api.files) or ["index.html"], dispatch="run",
                                 max_calls=5 if api.files else 1, require_independent=True)
    assert tool == "chat_goal"
    return "GOAL-RECEIPT"


def verified_files(source):
    if not source:
        return {}
    if source == "fixture":
        return {"index.html": "<!doctype html><title>Local delivery regression</title>\n"}
    # Optional replay of the previously tested release. Never unpack paths or
    # execute files from the operator's archive. Send bytes only to the local Pi double.
    raw = Path(source).read_bytes()
    if hashlib.sha256(raw).hexdigest() != "7df9231846524beb08b55636742c3ba6837e85fa4d73654ede7f3554b9994a63":
        raise ValueError("Expected the verified Gomoku 1.0.0 package")
    with ZipFile(BytesIO(raw)) as f:
        return {name: f.read(name).decode() for name in f.namelist() if not name.endswith("/")}


def replay_work(lab, crew, messages, files):
    board = lab.board("gomoku")
    parent = board["orders"][0]
    active, = [o for o in board["orders"] if o.get("run")]
    assert active["owner"] == crew.owner
    replies = [m["content"] for m in messages if m.get("role") == "tool"]
    if crew.owner == crew.dev:
        if len(replies) <= len(files):
            path = list(files)[len(replies) - 1]
            return dict(tool="write", args=dict(path=path, content=files[path]))
        crew.owner = board["leader"]
        return dict(action="submit", evidence="Prepared reviewed files")
    if crew.owner == crew.qa:
        assert active["integration_check"]
        if len(replies) == 1:
            return dict(tool="bash", args=dict(command="python3 -B -c 'import hashlib,pathlib; "
                        "print({str(p):hashlib.sha256(p.read_bytes()).hexdigest() "
                        "for p in pathlib.Path().rglob(\"*\") if p.is_file()})'"))
        assert all(hashlib.sha256(s.encode()).hexdigest() in str(replies[-1]) for s in files.values())
        crew.owner = board["leader"]
        return dict(action="submit", passed=True, evidence="All file digests match")
    assert crew.owner == board["leader"] and active["id"] == parent["id"]
    children = board["orders"][1:]
    if not children:
        crew.owner = crew.dev
        task = dict(action="create", owner=crew.dev, outcome="Assemble the offline package",
                    scope="Reviewed source files", acceptance="All files present", write_paths=list(files))
        return dict(action="wait", note="Waiting for package", actions=[task])
    approvals = [dict(action="accept", id=o["id"], note="Checked") for o in children if o["state"] == "SUBMITTED"]
    if not parent.get("integration"):
        crew.owner = crew.qa
        review = dict(orders=[children[0]["id"]], verifier=crew.qa, checks="Check every digest")
        return dict(action="wait", note="Verify package", actions=approvals, integrate=review)
    check, = [o for o in children if o["id"] == parent["integration"]["check_id"]]
    assert check["owner"] == crew.qa and check["integration_check"]["passed"]
    return dict(action="submit", actions=approvals, integration_id=parent["integration"]["id"],
                evidence="Offline package contents verified")


def deliver(lab, tty, files):
    board = lab.until(lambda: lab.board("gomoku"),
                      lambda b: b["orders"][0]["state"] == "SUBMITTED", timeout=100)
    assert len(board["orders"]) == 3
    dest = lab.home / "gomoku-v2"
    tty.say(ACCEPT)
    tty.wait("仅批准本版", also=("验证人",), timeout=35)
    req, = turns(lab)["pending"]
    assert req["tool"] == "chat_goal" and req["effect"]["input"]["action"] == "version.promote"
    tty.keys("1", "Enter")
    tty.wait("立即交付", also=("gomoku-v2",), timeout=35)
    req, = turns(lab)["pending"]
    assert req["tool"] == "chat_delivery" and req["effect"]["order"]["source"]["revision"] == 2
    assert req["effect"]["order"]["destination"] == str(dest) and not dest.exists()
    tty.keys("1", "Enter")
    tty.wait("LOCAL-DELIVERED", timeout=40)
    receipt, = lab.work("gomoku", action="delivery.list")["items"]
    assert receipt["state"] == "SUCCEEDED" and receipt["attempt"] == 1
    assert {str(p.relative_to(dest)): p.read_bytes() for p in dest.rglob("*") if p.is_file()} == {
        name: content.encode() for name, content in files.items()}
    assert len(turns(lab)["items"]) == 2
    saved = snapshot(lab)
    assert saved["boards"]["gomoku"]["runs"] == 5
    assert len(saved["decisions"]) == 10 and all(d["decision"] == "approve" for d in saved["decisions"])
    print("PASS delivery replay", len(files), "files, 2 messages, 10 decisions, 5 work runs", flush=True)


def run(lab, files):
    def respond(api, request, identity):
        raw = json.dumps(request["messages"], ensure_ascii=False)
        assert "INVENTED" not in raw
        if api is manager:
            if api.checked == 1:
                return dict(positions=["负责人", "开发", "独立测试"], people=[], alternatives=[],
                            reason="开发与复测分开", impact="三个独立角色")
            assert api.checked == 2
            return dict(outcome="离线五子棋", scope="由负责人分派开发与独立测试",
                        acceptance="禁手、交换和防守", verification="本机解压后测试")
        if files:
            return replay_work(lab, crew, request["messages"], files)
        assert "离线五子棋" in raw
        return dict(action="wait", note="Actual leader dispatch observed")

    with ExitStack() as stack:
        manager = lab.account(stack, "director", "0", "pi")
        crew = lab.account(stack, "crew", "0", "pi")
        manager.workflow = crew.workflow = respond
        api = setup(lab, stack, script)
        api.director = manager
        api.files = files
        lab.profile("director")
        lab.profile("crew")
        lab.api("models", action="default.set", harness="pi", profile_id="crew", revision=1, request_id=nonce(),
                version=lab.api("models", action="list")["version"])
        initial = snapshot(lab)
        assert not initial["manager"] and not initial["boards"] and len(initial["people"]) == 1
        with Terminal(lab).open("zh", 158, 52) as tty:
            tty.say(REQUEST)
            ids, team = [], []
            expected = [
                ("chat_project", "create"),
                ("chat_staffing", "hire"),
                ("chat_assignment", "appoint"),
                ("chat_model_config", "service_set"),
                ("chat_staffing", "consult_manager"),
                ("chat_staffing", "hire"),
                ("chat_goal", "consult_manager"),
                ("chat_goal", "create"),
            ]
            for tool, action in expected:
                page = lab.until(
                    lambda: turns(lab),
                    lambda p: (p["pending"] and p["pending"][0]["id"] not in ids) or
                              (p["items"] and p["items"][-1]["status"] in ("done", "interrupted")),
                    timeout=40,
                )
                assert page["pending"], page["items"][-1].get("reason")
                request, = page["pending"]
                effect = request["effect"]
                actual = effect.get("action") or effect.get("mode") or request["input"].get("mode")
                assert (request["tool"], actual) == (tool, action), (tool, actual)
                assert request["kind"] == "plan"
                ids.append(request["id"])
                if tool == "chat_goal" and action == "create":
                    board = lab.board("gomoku")
                    crew.owner = board["leader"]
                    assert board["leader"] and len(board["seats"]) == 3 and not board["orders"]
                    assert manager.owner not in board["seats"] and manager.checked == 2
                    assert effect["order"]["scope"] == "由负责人分派开发与独立测试"
                    assert effect["grant"]["max_calls"] == (5 if files else 1)
                    assert len(team) == 3 and team[0]["id"] == crew.owner
                    crew.dev, crew.qa = team[1]["id"], team[2]["id"]
                if tool == "chat_staffing" and action == "hire" and len(effect["people"]) == 3:
                    team = effect["people"]
                tty.wait("仅批准本版", also=("方案核对",))
                tty.keys("1", "Enter")
            tty.wait("GOAL-RECEIPT", timeout=40)
            evidence = snapshot(lab)["manager_evidence"]["gomoku"]
            assert all(evidence[k]["result"] == "coordinated" for k in ("first_team", "first_order")), evidence
            if files:
                deliver(lab, tty, files)
                return
            board = lab.until(lambda: lab.board("gomoku"),
                              lambda b: b["orders"] and b["orders"][0]["state"] == "WAITING", timeout=40)
            assert len(board["orders"]) == 1 and board["orders"][0]["owner"] == crew.owner
            assert len(turns(lab)["items"]) == 1 and crew.checked == 1
            print("PASS", len(ids), "reviews", manager.checked, "manager calls", crew.checked,
                  "leader run", api.posts, "secretary posts")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable assertions for scripted approvals")
    with tempfile.TemporaryDirectory(prefix="gm-combined-") as home:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--through-delivery", nargs="?", const="fixture", metavar="ZIP")
        run(Lab(Path(home)), verified_files(parser.parse_args().through_delivery))
