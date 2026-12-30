"""M78 V23/V24. Real tmux terminals. V23 defaults to Pi with a local model stream.

--offline runs only the isolated terminal matrix and zero-launch checks.
--live is a separate, billable Codex readback check. Supply one independently
generated, operator-reviewed short line on stdin. See home_readback.py.
"""
import argparse
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import tempfile
import threading

from home_readback import check_empty, live, stop_after
from personal_tools import setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


# Keep the pane alive after *mpa* exits. Check the same PTY before and after
# the child, including paste delimiters on the next line read by the shell.
PROBE = ("sh", "-c", """
before=$(stty -g) || exit 1
"$@"
status=$?
test "$(stty -g)" = "$before" || exit 2
echo "RESTORED=$status"
IFS= read -r line
test "$line" = probe || exit 3
echo PASTE-CLEAN
read -r done
""", "check-terminal")


class Trial:
    def __init__(self, case, report):
        self.case = case
        self.report = report
        self.count = 0
        self.exits = 0

    def frame(self, tty, action, label, **kwargs):
        screen = tty.wait(label, **kwargs)
        self.capture(screen, action)

    def capture(self, screen, action):
        self.count += 1
        if self.report:
            path = self.report / f"{self.case}-{self.count:03}.txt"
            path.write_text(f"{action}\n{screen}", encoding="utf-8")

    @staticmethod
    def title(expected, width):
        return "对话" if expected == "zh" else "Chat" if width < 43 else "Conversation"

    @contextmanager
    def open(self, lab, expected, lang=None, width=90, height=26, **kwargs):
        title = self.title(expected, width)
        with Terminal(lab).open(lang, width, height, ready=title, wrapper=PROBE, **kwargs) as tty:
            self.frame(tty, f"start {width}x{height} --lang={lang}", title)
            yield tty
            self.frame(tty, "mpa exited and restored tty attributes", "RESTORED=0")
            flags = tty.run("display-message", "-p", "#{alternate_on} #{mouse_any_flag} #{cursor_flag}")
            assert flags.strip() == "0 0 1", flags
            tty.paste("probe")
            tty.keys("Enter")
            self.frame(tty, "shell receives plain paste", "PASTE-CLEAN")
            self.exits += 1


def exit_matrix(trial, lab):
    for lang in ("zh", "en"):
        for width, height in ((32, 12), (100, 28)):
            exit_size(trial, lab, lang, width, height)


def exit_size(trial, lab, lang, width, height):
    params = (lab, lang, lang, width, height)
    with trial.open(*params) as tty:
        tty.say('/"exit"')
        trial.frame(tty, "quoted command has no match", '/"exit"  ·  ↑↓')
        tty.keys("Escape")
        trial.frame(tty, "quoted search dismissed", trial.title(lang, width), absent=('/"exit"',))
        tty.type("/exi")
        tty.keys("Enter")
        trial.frame(tty, "partial match stays open", "/exi  ·  Tab", also=("/exit",))
        tty.type("t")
        trial.frame(tty, "typed /exit", "/exit  ·  ↑↓")
        tty.keys("Enter")
    with trial.open(*params) as tty:
        tty.paste("/exit")
        tty.keys("Enter")
        trial.frame(tty, "paste stays in draft", "Ctrl+K", also=("/exit",))
        tty.keys("C-k")
        tty.paste("exit")
        tty.keys("Enter")
        trial.frame(tty, "pasted query stays open", "/exit  ·  Tab")
        tty.keys("Tab")
        trial.frame(tty, "explicitly selected command", "/exit  ·  ↑↓")
        tty.keys("Enter")
    for key in ("C-c", "Q"):
        with trial.open(*params) as tty:
            tty.type('Q "/exit"')
            trial.frame(tty, "Q and quoted text in a draft", 'Q "/exit"')
            tty.paste(" · /exit")
            trial.frame(tty, "paste within a draft", '"/exit" · /exit')
            if key == "Q":
                tty.keys("Escape")
                trial.frame(tty, "browse before Q", "输入" if lang == "zh" else "Write")
            tty.keys(key)


def reattach(trial, lab, request_id, prompt):
    def active():
        items = turns(lab)["items"]
        assert len(items) == 1
        item = items[0]
        assert item["request_id"] == request_id and item["starts"] == 1
        assert item["status"] == "generating" and not item.get("cancelling")

    # The same request remains live across terminals, language changes
    # and exit methods. Do not enter browse mode via Esc during a run,
    # since that key explicitly asks the console to interrupt it.
    for lang, key in (("zh", "/exit"), ("en", "C-c")):
        active()
        with trial.open(lab, lang, lang) as tty:
            trial.frame(tty, "reattach to background turn", prompt)
            if key == "/exit":
                tty.say(key)
            else:
                tty.keys(key)
    active()


