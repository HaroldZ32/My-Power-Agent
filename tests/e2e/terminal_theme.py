"""D1. Check the styles tmux receives, using isolated terminal preferences."""
import re
from pathlib import Path
from tempfile import TemporaryDirectory

from roadmap_lab import Lab
from terminal_lab import Terminal


# Page, body, focus, error and muted colors from the shared RGB themes.
COLORS = {
    "dark": ((14, 21, 32), (235, 241, 248), (85, 218, 201), (255, 144, 151), (159, 177, 200)),
    "light": ((248, 250, 253), (22, 31, 47), (0, 91, 88), (150, 25, 43), (78, 92, 113)),
    "high-contrast": ((0, 0, 0), (255, 255, 255), (100, 255, 241), (255, 157, 157), (218, 223, 236)),
}
SGR = re.compile(r"\x1b\[([\d;]*)m")


def style_at(ansi, label):
    # tmux carries graphics settings across rows. RGB components are data,
    # even when their values coincide with a reset or a modifier.
    fg = bg = None
    bold = reverse = False
    for group in SGR.findall(ansi[:ansi.index(label)]):
        codes = iter(int(code or 0) for code in group.split(";"))
        for code in codes:
            if code == 0:
                fg = bg = None
                bold = reverse = False
            elif code in (1, 22):
                bold = code == 1
            elif code in (7, 27):
                reverse = code == 7
            elif code in (38, 48):
                mode = next(codes)
                assert mode == 2, group
                rgb = (next(codes), next(codes), next(codes))
                if code == 38:
                    fg = rgb
                else:
                    bg = rgb
            elif code == 39:
                fg = None
            elif code == 49:
                bg = None
            else:
                assert not (30 <= code <= 47 or 90 <= code <= 107), group
    return fg, bg, bold, reverse


def expected(theme):
    page, body, focus, error, muted = COLORS[theme] if theme else (None,) * 5
    return dict(selected=(page, focus, True, not theme), body=(body, page, False, False),
                accent=(focus, page, True, False), error=(error, page, not theme, False),
                hint=(muted, page, False, False))


def check_styles(tty, theme, **labels):
    # Wait for all labels in one styled frame, even during a partial repaint.
    frame = tty.lab.until(lambda: dict(ansi=tty.run("capture-pane", "-e", "-p")),
                          lambda v: all(label in v["ansi"] for label in labels.values()), timeout=5)
    styles = expected(theme)
    for role, label in labels.items():
        actual = style_at(frame["ansi"], label)
        assert actual == styles[role], (theme, label, actual, styles[role])


def pages(tty, theme, pane_env=()):
    with tty.open(width=110, height=29, pane_env=pane_env):
        tty.project_view()
        tty.type("/staff")
        tty.keys("Enter")
        check_styles(tty, theme, selected="› @8793", body="@8794")
        tty.keys("Down")
        check_styles(tty, theme, selected="› @8794", body="@8793")
        tty.keys("Escape")
        tty.wait("Local workbench", absent=("Working…",))
        tty.type("/model")
        tty.keys("Enter")
        check_styles(tty, theme, selected="› [ ] #8791", body="[ ] #8792")
        tty.keys("Enter")
        check_styles(tty, theme, selected="› Change model", body="Switch login")
        tty.keys("Escape")
        tty.wait("Enter Edit", also=("#8791", "#8792"))
        tty.keys("Escape")
        tty.wait("Local workbench", absent=("Working…",))
        tty.type("/meeting")
        tty.keys("Enter")
        # The meeting list uses an accent and a bold marker on the page background.
        # Members are checking in. There is no pending decision for the user.
        tty.wait("Checking in", also=("Next · Check in",), absent=("Decide ·",))
        check_styles(tty, theme, accent="› Login policy", body="Enter Actions")
    with tty.open(width=110, height=29, args=["memory"], ready="Model Config", pane_env=pane_env):
        check_styles(tty, theme, selected="▶ Memory Data Dir", body="Model Config")
        # Storage has no model target. The local error must not start discovery.
        tty.keys("a", "/")
        check_styles(tty, theme, error="Select an LLM, Embedding or Rerank field.")
        tty.keys("Enter")
        check_styles(tty, theme, hint="Enter Confirm | Esc Cancel")
        tty.keys("Escape")
        # The selected field remains visible behind the editor.
        tty.lab.until(lambda: dict(screen=tty.run("capture-pane", "-p")),
                      lambda v: "▶ Memory Data Dir" in v["screen"] and "Enter Confirm" not in v["screen"],
                      timeout=5)
        tty.keys("Down")
        check_styles(tty, theme, selected="▶ LLM Enabled", body="Model Config")


