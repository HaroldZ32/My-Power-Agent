"""Exercise a real terminal with isolated preferences, including ANSI capture."""
import re
from pathlib import Path
from tempfile import TemporaryDirectory

from roadmap_lab import Lab
from terminal_lab import Terminal


def fallback(tty):
    def selected():
        ansi = tty.run("capture-pane", "-e", "-p")
        return dict(ansi=ansi, row=next((line for line in ansi.splitlines() if "›" in line), ""))

    for key, label in (("/", "Esc Cancel"), ("@", "@8791")):
        tty.type(key)
        tty.wait(label)
        previous = ""
        for step in range(2):
            if step:
                tty.keys("Down")
            view = tty.lab.until(selected, lambda v: v["row"] and v["row"] != previous, timeout=5)
            previous = view["row"]
            if key == "@":
                assert f"@{8791 + step}" in previous, previous
            # tmux carries SGR attributes across rows. Check the effective
            # style at the marker, including resets on the preceding lines.
            active = set()
            sgr = re.compile(r"\x1b\[([\d;]*)m")
            for group in sgr.findall(view["ansi"].split("›")[0]):
                for code in group.split(";"):
                    if code in ("", "0"):
                        active.clear()
                    elif code in ("22", "27"):
                        active.discard("1" if code == "22" else "7")
                    else:
                        active.add(code)
            assert {"1", "7"} <= active, repr(previous)
            for group in sgr.findall(view["ansi"]):
                for code in group.split(";"):
                    assert not re.fullmatch(r"[34][0-8]|9[0-7]|10[0-7]", code), repr(group)
        tty.keys("Escape")
        tty.wait("Try")


def check(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off", COLORTERM="truecolor")
    pref = lab.home / ".config/mpa/theme"
    tty = Terminal(lab)
    with lab.serve():
        lab.new_project("a")
        for agent in ("8791", "8792"):
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="codex")
        lab.write(action="leader", agent="8791")
        with tty.open("zh", 32, 12):
            tty.type("?")
            tty.wait("Ctrl+N")
            tty.keys("Escape")
            tty.type("中文?")
            tty.wait("中文?")
            tty.keys("C-k")
            tty.type("theme")
            tty.keys("Enter")
            tty.wait("主题预览")
            tty.keys("Down", "Down", "Enter")
            tty.wait("主题预览")
            assert not pref.exists()
            tty.keys("Escape")
            tty.wait("中文?")
            assert not pref.exists()
        colors = set()
        for n, value in enumerate(("dark", "light", "high-contrast", "auto")):
            lab.env["COLORFGBG"] = "0;15" if n % 2 else "15;0"
            with tty.open(width=80 if n % 2 else 120, height=26):
                tty.type("/theme")
                tty.keys("Enter")
                tty.wait("Theme preview")
                tty.keys("Down", "Y")
                lab.until(lambda: dict(saved=pref.read_text().strip() if pref.exists() else ""),
                          lambda result: result["saved"] == value, timeout=4)
                tty.type("/")
                tty.wait("Esc Cancel")
                ansi = tty.run("capture-pane", "-e", "-p")
                assert "›" in ansi and "\x1b[" in ansi
                colors.add(ansi)
                tty.keys("Escape")
                tty.run("resize-window", "-x", "32", "-y", "12")
                tty.wait("Try")
                tty.run("resize-window", "-x", "19", "-y", "6")
                tty.wait("32 × 12")
        assert len(colors) >= 3
        # tmux can set COLORTERM for a new pane. Force the capabilities
        # seen by mpa itself to test an ordinary indexed-color terminal.
        with tty.open(pane_env=("-u", "COLORTERM", "TERM=xterm-256color")):
            fallback(tty)
        lab.env.update(COLORTERM="truecolor", NO_COLOR="1")
        with tty.open():
            fallback(tty)
        print("Narrow and wide tmux, CJK, help, theme preview, persistence, ANSI, limited color and NO_COLOR OK")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="colors-") as tmp:
        check(Lab(Path(tmp)))