def exits(trial, lab, offline):
    if offline:
        lab.env["MPA_HOST_MODE"] = "off"
        with stop_after(85), lab.serve():
            check_empty(lab)
            exit_matrix(trial, lab)
            check_empty(lab)
        print("V23 offline terminals only. No model or background readback tested.")
        return dict(exit_requests=0, host_starts=0, background_cancellations=0)

    prompt, response = nonce()[:12], nonce()[:12]
    accepted = threading.Event()
    release = threading.Event()

    def reply(api, messages, names):
        assert prompt in str(messages) and "/exit" not in str(messages)
        accepted.set()
        assert release.wait(45)
        return response

    with ExitStack() as stack:
        api = setup(lab, stack, reply)
        stack.callback(release.set)
        exit_matrix(trial, lab)
        assert api.posts == 0 and not accepted.is_set() and not turns(lab)["items"]
        with trial.open(lab, "en", "en") as tty:
            tty.say(prompt)
            assert accepted.wait(45)
            before = turns(lab)["items"][-1]
            assert before["status"] == "generating"
            tty.type("/exit")
            trial.frame(tty, "quit while Pi is running", "/exit")
            tty.keys("Enter")

        reattach(trial, lab, before["request_id"], prompt)
        release.set()
        page = lab.until(lambda: turns(lab), lambda p: p["items"][-1]["status"] == "done", timeout=45)
        assert len(page["items"]) == 1 and not page["pending"]
        done = page["items"][0]
        assert done["request_id"] == before["request_id"] and done["starts"] == 1
        assert done["answer"] == response and not done.get("cancelling")
        with trial.open(lab, "en", clear_language=True) as tty:
            trial.frame(tty, "read completed reply after reopening", response)
            tty.keys("C-c")
        assert api.posts == 1 and len(turns(lab)["items"]) == 1
        print("V23 exit requests 0, background cancellations 0, Pi control prompt 1, replies 1")
        return dict(user_actions=1, model_requests=api.posts, approvals=len(page["pending"]),
                    host_starts=done["starts"], exit_requests=api.posts - 1,
                    background_cancellations=sum(bool(t.get("cancelling")) for t in page["items"]))


def switch(trial, tty, lang):
    tty.keys("Escape")
    trial.frame(tty, "browse", "Write" if lang == "zh" else "输入")
    tty.keys("L")
    trial.frame(tty, "switch language", "对话" if lang == "zh" else "Conversation")


def locale_order(trial, lab, shared):
    # Each precedence case starts from its own saved value, independent of
    # which language the previous terminal wrote back on exit.
    for saved, environment, expected in (
        ("zh", ("MPA_LANG=", "LC_ALL=C", "LC_MESSAGES=en_US.UTF-8"), "zh"),
        ("en", ("MPA_LANG=zh", "LC_ALL=C"), "zh"),
        ("invalid", ("LC_ALL=C", "LC_MESSAGES=zh_CN.UTF-8", "LANG=zh_CN.UTF-8"), "en"),
        ("invalid", ("LC_MESSAGES=zh_CN.UTF-8", "LANG=C.UTF-8"), "zh"),
        ("invalid", ("LC_ALL=", "LC_MESSAGES=", "LANG=zh_CN.UTF-8"), "zh"),
    ):
        original = saved + "\n"
        shared.write_text(original)
        environment_for_cli = dict(lab.env)
        environment_for_cli.pop("MPA_LANG", None)
        environment_for_cli.update(value.split("=", 1) for value in environment)
        title = "第一次使用" if expected == "zh" else "First steps"
        assert title in lab.invoke("mpa", "--help", env=environment_for_cli).decode()
        assert shared.read_text() == original
        with trial.open(lab, expected, clear_language=True, pane_env=environment) as tty:
            tty.keys("C-c")
        assert shared.read_text() == expected + "\n", environment


