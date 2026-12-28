"""Isolated terminal with a fresh tmux server under the fixture home."""
import contextlib
import subprocess
import time

from roadmap_lab import BINS


class Terminal:
    def __init__(self, lab):
        self.lab = lab
        self.args = ["tmux", "-S", str(lab.home / "terminal.sock"), "-f", "/dev/null"]

    def run(self, *args, data=None, check=True):
        return subprocess.run([*self.args, *args], cwd=self.lab.home, env=self.lab.env,
                              capture_output=True, text=True, timeout=6, check=check, input=data).stdout

    @contextlib.contextmanager
    def open(self, lang="en", width=86, height=24, legacy=False, args=(), ready=None, bins=BINS,
             pane_env=(), *, clear_language=False, wrapper=()):
        """Pass lang=None to exercise the program's own language selection."""
        self.lang = lang
        environment = ["-u", "MPA_LANG"] if clear_language else []
        self.run("new-session", "-d", "-x", str(width), "-y", str(height),
                 *wrapper, "env", *environment, *pane_env, str(bins / "mpa"),
                 *(["--lang", lang] if lang is not None else []),
                 *(["--legacy"] if legacy else []), *args)
        try:
            title = "对话" if lang == "zh" else "Chat" if width < 43 else "Conversation"
            self.wait(ready or ("Workspace" if legacy else title))
            yield self
        finally:
            self.run("kill-server", check=False)

    def desk(self):
        """Explicit local workbench for legacy project and form scenarios."""
        self.type("/desk")
        self.keys("Enter")

    def project_view(self, index=0):
        """Choose the explicit compatibility view before a project-specific exercise."""
        self.type("/project")
        self.keys("Enter", *(["Down"] * (index + 1)), "Enter")
        # The project switch is asynchronous. Keys entered while the previous
        # view still owns focus must not act on the newly selected project.
        self.wait("本机工作台" if self.lang == "zh" else "Local workbench",
                  absent=("处理中…", "Working…"))

    def keys(self, *keys):
        self.run("send-keys", *keys)

    def type(self, text):
        self.run("send-keys", "-l", "--", text)

    def paste(self, text):
        self.run("load-buffer", "-", data=text)
        self.run("paste-buffer", "-p", "-d")

    def say(self, text):
        self.type(text)
        self.keys("Enter")

    def wait(self, label, timeout=12, *, also=(), absent=()):
        # tmux can capture a partial redraw. Require the title and all review
        # fields in one frame before sending any confirmation keys.
        expected = (label, *also)
        view = ""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            view = self.run("capture-pane", "-p")
            # A dismissed popup often repeats its underlying draft or title.
            # Wait for it to leave before entering the next key sequence.
            if all(text in view for text in expected) and not any(text in view for text in absent):
                return view
            time.sleep(.05)
        raise AssertionError(([text for text in expected if text not in view],
                              [text for text in absent if text in view], view[-1400:]))


def turn_metrics(turn, model_requests, decisions=0):
    """Collect host starts, tool calls, duplicates and user decisions for a turn."""
    calls = turn.get("calls") or []
    seen = {}
    tools = []
    for c in calls:
        src = c.get("source") or {}
        key = (c.get("tool"), src.get("view") or src.get("kind"), src.get("project"))
        tools.append((c.get("tool"), src.get("view") or src.get("kind"), c.get("state")))
        if c.get("state") != "waiting":
            seen[key] = seen.get(key, 0) + 1
    duplicates = sum(max(0, count - 1) for count in seen.values())
    return dict(
        decisions=decisions,
        host_starts=int(turn.get("starts") or 0),
        model_requests=model_requests,
        tools=tools,
        tool_calls=len(calls),
        duplicate_tools=duplicates,
    )