def menus(tty, theme):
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
            assert style_at(view["ansi"], "›") == expected(theme)["selected"], repr(previous)
            if not theme:
                for group in SGR.findall(view["ansi"]):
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
        for agent in ("8793", "8794"):
            lab.spawn(agent)
        goal = lab.write(action="create", outcome="Review lock policy", scope="api",
                         acceptance="Tests", input_baseline="policy-v1")["id"]
        spec = dict(goal=goal, topic="Login policy", question="How long should the lock last?",
                    impact="Unlock tests", options=["10 minutes", "30 minutes"])
        preview = lab.work(action="meeting.preview", expected_instance=lab.board()["instance"], **spec)
        lab.write(action="meeting.open", preview=preview["preview"], **spec)
        before = lab.board()
        settings = lab.request("config")["config"]
        with tty.open("zh", 32, 12):
            tty.type("?")
            tty.wait("Ctrl+N")
            tty.keys("Escape")
            # Wait for the input box before sending text. An adjacent Escape
            # and character can be interpreted as one Alt-modified key.
            tty.wait("发消息给秘书", absent=("Ctrl+N", "提示"))
            tty.type("中文?")
            tty.wait("中文?", absent=("提示",))
            tty.keys("C-k")
            tty.type("theme")
            tty.keys("Enter")
            tty.wait("主题预览")
            tty.keys("Down", "Down", "Enter")
            tty.wait("主题预览")
            assert not pref.exists()
            tty.keys("Escape")
            tty.wait("中文?", absent=("主题预览",))
            assert not pref.exists()
        for n, value in enumerate(("dark", "light", "high-contrast", "auto")):
            lab.env["COLORFGBG"] = "0;15" if n % 2 else "15;0"
            theme = "light" if value == "auto" else value
            with tty.open(width=80 if n % 2 else 120, height=26):
                tty.project_view()
                tty.type("/theme")
                tty.keys("Enter")
                tty.wait("Theme preview")
                tty.keys("Down", "Y")
                lab.until(lambda: dict(saved=pref.read_text().strip() if pref.exists() else ""),
                          lambda result: result["saved"] == value, timeout=4)
                menus(tty, theme)
                tty.run("resize-window", "-x", "32", "-y", "12")
                tty.wait("Try")
                tty.run("resize-window", "-x", "19", "-y", "6")
                tty.wait("32 × 12")
            pages(tty, theme)
        # tmux can set COLORTERM for a new pane. Force the capabilities
        # seen by mpa itself to test an ordinary indexed-color terminal.
        limited = ("-u", "COLORTERM", "TERM=xterm-256color")
        with tty.open(pane_env=limited):
            tty.project_view()
            menus(tty, None)
        pages(tty, None, limited)
        lab.env.update(COLORTERM="truecolor", NO_COLOR="1")
        with tty.open():
            tty.project_view()
            menus(tty, None)
        pages(tty, None)
        assert lab.board() == before and lab.request("config")["config"] == settings
        print("Staffing, model choices, meeting room, memory focus and errors across six terminal settings OK")
        print("Narrow and wide tmux, CJK, help, theme preview, persistence, ANSI, limited color and NO_COLOR OK")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="colors-") as tmp:
        check(Lab(Path(tmp)))
