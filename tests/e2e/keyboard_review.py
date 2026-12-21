"""D2. Follow visible keyboard hints from Conversation to a single seat change."""
import json
from pathlib import Path
import shutil
import tempfile

from harness_profiles import endpoint, login
from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab, lang, missing):
    def tr(en, zh):
        return zh if lang == "zh" else en

    pi = shutil.which("pi")
    assert pi, "Pi is required for offline catalog discovery"
    lab.env.update(TERM="xterm-256color", NO_COLOR="1", MPA_HOST_MODE="off", MPA_PI_BIN=pi)
    with endpoint("pi", 0) as api:
        # Import once, with both choices in the same isolated Pi account.
        lab.apis["keys"] = api
        folder = lab.home / "private-keys"
        login(folder, api)
        path = folder / "models.json"
        spec = json.loads(path.read_text())
        models = spec["providers"]["fixture"]["models"]
        models.append(dict(models[0], id="draft", name="Draft"))
        path.write_text(json.dumps(spec))
        lab.refs["keys"] = lab.import_login("keys")
        with lab.serve():
            lab.new_project("a")
            lab.profile("keys")
            for agent in ("8651", "8652"):
                lab.spawn(agent)
                lab.write(action="join", agent=agent, harness="pi", profile_id="keys", revision=1)
            lab.write(action="leader", agent="8651")
            before = lab.board()
            catalog = lab.api("models", action="list")
            with Terminal(lab).open(lang, 108, 29) as tty:
                def see(label, *expected):
                    view = tty.wait(label)
                    # tmux can capture the new title before the footer is redrawn.
                    for text in expected:
                        if text not in view:
                            view = tty.wait(text, timeout=3)
                    assert api.secret not in view
                    assert all(text in view for text in (label, *expected)), view
                    return view

                def help_on(page, view, content):
                    # Collect missing hints on both pages without using a hidden key.
                    if hint not in view:
                        missing.append((lang, page, view.strip().splitlines()[-1]))
                        return
                    tty.keys("?")
                    see(content, "Esc")
                    tty.keys("Escape")
                    # Wait for Esc to be consumed before the next escape sequence.
                    lab.until(lambda: dict(screen=tty.run("capture-pane", "-p")),
                              lambda frame: content not in frame["screen"], timeout=4)

                hint = tr("? Help", "? 帮助")
                team = tr("Team models", "模型与团队")
                edit = tr("› Change model", "› 修改模型")
                confirm = tr("Y Confirm", "Y 确认")
                cancel = tr("Esc Cancel", "Esc 取消")
                current = tr("current bench", "当前 bench")
                model_help = tr("Only Y", "按 Y 才写入")

                home = see(hint, tr("Settings", "配置"))
                help_on("Conversation", home, "Shift+Tab")
                tty.keys("BTab")
                settings = see(team, "↑↓", "Enter")
                help_on("Settings", settings, tr("Only the local administrator", "仅本机管理员"))
                tty.keys("Down", "Down", "Down")
                see("▸ " + team, "Enter")
                tty.keys("Enter")
                seats = see("› [ ] #8651", "[ ] #8652", hint, tr("Space Pick", "空格勾选"))
                help_on("Team models", seats, model_help)
                see("› [ ] #8651")
                tty.keys("Down", "Space", "Up")
                see("[x] #8652", "› [ ] #8651", tr("Enter Edit", "回车修改"))
                # The cursor and the checked seat are deliberately different.
                tty.keys("Enter")
                layer = see(edit, "#8652", "↑↓", "Esc")
                assert "#8651" not in layer
                help_on("Change settings", layer, model_help)

                def choose_draft():
                    see(edit)
                    tty.keys("Enter")
                    see("fixture/bench", "2/2", "› " + current, "draft", "#8652", "↑↓", "Esc")
                    tty.keys("Down")
                    view = see("fixture/draft", current, tr("Enter", "回车"))
                    focus, = [line for line in view.splitlines() if "›" in line]
                    assert "draft" in focus and current not in focus, view
                    tty.keys("Enter")

                def cancel_review():
                    # Esc returning to the editor is also a barrier after Enter.
                    tty.keys("Enter", "Escape")
                    see(edit, "#8652")
                    assert lab.board() == before

                def profile_review():
                    choose_draft()
                    see(tr("New settings", "保存后需"), confirm, cancel, "fixture/draft",
                        lab.refs["keys"]["source_id"])

                def seat_review():
                    view = see(tr("Review changes", "核对改动"), confirm, cancel, "#8652",
                               "fixture/bench", "fixture/draft", lab.refs["keys"]["source_id"])
                    assert "#8651" not in view

                profile_review()
                cancel_review()
                assert lab.api("models", action="list") == catalog
                profile_review()
                tty.keys("Y")
                see(tr("Profile saved", "已保存实例"), tr("Enter", "回车"))
                assert lab.board() == before
                saved = lab.api("models", action="list")
                assert len(saved["profiles"]) == 2
                tty.keys("Enter")
                seat_review()
                cancel_review()
                choose_draft()
                seat_review()
                tty.keys("Y")
                see(tr("Applied batch", "已应用批次"))
            after = lab.board()
            assert after["version"] == before["version"] + 1
            assert after["seats"]["8651"] == before["seats"]["8651"]
            seat = after["seats"]["8652"]
            assert seat["model"] == "fixture/draft" and seat["source_ref"] == lab.refs["keys"]
            assert lab.api("models", action="list") == saved
            assert not after["orders"] and not after["automatic"]
        assert api.calls == 0 and not api.error
        print(lang, "NO_COLOR · two canceled reviews, one seat changed, zero inference calls")


if __name__ == "__main__":
    missing = []
    for lang in ("en", "zh"):
        with tempfile.TemporaryDirectory(prefix="keyboard-") as home:
            exercise(Lab(Path(home)), lang, missing)
    assert not missing, ("Missing keyboard help hints", missing)
