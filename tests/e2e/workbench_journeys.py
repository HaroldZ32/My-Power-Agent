"""H1/H2. Exercise real terminal paths with disposable local accounts."""
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import tempfile
import threading

from harness_profiles import check_effort, endpoint, login
from roadmap_lab import Lab, MODELS, nonce
from terminal_lab import Terminal


def primary(lab, stack):
    lab.env["TERM"] = "xterm-256color"
    MODELS["codex"] = "gpt-5.5"
    api = lab.account(stack, "studio", "8582", "codex")
    with lab.serve():
        lab.new_project("a")
        for agent in ("8581", "8582"):
            lab.spawn(agent)
        lab.write(action="join", agent="8581", harness="codex")
        lab.write(action="leader", agent="8581")
        base = lab.board()
        assert not lab.api("models", action="list")["profiles"]

        def draft():
            return lab.api("secretary", action="draft", step="current", project="a",
                           expected_instance=base["instance"])

        def view(kind):
            def matches(d):
                if d.get("status") == "choose":
                    raise AssertionError((kind, d.get("reason")))
                return d.get("status") == "review" and d["preview"]["kind"] == kind
            return lab.until(draft, matches, timeout=30)

        with Terminal(lab).open("en", 104, 32) as tty:
            tty.project_view()
            tty.paste("Add one Codex agent, model gpt-5.5, effort high")
            tty.keys("Enter")
            english = view("profile")
            assert english["intent"]["count"] == 1 and english["runtime"]["effort"] == "high"
            assert english["runtime"]["source_ref"] == lab.refs["studio"]
            tty.wait("Ctrl+Y")
            tty.type("cancel")
            tty.keys("Enter")
            lab.until(draft, lambda d: d["status"] == "cancelled", timeout=15)
        assert lab.board()["seats"] == base["seats"] and not lab.api("models", action="list")["profiles"]
        with Terminal(lab).open("zh", 104, 32) as tty:
            tty.project_view()
            tty.paste("给这个工程加个用 Codex 的工程成员，模型用 gpt-5.5，effort 选 high。")
            tty.keys("Enter")
            proposed = view("profile")
            runtime = proposed["preview"]["runtime"]
            assert runtime["source_ref"] == lab.refs["studio"] and runtime["effort"] == "high"
            assert "high" in tty.wait("单独保存新实例")
            assert not lab.api("models", action="list")["profiles"]
            tty.type("就按这个办。")
            tty.keys("Enter")
            tty.wait("Y 确认")
            assert not lab.api("models", action="list")["profiles"]
            tty.keys("Y")
            tty.wait("已单独保存实例")
            assert lab.board()["seats"] == base["seats"]
            tty.keys("C-y")
            team = view("team")
            assert team["preview"]["added"] == ["8582"] and team["preview"]["leader"] == "8581"
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            tty.wait("Y 确认")
            tty.keys("Y")
            tty.wait("已完成")
            assert lab.board()["seats"]["8582"] == runtime
            assert len(lab.api("models", action="list")["profiles"]) == 1
            tty.type("我想新建一个工程成员，叫 June，用 Codex，模型用 gpt-5.5，强度 high。")
            tty.keys("Enter")
            identity = view("person")
            generated = identity["preview"]["agent"]
            assert generated.isdigit() and generated not in lab.board()["seats"]
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            tty.wait("Y 确认")
            tty.keys("Y")
            tty.wait("未入组")
            assert generated not in lab.board()["seats"]
        with Terminal(lab).open("zh", 90, 30) as tty:
            tty.project_view()
            tty.wait("未入组")
            tty.keys("C-y")
            assert view("team")["preview"]["added"] == [generated]
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            assert "June" in tty.wait("Y 确认")
            tty.keys("Y")
            tty.wait("已完成")
        final = lab.board()
        assert final["seats"][generated] == runtime
        assert final["leader"] == "8581" and final["seats"]["8581"] == base["seats"]["8581"]
        assert not final["automatic"] and not final["orders"] and api.posts == 0
        assert api.secret not in json.dumps(draft())
        print("H1 · one discovered login, two independent confirmations, zero clarifications, "
              "resume identity, no order, grant or inference")


