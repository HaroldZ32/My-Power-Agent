"""Exercise a real terminal with isolated preferences, including ANSI capture."""
from pathlib import Path
from tempfile import TemporaryDirectory

from roadmap_lab import Lab
from terminal_lab import Terminal


def check(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off", COLORTERM="truecolor")
    pref = lab.home / ".config/mpa/theme"
    tty = Terminal(lab)
    with lab.serve():
        lab.new_project("a")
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
        lab.env["NO_COLOR"] = "1"
        with tty.open():
            tty.type("/")
            tty.wait("Esc Cancel")
            assert "›" in tty.run("capture-pane", "-p")
        print("Narrow and wide tmux, CJK, help, theme preview, persistence, ANSI and fallback OK")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="colors-") as tmp:
        check(Lab(Path(tmp)))
