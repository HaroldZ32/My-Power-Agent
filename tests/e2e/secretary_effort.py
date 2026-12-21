"""Natural-language settings are resolved against a scoped, real Pi SDK catalog."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
from roadmap_lab import Lab, nonce


def exercise(lab):
    with ExitStack() as stack:
        api = lab.account(stack, "local", "8532", "pi")
        source = lab.home / "private-local" / "models.json"
        catalog = json.loads(source.read_text())
        catalog["providers"]["fixture"]["models"][0]["reasoning"] = True
        source.write_text(json.dumps(catalog))
        ref = lab.refs["local"] = lab.import_login("local")
        with lab.serve():
            lab.new_project("a")
            lab.profile("local")
            for agent in ["8531", "8532", "8533", "8534"]:
                lab.spawn(agent)
            for agent in ["8531", "8532", "8533"]:
                lab.write(action="join", agent=agent, harness="pi", profile_id="local", revision=1)
            lab.write(action="leader", agent="8531")
            before = lab.board()
            scope = dict(action="draft", project="a", expected_instance=before["instance"])

            def call(step, **params):
                return lab.api("secretary", step=step, **scope, **params)

            def edit(raw, d=None):
                ref = dict(draft_id=d["draft_id"], revision=d["revision"]) if d else {}
                return call("edit", request_id=nonce(), text=raw, **ref)

            def approve(d):
                fields = dict(draft_id=d["draft_id"], revision=d["revision"],
                              request_id=nonce(), review_id=d["review_id"])
                result = call("apply", **fields)
                assert result == call("apply", **fields) == call("receipt", request_id=fields["request_id"])
                return result

            # A Pi shorthand must survive normalization to the SDK model ID.
            legacy = edit("@8532 的模型换成 fixture/bench:high，账号照旧")
            assert legacy["status"] == "review" and legacy["preview"]["kind"] == "profile", (
                legacy["status"], legacy.get("reason"), legacy.get("preview", {}).get("kind"))
            rt = legacy["preview"]["runtime"]
            assert rt["model"] == "fixture/bench" and rt["effort"] == "high"
            assert rt["source_ref"] == ref
            assert edit("取消", legacy)["status"] == "cancelled"
            conflict = edit("@8532 的模型换成 fixture/bench:high，强度 low")
            assert conflict["status"] == "choose" and conflict["reason"] == "pi_effort_conflict"
            assert "review_id" not in conflict
            assert edit("取消", conflict)["status"] == "cancelled"
            assert lab.board() == before
            d = edit("@8532 的强度改为 medium，账号照旧")
            assert d["status"] == "review" and d["preview"]["kind"] == "profile", (d.get("status"), d.get("reason"))
            assert d["preview"]["runtime"]["source_ref"] == ref
            assert len(lab.api("models", action="list")["profiles"]) == 1
            created = approve(d)
            assert created["status"] == "created" and created["receipt"]["kind"] == "profile"
            assert lab.board()["seats"] == before["seats"]
        with lab.serve():
            assert call("current")["revision"] == created["revision"]
            assign = edit("刷新", created)
            assert assign["preview"]["effects"][0]["new"]["effort"] == "medium"
            assert approve(assign)["status"] == "done"
            mid = lab.board()
            assert mid["seats"]["8532"]["source_ref"] == ref
            assert mid["seats"]["8532"]["effort"] == "medium"
            for agent in ("8531", "8533"):
                assert mid["seats"][agent] == before["seats"][agent]
            legacy = edit("@8532 的模型换成 fixture/bench:high，账号照旧")
            assert legacy["preview"]["runtime"]["effort"] == "high"
            assert edit("取消", legacy)["status"] == "cancelled"
            higher = edit("@8532 的强度调高一档")
            assert higher["preview"]["runtime"]["effort"] == "high"
            assert edit("取消", higher)["status"] == "cancelled"
            assert lab.board()["seats"] == mid["seats"]
            add = edit("再加一名工程成员，用 Pi，模型选 fixture/bench，强度 medium")
            assert add["reason"] == "choose_source" and len(add["choices"]) == 2
            pick = next(i for i, item in enumerate(add["choices"], 1)
                        if item["runtime"]["source_ref"] == ref)
            add = edit(f"第{pick}个，强度照旧", add)
            assert add["preview"]["kind"] == "team"
            approve(add)
            after = lab.board()
            assert after["seats"]["8534"] == mid["seats"]["8532"]
            assert after["orders"] == before["orders"] and not after["automatic"]
            # A harness-only change should recover the exact previous private
            # preference, even if another profile is the first in the catalog.
            lab.batch([dict(agent="8532", harness="codex", model="sample", effort="low")])
            restore = edit("@8532 切换 Harness 到 Pi")
            assert restore["preview"]["kind"] == "runtime", restore.get("reason")
            effect = restore["preview"]["effects"][0]
            assert effect["source"] == "preference" and effect["new"] == mid["seats"]["8532"], effect
            approve(restore)
            assert lab.board()["seats"]["8532"] == mid["seats"]["8532"]
            assert edit("@8532 的强度调低一档")["preview"]["runtime"]["effort"] == "low"
            edit("取消", call("current"))
            # A missing model must offer real alternatives on this login.
            missing = edit("@8532 的模型改为 fixture/absent，账号照旧")
            assert missing["status"] == "choose" and missing["reason"] == "model_unavailable"
            options = missing.get("choices", [])
            assert options and all(item["runtime"]["source_ref"] == ref for item in options), options
            assert [v["runtime"]["model"] for v in options] == ["fixture/bench"]
            chosen = edit("第一个，强度照旧", missing)
            assert chosen["preview"]["effects"][0]["new"] == mid["seats"]["8532"], chosen.get("reason")
            edit("取消", chosen)
            other = lab.account(stack, "second", "8532", "pi")
            # Login changes cannot silently choose a different model just
            # because this login has no profile for the existing model.
            second = edit("@8532 的强度改为 high，来源 second")
            assert second["status"] == "choose" and second["reason"] == "effort_unverified", second.get("reason")
            edit("取消", second)
            lab.spawn("8535")
            query = edit("给这个工程加一名用 Pi 的工程成员，模型选 fixture/bench，强度 medium")
            assert query["reason"] == "choose_source" and len(query["choices"]) == 3
            pick = next(i for i, item in enumerate(query["choices"], 1)
                        if item["runtime"]["source_ref"] == ref)
            resolved = edit(f"第{pick}个，强度照旧", query)
            assert resolved["preview"]["team"][-1]["runtime"] == mid["seats"]["8532"]
            edit("取消", resolved)
            lab.api("models", action="create", profile_id="work", name="different",
                    harness="pi", model="fixture/bench", source_ref=lab.refs["second"],
                    version=lab.api("models", action="list")["version"], request_id=nonce())
            different = edit("@8532 改模型为 fixture/bench，来源 second")
            assert different["preview"]["effects"][0]["new"]["source_ref"] == lab.refs["second"], different.get("reason")
            edit("取消", different)
            wrong = edit("@8532 改模型为 fixture/bench，来源 different")
            assert wrong["status"] == "choose" and wrong["reason"] == "model_source_unavailable"
            edit("取消", wrong)
            # There are two separately imported logins named local.
            ambiguous = edit("@8532 的强度改为 high，来源 local")
            assert ambiguous["reason"] == "choose_source" and len(ambiguous["choices"]) == 2
            pick = next(i for i, item in enumerate(ambiguous["choices"], 1)
                        if item["runtime"]["source_ref"] == ref)
            invalid = edit(f"第{pick}个，强度 impossible", ambiguous)
            assert invalid["status"] == "choose" and invalid["reason"] == "effort_unavailable"
            cancelled = edit("取消", invalid)
            assert cancelled["status"] == "cancelled"
            # Selecting a replacement model for a member batch must not
            # spread the first member's private login to the others.
            lab.batch([dict(agent="8533", profile_id="work", revision=1)])
            mixed = lab.board()["seats"]
            assert mixed["8533"]["source_ref"] == lab.refs["second"]
            batch = edit("所有成员的模型改为 fixture/absent，账号照旧")
            assert batch["reason"] == "model_unavailable"
            choice = edit("第一个，强度照旧", batch)
            assert choice["status"] == "review" and choice["preview"]["kind"] == "runtime", choice.get("reason")
            effects = choice["preview"]["effects"]
            assert {r["agent"] for r in effects} == {"8532", "8533", "8534"}
            assert all(r["new"]["source_ref"] == mixed[r["agent"]]["source_ref"] for r in effects)
            edit("取消", choice)
            assert mixed == lab.board()["seats"]
            assert other.calls == 0 and lab.board()["seats"]["8532"] == mid["seats"]["8532"]
            # Saving the normalized profile must not lose the shorthand
            # level on the next, independent appointment confirmation.
            legacy = edit("@8532 的模型换成 fixture/bench:high，账号照旧")
            saved = approve(legacy)
            assert saved["status"] == "created" and lab.board()["seats"] == mixed
            final = edit("刷新", saved)
            assert final["preview"]["kind"] == "runtime", final.get("reason")
            seat = final["preview"]["effects"][0]["new"]
            assert seat["source_ref"] == ref and seat["effort"] == "high"
            assert seat["model"] == "fixture/bench"
            assert approve(final)["status"] == "done"
            assert lab.board()["seats"] == {**mixed, "8532": seat}
            assert api.calls == 0 and api.secret not in json.dumps(call("current"))
        print("Scoped SDK levels, separate binding, restart, relative change, cancellation and reuse OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="secretary-level-") as home:
        exercise(Lab(Path(home)))