def appointment(lab, stack):
    actor = "8592"
    lab.env.update(TERM="xterm-256color", MPA_PI_BIN=shutil.which("pi"))
    for i, key in enumerate(("studio", "remote")):
        api = lab.apis[key] = stack.enter_context(endpoint("pi", i))
        api.owner, api.barrier = actor, threading.Barrier(1)
        api.level, api.selection, api.wire = "high", "fixture/bench", []
        folder = lab.home / ("private-" + key)
        login(folder, api)
        spec = folder / "models.json"
        config = json.loads(spec.read_text())
        choices = config["providers"]["fixture"]["models"]
        choices.append(dict(choices[0], id="alternative", name="Alternative"))
        spec.write_text(json.dumps(config))
        lab.refs[key] = lab.import_login(key)
    with lab.serve():
        lab.new_project("a")
        lab.spawn("8591")
        lab.spawn(actor)
        lab.write(action="join", agent="8591", harness="pi")
        lab.write(action="leader", agent="8591")
        for name, key, level in [("office", "studio", "high"), ("quiet", "studio", "low"),
                                 ("outside", "remote", "low")]:
            lab.api("models", action="create", profile_id=name, name=name,
                    harness="pi", model="fixture/bench", source_ref=lab.refs[key], effort=level,
                    version=lab.api("models", action="list")["version"], request_id=nonce())
        lab.api("models", action="create", profile_id="design", name="design",
                harness="pi", model="fixture/alternative", source_ref=lab.refs["studio"],
                effort="high", version=lab.api("models", action="list")["version"], request_id=nonce())
        # The staffing picker returns a staged selection to the team form.
        with Terminal(lab).open("en", 110, 32) as tty:
            tty.project_view()
            tty.type("/staff")
            tty.keys("Enter")
            tty.wait("Project team")
            tty.keys("/")
            tty.paste(actor)
            tty.keys("Enter", "m")
            tty.wait("Choose a model")
            tty.keys("d")
            tty.wait("Choose harness")
            tty.paste("pi")
            tty.keys("Enter")
            tty.wait("Choose login")
            tty.paste("studio")
            tty.keys("Enter")
            tty.wait("fixture/bench")
            tty.paste("bench")
            tty.keys("Enter")
            tty.wait("Effort")
            tty.paste("high")
            tty.keys("Enter")
            tty.wait("Member @")
            tty.keys("Enter")
            assert "high" in tty.wait("Y Apply")
            assert actor not in lab.board()["seats"]
            tty.keys("Y")
            tty.wait("Receipt")
        target = lab.board()["seats"][actor]
        assert target["profile_id"] == "office" and target["effort"] == "high"
        lab.new_project("b")
        lab.write("b", action="join", agent=actor, harness="pi", profile_id="outside", revision=1)
        lab.write("b", action="leader", agent=actor)
        other = lab.board("b")
        # Independently project the exact change represented by the picker.
        before = lab.board()
        model_plan = lab.work(action="runtime.preview", version=before["version"],
                              expected_instance=before["instance"],
                              changes=[dict(agent=actor, profile_id="design", revision=1)])
        expected = model_plan["effects"][0]
        assert expected["old"] == target and expected["new"]["source_ref"] == lab.refs["studio"]
        assert expected["new"]["effort"] == "high"

        def select_appointment(tty):
            tty.keys("Tab", "Tab")
            tty.wait("Directory")
            tty.keys("/")
            tty.wait("Search")
            tty.paste("#" + actor)
            tty.keys("Enter")
            tty.wait("Seat" + actor)
            tty.keys("Enter")
            tty.wait("Overview")
            tty.keys("5")
            tty.wait("Configuration")
            tty.keys("Home", "Enter")
            tty.wait("Change model")

        with Terminal(lab).open("en", 112, 32) as tty:
            tty.project_view()
            select_appointment(tty)
            tty.keys("Enter")
            tty.wait("Ctrl+E Manual", timeout=35)
            tty.paste("alternative")
            tty.wait("fixture/alternative")
            tty.keys("Enter")
            tty.wait("Effort")
            tty.paste("high")
            tty.keys("Enter")
            preview = tty.wait("Review changes")
            for token in (actor, "fixture/bench", "fixture/alternative", "office@1", "design@1",
                          "effort high", lab.refs["studio"]["source_id"], "immediately"):
                assert token in preview, (token, preview)
            assert lab.refs["remote"]["source_id"] not in preview
            tty.keys("n")
            tty.wait("Change model")
            assert lab.board()["seats"] == before["seats"] and lab.board()["version"] == before["version"]
            tty.wait("Change effort")
            tty.paste("Change effort")
            tty.keys("Enter")
            tty.wait("Effort")
            tty.paste("low")
            tty.keys("Enter")
            review = tty.wait("Review changes")
            assert "low" in review and "high" in review
            tty.keys("Y")
            tty.wait("Applied batch")
        assert lab.board()["seats"][actor]["profile_id"] == "quiet"
        assert lab.board("b") == other

        def review(text, confirm):
            scope = dict(action="draft", project="a", expected_instance=lab.board()["instance"])
            d = lab.api("secretary", **scope, step="edit", request_id=nonce(), text=text)
            assert d["status"] == "review", d.get("reason")
            choice = d["preview"]["effects"][0]
            step = dict(step="apply", review_id=d["review_id"]) if confirm else dict(step="edit", text="取消")
            lab.api("secretary", **scope, **step, request_id=nonce(), draft_id=d["draft_id"], revision=d["revision"])
            return choice

        effect = review("@8592 的强度改为 high，账号照旧", True)
        assert effect["new"] == target and lab.board()["seats"][actor] == target
        for confirm in (False, True):
            effect = review("@8592 的模型改为 fixture/alternative，账号照旧", confirm)
            # Secretary previews also include the verified identity and name.
            assert effect["identity"] and effect["name"] == "Seat" + actor
            assert {k: effect[k] for k in expected} == expected
            assert lab.board()["seats"][actor] == (expected["new"] if confirm else target)
            assert lab.board("b") == other
        assert review("@8592 的模型改为 fixture/bench，账号照旧", True)["new"] == target
        # Compare the saved choice through both interfaces, including the
        # old account and exact revision when switching back to Pi.
        def switch(remembered, confirm):
            before = lab.board()
            with Terminal(lab).open("en", 112, 32) as tty:
                tty.project_view()
                select_appointment(tty)
                tty.paste("Switch harness")
                tty.keys("Enter")
                tty.wait("Choose harness")
                tty.paste(remembered["harness"])
                tty.keys("Enter")
                tty.wait("Last choice")
                tty.keys("Enter")
                preview = tty.wait("Review changes")
                assert "last choice" in preview and actor in preview
                assert remembered["model"] in preview and "effort " + remembered["effort"] in preview
                if remembered.get("source_ref"):
                    assert remembered["source_ref"]["source_id"] in preview
                    assert remembered["profile_id"] + "@" + str(remembered["revision"]) in preview
                tty.keys("Y" if confirm else "n")
                tty.wait("Applied batch" if confirm else "Last choice")
            if confirm:
                assert lab.board()["seats"][actor] == remembered
            else:
                assert lab.board()["version"] == before["version"]
                assert lab.board()["seats"] == before["seats"]
            assert lab.board("b") == other

        lab.batch([dict(agent=actor, harness="codex", model="gpt-5.5", effort="low")])
        alternate = lab.board()["seats"][actor]
        switch(target, False)
        effect = review("@8592 切换 Harness 到 Pi", True)
        assert effect["new"] == target and effect["source"] == "preference"
        switch(alternate, True)
        switch(target, True)
        assert review("@8592 的强度改为 low", False)["old"] == target
        assert lab.board("b") == other and lab.board()["seats"][actor] == target
        assert len(lab.api("models", action="list")["profiles"]) == 4
        assert all(a.posts == 0 for a in lab.apis.values())
        lab.write(action="leader", agent=actor)
        lab.write(action="create", outcome="fixture-0", scope="documentation",
                  acceptance="Report the authenticated ID")
        lab.write(action="automatic", on=True)
        order = lab.until(lambda: lab.board()["orders"][0], lambda o: o["state"] in ("SUBMITTED", "FAILED"))
        lab.write(action="automatic", on=False)
        assert order["state"] == "SUBMITTED" and lab.apis["studio"].checked == 1
        evidence = lab.work(action="run.history", run=order["delivery_run"])["items"][0]
        assert evidence["claim"]["source_ref"] == target["source_ref"]
        check_effort(lab.apis["studio"], evidence)
        assert lab.apis["remote"].posts == 0 and lab.board("b") == other
        print("H2 · same binding across staffing, people and secretary, role isolation, preference and whoami")


if __name__ == "__main__":
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-journey-"))
        primary(Lab(Path(home)), stack)
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-journey-"))
        appointment(Lab(Path(home)), stack)
