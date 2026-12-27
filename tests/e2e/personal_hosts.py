"""Check real personal-host discovery and whoami using isolated local providers."""
import argparse
import contextlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading

from harness_profiles import REPO, endpoint, login
from roadmap_lab import Lab
from terminal_lab import Terminal


PERSONAL_TOOLS = (
    "whoami",
    "chat_lookup",
    "chat_question",
    "chat_assignment",
    "chat_person",
    "chat_briefing",
    "chat_governance",
    "chat_group",
    "chat_model_config",
    "chat_import",
    "chat_project",
    "chat_goal",
    "chat_order",
    "chat_inquiry",
    "chat_message",
    "chat_meeting",
    "chat_coordination",
    "chat_delivery",
    "chat_staffing",
    "chat_follow",
)


def exercise(home, kind):
    lab = Lab(home)
    binary = shutil.which(kind)
    assert binary
    lab.env.update(MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
    lab.env[f"MPA_{kind.upper()}_BIN"] = binary
    print(subprocess.check_output([binary, "--version"], env=lab.env, cwd=home, timeout=20).decode().strip(),
          flush=True)

    def reply(api, req, me):
        assert "secretary" in str(me) and api.owner in str(me)
        wire = str(req)
        assert "HELLO-USER" in wire
        assert not any(name in wire for name in ("secretary_step", "secretary_context", "secretary_team",
                                                 "mpa_git_sync", "project_snapshot"))
        api.discovered = [name for name in PERSONAL_TOOLS if name in wire]
        return "IDENTITY-VERIFIED"

    with contextlib.ExitStack() as stack:
        api = lab.apis["local"] = stack.enter_context(endpoint(kind, 0))
        api.barrier, api.workflow, api.discovered = threading.Barrier(1), reply, []
        folder = home / "source"
        login(folder, api)
        mode = "agy-gemini" if kind == "agy" else kind
        lab.refs["local"] = lab.cli("mpa", "models", "source", "import", mode, "local", str(folder))["source_ref"]
        stack.enter_context(lab.serve())
        lab.profile("local")
        lab.service("secretary", "local")
        api.owner = lab.api("secretary", action="status")["agent_id"]
        with Terminal(lab).open("en", 102, 30) as tty:
            tty.type("HELLO-USER")
            tty.keys("Enter")
            turn = lab.until(lambda: lab.api("secretary", action="personal.list"),
                             lambda v: v["items"] and v["items"][-1]["status"] in ("interrupted", "done"),
                             timeout=115)["items"][-1]
            assert turn["status"] == "done", turn.get("reason")
            tty.wait("IDENTITY-VERIFIED")
            assert api.checked == 1 and api.discovered == list(PERSONAL_TOOLS), (api.checked, api.discovered)
            print(kind, "personal tool discovery", api.discovered, "verified secretary whoami", api.posts, "posts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=["pi", "codex", "dsh", "agy"])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-private-") as root:
        exercise(Path(root), args.kind)