def language(trial, lab):
    path = lab.home / ".config/mpa/language"
    lab.env["MPA_LANG"] = "zh"
    for exit_key, final in (("/exit", "zh"), ("C-c", "en"), ("Q", "zh")):
        with trial.open(lab, "en" if final == "zh" else "zh", clear_language=True) as tty:
            switch(trial, tty, final)
            if exit_key == "/exit":
                tty.keys("I")
                tty.say("/exit")
            else:
                tty.keys(exit_key)
        assert path.read_text() == final + "\n"
        with trial.open(lab, final, clear_language=True) as tty:
            tty.keys("C-c")
    lab.env["MPA_LANG"] = "en"
    with trial.open(lab, "en") as tty:
        tty.keys("C-c")
    assert path.read_text() == "en\n"
    with trial.open(lab, "zh", "zh") as tty:
        tty.keys("C-c")
    assert path.read_text() == "zh\n"
    inode = path.stat().st_ino
    assert b"First steps" in lab.invoke("mpa", "--lang", "en", "--help")
    lab.invoke("mpa", "--version")
    lab.invoke("mpa")
    lab.invoke("mpa", "--lang", "xx", fail=True)
    assert path.stat().st_ino == inode and path.read_text() == "zh\n"

    # Separate HOME directories and deliberately shared XDG directories.
    with tempfile.TemporaryDirectory(prefix="v24-other-") as folder:
        other = Lab(Path(folder))
        with trial.open(lab, "zh", clear_language=True) as left, trial.open(other, "en") as right:
            left.keys("C-c")
            right.keys("C-c")
        assert path.read_text() == "zh\n"
        assert (other.home / ".config/mpa/language").read_text() == "en\n"
        xdg = lab.home / "config"
        first = dict(XDG_CONFIG_HOME=str(xdg))
        lab.env.update(first)
        other.env.update(first)
        with trial.open(lab, "zh", "zh") as left:
            with trial.open(other, "en", "en") as right:
                right.keys("C-c")
            shared = xdg / "mpa/language"
            assert shared.read_text() == "en\n"
            trial.frame(left, "other session exited, local language unchanged", "对话")
            left.keys("C-c")
        assert shared.read_text() == "zh\n"
        assert list(shared.parent.iterdir()) == [shared]

    locale_order(trial, lab, shared)
    shared.write_bytes(b"\xff")
    with trial.open(lab, "en", clear_language=True) as tty:
        switch(trial, tty, "zh")
        tty.keys("Q")
    assert shared.read_text() == "zh\n"
    shared.write_text("invalid")
    with trial.open(lab, "zh", clear_language=True, pane_env=("LC_MESSAGES=zh_CN.UTF-8",)) as tty:
        tty.keys("C-c")
    shared.parent.chmod(0o555)
    try:
        with trial.open(lab, "zh", clear_language=True) as tty:
            switch(trial, tty, "en")
            tty.keys("Q")
        if os.geteuid() != 0:
            assert shared.read_text() == "zh\n"
    finally:
        shared.parent.chmod(0o700)
    # ENOTDIR also exercises a guaranteed write failure when running as root.
    lab.env["XDG_CONFIG_HOME"] = str(shared)
    with trial.open(lab, "en", clear_language=True) as tty:
        switch(trial, tty, "zh")
        tty.keys("Q")
    lab.env["XDG_CONFIG_HOME"] = "relative"
    with trial.open(lab, "zh", clear_language=True) as tty:
        tty.keys("C-c")
    assert not (lab.home / "relative").exists()
    print("V24 three normal exits, overrides, two terminals, CLI, corrupt and read-only settings")
    return {}


def options(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--case", choices=["V23", "V24"])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--offline", action="store_true", help="skip Pi, leave V23 readback pending")
    mode.add_argument("--live", action="store_true", help="V23 only, one real Codex turn, may incur charges")
    parser.add_argument("--product-home", type=Path, help="explicit authorized Codex source directory")
    parser.add_argument("--model", help="explicit Codex model ID")
    parser.add_argument("--reviewed", action="store_true",
                        help="operator verified fresh independent generation and approved this line for sending")
    parser.add_argument("--report", type=Path, help="new private directory for terminal frames")
    args = parser.parse_args(argv)
    if not __debug__:
        parser.error("terminal checks require assertions")
    if args.live:
        if not (args.case == "V23" and args.product_home and args.product_home.is_dir()
                and args.model and args.model.strip() and args.reviewed):
            parser.error("--live requires --case V23 --product-home DIR --model ID --reviewed")
    elif args.product_home is not None or args.model is not None or args.reviewed:
        parser.error("Codex options require explicit --live")
    return args


def main():
    args = options()
    if args.report:
        args.report.mkdir(mode=0o700, parents=True, exist_ok=False)
    elif args.live:
        args.report = Path(tempfile.mkdtemp(prefix="mpa-v23-evidence-", dir="/tmp"))
    if args.live:
        print("Private terminal evidence:", args.report, flush=True)
    for case in ([args.case] if args.case else ["V23", "V24"]):
        with tempfile.TemporaryDirectory(prefix=f"{case}-") as folder:
            trial = Trial(case, args.report)
            fixture = Lab(Path(folder))
            if args.live:
                metrics = live(trial, fixture, args)
            elif case == "V23":
                metrics = exits(trial, fixture, args.offline)
            else:
                metrics = language(trial, fixture)
            print(case, trial.exits, "clean exits,", trial.count, "checked frames")
            print("AUTONOMY " + json.dumps(metrics))


if __name__ == "__main__":
    main()
