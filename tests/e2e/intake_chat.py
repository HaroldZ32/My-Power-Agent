"""V9. Keep directory details local, bind the approved baseline and resume the team."""
from contextlib import ExitStack
from pathlib import Path
import subprocess
import tempfile

from personal_tools import model_input, setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab
from terminal_lab import Terminal


def git(lab, repo, *args):
    return subprocess.run(["git", "-C", str(repo), *args], check=True, env=lab.env,
                          text=True, capture_output=True, timeout=10).stdout.strip()


def import_or_team(api, messages, names):
    wire = str(messages)
    cont = model_input(messages).get("continuation") or {}
    assert "chat_import" in str(names) and "[local source]" in wire
    for marker in [api.home, api.private, "NEVER-SEND.txt", "TRACKED.md", "ignored-only", "my files", "replacement private"]:
        at = wire.find(marker)
        assert at == -1, "local source disclosed"
    if cont.get("source_index") and cont.get("state") == "answered":
        assert "otherprivate" not in wire
        return "chat_import", dict(source=2)
    if api.team and cont.get("tool") == "chat_import" and cont.get("state") == "done":
        assert "joined" not in str(cont)
        return "chat_staffing", dict(mode="hire", project="portal", harness="pi", count=2, leader="first")
    return proposed(api, messages, names)


def revise_source(lab, api, tty, req):
    replacement = lab.home / "replacement private"
    replacement.mkdir()
    (replacement / "TRACKED.md").write_text("Replacement\n")
    for revision, text, name in [
        (2, f"改用 “{replacement}”，叫 portal。", "portal"),
        (3, "只把项目名改为 gateway，其他不动。", "gateway"),
    ]:
        api.params = dict(project=name)
        tty.keys("2", "Enter")
        tty.paste(text)
        tty.keys("Enter")
        tty.wait("旧版已失效", also=(name, f"· v{revision} "), timeout=35)
        assert lab.api("secretary", action="personal.request", id=req["id"])["state"] == "superseded"
        req = pending(lab, tty)
        assert req["revision"] == revision and req["effect"]["project"] == name
        assert req["effect"]["location"] == str(replacement), "source reverted after revision " + str(revision)
        tty.wait("本机接入", also=(str(replacement), name))
        assert not lab.api("secretary", action="intake", step="list")["drafts"]
    # A concurrent change forces a fresh review and clears decision_id.
    (replacement / "TRACKED.md").write_text("Changed before approval\n")
    tty.keys("1", "Enter")
    # A path may contain "v4" while the terminal still shows revision 3.
    # Wait for the new review header and verify replacement in the store.
    tty.wait("旧版已失效", also=(str(replacement), "gateway", "· v4 "), timeout=20)
    assert lab.api("secretary", action="personal.request", id=req["id"])["state"] == "replaced"
    fresh = pending(lab, tty)
    assert fresh["id"] != req["id"]
    assert fresh["revision"] == 4 and fresh["effect"]["location"] == str(replacement)
    assert fresh["effect"]["source"]["digest"] != req["effect"]["source"]["digest"]
    receipt = approve(lab, api, tty, fresh)
    assert receipt["result"]["project"] == "gateway"
    draft, = lab.api("secretary", action="intake", step="list")["drafts"]
    saved = lab.api("secretary", action="intake", step="get", draft_id=draft["draft_id"])
    assert saved["location"] == str(replacement) and saved["status"] == "imported"
    assert saved["instance"] == lab.board("gateway")["instance"]
    print("V9 change source, then name, imported only the revised directory", api.posts, "Pi posts")


