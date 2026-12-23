"""B5. Use a mixed selection in the real terminal, with loopback-only logins."""
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import tempfile

from harness_profiles import endpoint, login
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


SOURCES = [("8312", "north", "pi"), ("8313", "south", "pi"), ("8314", "west", "codex")]
LEADER = "8311"


def profiles(lab, stack):
    for i, (agent, key, kind) in enumerate(SOURCES):
        tool = shutil.which(kind)
        assert tool, "missing " + kind
        lab.env[f"MPA_{kind.upper()}_BIN"] = tool
        server = lab.apis[key] = stack.enter_context(endpoint(kind, i))
        server.level, server.owner = "low", agent
        folder = lab.home / ("private-" + key)
        login(folder, server)
        if kind == "pi":
            path = folder / "models.json"
            doc = json.loads(path.read_text())
            choices = doc["providers"]["fixture"]["models"]
            choices.append(dict(choices[0], id="alternate", name="Alternate"))
            path.write_text(json.dumps(doc))
        lab.refs[key] = lab.import_login(key)


def prepare(lab):
    lab.new_project("a")
    lab.spawn(LEADER)
    lab.write(action="join", agent=LEADER, harness="pi")
    lab.write(action="leader", agent=LEADER)
    targets = {}
    for agent, key, kind in SOURCES:
        lab.spawn(agent)
        listing = lab.api("models", action="discover", project="a", instance=lab.board()["instance"],
                          scene="work", role="member", harness=kind, source_ref=lab.refs[key])
        available = [row["selection"] for row in listing["models"]]
        supported = [row["selection"] for row in listing["models"]
                     if {"low", "high"}.issubset(row["effort"]["levels"])]
        # Avoid ambiguous substring matches in the filter. A CLI may still
        # list a legacy model without advertising any supported levels.
        target = next(m for m in supported if sum(m in other for other in available) == 1)
        base = next(m for m in supported if m != target)
        targets[key] = (base, target)
        for suffix, level in (("base", "low"), ("boost", "high"), ("next", "high")):
            model = target if suffix == "next" else base
            lab.api("models", action="create", profile_id=f"{key}-{suffix}", name=f"{key} {suffix}",
                    harness=kind, model=model, source_ref=lab.refs[key], effort=level,
                    version=lab.api("models", action="list")["version"], request_id=nonce())
        lab.write(action="join", agent=agent, harness=kind, profile_id=key + "-base", revision=1)
    return targets


def choose_members(tty):
    tty.keys("BTab", "Down", "Down", "Down", "Enter")
    tty.wait("On demand")
    tty.keys("a", "Space", "Enter")
    tty.wait("Change model · keep each login")


def group_review(lab, targets, effort):
    before = lab.board()
    with Terminal(lab).open("en", 126, 40) as tty:
        tty.project_view()
        choose_members(tty)
        tty.paste("Change effort" if effort else "Change model")
        tty.keys("Enter")
        screen = tty.wait("Review all selected seats")
        assert all(agent in screen for agent, _, _ in SOURCES)
        tty.keys("End", "Enter")
        tty.wait("Choose a model for every login first")
        tty.keys("Home")
        for agent, key, kind in SOURCES:
            tty.keys("Enter")
            if not effort:
                model = targets[key][1]
                tty.wait("Ctrl+E Manual", timeout=35)
                tty.paste(model)
                tty.wait("Search " + model)
                tty.keys("Enter")
            tty.wait("Effort", timeout=35)
            tty.wait("high")
            tty.paste("high")
            tty.keys("Enter")
            screen = tty.wait("Review all selected seats")
            assert f"[x] {kind} · {key}" in screen and agent in screen, screen
            assert lab.board()["seats"] == before["seats"]
        tty.keys("Enter")
        review = tty.wait("Review changes")
        assert all(agent in review for agent, _, _ in SOURCES)
        assert all(api.secret not in review for api in lab.apis.values())
        tty.keys("n")
        tty.wait("Review all selected seats")
        assert lab.board()["version"] == before["version"]
        tty.keys("Enter")
        tty.wait("Review changes")
        tty.keys("Y")
        tty.wait("batch")
    after = lab.board()
    assert after["version"] == before["version"] + 1
    assert after["seats"][LEADER] == before["seats"][LEADER]
    for agent, key, kind in SOURCES:
        seat = after["seats"][agent]
        assert seat["harness"] == kind and seat["source_ref"] == lab.refs[key]
        assert seat["profile_id"] == key + ("-boost" if effort else "-next")
        assert seat["effort"] == "high"
    print("Effort" if effort else "Model", "· 3 of 4 seats, 3 logins, 2 hosts, cancel then one commit")


def switch_host(lab, targets):
    before = lab.board()
    for confirm in (False, True):
        with Terminal(lab).open("en", 126, 40) as tty:
            tty.project_view()
            choose_members(tty)
            tty.paste("Switch harness")
            tty.keys("Enter")
            tty.wait("Choose harness")
            tty.paste("pi")
            tty.keys("Enter")
            tty.wait("Choose login")
            tty.paste("north")
            tty.keys("Enter")
            tty.wait("Ctrl+E Manual", timeout=35)
            tty.paste(targets["north"][0])
            tty.keys("Enter")
            tty.wait("Effort")
            tty.paste("low")
            tty.keys("Enter")
            review = tty.wait("Review changes")
            assert all(agent in review for agent, _, _ in SOURCES)
            assert review.count("north-base@1") == len(SOURCES)
            assert lab.board()["seats"] == before["seats"]
            if confirm:
                tty.keys("Y")
                tty.wait("batch")
            else:
                tty.keys("n")
                tty.wait("Esc Back")
                assert lab.board()["seats"] == before["seats"]
                assert lab.board()["version"] == before["version"]
    after = lab.board()
    assert after["version"] == before["version"] + 1
    assert after["seats"][LEADER] == before["seats"][LEADER]
    for agent, _, _ in SOURCES:
        seat = after["seats"][agent]
        assert seat["harness"] == "pi" and seat["source_ref"] == lab.refs["north"]
        assert seat["profile_id"] == "north-base" and seat["effort"] == "low"
    print("Explicit switch · cancel, recheck Pi login, commit once, unselected leader unchanged")


def exercise(lab, stack):
    lab.env.update(TERM="xterm-256color")
    profiles(lab, stack)
    with lab.serve():
        targets = prepare(lab)
        group_review(lab, targets, True)
        group_review(lab, targets, False)
        switch_host(lab, targets)
        assert not any(api.posts for api in lab.apis.values())


if __name__ == "__main__":
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-mix-"))
        exercise(Lab(Path(home)), stack)
