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

# A different participant wrote these utterances without seeing the parser.
# The second extraction kept the count but lost both names. Recover them
# locally from the eligible roster or ask again, never fill from the top.
FOLLOW_UP = [
    ("咱们这个工程再加个叫小满的同事吧，用 Pi 跑 fixture/bench，负责人还是原来那位。",
     dict(action="add", count=1, name="小满", harness="pi", model="fixture/bench", leader=False)),
    ("Could you bring Nora and Ellis onto this project?",
     dict(action="add", count=2)),
    ("帮我把小夏用的模型换成 fixture/draft 就行，账号照旧。",
     dict(action="configure", name="小夏", model="fixture/draft")),
    ("那 Linda 手上那块儿呢，有没有遇到什么卡点？",
     dict(action="progress", name="Linda")),
    ("先帮我看看现在谁有空，暂时别往项目里加人。",
     dict(action="available")),
    ("给咱们项目新建一个叫星河的成员，别从其他组调人过来。",
     dict(action="create", count=1, name="星河")),
    ("刚才群里有人提议给项目再加个测试同学，我先跟你说一声，别急着操作。",
     dict(action="unknown")),
]


def exercise(lab, stack):
    api = lab.account(stack, "desk", "unused", "pi")
    models = lab.home / "private-desk" / "models.json"
    config = json.loads(models.read_text())
    specs = config["providers"]["fixture"]["models"]
    specs[0]["reasoning"] = True
    specs.append(dict(specs[0], id="draft", name="Draft"))
    models.write_text(json.dumps(config))
    lab.refs["desk"] = lab.import_login("desk")
    with lab.serve():
        lab.new_project("a")
        for agent, name in (("8781", "Linda"), ("8782", "小夏"), ("8783", "Yuki"), ("8784", "Val"),
                            ("8785", "Nora"), ("8786", "Ellis"), ("8787", "小满")):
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
        for number, (text, recorded) in enumerate(CASES + FOLLOW_UP, 1):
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
            if recorded.get("name") == "小满":
                # Reimporting the updated Pi catalog created two logins with
                # the same label. Only the revised login has our desk profile.
                assert result.get("reason") == "choose_source"
                assert [v["name"] for v in result["selected"]] == ["小满"]
                choices = result["choices"]
                assert len(choices) == 2
                pick, = [i for i, row in enumerate(choices, 1)
                         if row["runtime"]["source_ref"] == lab.refs["desk"]]
                result = lab.api("secretary", **scope, step="edit", text=f"第{pick}个",
                                 request_id=nonce(), draft_id=result["draft_id"], revision=result["revision"])
                assert api.calls == before
                print(number, "selected login", result["status"], result.get("reason"), flush=True)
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
                    if recorded.get("name"):
                        assert [v["name"] for v in result["selected"]] == [recorded["name"]]
                        assert preview["added"] == ["8787"]
                        selected = next(row for row in preview["team"] if row["id"] == "8787")
                        assert selected["runtime"]["source_ref"] == lab.refs["desk"]
                        assert selected["runtime"]["model"] == recorded["model"]
                        assert selected["runtime"]["harness"] == recorded["harness"]
                    if "Nora" in text:
                        assert set(preview["added"]) == {"8785", "8786"}
                elif action == "configure":
                    assert preview["kind"] == "profile"
                    if "effort" in recorded:
                        assert preview["runtime"]["effort"] == recorded["effort"]
                    if "model" in recorded:
                        assert preview["runtime"]["model"] == recorded["model"]
                    assert preview["runtime"]["source_ref"] == lab.refs["desk"]
                    assert [v["id"] for v in result["selected"]] == ["8782"]
                else:
                    assert preview["kind"] == "person" and preview["name"] == recorded["name"]
                cancelled = lab.api("secretary", **scope, step="edit", text="取消", request_id=nonce(),
                                    draft_id=result["draft_id"], revision=result["revision"])
                assert cancelled["status"] == "cancelled"
            assert api.secret not in json.dumps(result)
            after = lab.board()
            for key in ["seats", "leader", "orders", "automatic", "version"]:
                assert after[key] == base[key]
        # Separate from the blind corpus. Changing the names while keeping
        # the count must replace the recommended candidates without a call.
        calls = api.calls

        def edit(text, draft=None):
            ref = dict(draft_id=draft["draft_id"], revision=draft["revision"]) if draft else {}
            return lab.api("secretary", **scope, step="edit", text=text, request_id=nonce(), **ref)

        settings = edit("请加两名成员，用 Pi，账号照旧。")
        assert settings["intent"]["harness"] == "pi" and not settings["intent"]["source"]
        assert settings["preview"]["added"] == ["8783", "8784"]
        assert edit("取消", settings)["status"] == "cancelled"
        initial = edit("请加两名成员。")
        assert initial["preview"]["added"] == settings["preview"]["added"]
        named = edit("请加两名成员，Nora和Ellis。", initial)
        assert named["preview"]["added"] == ["8785", "8786"]
        assert named["original"] == initial["original"] and "selection_text" not in named
        partial = edit("请加两名成员，Nora与未知。", named)
        assert partial["reason"] == "unverified_member_list" and "review_id" not in partial
        restored = edit("撤回上一步", partial)
        assert restored["preview"]["added"] == named["preview"]["added"]
        assert edit("取消", restored)["status"] == "cancelled"
        assert api.calls == calls and lab.board()["seats"] == base["seats"]
        assert len(lab.api("models", action="list")["profiles"]) == 1
        print("No change to seats, profiles, authority, orders or active leader.")


if __name__ == "__main__":
    with ExitStack() as stack:
        root = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-language-"))
        exercise(Lab(Path(root)), stack)