def exercise(lab, case):
    with ExitStack() as stack:
        api = setup(lab, stack, import_or_team)
        api.tool, api.team = "chat_import", case == "git"
        source = lab.home / ("my files" if case != "git" else "repo")
        api.home, api.private = str(lab.home), str(source)
        if case != "new":
            source.mkdir()
            (source / "TRACKED.md").write_text("Fixture\n")
            if case == "git":
                git(lab, source, "init", "-q", "-b", "develop")
                git(lab, source, "add", "TRACKED.md")
                git(lab, source, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                    "commit", "-qm", "Local source")
                baseline = git(lab, source, "rev-parse", "HEAD")
                (source / "TRACKED.md").write_text("Edited\n")
            (source / "NEVER-SEND.txt").write_text("private file\n")
            (source / ".gitignore").write_text("ignored-only\n")
            (source / "ignored-only").write_text("ignored\n")
        with Terminal(lab).open("zh", 132, 45) as tty:
            if case == "git":
                send(api, tty, f"把 “{source}” 接进来叫 portal，招两位，第一位带队。", project="portal")
            elif case == "choose":
                first = lab.home / "otherprivate"
                first.mkdir()
                send(api, tty, f"请确认后接入其中一个 “{first}” 或 “{source}”。")
                tty.wait("请选择本机来源", also=("otherprivate", "my files"), timeout=35)
                tty.keys("2", "Enter")
            elif case == "new":
                send(api, tty, f"创建目录 “{source}” 并接入。")
            else:
                api.params, api.number = {}, 1
                tty.paste(str(source))
                tty.keys("Enter")
            req = pending(lab, tty)
            tty.wait("本机接入", also=("只读", "不启动执行", str(source)))
            assert not lab.api("secretary", action="intake", step="list")["drafts"]
            effect = req["effect"]
            assert effect["write_paths"] == [] and effect["project"] == ("portal" if api.team else "my-files")
            s = effect["source"]
            if case == "edit":
                return revise_source(lab, api, tty, req)
            if case == "git":
                assert s["commit"] == baseline and "TRACKED.md" in str(s["working_changes"])
                assert "NEVER-SEND.txt" not in str(s["paths"])
                tty.wait("仅导入下列提交", also=("未提交", "TRACKED.md"))
                tty.keys("1", "Enter")
                tty.wait("新建 2", also=("任命负责人", "portal"), timeout=35)
                assert lab.api("secretary", action="personal.request", id=req["id"])["state"] == "done"
                req = pending(lab, tty)
                assert req["revision"] == 2 and req["effect"]["kind"] == "staffing"
                assert not lab.board("portal")["seats"]
                assert approve(lab, api, tty, req)["result"]["created"] == 2
                b = lab.board("portal")
                assert len(b["seats"]) == 2 and b["leader"] in b["seats"]
                assert git(lab, source, "rev-parse", "HEAD") == baseline
                assert (source / "TRACKED.md").read_text() == "Edited\n"
            elif case == "drift":
                assert s["kind"] == "directory" and "TRACKED.md" in str(s["paths"])
                (source / "TRACKED.md").write_text("Changed\n")
                tty.keys("1", "Enter")
                tty.wait("旧版已失效", timeout=20)
                fresh, = turns(lab)["pending"]
                assert fresh["revision"] == 2 and fresh["effect"]["source"]["digest"] != s["digest"]
                tty.keys("n")
                tty.wait("已拒绝")
                assert not lab.api("secretary", action="intake", step="list")["drafts"]
                print("V9 pasted directory with spaces. Drift invalidates approval. Refusal leaves no import")
                return
            else:
                if case == "new":
                    assert not source.exists()
                receipt = approve(lab, api, tty, req)
                assert receipt["completed"][0]["kind"] == "imported" and source.exists()
                b = lab.board("my-files")
                assert not b["seats"] and receipt["completed"][0]["instance"] == b["instance"]
                assert lab.api("secretary", action="personal.decide", id=req["id"], revision=req["revision"],
                               decision="approve")["id"] == req["id"]
            assert b["enabled"] and not b["automatic"] and not b["orders"]
            assert not turns(lab)["pending"] and len(lab.api("secretary", action="intake", step="list")["drafts"]) == 1
            print("V9", case, "read-only baseline. No file manifest in prompts.", api.posts, "Pi posts")


if __name__ == "__main__":
    for scenario in ("directory", "drift", "new", "choose", "edit", "git"):
        prefix = "mpa-intake-v4-" if scenario == "edit" else "mpa-intake-"
        with tempfile.TemporaryDirectory(prefix=prefix) as root:
            exercise(Lab(Path(root)), scenario)
