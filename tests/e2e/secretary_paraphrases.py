"""Replay independently collected intent extractions through Pi and local review.

The saved outputs make the boundary checks repeatable. Running this script
does not evaluate model comprehension. See the separate blind observations
in the acceptance report. This fixture never uses an operator login.
"""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce


CASES = [
    ("咱这摊还差个搭把手的，匀一位过来吧。", dict(action="add", count=1)),
    ("有谁这会儿手头比较松，能分点精力？", dict(action="available")),
    ("The project could use a pair of extra hands on Pi. Bring two teammates aboard.",
     dict(action="add", count=2, harness="pi")),
    ("把小夏那一席的思考深度拨到 high，原账户接着用。",
     dict(action="configure", name="小夏", effort="high")),
    ("独立开个新人档案，名字就取 June，算在本组。", dict(action="create", name="June")),
    ("我想知道 Linda 眼下折腾的那件事到了哪一步。", dict(action="progress", name="Linda")),
    ("假如要多两个人手，怎么操作？", dict(action="unknown")),
]


def exercise(lab, stack):
    api = lab.account(stack, "desk", "unused", "pi")
    models = lab.home / "private-desk" / "models.json"
    config = json.loads(models.read_text())
    config["providers"]["fixture"]["models"][0]["reasoning"] = True
    models.write_text(json.dumps(config))
    lab.refs["desk"] = lab.import_login("desk")
    with lab.serve():
        lab.new_project("a")
        for agent, name in (("8781", "Linda"), ("8782", "小夏"), ("8783", "Yuki"), ("8784", "Val")):
            lab.invoke("mpa_agent", "--no-auto-launch", "spawn", "--name", name, "--id", agent)
        lab.profile("desk")
        for agent in ("8781", "8782"):
            lab.write(action="join", agent=agent, harness="pi", profile_id="desk", revision=1)
        lab.write(action="leader", agent="8781")
        lab.service("secretary", "desk")
        status = lab.api("secretary", action="status")
        api.owner = status["agent_id"]
        base = lab.board()
        scope = dict(action="draft", project="a", expected_instance=base["instance"])
        for number, (text, recorded) in enumerate(CASES, 1):
            before = api.calls
            local = lab.api("secretary", **scope, step="edit", text=text, request_id=nonce())
            assert api.calls == before
            result, path = local, "local"
            if local.get("reason") == "not_understood" and recorded["action"] != "unknown":
                path = "recorded"
                api.reply = json.dumps(recorded, ensure_ascii=False)
                req = dict(**scope, text=text, step="interpret", permit="utterance_only",
                           expected_policy_version=status["version"], request_id=nonce())
                result = lab.api("secretary", **req)
                original = api.calls
                assert original > before and lab.api("secretary", **req) == result and api.calls == original
            action = recorded["action"]
            detail = result.get("reason") or result.get("preview", {}).get("kind")
            print(number, path, action, result["status"], detail, flush=True)
            if action == "unknown":
                assert "review_id" not in result and "draft_id" not in result and api.calls == before
            elif action == "available":
                assert result["reason"] == "read_only" and len(result["people"]) >= 2
            elif action == "progress":
                assert result["reason"] == "progress" and result["people"][0]["id"] == "8781"
            else:
                assert result["status"] == "review"
                preview = result["preview"]
                if action == "add":
                    assert preview["kind"] == "team" and len(preview["added"]) == recorded["count"]
                    assert preview["leader"] == "8781"
                elif action == "configure":
                    assert preview["kind"] == "profile" and preview["runtime"]["effort"] == "high"
                    assert preview["runtime"]["source_ref"] == lab.refs["desk"]
                    assert [v["id"] for v in result["selected"]] == ["8782"]
                else:
                    assert preview["kind"] == "person" and preview["name"] == "June"
                cancelled = lab.api("secretary", **scope, step="edit", text="取消", request_id=nonce(),
                                    draft_id=result["draft_id"], revision=result["revision"])
                assert cancelled["status"] == "cancelled"
            assert api.secret not in json.dumps(result)
            after = lab.board()
            for key in ["seats", "leader", "orders", "automatic", "version"]:
                assert after[key] == base[key]
        assert len(lab.api("models", action="list")["profiles"]) == 1
        print("No change to seats, profiles, authority, orders or active leader.")


if __name__ == "__main__":
    with ExitStack() as stack:
        root = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-language-"))
        exercise(Lab(Path(root)), stack)
